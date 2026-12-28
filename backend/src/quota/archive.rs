//! Local, directory-scoped snapshots. Persist only normalized public fields.
use super::history::{IDLE_TOLERANCE, TOLERANCE};
use super::{iso, n, stamp, values};
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) fn save(c: &Connection, home: &str, key: &str, quota: &Value) -> Result<()> {
    let mut payload = json!({"status":"ready","message":null});
    for field in [
        "source",
        "plan_type",
        "windows",
        "credits",
        "reset_credits_available",
        "reset_credits",
        "reset_credits_details_available",
        "fetched_at",
        "checked_at",
    ] {
        payload[field] = quota[field].clone();
    }
    let fetched = stamp(&quota["fetched_at"]).context("Missing quota timestamp")?;
    c.execute(
        "INSERT OR IGNORE INTO quota_account_reads
        (home_key,account_key,fetched_at,payload_json) VALUES (?,?,?,?)",
        params![home, key, fetched, payload.to_string()],
    )?;
    Ok(())
}

pub(super) fn latest(
    c: &Connection,
    home: &str,
    key: Option<&str>,
) -> Result<Option<(String, Value)>> {
    // Keep the (home_key,account_key,fetched_at) index usable when looking up
    // an identified account on a machine with several large local archives.
    let account_filter = if key.is_some() {
        "AND account_key=?"
    } else {
        ""
    };
    let row = c
        .query_row(
            &format!(
                "SELECT account_key,payload_json FROM quota_account_reads
        WHERE home_key=? {account_filter}
        ORDER BY fetched_at DESC,id DESC LIMIT 1"
            ),
            rusqlite::params_from_iter(std::iter::once(home).chain(key)),
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((account, payload)) = row {
        return Ok(Some((account, serde_json::from_str(&payload)?)));
    }
    // Pre-directory-index records can only be shown with an explicit legacy label.
    for (table, order) in [
        ("quota_value_observations", "fetched_at DESC,id DESC"),
        ("quota_reset_events", "detected_at DESC"),
    ] {
        let column = if table == "quota_reset_events" {
            "detected_at"
        } else {
            "fetched_at"
        };
        let row = c
            .query_row(
                &format!(
                    "SELECT account_key,{column} FROM {table}
            WHERE account_key NOT IN (SELECT account_key FROM quota_account_reads)
            {account_filter} ORDER BY {order} LIMIT 1"
                ),
                rusqlite::params_from_iter(key),
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)),
            )
            .optional()?;
        if let Some((account, time)) = row {
            return Ok(Some((
                account,
                json!({"legacy":true,"fetched_at":iso(time)}),
            )));
        }
    }
    Ok(None)
}

fn idle(c: &Connection, home: &str, key: &str, prior: &Value, record: &Value) -> Result<bool> {
    let (Some(start), Some(end)) = (stamp(&prior["reset_at"]), stamp(&record["reset_at"])) else {
        return Ok(false);
    };
    let minutes = n(&record["window_minutes"]);
    let duration = minutes * 60.;
    if end - start >= duration {
        return Ok(false);
    }
    let mut query = c.prepare_cached(
        "SELECT fetched_at,payload_json FROM quota_account_reads
        WHERE home_key=? AND account_key=? AND fetched_at>=? AND fetched_at<?
        ORDER BY fetched_at",
    )?;
    let mut rows = query.query(params![home, key, start, end])?;
    let mut last = start;
    let mut first = None;
    let mut deadline = 0.;
    let mut credits = Value::Null;
    while let Some(row) = rows.next()? {
        let t = row.get::<_, f64>(0)?;
        if t - last > TOLERANCE {
            return Ok(false);
        }
        let payload: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
        let Some(w) = values(&payload["windows"])
            .iter()
            .find(|w| w["limit_id"] == record["limit_id"] && n(&w["window_minutes"]) == minutes)
        else {
            return Ok(false);
        };
        deadline = n(&w["resets_at"]);
        if n(&w["used_percent"]) != 0.
            || !deadline.is_finite()
            || deadline == 0.
            || (deadline - duration - t).abs() > IDLE_TOLERANCE
        {
            return Ok(false);
        }
        if first.is_none() {
            first = Some(deadline);
            credits = payload["reset_credits_available"].clone();
        } else if credits != payload["reset_credits_available"] {
            return Ok(false);
        }
        last = t;
    }
    Ok(first.is_some_and(|x| deadline - x > IDLE_TOLERANCE) && end - last <= TOLERANCE)
}

pub(super) fn timeline(
    c: &Connection,
    home: &str,
    key: &str,
    records: &[Value],
) -> Result<Vec<Value>> {
    let mut seen = HashMap::new();
    let mut visible = Vec::new();
    for record in records.iter().rev() {
        let lane = (
            record["limit_id"].as_str(),
            n(&record["window_minutes"]).to_bits(),
        );
        if let Some(prior) = seen.insert(lane, record) {
            if prior["method"] == "scheduled"
                && record["method"] == "estimated"
                && idle(c, home, key, prior, record)?
            {
                continue;
            }
        }
        visible.push(record.clone());
    }
    visible.reverse();
    Ok(visible)
}

