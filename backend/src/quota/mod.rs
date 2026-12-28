//! Account quota, reset evidence, archived dollar values and credit estimates.
//! No OAuth material is read. All identity matching uses the legacy salted or
//! SHA-256 identifiers, preserving access to existing local history.
mod archive;
mod credits;
mod fit;
mod history;
mod rpc;
mod value;

pub use archive::{QuotaPoint, QuotaSeries};

use crate::db;
use anyhow::{anyhow, bail, ensure, Result};
use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use chrono_tz::Tz;
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|v| v.is_finite())
}
fn n(value: &Value) -> f64 {
    number(value).unwrap_or(f64::NAN)
}
fn text(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}
fn values(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn epoch(time: f64) -> Option<DateTime<Utc>> {
    if !time.is_finite() {
        return None;
    }
    DateTime::<Utc>::from_timestamp_micros((time * 1_000_000.).round() as i64)
        .filter(|dt| (1..=9999).contains(&dt.year()))
}
fn stamp(v: &Value) -> Option<f64> {
    if let Some(s) = v.as_str() {
        let dt = DateTime::parse_from_rfc3339(s).ok()?;
        return Some(dt.timestamp_micros() as f64 / 1_000_000.);
    }
    number(v).filter(|t| epoch(*t).is_some())
}
// Match AwareDatetime query strings accepted by the Python dashboard, including
// Unix seconds, Unix milliseconds and offset timestamps without seconds.
fn through_stamp(raw: &str) -> Option<f64> {
    if raw
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'-'))
    {
        let number = raw.parse::<f64>().ok()?;
        let seconds = if number.abs() > 20_000_000_000. {
            number / 1000.
        } else {
            number
        };
        return (seconds >= 0. && epoch(seconds).is_some()).then_some(seconds);
    }
    let dt = DateTime::parse_from_rfc3339(raw)
        .or_else(|_| DateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M%#z"))
        .or_else(|_| DateTime::parse_from_str(raw, "%Y-%m-%d %H:%M%#z"))
        .ok()?;
    (dt.year() >= 1970).then(|| dt.timestamp_micros() as f64 / 1_000_000.)
}

fn iso(time: f64) -> String {
    epoch(time)
        .map(|dt| {
            dt.to_rfc3339_opts(
                if dt.timestamp_subsec_micros() == 0 {
                    SecondsFormat::Secs
                } else {
                    SecondsFormat::Micros
                },
                false,
            )
        })
        .unwrap_or_default()
}

fn hash(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

// Python json.dumps has comma-space separators and escapes non-ASCII UTF-16
// code units. Both choices matter because the old account key hashes those bytes.
fn py_array(parts: &[&Value]) -> String {
    use std::fmt::Write;
    let mut out = String::from("[");
    for (i, v) in parts.iter().enumerate() {
        if i != 0 {
            out.push_str(", ")
        }
        for unit in v.to_string().encode_utf16() {
            if unit < 127 {
                out.push(unit as u8 as char)
            } else {
                let _ = write!(&mut out, "\\u{unit:04x}");
            }
        }
    }
    out.push(']');
    out
}

fn account_key(home: &Path, account: &Value) -> Option<String> {
    let email = account["email"].as_str().map(|s| s.trim().to_lowercase());
    let mut id = &account["accountId"];
    if id.is_null() || id == "" {
        id = &account["id"]
    }
    if (id.is_null() || id == "") && email.as_ref().is_none_or(String::is_empty) {
        return None;
    }
    Some(hash(&py_array(&[
        &json!(home.to_string_lossy()),
        id,
        &json!(email),
    ])))
}

pub fn validate_proxy_url(value: Option<&str>) -> Result<Option<String>> {
    let error = "400:请输入有效的 HTTP 或 HTTPS 代理地址，例如 http://127.0.0.1:7890。";
    let raw = value.unwrap_or("").trim();
    if raw.is_empty() {
        return Ok(None);
    }
    ensure!(
        !raw.chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '?' | '#' | '@')),
        error
    );
    let (scheme, address) = raw.split_once("://").unwrap_or(("http", raw));
    let scheme = scheme.to_ascii_lowercase();
    let host = address.strip_suffix('/').unwrap_or(address);
    ensure!(
        matches!(scheme.as_str(), "http" | "https")
            && !host.is_empty()
            && !host.contains('/')
            && !host.ends_with(':'),
        error
    );
    let proxy = format!("{scheme}://{host}");
    let parsed = url::Url::parse(&proxy).map_err(|_| anyhow!(error))?;
    ensure!(
        parsed.host_str().is_some() && parsed.port() != Some(0),
        error
    );
    Ok(Some(proxy))
}

