//! Import Codex rollouts, trace evidence and thread metadata into the shared
//! SQLite schema. Parsing is bounded and parallel. Writes stay ordered and
//! retain history when a source has been truncated, archived or removed.
mod extras;
mod parser;
mod storage;
mod titles;
mod trace;
#[cfg(windows)]
pub(crate) use trace::file_id;
pub(crate) use trace::tier_counts;

use crate::db::{metadata, set_metadata};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use chrono_tz::Tz;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VERSION: &str = "9";
const ROOTS: [&str; 2] = ["sessions", "archived_sessions"];

fn now() -> String {
    extras::iso(Utc::now())
}

fn tier(s: &str) -> Option<&'static str> {
    match s.trim().to_ascii_lowercase().as_str() {
        "priority" | "fast" => Some("priority"),
        "standard" | "default" => Some("standard"),
        _ => None,
    }
}

fn read_only(path: &Path) -> Result<Connection> {
    let c = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.busy_timeout(Duration::from_millis(250))?;
    c.pragma_update(None, "query_only", true)?;
    Ok(c)
}

/// Match pathlib.resolve, including Windows drive/UNC paths in old checkpoints.
fn resolved(path: &Path) -> PathBuf {
    let result = path.canonicalize().unwrap_or_else(|_| {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            if let Ok(dir) = parent.canonicalize() {
                return dir.join(name);
            }
        }
        std::path::absolute(path).unwrap_or_else(|_| path.to_owned())
    });
    #[cfg(windows)]
    if !path.to_string_lossy().starts_with(r"\\?\") {
        let raw = result.to_string_lossy();
        if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(drive) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(drive);
        }
    }
    result
}

#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    size: u64,
    mtime_ns: i64,
    created: Option<SystemTime>,
    #[cfg(unix)]
    unix_id: (u64, u64, i64, i64),
}

fn stamp(info: &fs::Metadata) -> Result<Stamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let mtime = match info.modified()?.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos())?,
        Err(e) => -i64::try_from(e.duration().as_nanos())?,
    };
    Ok(Stamp {
        size: info.len(),
        mtime_ns: mtime,
        created: info.created().ok(),
        #[cfg(unix)]
        unix_id: (info.dev(), info.ino(), info.ctime(), info.ctime_nsec()),
    })
}

/// Invalidate only the parse checkpoints. Archived evidence, historical usage
/// and price references survive a parser upgrade even if a source is gone.
pub fn prepare_scanner_version(c: &mut Connection) -> Result<bool> {
    const KEY: &str = "scanner_parser_version";
    if metadata(c, KEY)?.as_deref() == Some(VERSION) {
        return Ok(false);
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("UPDATE file_state SET mtime_ns=-1,append_safe=0", [])?;
    set_metadata(&tx, KEY, VERSION)?;
    tx.commit()?;
    Ok(true)
}

#[derive(Default)]
struct Stats {
    discovered: usize,
    scanned: usize,
    unchanged: usize,
    incremental: usize,
    stored: usize,
    errors: u64,
    skipped: u64,
    retry: bool,
}

impl Stats {
    fn unreadable(&mut self) {
        self.errors += 1;
        self.retry = true;
    }
}

struct Job {
    path: PathBuf,
    before: Stamp,
    old: Option<storage::Checkpoint>,
}

fn walk(root: &Path, stats: &mut Stats, visit: &mut impl FnMut(PathBuf, Stamp)) {
    let mut dirs = vec![resolved(root)];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = dir.read_dir() else {
            stats.unreadable();
            continue;
        };
        for entry in entries {
            let Ok(e) = entry else {
                stats.unreadable();
                continue;
            };
            let Ok(kind) = e.file_type() else {
                stats.unreadable();
                continue;
            };
            let path = e.path();
            if kind.is_dir() {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    // Avoid following directory junctions back into this tree.
                    if e.metadata().is_ok_and(|m| m.file_attributes() & 0x400 != 0) {
                        continue;
                    }
                }
                dirs.push(path);
            } else if path
                .extension()
                .is_some_and(|v| v.eq_ignore_ascii_case("jsonl"))
            {
                stats.discovered += 1;
                let (path, info) = if kind.is_symlink() {
                    (resolved(&path), path.metadata())
                } else {
                    // An NTFS directory entry can lag an open writer. Query the
                    // path directly so periodic reconciliation sees missed appends.
                    #[cfg(windows)]
                    let info = path.metadata();
                    #[cfg(not(windows))]
                    let info = e.metadata();
                    (path, info)
                };
                match info.ok().and_then(|m| stamp(&m).ok()) {
                    Some(st) => visit(path, st),
                    None => stats.unreadable(),
                }
            }
        }
    }
}

