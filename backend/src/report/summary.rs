//! UTC-hour summaries store separate Fast and non-Fast model subtotals.
//! Keep per-call timing additions ordered even when merging model subtotals.
use super::{
    events::{project_name, visit, Bucket, Event, Filter},
    store::{self, Catalog},
};
use crate::range::{reporting_date, Range};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Duration, NaiveDateTime, NaiveTime, Utc};
use chrono_tz::Tz;
use indexmap::IndexMap;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

fn tokens(v: &Value) -> std::cmp::Reverse<i64> {
    std::cmp::Reverse(v["total_tokens"].as_i64().unwrap_or_default())
}

type Models = IndexMap<Option<String>, Bucket>;
fn model_rows(models: &Models, cat: &Catalog, nested: bool, sort: bool) -> Vec<Value> {
    let mut rows = Vec::new();
    for (model, b) in models {
        let key = model.as_deref().unwrap_or("unknown");
        let mut row = b.public(key);
        row["display_name"] = json!(cat.display(model.as_deref()));
        if nested {
            row["model"] = json!(key);
        }
        rows.push(row);
    }
    if sort {
        rows.sort_by_key(tokens);
    }
    rows
}

#[derive(Default)]
struct Group {
    total: Bucket,
    models: Models,
}
impl Group {
    fn add(&mut self, model: &Option<String>, b: &Bucket) {
        self.total.merge(b);
        self.models.entry(model.clone()).or_default().merge(b);
    }
    fn row(&self, key: &str, cat: &Catalog, sort: bool) -> Value {
        let mut out = self.total.public(key);
        out["models"] = Value::Array(model_rows(&self.models, cat, true, sort));
        out
    }
}
#[derive(Default)]
pub(super) struct Summary {
    total: Group,
    // Only the overview needs a second projection. Charts still group by model.
    by_tier: Option<[Models; 2]>,
    daily: BTreeMap<String, Group>,
    hourly: BTreeMap<String, Group>,
}

fn local_hour(e: &Event, tz: Tz) -> String {
    e.instant
        .with_timezone(&tz)
        .format("%Y-%m-%dT%H:00:00%:z")
        .to_string()
}
impl Summary {
    fn merge(&mut self, day: &str, hour: &str, model: &Option<String>, b: &Bucket) {
        self.total.add(model, b);
        if let Some(tiers) = &mut self.by_tier {
            tiers[usize::from(b.is_fast())]
                .entry(model.clone())
                .or_default()
                .merge(b);
        }
        self.daily.entry(day.to_owned()).or_default().add(model, b);
        self.hourly
            .entry(hour.to_owned())
            .or_default()
            .add(model, b);
    }
    pub fn add(&mut self, e: &Event, tz: Tz, range: &Range) {
        let shifted;
        let day = if range.day_start == NaiveTime::MIN {
            &e.day
        } else {
            shifted = reporting_date(e.instant.with_timezone(&tz), range.day_start).to_string();
            &shifted
        };
        self.merge(day, &local_hour(e, tz), &e.model, &e.charges);
    }
    pub fn public(&self, cat: &Catalog) -> Value {
        let daily = self
            .daily
            .iter()
            .map(|(k, b)| b.row(k, cat, true))
            .collect::<Vec<_>>();
        let mut hourly = self
            .hourly
            .iter()
            .map(|(k, b)| {
                let mut row = b.row(k, cat, false);
                row["label"] = json!(format!("{} {}:00", &k[5..10], &k[11..13]));
                row
            })
            .collect::<Vec<_>>();
        hourly.sort_by_cached_key(|v| {
            DateTime::parse_from_rfc3339(v["key"].as_str().unwrap_or_default()).ok()
        });
        let models = model_rows(&self.total.models, cat, false, true);
        let unknown = models
            .iter()
            .filter(|m| m["unknown_price_calls"] != 0)
            .map(|m| m["key"].clone())
            .collect::<Vec<_>>();
        let mut out = json!({"total":self.total.total.public("total"),"daily":daily,"hourly":hourly,
            "models":models,"unknown_models":unknown,"pricing":cat.public(),"notes":[
            "cached input 已包含在 input tokens 中。",
            "Fast 请求由 logs_2.sqlite 中 response.create/Submission 的 priority 证据按 turn_id 关联。",
            "等价金额是基础美元单价与订阅 Fast 倍率的估算，按调用汇总。",
            "无法确认服务档位的请求按 Standard 基础价估算，并单独显示档位覆盖率。",
            "工具调用、套餐抵扣、合同折扣和区域处理倍率不在金额中。"
        ]});
        if let Some(tiers) = &self.by_tier {
            let mut rows: Vec<_> = tiers
                .iter()
                .flat_map(|models| model_rows(models, cat, false, false))
                .collect();
            rows.sort_by_key(tokens);
            out["models_by_tier"] = Value::Array(rows);
        }
        out
    }
}