fn empty(message: &str) -> Value {
    json!({"status":"unavailable","message":message,"source":"codex-app-server",
        "plan_type":null,"windows":[],"credits":null,"ordinary_usage_allowed":null,
        "rate_limit_reached_types":[],"reset_credits_available":null,"reset_credits":[],
        "reset_credits_details_available":false,"reset_events":[],"reset_records":[]})
}

fn normalize(account: &Value, response: &Value) -> Value {
    let legacy = &response["rateLimits"];
    let mut buckets: Vec<_> = response["rateLimitsByLimitId"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.iter())
        .filter(|(_, v)| v.is_object())
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    if buckets.is_empty() && legacy.as_object().is_some_and(|v| !v.is_empty()) {
        buckets.push((text(&legacy["limitId"]).unwrap_or("codex"), legacy));
    }
    let main = buckets
        .iter()
        .find(|(id, _)| *id == "codex")
        .map(|(_, b)| *b)
        .unwrap_or(legacy);
    let mut windows = Vec::new();
    let mut reached = BTreeSet::new();
    let valid_time = |v: &Value| number(v).filter(|t| epoch(*t).is_some());
    for (id, bucket) in buckets {
        if let Some(kind) = bucket["rateLimitReachedType"].as_str().filter(|v| {
            matches!(
                *v,
                "rate_limit_reached"
                    | "workspace_owner_credits_depleted"
                    | "workspace_member_credits_depleted"
                    | "workspace_owner_usage_limit_reached"
                    | "workspace_member_usage_limit_reached"
            )
        }) {
            reached.insert(kind);
        }
        for slot in ["primary", "secondary"] {
            let w = &bucket[slot];
            if !w.is_object() {
                continue;
            }
            let used = number(&w["usedPercent"]);
            windows.push(json!({
                "limit_id":id,"limit_name":text(&bucket["limitName"]).unwrap_or(id),"slot":slot,
                "used_percent":used,"remaining_percent":used.map(|v|(100.-v).clamp(0.,100.)),
                "window_minutes":number(&w["windowDurationMins"]).filter(|v|*v>0.),
                "resets_at":valid_time(&w["resetsAt"])
            }));
        }
    }
    let card = &main["credits"];
    let resets = &response["rateLimitResetCredits"];
    let available = number(&resets["availableCount"]).filter(|v| *v >= 0. && v.fract() == 0.);
    let mut cards = Vec::new();
    for credit in values(&resets["credits"]) {
        if credit["status"] != "available" {
            continue;
        }
        let expires = valid_time(&credit["expiresAt"]);
        let known = expires.is_some() || credit.get("expiresAt").is_some_and(Value::is_null);
        cards.push(
            json!({"title":text(&credit["title"]),"expires_at":expires,"expiry_known":known}),
        );
    }
    json!({"status":"ready","message":null,"source":"codex-app-server",
        "plan_type":text(&main["planType"]).or_else(||text(&account["planType"])),
        "windows":windows,"ordinary_usage_allowed":response["ordinaryUsageAllowed"].as_bool(),
        "rate_limit_reached_types":reached,
        "credits":card.is_object().then(||json!({"balance":number(&card["balance"]),
            "has_credits":card["hasCredits"].as_bool(),"unlimited":card["unlimited"].as_bool()})),
        "reset_credits_available":available,"reset_credits":cards,
        "reset_credits_details_available":resets["credits"].is_array()
    })
}

