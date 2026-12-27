//! Native usage reports and pricing. Public handlers are blocking and run on
//! the server's worker pool, not on the async executor.
mod credits;
mod events;
mod remote;
mod sessions;
mod store;
mod summary;

pub use credits::CreditRates;
pub use remote::refresh;
pub use store::{capture_snapshots, init};
pub use summary::warm;

use crate::{
    db::{metadata, storage_stats},
    range::{iso, Range},
};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Duration, Timelike, Utc};
use events::{visit, Filter, QuotaAggregate};
use regex::Regex;
use rusqlite::Connection;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

const CATALOG_KEY: &str = "models_dev_catalog_v1";
const SPEED_KEY: &str = "codex_speed_multipliers_v1";
const CREDIT_KEY: &str = "codex_credit_rates_v1";
fn now() -> String {
    iso(Utc::now())
}
fn cached(c: &Connection, key: &str) -> Result<Value> {
    Ok(metadata(c, key)?
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default())
}
fn model_base(model: &str) -> &str {
    static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-\d{4}-\d{2}-\d{2}$").unwrap());
    DATE.find(model)
        .map(|m| &model[..m.start()])
        .unwrap_or(model)
}

#[derive(PartialEq)]
struct QuotaKey {
    database: String,
    mode: String,
    start: DateTime<Utc>,
    hour: DateTime<Utc>,
    pricing_key: String,
    usage: i64,
}

/// Unrounded completed-hour prefixes. Current and historical modes never
/// share totals, and late imports, exclusions or rate changes invalidate them.
pub fn quota_totals(
    c: &Connection,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    price_mode: &str,
) -> Result<(Value, Value)> {
    static PREFIX: Mutex<Vec<(QuotaKey, QuotaAggregate)>> = Mutex::new(Vec::new());
    ensure!(
        matches!(price_mode, "current" | "snapshot"),
        "400:请求参数无效"
    );
    let catalog = store::prepare(c, true)?;
    let hour = end
        .with_minute(0)
        .unwrap()
        .with_second(0)
        .unwrap()
        .with_nanosecond(0)
        .unwrap();
    let path = c.path().unwrap_or_default();
    let key = if start < hour && !path.is_empty() {
        Some(QuotaKey {
            database: path.to_owned(),
            mode: price_mode.to_owned(),
            start,
            hour,
            pricing_key: summary::pricing_key(&catalog.version, "UTC"),
            usage: c.query_row(
                "SELECT COALESCE(SUM(version),0) FROM quota_usage_hours WHERE hour<?",
                [&iso(hour)[..13]],
                |r| r.get(0),
            )?,
        })
    } else {
        None
    };
    let prefix = key.as_ref().and_then(|key| {
        PREFIX
            .lock()
            .ok()?
            .iter()
            .find(|p| &p.0 == key)
            .map(|p| p.1.clone())
    });
    let need = prefix.is_none();
    let from = if need { start } else { hour };
    let lower = iso(from.with_nanosecond(0).unwrap());
    let upper = iso(end
        .with_nanosecond(0)
        .unwrap()
        .checked_add_signed(Duration::seconds(1))
        .unwrap_or(end));
    let mut total = prefix.unwrap_or_default();
    let mut previous = None;
    let mut complete = true;
    visit(
        c,
        &catalog,
        price_mode,
        Filter {
            lower: Some(&lower),
            upper: Some(&upper),
            quota: true,
            ..Filter::default()
        },
        |e| {
            if e.instant >= from && e.instant < end {
                if e.instant < hour && !e.pinned {
                    complete = false;
                }
                if key.is_some() && need && previous.is_none() && e.instant >= hour {
                    previous = Some(total.clone());
                }
                total.add(e);
            }
            Ok(())
        },
    )?;
    if let Some(key) = key.filter(|_| need && complete) {
        let mut cache = PREFIX.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= 16 {
            cache.remove(0);
        }
        cache.push((key, previous.unwrap_or_else(|| total.clone())));
    }
    Ok(total.result())
}

pub fn handle(
    c: &mut Connection,
    tz: &str,
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    body: &Value,
) -> Result<Value> {
    if let Some(name) = path
        .strip_prefix("/api/pricing/models/")
        .and_then(|p| p.strip_suffix("/override"))
    {
        return store::change(c, method, name, body);
    }
    if path == "/api/pricing/refresh" && method == "POST" {
        return refresh(c, tz, true);
    }
    ensure!(method == "GET", "405:请求方法不受支持");
    let operation = match path {
        "/api/pricing" => Report::Prices,
        "/api/summary" => Report::Summary,
        "/api/projects" => Report::Projects,
        "/api/projects/daily" => Report::Project,
        "/api/sessions" => Report::Sessions,
        "/api/sessions/detail" => Report::Session,
        _ => bail!("404:未知接口"),
    };
    query_report(c, tz, operation, query)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    Summary,
    Projects,
    Project,
    Sessions,
    Session,
    Prices,
}

pub fn set_override(c: &mut Connection, name: &str, prices: Option<&Value>) -> Result<Value> {
    match prices {
        Some(body) => store::change(c, "PUT", name, body),
        None => store::change(c, "DELETE", name, &Value::Null),
    }
}

pub fn query_report(
    c: &mut Connection,
    tz: &str,
    operation: Report,
    query: &HashMap<String, String>,
) -> Result<Value> {
    if operation == Report::Prices {
        return Ok(store::Catalog::load(c)?.state());
    }
    let range = Range::parse(query, tz)?;
    let zone = tz.parse().context("Invalid timezone")?;
    let catalog = store::prepare(c, true)?;
    let mut result = match operation {
        Report::Summary => {
            let mut out = summary::summary(c, &catalog, &range, zone)?;
            out["storage"] = storage_stats(c)?;
            out["last_scan"] = cached(c, "last_scan")?;
            out
        }
        Report::Projects => summary::projects(c, &catalog, &range)?,
        Report::Project => {
            let key = query
                .get("project")
                .filter(|s| !s.is_empty())
                .context("400:请求参数无效")?;
            summary::project_daily(c, &catalog, &range, zone, key)?
        }
        Report::Sessions => sessions::list(c, &catalog, &range)?,
        Report::Session => sessions::detail(c, &catalog, &range, zone, query)?,
        Report::Prices => unreachable!(),
    };
    result["range"] = range.public();
    Ok(result)
}
