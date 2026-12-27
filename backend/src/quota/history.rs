//! Recover cycle boundaries only from account-scoped, consistent observations.
use super::{epoch, iso, n, number, py_array, values};
use anyhow::Result;
use chrono_tz::Tz;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

pub(super) const TOLERANCE: f64 = 120.;
pub(super) const IDLE_TOLERANCE: f64 = 30.;

fn transition(old: &Value, current: &Value, now: f64) -> (Option<f64>, Value) {
    let baseline = &old["baseline"];
    let pending = &old["pending"];
    let before = n(&baseline["resets_at"]);
    let after = n(&current["resets_at"]);
    let last = n(&baseline["observed_at"]);
    let start = after - n(&current["window_minutes"]) * 60.;
    if now <= last || after <= before + TOLERANCE {
        return (None, Value::Null);
    }
    let used = n(&current["used_percent"]);
    let prev = n(&baseline["used_percent"]);
    if last < before
        && before <= now
        && (start - before).abs() <= TOLERANCE
        && (prev > 0. || used > 0.)
    {
        return (Some(before), Value::Null);
    }
    // A zero reading may still have a rolling expiry. Only accept a stable
    // candidate observed again at least a minute later.
    if now < before && prev - used >= 1. && last < start && start <= now {
        let elapsed = now - n(&pending["observed_at"]);
        let prior = n(&pending["used_percent"]);
        let tolerance = if prior == 0. {
            IDLE_TOLERANCE
        } else {
            TOLERANCE
        };
        if (0. ..=900.).contains(&elapsed)
            && (after - n(&pending["resets_at"])).abs() <= tolerance
            && used >= prior
        {
            return if elapsed >= 60. {
                (number(&pending["reset_at"]), Value::Null)
            } else {
                (None, pending.clone())
            };
        }
        let mut next = current.clone();
        next["reset_at"] = json!(start);
        return (None, next);
    }
    (None, Value::Null)
}

fn store(
    c: &Connection,
    key: &str,
    window: &Value,
    reset: f64,
    now: f64,
    method: &str,
) -> Result<()> {
    let id = window["limit_id"].as_str().unwrap_or_default();
    let minutes = n(&window["window_minutes"]);
    let near = params![key, id, minutes, reset, TOLERANCE];
    if method == "estimated" {
        if c.query_row("SELECT EXISTS(SELECT 1 FROM quota_reset_events
             WHERE account_key = ? AND limit_id = ? AND window_minutes = ? AND ABS(reset_at - ?) <= ?)",
             near, |r| r.get::<_,bool>(0))? {
            return Ok(());
        }
    } else {
        c.execute(
            "DELETE FROM quota_reset_events WHERE account_key = ? AND limit_id = ?
            AND window_minutes = ? AND ABS(reset_at - ?) <= ? AND method='estimated'",
            near,
        )?;
    }
    c.execute(
        "INSERT INTO quota_reset_events
        (account_key, limit_id, limit_name, window_minutes, reset_at, detected_at, method)
        VALUES(?,?,?,?,?,?,?)
        ON CONFLICT(account_key, limit_id, window_minutes, reset_at) DO UPDATE SET
            method=excluded.method, detected_at=excluded.detected_at
        WHERE quota_reset_events.method='estimated' AND excluded.method!='estimated'",
        params![
            key,
            id,
            window["limit_name"].as_str().unwrap_or(id),
            minutes,
            reset,
            now,
            method
        ],
    )?;
    Ok(())
}

pub(super) fn observe(c: &mut Connection, key: &str, quota: &Value, now: f64) -> Result<()> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let raw = tx
        .query_row(
            "SELECT payload_json FROM quota_snapshot_state WHERE account_key=?",
            [key],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let state: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
    let previous = if state["plan_type"] == quota["plan_type"] {
        state["windows"].as_object().cloned().unwrap_or_default()
    } else {
        Default::default()
    };
    let mut windows = previous.clone();
    for window in values(&quota["windows"]) {
        let used = n(&window["used_percent"]);
        let minutes = n(&window["window_minutes"]);
        let after = n(&window["resets_at"]);
        if !((0. ..=100.).contains(&used)
            && minutes > 0.
            && now < after
            && after <= now + minutes * 60. + TOLERANCE)
        {
            continue;
        }
        let lane = py_array(&[&window["limit_id"], &window["slot"], &json!(minutes)]);
        let matches =
            |v: &Value| v["limit_id"] == window["limit_id"] && v["slot"] == window["slot"];
        // Find numeric-equivalent legacy keys too (300 and 300.0).
        let prior = previous.get(&lane).or_else(|| {
            previous.values().find(|item| {
                let b = &item["baseline"];
                matches(b) && n(&b["window_minutes"]) == minutes
            })
        });
        windows.retain(|_, v| !matches(&v["baseline"]));
        let mut current = window.clone();
        current["observed_at"] = json!(now);
        let (reset, pending) = prior
            .map(|old| transition(old, &current, now))
            .unwrap_or_default();
        if let Some(reset) = reset {
            let scheduled = prior.is_some_and(|item| reset == n(&item["baseline"]["resets_at"]));
            store(
                &tx,
                key,
                window,
                reset,
                now,
                if scheduled { "scheduled" } else { "early" },
            )?;
        }
        let inferred = after - minutes * 60.;
        if used > 0. && (0. ..=now).contains(&inferred) {
            store(&tx, key, window, inferred, now, "estimated")?;
        }
        let baseline = if !pending.is_null() {
            prior.map(|row| &row["baseline"]).unwrap_or(&current)
        } else {
            &current
        };
        windows.insert(lane, json!({"baseline":baseline, "pending":pending}));
    }
    tx.execute(
        "INSERT INTO quota_snapshot_state(account_key,payload_json) VALUES(?,?)
        ON CONFLICT(account_key) DO UPDATE SET payload_json=excluded.payload_json",
        params![
            key,
            json!({"plan_type":quota["plan_type"],"windows":windows}).to_string()
        ],
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn records(c: &Connection, key: &str, now: f64, tz: Tz) -> Result<Vec<Value>> {
    let mut query = c.prepare(
        "SELECT limit_id,limit_name,window_minutes,reset_at,detected_at,method
        FROM quota_reset_events WHERE account_key=? AND reset_at<=?
        ORDER BY reset_at DESC,limit_id,window_minutes",
    )?;
    let mut rows = query.query(params![key, now])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let instant = row.get::<_, f64>(3)?;
        let Some(date) = epoch(instant) else { continue };
        let method = row.get::<_, String>(5)?;
        records.push(json!({
            "limit_id":row.get::<_,String>(0)?, "limit_name":row.get::<_,String>(1)?,
            "window_minutes":row.get::<_,f64>(2)?, "reset_at":iso(instant),
            "detected_at":iso(row.get::<_,f64>(4)?), "method":method,
            "confidence":if method=="estimated" {"estimated"} else {"confirmed"},
            "time_estimated": matches!(method.as_str(),"estimated"|"early"),
            "date":date.with_timezone(&tz).date_naive().to_string()
        }));
    }
    Ok(records)
}