#[derive(Clone, Copy, Debug)]
pub struct QuotaPoint {
    pub at: f64,
    pub remaining: f64,
    pub deadline: Option<f64>,
}

pub struct QuotaSeries {
    pub window: Value,
    pub readings: Vec<QuotaPoint>,
}

// Unlike the paged web report, a draggable chart needs to re-bin the original
// readings at arbitrary scales. Keep only the fields used for that purpose.
pub(super) fn series(
    c: &Connection,
    home: &str,
    key: &str,
    after: Option<f64>,
    end: f64,
) -> Result<Vec<QuotaSeries>> {
    let mut query = c.prepare(
        "SELECT fetched_at,payload_json FROM quota_account_reads
         WHERE home_key=? AND account_key=? AND fetched_at>? AND fetched_at<=?
         ORDER BY fetched_at",
    )?;
    let mut rows = query.query(params![home, key, after.unwrap_or(f64::MIN), end])?;
    let mut series = Vec::<QuotaSeries>::new();
    let mut ids = HashMap::new();
    while let Some(row) = rows.next()? {
        let at: f64 = row.get(0)?;
        if super::epoch(at).is_none() {
            continue;
        }
        let payload: Value = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
        for w in values(&payload["windows"]) {
            let minutes = n(&w["window_minutes"]);
            let remaining = n(&w["remaining_percent"]);
            if !minutes.is_finite() || minutes <= 0. || !(0. ..=100.).contains(&remaining) {
                continue;
            }
            let id = w["limit_id"].as_str().unwrap_or_default();
            let i = *ids.entry((id.to_string(), minutes.to_bits())).or_insert_with(|| {
                series.push(QuotaSeries {
                    window: json!({"limit_id": id, "limit_name": w["limit_name"], "window_minutes": minutes}),
                    readings: Vec::new(),
                });
                series.len() - 1
            });
            series[i].readings.push(QuotaPoint {
                at,
                remaining,
                deadline: super::number(&w["resets_at"]),
            });
        }
    }
    Ok(series)
}

pub(super) fn usage(c: &Connection, home: &str, key: &str, end: f64) -> Result<Value> {
    const MAX: f64 = 28. * 86400.;
    const COUNT: usize = 64;
    let previous = |boundary: f64| {
        c.query_row(
            "SELECT MAX(fetched_at) FROM quota_account_reads
         WHERE home_key=? AND account_key=? AND fetched_at<=?",
            params![home, key, boundary],
            |r| r.get::<_, Option<f64>>(0),
        )
    };
    let page = |older: Option<f64>, span: f64| {
        older.map(|t| iso(if t > end - 2. * span { end - span } else { t }))
    };
    let before = previous(end - MAX)?;
    let mut query = c.prepare(
        "SELECT fetched_at,payload_json FROM quota_account_reads
        WHERE home_key=? AND account_key=? AND fetched_at>=? AND fetched_at<=?
        ORDER BY fetched_at DESC",
    )?;
    let mut rows = query.query(params![home, key, before.unwrap_or(end - MAX), end])?;
    let mut series: Vec<Value> = Vec::new();
    let mut ids = HashMap::new();
    let mut newer = HashMap::<(String, u64), (f64, f64, f64)>::new();
    while let Some(row) = rows.next()? {
        let t = row.get::<_, f64>(0)?;
        let payload: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
        for w in values(&payload["windows"]) {
            let minutes = n(&w["window_minutes"]);
            let remaining = n(&w["remaining_percent"]);
            if !minutes.is_finite() || minutes <= 0. || !(0. ..=100.).contains(&remaining) {
                continue;
            }
            let span = MAX.min(minutes * 240.);
            let age = end - t;
            let id = (
                w["limit_id"].as_str().unwrap_or("").to_owned(),
                minutes.to_bits(),
            );
            let deadline = n(&w["resets_at"]);
            if let (Some(&i), Some(&(time, after, next))) = (ids.get(&id), newer.get(&id)) {
                if after > remaining && deadline == next && time < deadline {
                    let series_row: &mut Value = &mut series[i];
                    if let Some(items) = series_row["increases"].as_array_mut() {
                        items
                            .push(json!({"fetched_at":iso(time),"before":remaining,"after":after}));
                    }
                }
            }
            if age >= span {
                newer.remove(&id);
                continue;
            }
            newer.insert(id.clone(), (t, remaining, deadline));
            let i = *ids.entry(id).or_insert_with(|| series.len());
            if i == series.len() {
                let older = if span == MAX {
                    before
                } else {
                    previous(end - span)?
                };
                series.push(
                    json!({"limit_id":w["limit_id"], "limit_name":w["limit_name"],
                    "window_minutes":minutes,"intervals":vec![Value::Null;COUNT],"increases":[],
                    "start_at":iso(end-span),"end_at":iso(end),"previous_at":page(older,span)}),
                );
            }
            let index = (COUNT - 1).saturating_sub((age * COUNT as f64 / span) as usize);
            let bucket = &mut series[i]["intervals"][index];
            if bucket.is_null() {
                *bucket = json!({"fetched_at":iso(t),"remaining_percent":remaining});
            }
        }
    }
    Ok(json!({"windows":series,"previous_at":page(before,MAX)}))
}
