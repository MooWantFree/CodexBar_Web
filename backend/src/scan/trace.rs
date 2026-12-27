//! Incremental service-tier evidence from the optional Codex trace database.
use super::{extras::iso, now, read_only, resolved, tier};
use crate::db::{metadata, set_metadata};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::LazyLock;

const VERSION: &str = "4";
static FIELDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s,\[({])(turn\.id|turn_id|thread_id|model)=([^\s,\])}:]+)").unwrap()
});
static SUB_TIER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)service_tier:\s*Some\(Some\("(priority|fast|default|standard)"\)\)"#).unwrap()
});
static SUB_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\bid:\s*"([^"]+)""#).unwrap());

#[derive(Deserialize)]
struct Request {
    #[serde(rename = "type", default)]
    kind: Value,
    #[serde(default)]
    service_tier: Value,
    #[serde(default)]
    model: Value,
    #[serde(default)]
    turn_id: Value,
}

struct Turn {
    id: String,
    thread: Option<String>,
    model: Option<String>,
    tier: &'static str,
    ts: Option<String>,
    row: i64,
}

fn stamp(ts: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp(ts, 0).map(iso)
}

fn extract(row: i64, ts: i64, body: &str) -> Option<Turn> {
    const SUB: &str = "Submission sub=Submission {";
    let (prefix, kind, rest) = if let Some((p, json)) = body.split_once("websocket request:") {
        (p, "request", json)
    } else if let Some((p, submission)) = body.split_once(SUB) {
        (p, "submission", submission)
    } else {
        let (p, tags) = body.split_once("tags_json=")?;
        (p, "tags", tags)
    };
    let (mut turn, mut alt, mut thread, mut model) = (None, None, None, None);
    for caps in FIELDS.captures_iter(prefix) {
        let value = caps[2].trim_matches('"');
        if value.is_empty() {
            continue;
        }
        let key = match &caps[1] {
            "turn.id" => &mut turn,
            "turn_id" => &mut alt,
            "thread_id" => &mut thread,
            _ => &mut model,
        };
        key.get_or_insert_with(|| value.to_owned());
    }
    let id = turn.or(alt);
    let (id, model, tier) = if kind == "submission" {
        let tier = tier(&SUB_TIER.captures(body)?[1])?;
        (SUB_ID.captures(rest)?[1].to_owned(), None, tier)
    } else {
        // Tolerate trailing span text. Skip the request body and tool schemas.
        let request =
            Request::deserialize(&mut serde_json::Deserializer::from_str(rest.trim_start()))
                .ok()?;
        let requested = request.service_tier.as_str().and_then(tier);
        if kind == "tags" {
            (id?, model, requested?)
        } else {
            if request.kind != "response.create" {
                return None;
            }
            let model = request
                .model
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if requested.is_none() && model.is_none() {
                return None;
            }
            let id = id.or_else(|| {
                request
                    .turn_id
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })?;
            (id, model, requested.unwrap_or("unknown"))
        }
    };
    Some(Turn {
        id,
        thread,
        model,
        tier,
        ts: stamp(ts),
        row,
    })
}

#[cfg(windows)]
pub(crate) fn file_id(handle: &std::fs::File) -> Result<(u64, u128)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandleEx, FILE_ID_INFO,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    // CPython uses the full 64-bit volume serial and 128-bit file ID on
    // recent Windows. A truncated volume number spuriously resets the cursor.
    let mut extended = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: the live handle and writable output buffer are valid for this call.
    // FileIdInfo initializes FILE_ID_INFO when it returns nonzero.
    unsafe {
        if GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileIdInfo,
            extended.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        ) != 0
        {
            let info = extended.assume_init();
            return Ok((
                info.VolumeSerialNumber,
                u128::from_le_bytes(info.FileId.Identifier),
            ));
        }
    }
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: handle lives through this call. Windows initializes the entire
    // structure on success, and no fields are read on failure.
    let info = unsafe {
        if GetFileInformationByHandle(handle.as_raw_handle(), info.as_mut_ptr()) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        info.assume_init()
    };
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), u128::from(index)))
}

#[cfg(windows)]
fn identity(path: &Path) -> Result<String> {
    let (volume, index) = file_id(&std::fs::File::open(path)?)?;
    Ok(format!("{volume}:{index}"))
}

#[cfg(unix)]
fn identity(path: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let info = path.metadata()?;
    Ok(format!("{}:{}", info.dev(), info.ino()))
}

#[cfg(not(any(windows, unix)))]
fn identity(path: &Path) -> Result<String> {
    Ok(format!("{:?}", path.metadata()?.created()?))
}

struct State {
    identity: String,
    last: i64,
    start: Option<String>,
    end: Option<String>,
}

struct Batch {
    state: State,
    reset: bool,
    rows: u64,
    tiers: Vec<Turn>,
    models: Vec<Turn>,
}