pub struct QuotaService {
    home: PathBuf,
    home_key: String,
    salt: String,
    timezone: Tz,
    offline: bool,
    client: rpc::Client,
    cached: Value,
    checked: Option<Instant>,
    history_key: Option<String>,
    reports: value::Reports,
    credits: Arc<Mutex<credits::Credits>>,
    prewarm: Option<thread::JoinHandle<()>>,
    sampled: bool,
}

impl Drop for QuotaService {
    fn drop(&mut self) {
        if let Some(job) = self.prewarm.take() {
            let _ = job.join();
        }
    }
}

impl QuotaService {
    pub fn new(home: &Path, tz: &str) -> Self {
        let home = crate::config::absolute(home).unwrap_or_else(|_| home.to_owned());
        let mut name = home.to_string_lossy().to_string();
        if cfg!(windows) {
            name = name.replace('/', "\\").to_lowercase();
        }
        Self {
            home,
            home_key: hash(&name),
            salt: uuid::Uuid::new_v4().simple().to_string(),
            timezone: tz.parse().unwrap_or(chrono_tz::Asia::Taipei),
            offline: false,
            client: rpc::Client::default(),
            cached: Value::Null,
            checked: None,
            history_key: None,
            reports: Default::default(),
            credits: Default::default(),
            prewarm: None,
            sampled: false,
        }
    }

    pub fn set_offline(&mut self, offline: bool) {
        if self.offline != offline {
            self.client = rpc::Client::default();
            self.offline = offline;
            self.checked = None;
            self.cached = Value::Null;
            self.history_key = None;
            self.sampled = false;
        }
    }

    fn record(&mut self, c: &mut Connection, key: Option<String>, mut reading: Value, now: f64) {
        let ready = reading["status"] == "ready";
        reading["checked_at"] = json!(iso(now));
        reading["fetched_at"] = json!(ready.then(|| iso(now)));
        reading["archive_status"] = json!("available");
        let archive = (|| -> Result<Option<(String, Value)>> {
            if let Some(key) = key.as_deref().filter(|_| ready) {
                archive::save(c, &self.home_key, key, &reading)?;
            }
            if key.is_some() || !ready {
                return archive::latest(c, &self.home_key, key.as_deref());
            }
            Ok(None)
        })();
        let saved = archive.unwrap_or_else(|_| {
            reading["archive_status"] = json!("error");
            None
        });
        let verified = key.is_some();
        self.history_key = key.or_else(|| saved.as_ref().map(|(key, _)| key.clone()));
        let history = self.history_key.as_deref();
        let legacy = saved.as_ref().is_some_and(|(_, q)| q["legacy"] == true);
        reading["history_mode"] = json!(if verified {
            "verified"
        } else if history.is_some() {
            "offline"
        } else {
            "unavailable"
        });
        reading["history_label"] = json!(if verified {
            Some("当前账号")
        } else if legacy {
            Some("旧版本本地账号档案（日志目录归属未确认）")
        } else {
            history.map(|_| "上次保存的账号")
        });
        reading["history_directory_verified"] = json!(saved.is_some() && !legacy);
        reading["history_fetched_at"] = json!(saved.as_ref().map(|(_, q)| &q["fetched_at"]));
        reading["identity_status"] = json!(if verified { "verified" } else { "unavailable" });
        reading["reset_events"] = json!([]);
        reading["reset_records"] = json!([]);
        reading["reset_history_scope"] = Value::Null;
        let status = if ready {
            "identity_unavailable"
        } else {
            "unavailable"
        };
        reading["reset_history_status"] = json!(status);
        reading["value_history_status"] = json!(status);
        if let Some(key) = history {
            reading["reset_history_scope"] = json!(&hash(&format!("{}{key}", self.salt))[..16]);
            let recording = ready && verified;
            let status = if recording { "recording" } else { "available" };
            let resets = (|| -> Result<()> {
                if recording {
                    history::observe(c, key, &reading, now)?
                }
                let records = history::records(c, key, now, self.timezone)?;
                reading["reset_events"] = Value::Array(
                    records
                        .iter()
                        .filter(|r| r["method"] != "estimated")
                        .cloned()
                        .collect(),
                );
                reading["reset_records"] = Value::Array(records);
                if reading["archive_status"] == "available" {
                    reading["reset_records"] = Value::Array(archive::timeline(
                        c,
                        &self.home_key,
                        key,
                        values(&reading["reset_records"]),
                    )?);
                }
                Ok(())
            })();
            reading["reset_history_status"] = json!(if resets.is_err() { "error" } else { status });
            let failed = recording && self.reports.observe(c, key, &reading).is_err();
            reading["value_history_status"] = json!(if failed { "error" } else { status });
        }
        self.checked = Some(Instant::now());
        self.cached = reading;
    }