pub(super) fn projects(c: &Connection, cat: &Catalog, range: &Range) -> Result<Value> {
    let mut groups: IndexMap<String, (Group, Option<String>)> = IndexMap::new();
    visit(c, cat, &range.price_mode, Filter::range(range), |e| {
        groups
            .entry(e.project)
            .or_insert_with(|| (Group::default(), e.path))
            .0
            .add(&e.model, &e.charges);
        Ok(())
    })?;
    let mut rows = Vec::new();
    for (key, (group, path)) in groups {
        let mut row = group.row(&key, cat, true);
        row["display_name"] = json!(project_name(path.as_deref()));
        row["path"] = json!(path);
        rows.push(row);
    }
    rows.sort_by_key(tokens);
    Ok(json!({"projects":rows}))
}

pub(super) fn project_daily(
    c: &Connection,
    cat: &Catalog,
    range: &Range,
    tz: Tz,
    key: &str,
) -> Result<Value> {
    let path:Option<String>=if key=="unknown" {
        c.query_row("SELECT project_path FROM usage_events WHERE project_key IS NULL OR project_key='' LIMIT 1",[],|r|r.get(0))
    }else{
        c.query_row("SELECT project_path FROM usage_events WHERE project_key=? LIMIT 1",[key],|r|r.get(0))
    }.optional()?.context("404:项目不存在")?;
    let mut summary = Summary::default();
    visit(
        c,
        cat,
        &range.price_mode,
        Filter {
            project: Some(key),
            ..Filter::range(range)
        },
        |e| {
            summary.add(&e, tz, range);
            Ok(())
        },
    )?;
    let mut out = summary.public(cat);
    out["project"] = json!({"key":key,"display_name":project_name(path.as_deref()),"path":path});
    let object = out.as_object_mut().unwrap();
    object.remove("pricing");
    object.remove("notes");
    Ok(out)
}

fn quote(value: Option<&str>) -> String {
    // Match json.dumps(ensure_ascii=True), including non-BMP surrogate pairs.
    let mut out = String::new();
    for unit in json!(value).to_string().encode_utf16() {
        if unit >= 127 {
            write!(out, "\\u{unit:04x}").unwrap();
        } else {
            out.push(unit as u8 as char);
        }
    }
    out
}
pub(super) fn pricing_key(version: &store::PriceVersion, tz: &str) -> String {
    // v1 combined service tiers, so regenerate those hours from usage_events.
    let encoded = format!(
        "[2, {}, {}, {}, {}]",
        quote(Some(tz)),
        json!(version.revision),
        quote(version.speed.as_deref()),
        quote(version.credits.as_deref())
    );
    hex::encode(Sha256::digest(encoded.as_bytes()))
}

fn next(hour: &str) -> Result<String> {
    let t = NaiveDateTime::parse_from_str(&format!("{hour}:00:00"), "%Y-%m-%dT%H:%M:%S")?
        + Duration::hours(1);
    Ok(t.format("%Y-%m-%dT%H").to_string())
}

