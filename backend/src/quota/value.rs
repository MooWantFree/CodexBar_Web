//! Relate local usage to a live quota snapshot. Stored dollar observations are immutable.
use super::history::TOLERANCE;
use super::{epoch, iso, n, number, stamp, text, values};
use crate::{db, report};
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

fn start_at(quota: &Value, window: &Value, inferred: f64, fetched: f64) -> Option<(f64, bool)> {
    let mut options = Vec::new();
    for row in values(&quota["reset_records"]) {
        if row["limit_id"] != window["limit_id"]
            || n(&row["window_minutes"]) != n(&window["window_minutes"])
        {
            continue;
        }
        let Some(start) = stamp(&row["reset_at"]) else {
            continue;
        };
        let distance = (start - inferred).abs();
        if !(0. ..=fetched).contains(&start) || distance > TOLERANCE {
            continue;
        }
        let early = row["method"] == "early";
        let confirmed = row["confidence"] == "confirmed" || early || row["method"] == "scheduled";
        let estimated = row["time_estimated"]
            .as_bool()
            .unwrap_or(!confirmed || early);
        options.push((!confirmed, distance, -start, estimated));
    }
    options
        .into_iter()
        .min_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.2.total_cmp(&b.2))
        })
        .map(|(_, _, negative, estimated)| (-negative, estimated))
}

fn window_row(
    c: &Connection,
    quota: &Value,
    w: &Value,
    fetched: Option<f64>,
    mode: &str,
) -> Result<Value> {
    let used = n(&w["used_percent"]);
    let minutes = number(&w["window_minutes"]);
    let reset = stamp(&w["resets_at"]);
    let valid = (0. ..=100.).contains(&used);
    let mut row = json!({
        "limit_id":w["limit_id"],"limit_name":w["limit_name"],"slot":w["slot"],
        "window_minutes":minutes,"used_percent":used,"remaining_percent":valid.then_some(100.-used),
        "cycle_start_at":null,"cycle_start_estimated":false,"resets_at":reset.map(iso),
        "status":"unavailable","message":null,"total":null,"fast_multiplier_basis":"subscription",
        "usd_per_percent":null,"full_quota_usd":null,"remaining_quota_usd":null
    });
    let fail = |mut row: Value, status: &str, message: &str| -> Result<Value> {
        row["status"] = json!(status);
        row["message"] = json!(message);
        Ok(row)
    };
    if !valid {
        return fail(row, "unavailable", "缺少有效的已消耗百分比，无法计算金额。");
    }
    let (Some(end), Some(reset), Some(minutes)) = (fetched, reset, minutes.filter(|m| *m > 0.))
    else {
        return fail(
            row,
            "unavailable",
            "缺少有效的额度快照、重置时间或窗口长度，无法确定统计范围。",
        );
    };
    if reset <= end {
        return fail(row, "expired", "快照中的重置时间已过期，请刷新额度后计算。");
    }
    let inferred = reset - minutes * 60.;
    if epoch(inferred).is_none() {
        return fail(
            row,
            "unavailable",
            "窗口长度超出支持范围，无法确定周期开始时间。",
        );
    }
    let start = start_at(quota, w, inferred, end)
        .or_else(|| (used > 0. && (0. ..=end).contains(&inferred)).then_some((inferred, true)));
    if let Some((start, estimated)) = start {
        row["cycle_start_at"] = json!(iso(start));
        row["cycle_start_estimated"] = json!(estimated);
    }
    if w["limit_id"] != "codex" {
        return fail(
            row,
            "unsupported",
            "本地调用日志没有额度组标识，无法分配到此额度组。",
        );
    }
    let Some((start, _)) = start else {
        if used == 0. {
            return fail(
                row,
                "no_usage",
                "已消耗为 0%，不推测未使用的滚动窗口或额度美元价值。",
            );
        }
        return fail(row, "unavailable", "无法确定当前周期起点，暂不计算金额。");
    };
    let (total, basis) = report::quota_totals(
        c,
        epoch(start).context("invalid start")?,
        epoch(end).context("invalid end")?,
        mode,
    )?;
    if n(&total["calls"]) == 0. && used > 0. {
        return fail(
            row,
            "missing_usage",
            "此周期没有本地调用记录，已消耗额度的金额未知。",
        );
    }
    row["total"] = total;
    row["credit_basis"] = basis;
    if used == 0. {
        return fail(
            row,
            "no_usage",
            "已消耗为 0%，无法据此外推每 1% 或整窗价值。",
        );
    }
    let partial = n(&row["total"]["unknown_price_calls"]) > 0.;
    row["status"] = json!(if partial { "partial_pricing" } else { "ready" });
    if partial {
        row["message"] = json!("按已知金额换算；未定价调用未计入金额。")
    }
    if n(&row["total"]["priced_calls"]) == 0. {
        row["message"] = json!("此周期没有已定价调用，暂时无法换算额度美元。");
    } else {
        let per = n(&row["total"]["api_usd_known"]) / used;
        row["usd_per_percent"] = json!(per);
        row["full_quota_usd"] = json!(per * 100.);
        row["remaining_quota_usd"] = json!(per * (100. - used));
    }
    Ok(row)
}