    fn read(&mut self, c: &mut Connection, force: bool, requested: Instant) -> Result<Value> {
        if self.checked.is_some_and(|t| {
            t >= requested
                || (!force && requested.saturating_duration_since(t) < Duration::from_secs(60))
        }) {
            return Ok(self.cached.clone());
        }
        let (key, reading) = if self.offline {
            (None, empty("离线模式已启用，显示本地保存的额度历史。"))
        } else {
            let proxy = db::metadata(c, "settings.proxy_url")?.filter(|s| !s.is_empty());
            self.client.fetch(&self.home, proxy.as_deref())
        };
        self.record(
            c,
            key,
            reading,
            Utc::now().timestamp_micros() as f64 / 1_000_000.,
        );
        Ok(self.cached.clone())
    }

    pub fn sample(&mut self, c: &mut Connection) -> Result<()> {
        self.read(c, self.sampled, Instant::now())?;
        if !self.sampled {
            if let (Some(key), Some(path)) =
                (self.history_key.clone(), c.path().filter(|s| !s.is_empty()))
            {
                let path = PathBuf::from(path);
                let credits = self.credits.clone();
                self.prewarm = Some(
                    thread::Builder::new()
                        .name("quota-credit-index".into())
                        .spawn(move || {
                            if let Ok(conn) = Connection::open_with_flags(
                                path,
                                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                            ) {
                                let _ = conn.pragma_update(None, "mmap_size", 1073741824_i64);
                                if let Ok(mut cache) = credits.lock() {
                                    let _ = cache.prepare(&conn, &key, 0.);
                                }
                            }
                        })?,
                );
            }
            self.sampled = true;
        }
        Ok(())
    }

    fn usage(&self, c: &Connection, through: Option<f64>) -> Result<Value> {
        let q = &self.cached;
        let latest = stamp(&q["fetched_at"]).or_else(|| stamp(&q["history_fetched_at"]));
        let mut report = if let (Some(key), Some(last)) = (self.history_key.as_deref(), latest) {
            archive::usage(c, &self.home_key, key, through.unwrap_or(last).min(last))?
        } else {
            json!({"windows":[]})
        };
        report["reset_history_scope"] = q["reset_history_scope"].clone();
        Ok(report)
    }

    fn context(&self, report: &mut Value, archived: bool) {
        for name in ["history_mode", "history_label", "history_fetched_at"] {
            report[name] = self.cached[name].clone();
        }
        if archived {
            report["history_directory_verified"] =
                self.cached["history_directory_verified"].clone();
        }
    }

    fn dollars(&mut self, c: &Connection, mode: &str) -> Result<Value> {
        let saved = if let Some(key) = self
            .history_key
            .as_deref()
            .filter(|_| self.cached["status"] != "ready")
        {
            value::latest(c, key, mode)?
        } else {
            None
        };
        let archived = saved.is_some();
        let mut report = if let Some(saved) = saved {
            saved
        } else if self.cached.is_null() {
            self.reports.live(c, &empty("请先读取账号额度。"), mode)?
        } else {
            self.reports.live(c, &self.cached, mode)?
        };
        self.context(&mut report, archived);
        report["last_scan"] = value::last_scan(c)?;
        Ok(report)
    }

