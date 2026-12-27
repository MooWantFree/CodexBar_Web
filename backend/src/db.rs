//! SQLite storage shared by the Rust and Python backends.
use anyhow::{ensure, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path, time::Duration};

pub fn connect(path: &Path) -> Result<Connection> {
    let c = Connection::open(path)?;
    c.busy_timeout(Duration::from_secs(30))?;
    c.pragma_update(None, "foreign_keys", true)?;
    if cfg!(target_pointer_width = "64") {
        c.pragma_update(None, "mmap_size", 1073741824_i64)?;
    }
    Ok(c)
}

pub fn metadata(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(
        c.query_row("SELECT value FROM metadata WHERE key=?", [key], |r| {
            r.get(0)
        })
        .optional()?,
    )
}
pub fn set_metadata(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.execute("INSERT INTO metadata(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE value IS NOT excluded.value",[key,value])?;
    Ok(())
}

/// A consistent snapshot includes committed WAL frames. Never copy the .sqlite3
/// file alone, and never overwrite a previous backup.
pub fn open_live(path: &Path) -> Result<Connection> {
    if !path.is_file() || path.metadata()?.len() == 0 {
        return new_database(path);
    }
    let source = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // Pin a single WAL snapshot across backup steps, even with a busy writer.
    source.execute_batch("BEGIN")?;
    let exists: bool = source.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='usage_events')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        drop(source);
        return new_database(path);
    }
    let prepared: bool = source.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='metadata')",
        [],
        |r| r.get(0),
    )?;
    if prepared && metadata(&source, "rust_backup_v1")?.is_some() {
        drop(source);
        return open(path);
    }
    let dir = path.parent().unwrap_or(Path::new(".")).join("backups");
    std::fs::create_dir_all(&dir)?;
    let backup = dir.join(format!(
        "before-rust-{}-{}.sqlite3",
        chrono::Utc::now().format("%Y%m%d-%H%M%S"),
        uuid::Uuid::new_v4()
    ));
    let tmp = tempfile::Builder::new()
        .prefix("rust-backup-")
        .tempfile_in(&dir)?;
    {
        let mut dst = Connection::open(tmp.path())?;
        rusqlite::backup::Backup::new(&source, &mut dst)?.run_to_completion(
            4096,
            Duration::from_millis(5),
            None,
        )?;
        ensure!(
            dst.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))? == "ok",
            "旧库备份完整性检查未通过"
        );
    }
    tmp.persist_noclobber(&backup)?;
    drop(source);
    let c = open(path)?;
    set_metadata(&c, "rust_backup_v1", &backup.to_string_lossy())?;
    Ok(c)
}

fn new_database(path: &Path) -> Result<Connection> {
    let c = open(path)?;
    set_metadata(&c, "rust_backup_v1", "created-with-rust")?;
    Ok(c)
}

fn add_columns(
    c: &Connection,
    table: &str,
    definitions: &[(&str, &str)],
) -> Result<HashSet<String>> {
    let mut q = c.prepare("SELECT name FROM pragma_table_info(?)")?;
    let mut columns = q
        .query_map([table], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    drop(q);
    let mut added = HashSet::new();
    if !columns.is_empty() {
        for &(name, ty) in definitions {
            if columns.insert(name.to_owned()) {
                c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {name} {ty}"))?;
                added.insert(name.to_owned());
            }
        }
    }
    Ok(added)
}

pub fn open(path: &Path) -> Result<Connection> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let mut c = connect(path)?;
    c.pragma_update(None, "journal_mode", "WAL")?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Legacy tables have to gain columns before SQLite validates new triggers.
    let flag = "INTEGER NOT NULL DEFAULT 0";
    let added = add_columns(
        &tx,
        "usage_events",
        &[
            ("estimated_work_seconds", "REAL"),
            ("session_id", "TEXT"),
            ("ordinal", "INTEGER"),
            ("is_subagent", flag),
            ("is_sidechat", flag),
            ("session_service_tier", "TEXT"),
            ("service_tier", "TEXT NOT NULL DEFAULT 'unknown'"),
            ("tier_source", "TEXT"),
            ("pricing_model", "TEXT"),
            ("project_key", "TEXT"),
            ("project_path", "TEXT"),
            ("workspace_root", "TEXT"),
            ("working_directory", "TEXT"),
        ],
    )?;
    add_columns(&tx, "session_metadata", &[("is_sidechat", flag)])?;
    add_columns(
        &tx,
        "file_state",
        &[
            ("session_id", "TEXT"),
            ("parser_mode", "TEXT NOT NULL DEFAULT 'none'"),
            ("parser_state_json", "TEXT"),
            ("append_safe", flag),
        ],
    )?;
    tx.execute_batch(include_str!("schema.sql"))?;
    if [
        "project_key",
        "project_path",
        "workspace_root",
        "working_directory",
    ]
    .iter()
    .any(|k| added.contains(*k))
    {
        tx.execute("UPDATE file_state SET mtime_ns=-1", [])?;
    }
    tx.execute_batch(include_str!("upgrade.sql"))?;
    for (key,sql) in [
        ("price_snapshot_queue_ready","INSERT OR IGNORE INTO price_snapshot_pending(event_id)
            SELECT e.event_id FROM usage_events e LEFT JOIN event_price_snapshots s USING(event_id) WHERE s.event_id IS NULL"),
        ("summary_hours_seeded","INSERT OR IGNORE INTO quota_usage_hours(hour,version)
            SELECT DISTINCT substr(timestamp_utc,1,13),0 FROM usage_events")
    ]{
        if tx.execute("INSERT OR IGNORE INTO metadata(key,value) VALUES(?,'1')",[key])?!=0 {
            tx.execute(sql,[])?;
        }
    }
    tx.commit()?;
    Ok(c)
}

pub fn storage_stats(c: &Connection) -> Result<Value> {
    let tx = c.unchecked_transaction()?;
    let (files, errors): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(parse_errors),0) FROM file_state",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut result = json!({"files":files,"parse_errors":errors,"standard_events":0,"priority_events":0,"unknown_events":0});
    let counts = crate::scan::tier_counts(&tx, false)?;
    let mut events = 0_i64;
    for tier in ["standard", "priority", "unknown"] {
        let count = counts[tier].as_i64().unwrap_or_default();
        events += count;
        result[format!("{tier}_events")] = count.into();
    }
    result["events"] = events.into();
    // Every range with the same start is covered by the longest such range.
    let (intervals,gap,last):(i64,f64,Option<String>)=tx.query_row(
        "WITH windows AS (SELECT coverage_start_utc a, MAX(coverage_end_utc) b, COUNT(*) n
             FROM trace_coverage GROUP BY coverage_start_utc),
         gaps AS (SELECT a,b,n, MAX(b) OVER (ORDER BY a ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) prev FROM windows)
         SELECT COALESCE(SUM(n),0),MAX(0,COALESCE(ROUND(MAX((julianday(a)-julianday(prev))*24),2),0)),MAX(b) FROM gaps",
         [], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    result["trace_coverage_intervals"] = intervals.into();
    result["max_trace_gap_hours"] = gap.into();
    result["last_trace_coverage_end"] = last.into();
    tx.commit()?;
    Ok(result)
}