type Key = (String, String, Option<String>, bool);
type SavedRow = (String, String, Option<String>, Bucket);
type Timings = Vec<(usize, f64)>;
#[derive(Default)]
struct Hour {
    groups: IndexMap<Key, Bucket>,
    timings: Timings,
    unpinned: bool,
}
impl Hour {
    fn add(&mut self, e: Event, tz: Tz) {
        self.unpinned |= !e.pinned;
        let key = (
            e.day.clone(),
            local_hour(&e, tz),
            e.model,
            e.charges.is_fast(),
        );
        let entry = self.groups.entry(key);
        let i = entry.index();
        let b = entry.or_default();
        b.merge(&e.charges);
        if e.charges.estimated_work_seconds > 0. {
            self.timings.push((i, e.charges.estimated_work_seconds));
        }
    }
    fn encode(self) -> Result<String> {
        let mut rows = Vec::new();
        // The bucket itself carries the Fast count, so no extra payload field is needed.
        for ((day, hour, model, _), b) in self.groups {
            let mut values = serde_json::to_value(b)?;
            values
                .as_object_mut()
                .unwrap()
                .remove("estimated_work_seconds");
            rows.push((day, hour, model, values));
        }
        Ok(serde_json::to_string(&(rows, self.timings))?)
    }
}

fn merge_cached(
    out: &mut Summary,
    payload: &str,
    range: &Range,
    shifted: Option<&str>,
) -> Result<()> {
    let (rows, times): (Vec<SavedRow>, Timings) = serde_json::from_str(payload)?;
    let keep = |day: &str| {
        range.start.as_deref().is_none_or(|s| day >= s)
            && range.end.as_deref().is_none_or(|e| day <= e)
    };
    for (day, hour, model, values) in &rows {
        if keep(day) {
            out.merge(shifted.unwrap_or(day), hour, model, values);
        }
    }
    // Only timing values are stored separately. Replay in source order.
    for (i, t) in times {
        let (day, hour, model, b) = rows.get(i).context("Invalid hour timing index")?;
        if keep(day) {
            if let Some(tiers) = &mut out.by_tier {
                tiers[usize::from(b.is_fast())]
                    .get_mut(model)
                    .unwrap()
                    .estimated_work_seconds += t;
            }
            for g in [
                &mut out.total,
                out.daily.get_mut(shifted.unwrap_or(day)).unwrap(),
                out.hourly.get_mut(hour).unwrap(),
            ] {
                g.total.estimated_work_seconds += t;
                g.models.get_mut(model).unwrap().estimated_work_seconds += t;
            }
        }
    }
    Ok(())
}

struct Row {
    hour: String,
    version: i64,
    payload: Option<String>,
}