fn build(c: &Connection, quota: &Value, mode: &str) -> Result<Value> {
    let mut report = json!({"status":quota["status"],"message":quota["message"],
        "plan_type":quota["plan_type"],"fetched_at":quota["fetched_at"],"price_mode":mode,"windows":[]});
    if report["status"] != "ready" {
        return Ok(report);
    }
    let fetched = stamp(&quota["fetched_at"]);
    let rows = values(&quota["windows"])
        .iter()
        .filter(|w| w.is_object())
        .map(|w| window_row(c, quota, w, fetched, mode))
        .collect::<Result<Vec<_>>>()?;
    if let Some(t) = fetched {
        report["fetched_at"] = json!(iso(t));
        if rows.is_empty() {
            report["status"] = json!("unavailable");
            report["message"] = json!("当前账号未返回可计算的额度窗口。");
        } else {
            report["message"] =
                json!("等价金额按本地调用估算。日志缺少账号标识，窗口可能重叠，金额需分别查看。");
        }
    } else {
        report["status"] = json!("unavailable");
        report["message"] = json!("缺少有效的额度快照时间，请刷新额度后计算。");
    }
    report["windows"] = Value::Array(rows);
    Ok(report)
}

fn find_cycle(
    c: &Connection,
    key: &str,
    plan: &str,
    w: &Value,
    start: f64,
    reset: f64,
) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT id FROM quota_value_cycles
        WHERE account_key=?1 AND plan_type=?2 AND limit_id=?3 AND slot=?4 AND window_minutes=?5
        AND abs(resets_at-?6)<=?7 AND abs(cycle_start_at-?8)<=?7
        ORDER BY abs(resets_at-?6),abs(cycle_start_at-?8),id DESC LIMIT 1",
        params![
            key,
            plan,
            w["limit_id"].as_str(),
            w["slot"].as_str(),
            n(&w["window_minutes"]),
            reset,
            TOLERANCE,
            start
        ],
        |r| r.get(0),
    )
    .optional()?)
}

fn current_ids(c: &Connection, key: &str, quota: &Value) -> Result<HashSet<i64>> {
    let mut ids = HashSet::new();
    if quota["status"] != "ready" {
        return Ok(ids);
    }
    let Some(end) = stamp(&quota["fetched_at"]) else {
        return Ok(ids);
    };
    let plan = text(&quota["plan_type"]).unwrap_or("");
    for w in values(&quota["windows"]) {
        let (Some(reset), Some(minutes)) = (stamp(&w["resets_at"]), number(&w["window_minutes"]))
        else {
            continue;
        };
        if reset <= end || minutes <= 0. {
            continue;
        }
        let inferred = reset - minutes * 60.;
        let start = start_at(quota, w, inferred, end).map_or(inferred, |p| p.0);
        if (0. ..=end).contains(&start) {
            if let Some(id) = find_cycle(c, key, plan, w, start, reset)? {
                ids.insert(id);
            }
        }
    }
    Ok(ids)
}

#[derive(PartialEq)]
struct Version(i64, i64, Option<String>, Option<String>);