fn read(path: &Path, previous: Option<&State>, upgrade: bool) -> Result<Batch> {
    let file_id = identity(path)?;
    let mut db = read_only(path)?;
    // Read bounds and evidence from the same WAL snapshot.
    let tx = db.transaction()?;
    let (last, start, end): (i64, Option<i64>, Option<i64>) = tx.query_row(
        "SELECT (SELECT COALESCE(MAX(id),0) FROM logs),
         (SELECT MIN(ts) FROM logs),(SELECT MAX(ts) FROM logs)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let reset = previous.is_some_and(|old| old.identity != file_id || old.last > last);
    let offset = previous
        .filter(|_| !reset && !upgrade)
        .map_or(0, |old| old.last);
    let mut batch = Batch {
        state: State {
            identity: file_id,
            last,
            start: start.and_then(stamp),
            end: end.and_then(stamp),
        },
        reset,
        rows: 0,
        tiers: vec![],
        models: vec![],
    };
    let mut stmt = tx.prepare(
        "SELECT id,ts,feedback_log_body FROM logs
        WHERE id>? AND feedback_log_body IS NOT NULL AND (
            feedback_log_body LIKE '%websocket request:%' OR
            (feedback_log_body LIKE '%service_tier%' AND
             (feedback_log_body LIKE '%Submission sub=Submission {%' OR
              feedback_log_body LIKE '%tags_json=%')))
        ORDER BY id",
    )?;
    let mut rows = stmt.query([offset])?;
    while let Some(row) = rows.next()? {
        batch.rows += 1;
        let Some(ts) = row.get::<_, Option<i64>>(1)? else {
            continue;
        };
        if let Some(turn) = extract(row.get(0)?, ts, row.get_ref(2)?.as_str()?) {
            if turn.tier == "unknown" {
                batch.models.push(turn)
            } else {
                batch.tiers.push(turn)
            }
        }
    }
    Ok(batch)
}

const INSERT: &str = "INSERT INTO priority_turns(source_path,turn_id,thread_id,pricing_model,
    requested_tier,trace_timestamp_utc,source_row_id) VALUES (?,?,?,?,?,?,?)
    ON CONFLICT(source_path,turn_id) DO UPDATE SET ";

fn save(c: &mut Connection, path: &str, key: &str, b: &Batch) -> Result<i64> {
    let at = now();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    {
        let guard = if b.reset {
            ""
        } else {
            " WHERE excluded.source_row_id>=priority_turns.source_row_id OR priority_turns.requested_tier='unknown'"
        };
        let mut explicit = tx.prepare(&format!(
            "{INSERT}
            thread_id=excluded.thread_id,
            pricing_model=COALESCE(excluded.pricing_model,priority_turns.pricing_model),
            requested_tier=excluded.requested_tier,trace_timestamp_utc=excluded.trace_timestamp_utc,
            source_row_id=excluded.source_row_id{guard}"
        ))?;
        let mut model = tx.prepare(&format!(
            "{INSERT} pricing_model=excluded.pricing_model
            WHERE priority_turns.pricing_model IS NULL"
        ))?;
        let mut queue = tx.prepare(
            "INSERT OR IGNORE INTO tier_classification_pending(event_id)
                         SELECT event_id FROM usage_events WHERE turn_id=?",
        )?;
        for t in b.tiers.iter().chain(b.models.iter().rev()) {
            let stmt = if t.tier == "unknown" {
                &mut model
            } else {
                &mut explicit
            };
            stmt.execute(params![path, t.id, t.thread, t.model, t.tier, t.ts, t.row])?;
            if !b.reset {
                queue.execute([&t.id])?;
            }
        }
    }
    if b.reset {
        tx.execute(
            "DELETE FROM metadata WHERE key='tier_classification_source'",
            [],
        )?;
    }
    let s = &b.state;
    if let (Some(start), Some(end)) = (&s.start, &s.end) {
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO trace_coverage
            (source_path,source_identity,coverage_start_utc,coverage_end_utc,scanned_at)
            VALUES (?,?,?,?,?)",
            params![path, s.identity, start, end, at],
        )?;
        if inserted > 0 && !b.reset {
            tx.execute(
                "INSERT OR IGNORE INTO tier_classification_pending(event_id)
                SELECT event_id FROM usage_events
                WHERE tier_source IS NULL AND turn_id IS NOT NULL AND turn_id!=''
                AND timestamp_utc BETWEEN ? AND ?",
                params![start, end],
            )?;
        }
    }
    tx.execute("INSERT INTO trace_state(source_path,source_identity,last_row_id,coverage_start_utc,
            coverage_end_utc,scanned_at) VALUES (?,?,?,?,?,?)
        ON CONFLICT(source_path) DO UPDATE SET
            source_identity=excluded.source_identity,last_row_id=excluded.last_row_id,
            coverage_start_utc=excluded.coverage_start_utc,coverage_end_utc=excluded.coverage_end_utc,
            scanned_at=excluded.scanned_at",params![path,s.identity,s.last,s.start,s.end,at])?;
    set_metadata(&tx, key, VERSION)?;
    let count = tx.query_row(
        "SELECT count(*) FROM priority_turns
        WHERE source_path=? AND requested_tier='priority'",
        [path],
        |r| r.get(0),
    )?;
    tx.commit()?;
    Ok(count)
}

