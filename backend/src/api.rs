use crate::{
    config, db, quota,
    range::Range,
    report,
    service::{blocking, State as Service},
    web,
};
use anyhow::{anyhow, bail, ensure, Result};
use axum::{
    body::to_bytes,
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json, Router,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::Path,
    time::Instant,
};
use url::Url;

type Query = HashMap<String, String>;
const INVALID: &str = "400:请求参数无效";

pub fn router(service: Service) -> Router {
    Router::new().fallback(dispatch).with_state(service)
}

async fn dispatch(State(s): State<Service>, request: Request) -> Response {
    match respond(s, request).await {
        Ok(response) => response,
        Err(err) => {
            let message = err.to_string();
            let (code, detail) = message
                .split_once(':')
                .and_then(|(code, msg)| {
                    let status = StatusCode::from_bytes(code.as_bytes()).ok()?;
                    (status.is_client_error() || status.is_server_error()).then_some((status, msg))
                })
                .unwrap_or_else(|| {
                    eprintln!("Backend error: {err:#}");
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "服务内部错误，请稍后重试。",
                    )
                });
            (code, Json(json!({"detail":detail}))).into_response()
        }
    }
}

fn loopback(ip: IpAddr) -> bool {
    ip.is_loopback()
        || matches!(ip,IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some_and(|v|v.is_loopback()))
}
fn origin_ok(headers: &HeaderMap, local: bool) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return !local && !headers.contains_key(header::ORIGIN);
    };
    let Ok(target) = Url::parse(&format!("http://{host}")) else {
        return false;
    };
    if local
        && !match target.host() {
            Some(url::Host::Domain("localhost")) => true,
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => loopback(ip.into()),
            _ => false,
        }
    {
        return false;
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(raw) = origin.to_str() else {
        return false;
    };
    let Ok(src) = Url::parse(raw) else {
        return false;
    };
    src.origin() == target.origin()
        && src.username().is_empty()
        && src.password().is_none()
        && src.path() == "/"
        && src.query().is_none()
        && src.fragment().is_none()
        && !raw.trim_start_matches("http://").contains(['/', '\\', '@'])
}

async fn respond(s: Service, request: Request) -> Result<Response> {
    let when = Instant::now();
    let (parts, body) = request.into_parts();
    let path = percent_encoding::percent_decode_str(parts.uri.path())
        .decode_utf8()
        .map_err(|_| anyhow!(INVALID))?
        .into_owned();
    let method = parts.method.to_string();
    if method == "GET" && path == "/api/usage-events" {
        use axum::response::sse::{Event, KeepAlive, Sse};
        use tokio_stream::{wrappers::WatchStream, StreamExt};
        let stream = WatchStream::new(s.revision.subscribe())
            .filter(|v| !v.is_empty())
            .map(|revision| Ok::<_, std::convert::Infallible>(Event::default().data(revision)));
        return Ok(Sse::new(stream)
            .keep_alive(KeepAlive::default())
            .into_response());
    }
    if matches!(method.as_str(), "GET" | "HEAD") {
        // Keep the original documentation URLs. Assets are exported once,
        // so serving them does not import or start the reference application.
        use axum::response::Html;
        match path.as_str() {
            "/openapi.json" => {
                return Ok((
                    [(header::CONTENT_TYPE, "application/json")],
                    include_str!("../api/openapi.json"),
                )
                    .into_response())
            }
            "/docs" => return Ok(Html(include_str!("../api/docs.html")).into_response()),
            "/docs/oauth2-redirect" => {
                return Ok(Html(include_str!("../api/redirect.html")).into_response())
            }
            "/redoc" => return Ok(Html(include_str!("../api/redoc.html")).into_response()),
            _ => {}
        }
        if let Some(name) = path.strip_prefix("/static/webui/") {
            return Ok(web::asset(name));
        }
        if matches!(
            path.as_str(),
            "/" | "/overview"
                | "/pricing"
                | "/settings"
                | "/daily"
                | "/projects"
                | "/resets"
                | "/quota-value"
                | "/sessions"
        ) {
            return blocking(move || Ok(web::index(s.ui_config(&s.connection()?)?))).await;
        }
        if path == "/api/health" {
            return Ok(Json(s.health()).into_response());
        }
    }
    ensure!(path.starts_with("/api/"), "404:Not Found");
    let query: Query = serde_urlencoded::from_str(parts.uri.query().unwrap_or(""))
        .map_err(|_| anyhow!(INVALID))?;
    let bytes = to_bytes(body, 1024 * 1024)
        .await
        .map_err(|_| anyhow!(INVALID))?;
    let payload: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|_| anyhow!(INVALID))?
    };
    if method == "POST" && path == "/api/settings/select-folder" {
        ensure!(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .is_some_and(|p| loopback(p.0.ip()))
                && origin_ok(&parts.headers, true),
            "403:只能从本机页面打开文件夹选择器。"
        );
        ensure!(
            payload.is_object() && payload.get("initial_path").is_none_or(Value::is_string),
            "{INVALID}"
        );
        let initial = payload["initial_path"].as_str().unwrap_or_default().trim();
        let dir = config::absolute(Path::new(initial))
            .ok()
            .filter(|p| !initial.is_empty() && p.is_dir())
            .or_else(|| Some(s.home()).filter(|p| p.is_dir()))
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let lock = s
            .picker
            .try_lock()
            .map_err(|_| anyhow!("409:文件夹选择器已打开，请先完成或取消选择。"))?;
        let mut command = tokio::process::Command::new(std::env::current_exe()?);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let output = command
            .arg("--pick-directory")
            .arg(dir)
            .kill_on_drop(true)
            .output()
            .await;
        drop(lock);
        let json = output
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
            .filter(|v| v.get("path").is_some_and(|v| v.is_string() || v.is_null()))
            .ok_or_else(|| anyhow!("503:无法打开系统文件夹选择器，请手工填写目录。"))?;
        return Ok(Json(json).into_response());
    }
    if path == "/api/settings/proxy" && method == "PUT" {
        ensure!(
            origin_ok(&parts.headers, false),
            "403:只能从当前页面修改代理设置。"
        );
    }
    // The app is local, and all state-changing requests must come from its own page.
    if matches!(method.as_str(), "PUT" | "POST" | "DELETE") {
        ensure!(origin_ok(&parts.headers, false), "403:请求来源无效。");
        if !bytes.is_empty() {
            ensure!(
                parts
                    .headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|h| h.to_str().ok())
                    .is_some_and(|v| v.split(';').next() == Some("application/json")),
                "{INVALID}"
            );
        }
    }
    blocking(move || run(s, &method, &path, &query, &payload, when)).await
}

