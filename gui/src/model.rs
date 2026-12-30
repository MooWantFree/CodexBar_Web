use anyhow::{Result, ensure};
use chrono::{DateTime, Days, NaiveDate, NaiveTime, Utc};
use chrono_tz::Tz;
use codex_report::{
    db,
    quota::{self, QuotaRequest},
    range::{Range, reporting_date},
    report::{self, Report},
    service::State,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Instant,
};

pub type Params = HashMap<String, String>;

#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum Page {
    #[default]
    Overview,
    Ledger,
    Projects,
    Sessions,
    Resets,
    Value,
    Settings,
}
impl Page {
    pub const ALL: [Page; 7] = [
        Self::Overview,
        Self::Ledger,
        Self::Projects,
        Self::Sessions,
        Self::Resets,
        Self::Value,
        Self::Settings,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "usageOverview",
            Self::Ledger => "dailyLedger",
            Self::Projects => "projectUsage",
            Self::Sessions => "sessionUsage",
            Self::Resets => "resetHistory",
            Self::Value => "quotaValue",
            Self::Settings => "settings",
        }
    }
    pub fn usage(self) -> bool {
        matches!(
            self,
            Self::Overview | Self::Ledger | Self::Sessions | Self::Projects
        )
    }
}
#[derive(Default, Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Preferences {
    pub lang: String,
    pub theme: String,
    pub day_start: String,
    pub page: Page,
    pub bounds: Option<[f32; 4]>,
    pub range: Period,
    pub split: f32,
    pub widths: HashMap<String, Vec<f32>>,
    pub hidden: HashMap<String, HashSet<String>>,
    pub credit: bool,
    pub updates: crate::update::Options,
}
impl Preferences {
    pub fn cutoff(&self) -> NaiveTime {
        NaiveTime::parse_from_str(&self.day_start, "%H:%M").unwrap_or_default()
    }
    pub fn report_params(&self) -> Params {
        self.range.params(self.cutoff())
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(default)]
pub struct Period {
    /// Rolling shortcut in days, zero for all history.
    pub days: Option<u64>,
    /// Follow the account's weekly reset instead of a fixed pair of instants.
    pub this_cycle: bool,
    /// Custom calendar dates follow the reporting boundary unless the user
    /// has chosen explicit local clock times.
    pub whole_days: bool,
    pub start: String,
    pub end: String,
    pub exact: Option<[String; 2]>,
    pub current: bool,
    pub hourly: bool,
}
impl Default for Period {
    fn default() -> Self {
        Self {
            days: Some(1),
            this_cycle: false,
            whole_days: false,
            start: String::new(),
            end: String::new(),
            exact: None,
            current: false,
            hourly: false,
        }
    }
}
impl Period {
    pub fn grain(&self) -> &'static str {
        if self.hourly { "hourly" } else { "daily" }
    }
    pub fn price(&self) -> &'static str {
        if self.current { "current" } else { "snapshot" }
    }
    pub fn is_whole(&self) -> bool {
        self.days.is_some() || self.whole_days
    }
    pub fn shortcut(&mut self, days: u64, today: NaiveDate, min: Option<NaiveDate>) {
        let start = if days == 0 {
            min.unwrap_or(today).min(today)
        } else {
            today.checked_sub_days(Days::new(days - 1)).unwrap_or(today)
        };
        self.days = Some(days);
        self.this_cycle = false;
        self.whole_days = false;
        self.start = format!("{start} 00:00");
        self.end = format!("{today} 23:59");
        self.exact = None;
    }
    pub fn between(&mut self, a: DateTime<Utc>, b: DateTime<Utc>, zone: Tz) {
        let (a, b) = (a.min(b), a.max(b));
        self.days = None;
        self.this_cycle = false;
        self.whole_days = false;
        self.start = a.with_timezone(&zone).format("%F %H:%M").to_string();
        self.end = b.with_timezone(&zone).format("%F %H:%M").to_string();
        self.exact = Some([a.to_rfc3339(), b.to_rfc3339()]);
    }
    pub fn cycle_to_now(&mut self, start: DateTime<Utc>, now: DateTime<Utc>, zone: Tz) {
        self.between(start, now, zone);
        self.this_cycle = true;
    }
    pub fn params(&self, cutoff: NaiveTime) -> Params {
        let mut q = Params::from([("price_mode".into(), self.price().into())]);
        for (key, v) in [("start", &self.start), ("end", &self.end)] {
            if let Some((date, time)) = v.trim().split_once(' ') {
                q.insert(key.into(), date.into());
                q.insert(format!("{key}_time"), time.trim().into());
            }
        }
        if let Some([a, b]) = &self.exact {
            q.insert("start_at".into(), a.clone());
            q.insert("end_at".into(), b.clone());
        }
        if cutoff != NaiveTime::MIN {
            q.insert("day_start".into(), cutoff.format("%H:%M").to_string());
            if self.is_whole() && self.exact.is_none() {
                q.remove("start_time");
                q.remove("end_time");
                q.insert("whole_days".into(), "true".into());
            }
        }
        q
    }
    pub fn validate(&self, zone: Tz, cutoff: NaiveTime) -> Result<()> {
        let q = self.params(cutoff);
        ensure!(
            q.contains_key("start") && q.contains_key("end"),
            "YYYY-MM-DD HH:MM"
        );
        Range::parse(&q, zone.name())?;
        let now = Utc::now().with_timezone(&zone);
        ensure!(
            q["end"].parse::<NaiveDate>()?
                <= if self.is_whole() {
                    reporting_date(now, cutoff)
                } else {
                    now.date_naive()
                },
            "futureDatesAreUnavailable"
        );
        Ok(())
    }
}