fn discover(
    c: &Connection,
    home: &Path,
    paths: Option<&[PathBuf]>,
    stats: &mut Stats,
) -> Result<(Vec<Job>, Vec<String>)> {
    let roots = ROOTS.map(|name| home.join(name));
    let missing = roots
        .iter()
        .filter(|d| !d.exists())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let mut jobs = Vec::new();
    if let Some(watched) = paths {
        let unique: HashSet<_> = watched.iter().map(|p| resolved(p)).collect();
        stats.discovered = unique.len();
        for path in unique {
            let Some(before) = path.metadata().ok().and_then(|m| stamp(&m).ok()) else {
                stats.unreadable();
                continue;
            };
            let old = storage::checkpoint(c, &path.to_string_lossy())?;
            if old
                .as_ref()
                .is_some_and(|o| o.size == before.size && o.mtime_ns == before.mtime_ns)
            {
                stats.unchanged += 1;
            } else {
                jobs.push(Job { path, before, old });
            }
        }
    } else {
        let mut stmt = c.prepare("SELECT source_file,mtime_ns,size_bytes FROM file_state")?;
        let fingerprints = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (r.get::<_, i64>(1)?, r.get::<_, u64>(2)?),
                ))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        for root in roots.iter().filter(|d| d.exists()) {
            let mut unchanged = 0;
            walk(root, stats, &mut |path, before| {
                if fingerprints.get(path.to_string_lossy().as_ref())
                    == Some(&(before.mtime_ns, before.size))
                {
                    unchanged += 1;
                } else {
                    jobs.push(Job {
                        path,
                        before,
                        old: None,
                    });
                }
            });
            stats.unchanged += unchanged;
        }
        for job in &mut jobs {
            let path = job.path.to_string_lossy();
            if fingerprints.contains_key(path.as_ref()) {
                job.old = storage::checkpoint(c, &path)?;
            }
        }
    }
    // Casing affects string ordering on Windows and therefore the last
    // physical source recorded when several copies have the same session id.
    #[cfg(windows)]
    jobs.sort_by_cached_key(|job| job.path.to_string_lossy().to_lowercase());
    #[cfg(not(windows))]
    jobs.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((jobs, missing))
}

fn parse_job(job: &Job, tz: Tz) -> Result<parser::FileResult> {
    parser::parse(&job.path, tz, job.before.size, job.old.as_ref())
}

fn write_file(
    c: &Connection,
    aliases: &mut storage::Aliases,
    stats: &mut Stats,
    job: &Job,
    parsed: Result<parser::FileResult>,
    scanned_at: &str,
) -> Result<()> {
    let Ok(file) = parsed else {
        stats.unreadable();
        return Ok(());
    };
    let Some(after) = job.path.metadata().ok().and_then(|m| stamp(&m).ok()) else {
        stats.unreadable();
        return Ok(());
    };
    if job.before != after || file.size != after.size {
        stats.retry = true;
        return Ok(());
    }
    storage::persist(
        c,
        aliases,
        &job.path.to_string_lossy(),
        after.mtime_ns,
        &file,
        scanned_at,
    )?;
    stats.scanned += 1;
    stats.stored += file.events.len();
    stats.errors += file.errors;
    stats.skipped += file.skipped;
    stats.incremental += usize::from(file.incremental);
    Ok(())
}

// Each worker may queue one file and parse its next while SQLite writes
// previous results. Receiving in path order keeps ownership deterministic
// for duplicate sessions, quota observations and old event aliases.
fn pipeline(
    c: &mut Connection,
    jobs: &[Job],
    tz: Tz,
    aliases: &mut storage::Aliases,
    stats: &mut Stats,
) -> Result<()> {
    use std::sync::mpsc::{sync_channel, RecvTimeoutError};

    if jobs.len() == 1 {
        let parsed = parse_job(&jobs[0], tz);
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        write_file(&tx, aliases, stats, &jobs[0], parsed, &now())?;
        tx.commit()?;
        return Ok(());
    }
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(4)
        .min(jobs.len());
    thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::with_capacity(workers);
        let mut lanes = Vec::with_capacity(workers);
        for i in 0..workers {
            let (tx, rx) = sync_channel(1);
            lanes.push(rx);
            handles.push(
                thread::Builder::new()
                    .name("rollout-parser".into())
                    .spawn_scoped(scope, move || {
                        for job in jobs.iter().skip(i).step_by(workers) {
                            if tx.send(parse_job(job, tz)).is_err() {
                                break;
                            }
                        }
                    })?,
            );
        }
        let result = (|| -> Result<()> {
            let mut next = 0;
            while next < jobs.len() {
                // Do not acquire the writer lock while waiting for the first
                // result. Release it promptly if parsing falls behind, and at
                // regular intervals to allow other local writers to proceed.
                let mut parsed = lanes[next % workers].recv()?;
                let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let began = Instant::now();
                let scanned_at = now();
                loop {
                    write_file(&tx, aliases, stats, &jobs[next], parsed, &scanned_at)?;
                    next += 1;
                    if next == jobs.len() || began.elapsed() >= Duration::from_secs(1) {
                        break;
                    }
                    match lanes[next % workers].recv_timeout(Duration::from_millis(40)) {
                        Ok(item) => parsed = item,
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => {
                            return Err(anyhow!("rollout parser disconnected"))
                        }
                    }
                }
                tx.commit()?;
            }
            Ok(())
        })();
        // A write failure must unblock senders even when all queues are full.
        drop(lanes);
        for handle in handles {
            handle
                .join()
                .map_err(|_| anyhow!("rollout parser worker failed"))?;
        }
        result
    })
}