fn run(
    s: Service,
    method: &str,
    path: &str,
    q: &Query,
    body: &Value,
    when: Instant,
) -> Result<Response> {
    let mut c = s.connection()?;
    let tz = &s.config.timezone;
    let value = match (method, path) {
        ("GET", "/api/ui-config") => s.ui_config(&c)?,
        ("GET", "/api/settings") => {
            let home = s.home();
            json!({"codex_home":home,"codex_home_exists":home.is_dir(),"proxy_url":db::metadata(&c,"settings.proxy_url")?.filter(|v|!v.is_empty())})
        }
        ("PUT", "/api/settings/proxy") => {
            let raw = body
                .get("proxy_url")
                .filter(|v| v.is_null() || v.is_string())
                .ok_or_else(|| anyhow!(INVALID))?;
            let proxy = quota::validate_proxy_url(raw.as_str())?;
            db::set_metadata(
                &c,
                "settings.proxy_url",
                proxy.as_deref().unwrap_or_default(),
            )
            .map_err(|_| anyhow!("503:保存代理设置失败，请稍后重试。"))?;
            json!({"proxy_url":proxy})
        }
        ("PUT", "/api/settings") => s.set_home(
            &c,
            body["codex_home"]
                .as_str()
                .ok_or_else(|| anyhow!(INVALID))?,
        )?,
        ("POST", "/api/scan") => {
            let result = s.run_scan(true, None, None)?;
            // The browser can follow price updates via health. Keep the original
            // synchronous contract for callers that only consume the response.
            if body["background_prices"] == true {
                s.price_check.notify_one();
            } else if let Err(e) = s.refresh(false) {
                eprintln!("Automatic pricing refresh: {e}")
            }
            result
        }
        ("POST", "/api/pricing/refresh") => s.refresh(true)?,
        ("GET", "/api/export.csv") => {
            let range = Range::parse(q, tz)?;
            let grain = q.get("grain").map(String::as_str).unwrap_or("daily");
            ensure!(matches!(grain, "daily" | "hourly"), "{INVALID}");
            let summary = report::handle(&mut c, tz, "GET", "/api/summary", q, body)?;
            return export(&range, grain, &summary);
        }
        ("GET", p) if p.starts_with("/api/sessions/") && p.ends_with("/quota") => {
            let key = p
                .trim_start_matches("/api/sessions/")
                .strip_suffix("/quota")
                .ok_or_else(|| anyhow!(INVALID))?;
            samples(&c, key, q)?
        }
        (
            "GET",
            "/api/summary"
            | "/api/sessions"
            | "/api/sessions/detail"
            | "/api/projects"
            | "/api/projects/daily"
            | "/api/pricing",
        ) => report::handle(&mut c, tz, method, path, q, body)?,
        ("PUT" | "DELETE", p)
            if p.starts_with("/api/pricing/models/") && p.ends_with("/override") =>
        {
            let _lock = s.prices.lock().unwrap();
            let result = report::handle(&mut c, tz, method, path, q, body)?;
            s.warm.notify_one();
            result
        }
        (
            "GET",
            "/api/quota" | "/api/quota/usage" | "/api/quota/value" | "/api/quota/value/history",
        )
        | ("POST", "/api/quota/refresh") => {
            quota::handle_locked(&s.quota, &mut c, method, path, q, when)?
        }
        ("GET", p) if p.starts_with("/api/quota/value/history/") => {
            quota::handle_locked(&s.quota, &mut c, method, path, q, when)?
        }
        _ => bail!("404:Not Found"),
    };
    Ok(Json(value).into_response())
}