    pub fn handle(
        &mut self,
        c: &mut Connection,
        method: &str,
        path: &str,
        query: &HashMap<String, String>,
    ) -> Result<Value> {
        self.handle_at(c, method, path, query, Instant::now())
    }

    pub fn handle_at(
        &mut self,
        c: &mut Connection,
        method: &str,
        path: &str,
        query: &HashMap<String, String>,
        requested: Instant,
    ) -> Result<Value> {
        self.prepare(c, QuotaRequest::parse(method, path)?, query, requested)?
            .finish(c)
    }

    fn prepare(
        &mut self,
        c: &mut Connection,
        operation: QuotaRequest,
        query: &HashMap<String, String>,
        requested: Instant,
    ) -> Result<Pending> {
        let include = matches!(
            operation,
            QuotaRequest::Value | QuotaRequest::History | QuotaRequest::Readings(_)
        ) && flag(query, "include_credits")?;
        let body = self.body(c, operation, query, requested)?;
        let analysis = self
            .history_key
            .as_ref()
            .filter(|_| include && body["status"] == "ready")
            .map(|key| (key.clone(), self.credits.clone()));
        Ok(Pending { body, analysis })
    }

    fn body(
        &mut self,
        c: &mut Connection,
        operation: QuotaRequest,
        query: &HashMap<String, String>,
        requested: Instant,
    ) -> Result<Value> {
        let invalid = || anyhow!("400:请求参数无效");
        let history_error = |_| anyhow!("503:额度历史读取失败，请稍后重试。");
        let integer = |key: &str, default: i64| {
            query
                .get(key)
                .map_or(Ok(default), |v| v.parse::<i64>().map_err(|_| invalid()))
        };
        match operation {
            QuotaRequest::Account { refresh } => {
                return self
                    .read(c, refresh, requested)
                    .map_err(|_| anyhow!("503:读取额度失败，请稍后重试。"))
            }
            QuotaRequest::Usage => {
                let through = query
                    .get("through")
                    .map(|s| through_stamp(s).ok_or_else(invalid))
                    .transpose()?;
                return self
                    .usage(c, through)
                    .map_err(|_| anyhow!("503:额度读数历史读取失败，请稍后重试。"));
            }
            _ => {}
        }
        let mode = query.get("price_mode").map_or("snapshot", String::as_str);
        ensure!(matches!(mode, "snapshot" | "current"), "400:请求参数无效");
        if operation == QuotaRequest::Value {
            return self.dollars(c, mode).map_err(history_error);
        }
        let mut report = if operation == QuotaRequest::History {
            let offset = integer("offset", 0)?;
            let limit = integer("limit", 20)?;
            let include_current = flag(query, "include_current")?;
            let current_window = query
                .get("current_window_minutes")
                .map(|_| integer("current_window_minutes", 0))
                .transpose()?;
            ensure!(
                offset >= 0 && (1..=100).contains(&limit) && current_window.is_none_or(|v| v > 0),
                "400:请求参数无效"
            );
            let Some(key) = self.history_key.as_deref() else {
                return Ok(
                    json!({"status":"unavailable","message":"请成功读取当前账号额度后查看历史；需要可识别的账号身份。",
                   "cycles":[],"total":0,"offset":offset,"limit":limit,"has_more":false}),
                );
            };
            value::records(
                c,
                key,
                &self.cached,
                value::Page {
                    mode,
                    offset,
                    limit,
                    include_current,
                    current_window,
                },
            )
            .map_err(history_error)?
        } else if let QuotaRequest::Readings(id) = operation {
            let missing = || anyhow!("404:当前账号没有此周期的历史记录。");
            let key = self
                .history_key
                .as_deref()
                .filter(|_| id > 0)
                .ok_or_else(missing)?;
            value::observations(c, key, &self.cached, id, mode)
                .map_err(|_| anyhow!("503:额度读数历史读取失败，请稍后重试。"))?
                .ok_or_else(missing)?
        } else {
            bail!("404:Not Found")
        };
        self.context(&mut report, true);
        Ok(report)
    }
}