fn import(c: &mut Connection, mut jobs: &mut [Job], tz: Tz, stats: &mut Stats) -> Result<()> {
    if jobs.is_empty() {
        return Ok(());
    }
    let mut aliases = storage::Aliases::load(c, jobs)?;
    while !jobs.is_empty() {
        let mut names = HashSet::new();
        for job in jobs.iter() {
            // A moved file may rely on the checkpoint for an earlier copy in
            // this scan. Finish that copy before choosing a resume point.
            if !names.insert(job.path.file_name()) {
                break;
            }
        }
        let (batch, remaining) = jobs.split_at_mut(names.len());
        jobs = remaining;
        for job in batch.iter_mut().filter(|j| j.old.is_none()) {
            job.old = aliases.moved(c, &job.path.to_string_lossy())?;
        }
        pipeline(c, batch, tz, &mut aliases, stats)?;
    }
    Ok(())
}

/// Caller serializes scans per database. A scoped scan accepts paths from
/// the directory watcher and avoids walking the rest of the tree.
pub fn scan(
    conn: &mut Connection,
    home: &Path,
    timezone: &str,
    incremental_tiers: bool,
    log_paths: Option<&[PathBuf]>,
) -> Result<Value> {
    let tz: Tz = timezone.parse().context("invalid timezone")?;
    prepare_scanner_version(conn)?;
    let started_at = now();
    let start = Instant::now();
    // A cold import touches several widely separated indexes. Only the
    // scanner's private connection needs a larger SQLite page cache.
    conn.pragma_update(None, "cache_size", -65536)?;
    let mut stats = Stats::default();
    let (mut jobs, missing) = discover(conn, home, log_paths, &mut stats)?;
    let discovered = Instant::now();
    let bulk = jobs.len() >= 128
        || jobs
            .iter()
            .fold(0_u64, |sum, job| sum.saturating_add(job.before.size))
            >= 128 * 1024 * 1024;
    if bulk {
        // Only this private scan connection gets a larger, on-demand cache
        // and less frequent WAL checkpoints. Keep SQLite's durability mode.
        conn.pragma_update(None, "cache_size", -262144)?;
        let page_size: i64 = conn.pragma_query_value(None, "page_size", |row| row.get(0))?;
        conn.pragma_update(None, "wal_autocheckpoint", 128 * 1024 * 1024 / page_size)?;
    }
    import(conn, &mut jobs, tz, &mut stats)?;
    let files = Instant::now();
    let trace = trace::scan(conn, home)?;
    let traced = Instant::now();
    let tier_counts = trace::classify(conn, &trace, incremental_tiers)?;
    let classified = Instant::now();
    let limited = log_paths.is_some() || incremental_tiers;
    crate::report::capture_snapshots(conn, limited)?;
    let priced = Instant::now();
    let changed = titles::scan(conn, home, limited)?;
    let finished = Instant::now();
    let result = json!({
        "started_at":started_at,"finished_at":now(),
        "discovered_files":stats.discovered,"scanned_files":stats.scanned,
        "unchanged_files":stats.unchanged,"stored_events":stats.stored,
        "parse_errors":stats.errors,"missing_directories":missing,
        "priority_trace":trace,"tier_counts":tier_counts,
        "incremental_files":stats.incremental,"skipped_copied_events":stats.skipped,
        "duration_seconds":finished.duration_since(start).as_secs_f64(),
        "retry_required":stats.retry,"metadata_changed":changed,
        "timings_seconds":{
            "discovery":discovered.duration_since(start).as_secs_f64(),
            "session_files":files.duration_since(discovered).as_secs_f64(),
            "priority_trace":traced.duration_since(files).as_secs_f64(),
            "classify_service_tiers":classified.duration_since(traced).as_secs_f64(),
            "price_snapshots":priced.duration_since(classified).as_secs_f64(),
            "session_titles":finished.duration_since(priced).as_secs_f64(),
        }
    });
    set_metadata(conn, "last_scan", &result.to_string())?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn changed_source_between_discovery_and_read_is_retried() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("sessions");
        fs::create_dir(&dir)?;
        let file = dir.join("race.jsonl");
        fs::write(&file, b"{}\n")?;
        let mut db = crate::db::open(&root.path().join("test.sqlite3"))?;
        let mut stats = Stats::default();
        let (mut pending, _) = discover(&db, root.path(), None, &mut stats)?;
        writeln!(fs::OpenOptions::new().append(true).open(&file)?, "{{}}")?;
        import(&mut db, &mut pending, chrono_tz::UTC, &mut stats)?;
        assert!(stats.retry);
        assert_eq!(stats.scanned, 0);
        assert_eq!(
            db.query_row("SELECT count(*) FROM file_state", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }
}