fn samples(c: &Connection, key: &str, q: &Query) -> Result<Value> {
    let num = |k: &str, d: i64| {
        q.get(k)
            .map(|v| v.parse::<i64>())
            .transpose()
            .map(|n| n.unwrap_or(d))
            .map_err(|_| anyhow!(INVALID))
    };
    let offset = num("offset", 0)?;
    let limit = num("limit", 50)?;
    ensure!(
        !key.trim().is_empty() && offset >= 0 && (1..=200).contains(&limit),
        "{INVALID}"
    );
    let children = match q
        .get("include_children")
        .map(|v| v.to_lowercase())
        .as_deref()
    {
        None | Some("0" | "false" | "f" | "off" | "no" | "n") => false,
        Some("1" | "true" | "t" | "on" | "yes" | "y") => true,
        _ => bail!("{INVALID}"),
    };
    // UNION (not UNION ALL) safely terminates for cyclic legacy parent links.
    let base="WITH RECURSIVE ids(id) AS (SELECT ?1 UNION SELECT m.session_id FROM session_metadata m JOIN ids ON m.parent_session_id=ids.id WHERE ?2)";
    let from = "FROM session_quota_observations WHERE session_id IN (SELECT id FROM ids)";
    let tx = c.unchecked_transaction()?;
    let total: i64 = tx.query_row(
        &format!("{base} SELECT COUNT(*) {from}"),
        params![key, children],
        |r| r.get(0),
    )?;
    let result = {
        let mut stmt=tx.prepare(&format!("{base} SELECT observation_id,session_id,timestamp_utc,limit_id,limit_name,slot,used_percent,window_minutes,resets_at,plan_type,source_kind,source_file,ordinal {from} ORDER BY timestamp_utc DESC,observation_id LIMIT ?3 OFFSET ?4"))?;
        let mut rows = stmt.query(params![key, children, limit, offset])?;
        let mut samples = Vec::new();
        while let Some(r) = rows.next()? {
            let mut item = json!({});
            for (i, k) in r.as_ref().column_names().iter().enumerate() {
                item[*k] = match i {
                    6 | 7 => json!(r.get::<_, f64>(i)?),
                    12 => json!(r.get::<_, i64>(i)?),
                    _ => json!(r.get::<_, Option<String>>(i)?),
                };
            }
            samples.push(item);
        }
        json!({"status":"ready","scope":"account_wide_observed_in_sessions","samples":samples,"total":total,
               "offset":offset,"limit":limit,"has_more":offset.saturating_add(samples.len() as i64)<total})
    };
    tx.commit()?;
    Ok(result)
}

fn export(range: &Range, grain: &str, summary: &Value) -> Result<Response> {
    const COLUMNS:&str="date,calls,standard_calls,fast_calls,unknown_tier_calls,input_tokens,uncached_input_tokens,cached_input_tokens,cache_write_input_tokens,output_tokens,reasoning_output_tokens,total_tokens,api_usd_known,standard_api_usd_known,fast_surcharge_usd,unknown_fast_price_calls,credits_known,tier_coverage_percent,unknown_price_calls,inferred_price_calls,price_mode";
    let mut csv = format!("\u{feff}{COLUMNS}\r\n");
    for row in summary[grain]
        .as_array()
        .ok_or_else(|| anyhow!("Missing report rows"))?
    {
        for (i, field) in COLUMNS.split(',').enumerate() {
            if i > 0 {
                csv.push(',')
            }
            if field == "price_mode" {
                csv.push_str(&range.price_mode);
                continue;
            }
            let value = &row[if field == "date" { "key" } else { field }];
            match value {
                Value::Null => {}
                Value::String(s) if s.contains([',', '\r', '\n', '"']) => {
                    csv.push('"');
                    csv.push_str(&s.replace('"', "\"\""));
                    csv.push('"');
                }
                Value::String(s) => csv.push_str(s),
                _ => csv.push_str(&value.to_string()),
            }
        }
        csv.push_str("\r\n")
    }
    let file = format!(
        "attachment; filename=\"codex-token-report-{}-{}-{}-{}-{}-{grain}.csv\"",
        range.start.as_deref().unwrap_or("all"),
        range.start_time.replace(':', ""),
        range.end.as_deref().unwrap_or("all"),
        range.end_time.replace(':', ""),
        range.price_mode
    );
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (header::CONTENT_DISPOSITION, &file),
        ],
        csv,
    )
        .into_response())
}