fn hours(c: &Connection, mode: &str, key: &str, lower: &str, upper: &str) -> Result<Vec<Row>> {
    let mut query = c.prepare_cached(
        "SELECT u.hour,u.version,s.payload FROM quota_usage_hours u
        LEFT JOIN summary_hours s ON s.hour=u.hour AND s.price_mode=? AND s.usage_version=u.version
        AND s.pricing_key=? WHERE u.hour!='' AND u.hour>=? AND u.hour<? ORDER BY u.hour",
    )?;
    let rows = query.query_map([mode, key, lower, upper], |r| {
        Ok(Row {
            hour: r.get(0)?,
            version: r.get(1)?,
            payload: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Adjacent cache misses share an indexed range read. Versions read before
/// pricing become part of the cache entry, so late corrections invalidate it.
fn populate(
    c: &Connection,
    cat: &Catalog,
    mode: &str,
    key: &str,
    tz: Tz,
    rows: &mut [Row],
) -> Result<()> {
    let mut updates = Vec::new();
    for span in rows.chunk_by_mut(|a, b| a.payload.is_none() == b.payload.is_none()) {
        if span[0].payload.is_some() {
            continue;
        }
        let start = &span[0].hour;
        let end = next(&span.last().unwrap().hour)?;
        let mut missing: HashMap<String, Hour> = HashMap::new();
        visit(
            c,
            cat,
            mode,
            Filter {
                lower: Some(start),
                upper: Some(&end),
                ..Filter::default()
            },
            |e| {
                missing
                    .entry(e.stamp[..13].to_owned())
                    .or_default()
                    .add(e, tz);
                Ok(())
            },
        )?;
        for row in span {
            let hour = missing.remove(&row.hour).unwrap_or_default();
            // A scan may insert a historical event after the pending queue
            // was drained. Its eventual pin does not bump the usage version.
            let cacheable = !hour.unpinned;
            let payload = hour.encode()?;
            if cacheable {
                updates.push((row.hour.clone(), row.version, payload.clone()));
            }
            row.payload = Some(payload);
        }
    }
    if !updates.is_empty() {
        let tx = c.unchecked_transaction()?;
        {
            let mut statement = tx.prepare_cached(
                "INSERT OR REPLACE INTO summary_hours
                (price_mode,hour,usage_version,pricing_key,payload) VALUES (?,?,?,?,?)",
            )?;
            for (hour, version, payload) in updates {
                statement.execute(params![mode, hour, version, key, payload])?;
            }
        }
        tx.commit()?;
    }
    Ok(())
}

pub fn warm(c: &mut Connection, tz: &str) -> Result<()> {
    let zone: Tz = tz.parse()?;
    let cutoff = Utc::now().format("%Y-%m-%dT%H").to_string();
    let count: i64 = c.query_row(
        "SELECT COUNT(*) FROM quota_usage_hours WHERE hour!='' AND hour<?",
        [&cutoff],
        |r| r.get(0),
    )?;
    if count < 24 {
        return Ok(());
    }
    let cat = store::prepare(c, true)?;
    let key = pricing_key(&cat.version, tz);
    for mode in ["snapshot", "current"] {
        let mut rows = hours(c, mode, &key, "", &cutoff)?;
        for batch in rows.rchunks_mut(96) {
            if batch.iter().all(|r| r.payload.is_some()) {
                continue;
            }
            if store::PriceVersion::read(c)? != cat.version {
                return Ok(());
            }
            populate(c, &cat, mode, &key, zone, batch)?;
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    Ok(())
}

pub(super) fn summary(c: &Connection, cat: &Catalog, range: &Range, tz: Tz) -> Result<Value> {
    let cutoff = Utc::now().format("%Y-%m-%dT%H").to_string();
    let mut lower = range
        .start_at
        .as_deref()
        .map_or("", |s| &s[..13])
        .to_owned();
    let upper = range
        .end_before
        .as_deref()
        .map(|s| &s[..13])
        .unwrap_or(&cutoff)
        .min(&cutoff);
    let mut result = Summary {
        by_tier: Some(Default::default()),
        ..Summary::default()
    };
    let read = |out: &mut Summary, lo: Option<&str>, hi: Option<&str>| {
        visit(
            c,
            cat,
            &range.price_mode,
            Filter {
                lower: lo,
                upper: hi,
                ..Filter::range(range)
            },
            |e| {
                out.add(&e, tz, range);
                Ok(())
            },
        )
    };
    if lower.as_str() >= upper {
        read(
            &mut result,
            range.start_at.as_deref(),
            range.end_before.as_deref(),
        )?;
        return Ok(result.public(cat));
    }
    if let Some(start) = range.start_at.as_deref() {
        if start > format!("{lower}:00:00+00:00").as_str() {
            lower = next(&lower)?;
            read(&mut result, Some(start), Some(&lower))?;
        }
    }
    let key = pricing_key(&cat.version, tz.name());
    let mut rows = hours(c, &range.price_mode, &key, &lower, upper)?;
    populate(c, cat, &range.price_mode, &key, tz, &mut rows)?;
    for row in rows {
        // Keep the shared UTC-hour cache independent of desktop preferences.
        // Only an hour straddling a local boundary needs individual calls.
        let shifted = if range.day_start == NaiveTime::MIN {
            None
        } else {
            let instant =
                NaiveDateTime::parse_from_str(&format!("{}:00:00", row.hour), "%Y-%m-%dT%H:%M:%S")?
                    .and_utc();
            let day = reporting_date(instant.with_timezone(&tz), range.day_start);
            let last = instant + Duration::hours(1) - Duration::seconds(1);
            if day != reporting_date(last.with_timezone(&tz), range.day_start) {
                read(&mut result, Some(&row.hour), Some(&next(&row.hour)?))?;
                continue;
            }
            Some(day.to_string())
        };
        merge_cached(
            &mut result,
            row.payload.as_deref().context("Missing cached hour")?,
            range,
            shifted.as_deref(),
        )?;
    }
    let tail = format!("{upper}:00:00+00:00");
    if range
        .end_before
        .as_deref()
        .is_none_or(|s| s > tail.as_str())
    {
        read(&mut result, Some(&tail), range.end_before.as_deref())?;
    }
    ensure!(result.total.total.calls >= 0, "Invalid cached call count");
    Ok(result.public(cat))
}