pub fn cycle_start(account: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let cycle = &account["weekly_cycle"];
    let start = stamp(&cycle["start_at"])?;
    (start < now && now < stamp(&cycle["resets_at"])?).then_some(start)
}

fn codex_week(window: &Value) -> bool {
    window["limit_id"] == "codex" && num(&window["window_minutes"]) == 10080.
}

// Reuse the valuation report's reset evidence, including early resets. Only
// accept an archived window from the latest reading for this log directory.
pub(crate) fn weekly_cycle(account: &Value, report: &Value) -> Option<Value> {
    let saved = account["status"] != "ready";
    let fetched = if saved {
        "history_fetched_at"
    } else {
        "fetched_at"
    };
    if saved != (report["saved"] == true)
        || (saved && account["history_directory_verified"] != true)
        || stamp(&account[fetched])? != stamp(&report["fetched_at"])?
    {
        return None;
    }
    let week = rows(report, "windows")
        .iter()
        .find(|w| codex_week(w) && !w["cycle_start_at"].is_null())?;
    Some(json!({
        "start_at":week["cycle_start_at"], "resets_at":week["resets_at"],
        "estimated":week["cycle_start_estimated"]
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    Config,
    Account,
    Summary,
    Projects,
    Project,
    Sessions,
    Session,
    Usage,
    Value,
    History,
    Readings,
    Prices,
    Scan,
    Home,
    Proxy,
    Override,
    Refresh,
    Export,
}
pub enum Job {
    Config,
    Report(Report, Params),
    Quota(QuotaRequest, Params),
    Scan { quota: bool },
    Home(String),
    Proxy(String),
    Override(String, Option<Value>),
    Refresh,
    Export(PathBuf, String),
}
impl Job {
    pub fn run(self, s: State, requested: Instant) -> Result<Value> {
        let mut c = s.connection()?;
        let mut read_account = |refresh, requested| -> Result<Value> {
            let mut account = quota::query_quota(
                &s.quota,
                &mut c,
                QuotaRequest::Account { refresh },
                &Params::new(),
                requested,
            )?;
            // The value request uses the local snapshot. It makes no account RPC.
            let has_week = if account["status"] == "ready" {
                rows(&account, "windows").iter().any(codex_week)
            } else {
                account["history_directory_verified"] == true
            };
            if has_week
                && let Ok(report) = quota::query_quota(
                    &s.quota,
                    &mut c,
                    QuotaRequest::Value,
                    &Params::from([("include_credits".into(), "false".into())]),
                    requested,
                )
                && let Some(cycle) = weekly_cycle(&account, &report)
            {
                account["weekly_cycle"] = cycle;
            }
            Ok(account)
        };
        match self {
            Self::Config => {
                let mut cfg = s.ui_config(&c)?;
                // The earliest call can belong to the preceding reporting day.
                cfg["firstUsage"] = json!(c.query_row(
                    "SELECT MIN(timestamp_utc) FROM reportable_usage_events",
                    [],
                    |row| row.get::<_, Option<String>>(0)
                )?);
                cfg["proxy_url"] = json!(db::metadata(&c, "settings.proxy_url")?);
                cfg["exists"] = s.home().is_dir().into();
                Ok(cfg)
            }
            Self::Report(r, q) => report::query_report(&mut c, &s.config.timezone, r, &q),
            Self::Quota(QuotaRequest::Account { refresh }, _) => read_account(refresh, requested),
            Self::Quota(r, q) => quota::query_quota(&s.quota, &mut c, r, &q, requested),
            Self::Scan { quota } => {
                s.run_scan(true, None, None)?;
                s.price_check.notify_one();
                if quota {
                    read_account(true, Instant::now())
                } else {
                    Ok(Value::Null)
                }
            }
            Self::Home(path) => s.set_home(&c, &path),
            Self::Proxy(address) => s.set_proxy(&c, Some(address.trim())),
            Self::Override(model, price) => s.change_price(&mut c, &model, price.as_ref()),
            Self::Refresh => s.refresh(true),
            Self::Export(file, csv) => {
                std::fs::write(&file, csv)?;
                Ok(json!(file))
            }
        }
    }
}

#[derive(Default)]
pub struct Results {
    values: HashMap<Slot, Value>,
    pending: HashMap<Slot, u64>,
    serial: u64,
}
impl Results {
    pub fn get(&self, slot: Slot) -> &Value {
        self.values.get(&slot).unwrap_or(&Value::Null)
    }
    pub fn pending(&self, slot: Slot) -> bool {
        self.pending.contains_key(&slot)
    }
    pub fn scanning(&self) -> bool {
        self.pending(Slot::Scan) || self.get(Slot::Scan)["state"] == "running"
    }
    // Keep the last completed scan visible across brief file watcher runs.
    // Explicit scans show progress immediately via the pending ticket.
    pub fn update_scan(&mut self, scan: &Value, now: DateTime<Utc>) -> bool {
        if self.get(Slot::Scan) == scan {
            return false;
        }
        if scan["state"] == "running"
            && stamp(&scan["started_at"])
                .is_some_and(|start| now - start < chrono::Duration::milliseconds(500))
        {
            return false;
        }
        self.store(Slot::Scan, scan.clone());
        true
    }
    pub fn start(&mut self, slot: Slot) -> u64 {
        self.serial += 1;
        self.pending.insert(slot, self.serial);
        self.serial
    }
    pub fn invalidate(&mut self, slot: Slot) {
        self.values.remove(&slot);
        self.pending.remove(&slot);
    }
    pub fn accept(&mut self, slot: Slot, ticket: u64) -> bool {
        if self.pending.get(&slot) != Some(&ticket) {
            return false;
        }
        self.pending.remove(&slot);
        true
    }
    pub fn store(&mut self, slot: Slot, value: Value) {
        self.values.insert(slot, value);
    }
}
pub fn rows<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map(Vec::as_slice).unwrap_or_default()
}
pub fn txt(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_default()
}
pub fn stamp(v: &Value) -> Option<DateTime<Utc>> {
    if let Some(n) = v.as_f64() {
        DateTime::from_timestamp_micros((n * 1_000_000.).round() as i64)
    } else {
        txt(v).parse::<DateTime<Utc>>().ok()
    }
}
pub fn count(v: &Value) -> String {
    let Some(n) = v.as_u64() else {
        return v.as_f64().map(|x| x.to_string()).unwrap_or("—".into());
    };
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',')
        }
        out.push(c)
    }
    out
}
pub fn short(v: &Value) -> String {
    let n = num(v);
    for (factor, suffix) in [(1e9, "B"), (1e6, "M"), (1e3, "K")] {
        if n >= factor {
            return format!("{:.2}{suffix}", n / factor);
        }
    }
    count(v)
}
pub fn percent(v: &Value) -> String {
    v.as_f64().map(|x| format!("{x:.1}%")).unwrap_or("—".into())
}
pub fn money(v: &Value) -> String {
    v.as_f64()
        .map(|x| {
            if x.abs() >= 100.0 {
                format!("${x:.2}")
            } else {
                format!("${x:.4}")
            }
        })
        .unwrap_or("—".into())
}
pub fn display(v: &Value) -> String {
    for k in ["title", "display_name", "model", "key"] {
        if !txt(&v[k]).is_empty() {
            return txt(&v[k]).into();
        }
    }
    "—".into()
}
pub fn missing(row: &Value, key: &str) -> bool {
    if row[key].is_null() {
        return true;
    }
    match key {
        "api_usd_known" => num(&row["unknown_price_calls"]) > 0. && num(&row["priced_calls"]) == 0.,
        "fast_surcharge_usd" => num(&row["unknown_fast_price_calls"]) > 0. && num(&row[key]) == 0.,
        _ => row[key].is_null(),
    }
}
pub fn price_label(row: &Value, key: &str, unknown: &str) -> String {
    if missing(row, key) {
        unknown.into()
    } else {
        money(&row[key])
    }
}
pub fn price_input(fields: [String; 5]) -> Result<Value> {
    let mut value = json!({});
    for (i, key) in [
        "input",
        "cached_input",
        "cache_write",
        "output",
        "api_fast_multiplier",
    ]
    .into_iter()
    .enumerate()
    {
        let input = fields[i].trim();
        if matches!(i, 2 | 4) && input.is_empty() {
            value[key] = Value::Null;
            continue;
        }
        let parsed = input
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.);
        ensure!(parsed.is_some(), "{key} ≥ 0");
        // The shared pricing service stores decimal text. Keep the user's precision.
        value[key] = json!(input);
    }
    Ok(value)
}