pub(super) fn scan(c: &mut Connection, home: &Path) -> Result<Value> {
    let path = resolved(&home.join("logs_2.sqlite"));
    let source = path.to_string_lossy();
    let key = format!("priority_parser_version:{source}");
    let mut result = json!({"source_path":source,"available":false,"scanned_rows":0,
        "discovered_priority_turns":0,"cached_priority_turns":0,"last_row_id":0,
        "coverage_start_utc":null,"coverage_end_utc":null,"reset":false,"error":null});
    if !path.exists() {
        result["error"] = "logs_2.sqlite 不存在".into();
        return Ok(result);
    }
    let previous = c
        .query_row(
            "SELECT source_identity,last_row_id,coverage_start_utc,coverage_end_utc
        FROM trace_state WHERE source_path=?",
            [source.as_ref()],
            |r| {
                Ok(State {
                    identity: r.get(0)?,
                    last: r.get(1)?,
                    start: r.get(2)?,
                    end: r.get(3)?,
                })
            },
        )
        .optional()?;
    let upgrade = metadata(c, &key)?.as_deref() != Some(VERSION);
    let state = match read(&path, previous.as_ref(), upgrade) {
        Err(e) => {
            result["error"] = e.to_string().into();
            previous
        }
        Ok(batch) => {
            let count = save(c, &source, &key, &batch)?;
            result["available"] = true.into();
            result["scanned_rows"] = batch.rows.into();
            result["cached_priority_turns"] = count.into();
            result["discovered_priority_turns"] = batch
                .tiers
                .iter()
                .filter(|t| t.tier == "priority")
                .count()
                .into();
            result["reset"] = batch.reset.into();
            Some(batch.state)
        }
    };
    if let Some(s) = state {
        result["last_row_id"] = s.last.into();
        result["coverage_start_utc"] = s.start.into();
        result["coverage_end_utc"] = s.end.into();
    }
    Ok(result)
}

pub(crate) fn tier_counts(c: &Connection, update_cache: bool) -> Result<Value> {
    const CACHE: &str = "rust_tier_counts_v1";
    let hour = Utc::now().format("%Y-%m-%dT%H").to_string();
    let version: i64 = c.query_row(
        "SELECT COALESCE(SUM(version),0) FROM quota_usage_hours WHERE hour<?",
        [&hour],
        |r| r.get(0),
    )?;
    let cached = metadata(c, CACHE)?.and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let mut counts = if let Some(v) =
        cached.filter(|v| v["hour"] == hour && v["version"] == version && v["counts"].is_object())
    {
        v["counts"].clone()
    } else {
        let mut base = json!({"standard":0,"priority":0,"unknown":0});
        let mut stmt = c.prepare(
            "SELECT service_tier,COUNT(*) FROM reportable_usage_events
            WHERE timestamp_utc<? GROUP BY service_tier",
        )?;
        let mut rows = stmt.query([&hour])?;
        while let Some(row) = rows.next()? {
            base[row.get::<_, String>(0)?] = row.get::<_, i64>(1)?.into();
        }
        if update_cache {
            set_metadata(
                c,
                CACHE,
                &json!({"hour":hour,"version":version,"counts":base}).to_string(),
            )?;
        }
        base
    };
    let mut stmt =
        c.prepare("SELECT service_tier FROM reportable_usage_events WHERE timestamp_utc>=?")?;
    let mut rows = stmt.query([hour])?;
    while let Some(row) = rows.next()? {
        let tier = row.get::<_, String>(0)?;
        counts[&tier] = (counts[&tier].as_i64().unwrap_or_default() + 1).into();
    }
    Ok(counts)
}

pub(super) fn classify(c: &mut Connection, trace: &Value, incremental: bool) -> Result<Value> {
    const KEY: &str = "tier_classification_source";
    let source = trace["source_path"].as_str().context("trace source")?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let event_source = if incremental && metadata(&tx, KEY)?.as_deref() == Some(source) {
        "tier_classification_pending AS pending CROSS JOIN usage_events AS event
           ON event.event_id = pending.event_id"
    } else {
        "usage_events AS event"
    };
    // Carry a compact integer through the materialized evidence and seek
    // directly into usage_events. Older/custom WITHOUT ROWID schemas can
    // still fall back to the stable external id.
    let key = if tx.prepare("SELECT rowid FROM usage_events LIMIT 0").is_ok() {
        "rowid"
    } else {
        "event_id"
    };
    let sql = include_str!("classify.sql")
        .replace("{event_source}", event_source)
        .replace("{event_key}", key);
    tx.execute(&sql, [source, source])?;
    tx.execute("DELETE FROM tier_classification_pending", [])?;
    set_metadata(&tx, KEY, source)?;
    let counts = tier_counts(&tx, true)?;
    tx.commit()?;
    Ok(counts)
}