fn flag(query: &HashMap<String, String>, key: &str) -> Result<bool> {
    match query.get(key).map(|s| s.to_ascii_lowercase()).as_deref() {
        None | Some("true" | "1" | "yes" | "on" | "y" | "t") => Ok(true),
        Some("false" | "0" | "no" | "off" | "n" | "f") => Ok(false),
        _ => Err(anyhow!("400:请求参数无效")),
    }
}

struct Pending {
    body: Value,
    analysis: Option<(String, Arc<Mutex<credits::Credits>>)>,
}
impl Pending {
    fn finish(mut self, c: &Connection) -> Result<Value> {
        if let Some((account, credits)) = self.analysis {
            let failure = || anyhow!("503:额度历史读取失败，请稍后重试。");
            credits
                .lock()
                .map_err(|_| failure())?
                .enrich(c, &account, &mut self.body)
                .map_err(|_| failure())?;
        }
        Ok(self.body)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaRequest {
    Account { refresh: bool },
    Usage,
    Value,
    History,
    Readings(i64),
}

impl QuotaRequest {
    fn parse(method: &str, path: &str) -> Result<Self> {
        Ok(match (method, path) {
            ("GET", "/api/quota") => Self::Account { refresh: false },
            ("POST", "/api/quota/refresh") => Self::Account { refresh: true },
            ("GET", "/api/quota/usage") => Self::Usage,
            ("GET", "/api/quota/value") => Self::Value,
            ("GET", "/api/quota/value/history") => Self::History,
            ("GET", path) => Self::Readings(
                path.strip_prefix("/api/quota/value/history/")
                    .ok_or_else(|| anyhow!("404:Not Found"))?
                    .parse()
                    .map_err(|_| anyhow!("400:请求参数无效"))?,
            ),
            _ => bail!("405:Method Not Allowed"),
        })
    }
}

/// Native charts keep the readings in memory and request only appended rows.
/// Capture the account under the lock, then release it before scanning history.
pub fn usage_timeline(
    service: &Mutex<QuotaService>,
    c: &Connection,
    scope: &str,
    after: Option<f64>,
) -> Result<Vec<QuotaSeries>> {
    let (home, account, end) = {
        let service = service
            .lock()
            .map_err(|_| anyhow!("503:额度读数历史读取失败，请稍后重试。"))?;
        let q = &service.cached;
        let last = stamp(&q["fetched_at"]).or_else(|| stamp(&q["history_fetched_at"]));
        let (Some(key), Some(end)) = (&service.history_key, last) else {
            return Ok(vec![]);
        };
        if q["reset_history_scope"] != scope || after.is_some_and(|t| t >= end) {
            return Ok(vec![]);
        }
        (service.home_key.clone(), key.clone(), end)
    };
    archive::series(c, &home, &account, after, end)
        .map_err(|_| anyhow!("503:额度读数历史读取失败，请稍后重试。"))
}

/// Capture the account, reading and credit index together. Release the RPC lock
/// before fitting credits so unrelated live quota and dollar requests can proceed.
pub fn handle_locked(
    service: &Mutex<QuotaService>,
    c: &mut Connection,
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    requested: Instant,
) -> Result<Value> {
    query_quota(
        service,
        c,
        QuotaRequest::parse(method, path)?,
        query,
        requested,
    )
}

pub fn query_quota(
    service: &Mutex<QuotaService>,
    c: &mut Connection,
    operation: QuotaRequest,
    query: &HashMap<String, String>,
    requested: Instant,
) -> Result<Value> {
    let pending = service
        .lock()
        .map_err(|_| anyhow!("503:读取额度失败，请稍后重试。"))?
        .prepare(c, operation, query, requested)?;
    pending.finish(c)
}

#[cfg(test)]
mod tests;