fn version(c: &Connection) -> Result<Version> {
    Ok(c.query_row(
        "SELECT
         (SELECT coalesce(sum(version),0) FROM quota_usage_hours),
         (SELECT coalesce(max(id),0) FROM price_revisions),
         (SELECT value FROM metadata WHERE key='codex_speed_multipliers_v1'),
         (SELECT value FROM metadata WHERE key='codex_credit_rates_v1')",
        [],
        |r| Ok(Version(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?)
}

#[derive(Default)]
pub(super) struct Reports(HashMap<String, (Value, Version, Value)>);

impl Reports {
    pub(super) fn live(&mut self, c: &Connection, quota: &Value, mode: &str) -> Result<Value> {
        if quota["status"] != "ready" {
            return build(c, quota, mode);
        }
        // Read the version first: a concurrent import invalidates this value on the next read.
        let signature = version(c)?;
        let identity = json!([
            quota["reset_history_scope"],
            quota["fetched_at"],
            quota["windows"],
            quota["plan_type"],
            quota["reset_records"]
        ]);
        if let Some((reading, old, report)) = self.0.get(mode) {
            if *reading == identity && *old == signature {
                return Ok(report.clone());
            }
        }
        let report = build(c, quota, mode)?;
        self.0
            .insert(mode.into(), (identity, signature, report.clone()));
        Ok(report)
    }

    pub(super) fn observe(&mut self, c: &mut Connection, key: &str, quota: &Value) -> Result<()> {
        let Some(time) = stamp(&quota["fetched_at"]) else {
            return Ok(());
        };
        if key.is_empty() || quota["status"] != "ready" {
            return Ok(());
        }
        let existing = |conn: &Connection| {
            conn.query_row(
                "SELECT EXISTS(
            SELECT 1 FROM quota_value_observations WHERE account_key=? AND fetched_at=?)",
                params![key, time],
                |r| r.get::<_, bool>(0),
            )
        };
        if existing(c)? {
            return Ok(());
        }
        let last_scan = last_scan(c)?;
        let reports = [
            self.live(c, quota, "snapshot")?,
            self.live(c, quota, "current")?,
        ];
        let plan = text(&quota["plan_type"]);
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if existing(&tx)? {
            return Ok(());
        }
        for report in reports {
            if report["status"] != "ready" {
                continue;
            }
            for window in values(&report["windows"]) {
                let (Some(start), Some(reset), Some(id), Some(slot)) = (
                    stamp(&window["cycle_start_at"]),
                    stamp(&window["resets_at"]),
                    text(&window["limit_id"]),
                    text(&window["slot"]),
                ) else {
                    continue;
                };
                let cycle = match find_cycle(&tx, key, plan.unwrap_or(""), window, start, reset)? {
                    Some(existing) => existing,
                    None => {
                        tx.execute("INSERT INTO quota_value_cycles
                            (account_key,plan_type,limit_id,slot,window_minutes,cycle_start_at,resets_at)
                            VALUES (?,?,?,?,?,?,?)",params![key,plan.unwrap_or(""),id,slot,
                                n(&window["window_minutes"]),start,reset])?;
                        tx.last_insert_rowid()
                    }
                };
                let mut payload = window.clone();
                payload["plan_type"] = json!(plan);
                payload["fetched_at"] = json!(iso(time));
                payload["price_mode"] = report["price_mode"].clone();
                payload["time_estimated"] = window["cycle_start_estimated"].clone();
                payload["last_scan"] = last_scan.clone();
                tx.execute(
                    "INSERT OR IGNORE INTO quota_value_observations
                    (cycle_id,account_key,fetched_at,price_mode,payload_json) VALUES(?,?,?,?,?)",
                    params![
                        cycle,
                        key,
                        time,
                        report["price_mode"].as_str(),
                        payload.to_string()
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

pub(super) fn last_scan(c: &Connection) -> Result<Value> {
    Ok(db::metadata(c, "last_scan")?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null))
}

pub(super) struct Page<'a> {
    pub mode: &'a str,
    pub offset: i64,
    pub limit: i64,
    pub include_current: bool,
    pub current_window: Option<i64>,
}

pub(super) fn records(c: &Connection, key: &str, quota: &Value, page: Page<'_>) -> Result<Value> {
    let ids = current_ids(c, key, quota)?;
    let encoded = serde_json::to_string(&ids)?;
    let visible = "WITH marked AS (
        SELECT id,account_key,window_minutes, id IN (SELECT value FROM json_each(?1)) AS is_current
        FROM quota_value_cycles WHERE account_key=?2
      ), visible AS (
        SELECT * FROM marked WHERE NOT is_current OR (?3 AND (?4 IS NULL OR window_minutes=?4))
      )";
    let total: i64 = c.query_row(
        &format!(
            "{visible} SELECT COUNT(*) FROM visible c WHERE EXISTS(
        SELECT 1 FROM quota_value_observations o WHERE o.cycle_id=c.id
        AND o.account_key=c.account_key AND o.price_mode=?5)"
        ),
        params![
            encoded,
            key,
            page.include_current,
            page.current_window,
            page.mode
        ],
        |r| r.get(0),
    )?;
    let mut query = c.prepare(&format!(
        "{visible} SELECT c.id,o.payload_json,
        (SELECT count(*) FROM quota_value_observations n WHERE n.cycle_id=c.id
         AND n.account_key=c.account_key AND n.price_mode=?5)
        FROM visible c JOIN quota_value_observations o ON o.id=(
          SELECT n.id FROM quota_value_observations n WHERE n.cycle_id=c.id
          AND n.account_key=c.account_key AND n.price_mode=?5
          ORDER BY n.fetched_at DESC,n.id DESC LIMIT 1)
        ORDER BY (c.is_current AND ?4 IS NOT NULL) DESC,o.fetched_at DESC,c.id DESC
        LIMIT ?6 OFFSET ?7"
    ))?;
    let mut rows = query.query(params![
        encoded,
        key,
        page.include_current,
        page.current_window,
        page.mode,
        page.limit,
        page.offset
    ])?;
    let mut cycles = Vec::new();
    while let Some(row) = rows.next()? {
        let id = row.get::<_, i64>(0)?;
        let mut payload: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
        anyhow::ensure!(payload.is_object(), "Invalid quota observation");
        payload["id"] = json!(id);
        payload["observation_count"] = json!(row.get::<_, i64>(2)?);
        payload["is_current"] = json!(ids.contains(&id));
        cycles.push(payload);
    }
    Ok(
        json!({"status":"ready","cycles":cycles,"total":total,"offset":page.offset,"limit":page.limit,
        "has_more":page.offset.saturating_add(cycles.len() as i64)<total}),
    )
}

pub(super) fn observations(
    c: &Connection,
    key: &str,
    quota: &Value,
    id: i64,
    mode: &str,
) -> Result<Option<Value>> {
    let mut query = c.prepare(
        "SELECT o.payload_json FROM quota_value_cycles c
        JOIN quota_value_observations o ON o.cycle_id=c.id AND o.account_key=c.account_key
        WHERE c.account_key=? AND c.id=? AND o.price_mode=? ORDER BY o.fetched_at DESC,o.id DESC",
    )?;
    let mut items = Vec::new();
    let mut rows = query.query(params![key, id, mode])?;
    while let Some(row) = rows.next()? {
        let payload: Value = serde_json::from_str(&row.get::<_, String>(0)?)?;
        anyhow::ensure!(payload.is_object(), "Invalid quota observation");
        items.push(payload);
    }
    let count = items.len();
    if count == 0 {
        return Ok(None);
    }
    let current = current_ids(c, key, quota)?.contains(&id);
    for item in &mut items {
        item["id"] = json!(id);
        item["observation_count"] = json!(count);
        item["is_current"] = json!(current);
    }
    Ok(Some(
        json!({"status":"ready","cycle":items[0],"observations":items}),
    ))
}

pub(super) fn latest(c: &Connection, key: &str, mode: &str) -> Result<Option<Value>> {
    let mut query=c.prepare("SELECT payload_json FROM quota_value_observations
        WHERE account_key=?1 AND price_mode=?2 AND fetched_at=(
            SELECT MAX(fetched_at) FROM quota_value_observations WHERE account_key=?1 AND price_mode=?2)
        ORDER BY cycle_id")?;
    let mut rows = query.query(params![key, mode])?;
    let mut windows = Vec::new();
    while let Some(row) = rows.next()? {
        windows.push(serde_json::from_str::<Value>(&row.get::<_, String>(0)?)?);
    }
    if windows.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        json!({"status":"ready","message":"显示最后一次保存的换算，金额与百分比保持当次读数。",
        "plan_type":windows[0]["plan_type"],"fetched_at":windows[0]["fetched_at"],
        "price_mode":mode,"windows":windows,"saved":true}),
    ))
}
