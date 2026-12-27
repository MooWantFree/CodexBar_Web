//! Ordered, transactional imports. The old checkpoint is replaced only after
//! usage, exclusions, request evidence and quota samples have all been saved.
use super::parser::FileResult;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

const INSERT_EVENT: &str = "
    INSERT INTO usage_events (
        event_id,source_file,session_id,ordinal,is_subagent,is_sidechat,
        source_kind,timestamp_utc,local_date,model,turn_id,response_id,
        estimated_work_seconds,input_tokens,cached_input_tokens,
        cache_write_input_tokens,output_tokens,reasoning_output_tokens,total_tokens,
        session_service_tier,service_tier,tier_source,pricing_model,
        project_key,project_path,workspace_root,working_directory
    ) VALUES (
        ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,
        ?20,COALESCE(?20,'unknown'),
        CASE WHEN ?20 IN ('standard','priority') THEN 'session_settings' END,
        ?10,?21,?22,?23,?24
    )
    ON CONFLICT(event_id) DO UPDATE SET
        source_file=excluded.source_file,
        session_id=COALESCE(excluded.session_id,usage_events.session_id),
        ordinal=excluded.ordinal,
        is_subagent=CASE WHEN MAX(excluded.is_sidechat,usage_events.is_sidechat)=1
            THEN 0 ELSE MAX(excluded.is_subagent,usage_events.is_subagent) END,
        is_sidechat=MAX(excluded.is_sidechat,usage_events.is_sidechat),
        source_kind=excluded.source_kind,
        timestamp_utc=excluded.timestamp_utc,
        local_date=excluded.local_date,
        model=COALESCE(excluded.model,usage_events.model),
        turn_id=COALESCE(excluded.turn_id,usage_events.turn_id),
        response_id=COALESCE(excluded.response_id,usage_events.response_id),
        estimated_work_seconds=COALESCE(excluded.estimated_work_seconds,usage_events.estimated_work_seconds),
        input_tokens=excluded.input_tokens,
        cached_input_tokens=excluded.cached_input_tokens,
        cache_write_input_tokens=excluded.cache_write_input_tokens,
        output_tokens=excluded.output_tokens,
        reasoning_output_tokens=excluded.reasoning_output_tokens,
        total_tokens=excluded.total_tokens,
        session_service_tier=COALESCE(excluded.session_service_tier,usage_events.session_service_tier),
        service_tier=CASE WHEN excluded.service_tier='unknown'
            THEN usage_events.service_tier ELSE excluded.service_tier END,
        tier_source=COALESCE(excluded.tier_source,usage_events.tier_source),
        pricing_model=CASE WHEN excluded.service_tier='unknown' AND usage_events.service_tier='priority'
            THEN COALESCE(usage_events.pricing_model,excluded.pricing_model)
            ELSE COALESCE(excluded.pricing_model,usage_events.pricing_model) END,
        project_key=COALESCE(excluded.project_key,usage_events.project_key),
        project_path=COALESCE(excluded.project_path,usage_events.project_path),
        workspace_root=COALESCE(excluded.workspace_root,usage_events.workspace_root),
        working_directory=COALESCE(excluded.working_directory,usage_events.working_directory)
";

const INSERT_QUOTA: &str = "
    INSERT OR IGNORE INTO session_quota_observations (
        observation_id,session_id,timestamp_utc,limit_id,limit_name,slot,
        used_percent,window_minutes,resets_at,plan_type,source_kind,source_file,ordinal
    ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)
";

const INSERT_META: &str = "
    INSERT INTO session_metadata(session_id,parent_session_id,is_subagent,is_sidechat)
    VALUES (?,?,?,?) ON CONFLICT(session_id) DO UPDATE SET
        parent_session_id=COALESCE(session_metadata.parent_session_id,excluded.parent_session_id),
        is_subagent=CASE WHEN MAX(session_metadata.is_sidechat,excluded.is_sidechat)=1
            THEN 0 ELSE MAX(session_metadata.is_subagent,excluded.is_subagent) END,
        is_sidechat=MAX(session_metadata.is_sidechat,excluded.is_sidechat)
    WHERE (session_metadata.parent_session_id IS NULL AND excluded.parent_session_id IS NOT NULL)
       OR excluded.is_sidechat > session_metadata.is_sidechat
       OR (session_metadata.is_sidechat=0 AND excluded.is_subagent > session_metadata.is_subagent)
";

pub(super) struct Checkpoint {
    pub session: Option<String>,
    pub mtime_ns: i64,
    pub size: u64,
    pub state: Option<String>,
    pub errors: u64,
    pub mode: String,
    pub safe: bool,
}

pub(super) fn checkpoint(c: &Connection, path: &str) -> Result<Option<Checkpoint>> {
    Ok(c.prepare_cached(
        "SELECT session_id,mtime_ns,size_bytes,parser_state_json,parse_errors,
        parser_mode,append_safe FROM file_state WHERE source_file=?",
    )?
    .query_row([path], |r| {
        Ok(Checkpoint {
            session: r.get(0)?,
            mtime_ns: r.get(1)?,
            size: r.get(2)?,
            state: r.get(3)?,
            errors: r.get(4)?,
            mode: r.get(5)?,
            safe: r.get(6)?,
        })
    })
    .optional()?)
}

fn basename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
}

/// Keep all names including legacy events with a missing checkpoint. Index
/// them once per scan, without loading parser JSON for unrelated files.
#[derive(Default)]
pub(super) struct Aliases {
    paths: HashMap<String, HashSet<String>>,
    // On a clean import, an event cannot alias a previous response from
    // another explicit session. Encountering anonymous usage disables this
    // fast path because those rows may be adopted by a later session.
    fresh: bool,
    seen: HashSet<String>,
}

impl Aliases {
    pub fn load(c: &Connection, jobs: &[super::Job]) -> Result<Self> {
        let fresh = c.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM usage_events)
            AND NOT EXISTS(SELECT 1 FROM file_state)
            AND NOT EXISTS(SELECT 1 FROM usage_event_exclusions)",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        let mut out = Self {
            fresh,
            ..Self::default()
        };
        if fresh {
            return Ok(out);
        }
        // Use the suffix indexes for watcher batches. Large imports instead
        // enumerate the distinct historical paths once, in index order.
        if jobs.len() <= 32 {
            let mut by_suffix = c.prepare_cached(
                "SELECT source_file FROM usage_events INDEXED BY idx_usage_filename_suffix
                 WHERE substr(source_file,-18)=?1 AND source_file!=?2
                 UNION SELECT source_file FROM file_state INDEXED BY idx_file_filename_suffix
                 WHERE substr(source_file,-18)=?1 AND source_file!=?2",
            )?;
            for job in jobs {
                let path = job.path.to_string_lossy();
                let name = basename(&path);
                if let Some((index, _)) = name.char_indices().rev().nth(17) {
                    let matches = by_suffix
                        .query_map(params![&name[index..], path.as_ref()], |r| {
                            r.get::<_, String>(0)
                        })?;
                    for candidate in matches {
                        // The suffix is a filter. Always check the entire name.
                        let candidate = candidate?;
                        if basename(&candidate) == name {
                            out.add(candidate);
                        }
                    }
                } else {
                    // Nonstandard short names cannot use a fixed-width suffix.
                    // Use the existing covering index even for headerless
                    // legacy rows with no matching file_state.
                    let mut stmt = c.prepare_cached(
                        "SELECT source_file FROM file_state WHERE instr(source_file,?1)
                         UNION SELECT source_file FROM usage_events INDEXED BY idx_usage_source_file
                         WHERE instr(source_file,?1)",
                    )?;
                    let paths = stmt.query_map([name], |r| r.get::<_, String>(0))?;
                    for candidate in paths {
                        out.add(candidate?);
                    }
                }
            }
            return Ok(out);
        }
        let mut stmt = c.prepare(
            "WITH RECURSIVE files(path) AS (
                SELECT MIN(source_file) FROM usage_events
                UNION ALL
                SELECT (SELECT MIN(source_file) FROM usage_events WHERE source_file > files.path)
                FROM files WHERE path IS NOT NULL
            )
            SELECT path FROM files WHERE path IS NOT NULL
            UNION ALL SELECT source_file FROM file_state",
        )?;
        let paths = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for path in paths {
            out.add(path?);
        }
        Ok(out)
    }

    fn add(&mut self, path: String) {
        self.paths
            .entry(basename(&path).to_owned())
            .or_default()
            .insert(path);
    }

    fn others<'a>(&'a self, path: &'a str) -> impl Iterator<Item = &'a String> {
        self.paths
            .get(basename(path))
            .into_iter()
            .flatten()
            .filter(move |p| *p != path)
    }

    pub fn moved(&self, c: &Connection, path: &str) -> Result<Option<Checkpoint>> {
        let filename = basename(path).to_lowercase();
        let mut found = None;
        for alias in self.others(path) {
            if let Some(old) = checkpoint(c, alias)? {
                if old
                    .session
                    .as_ref()
                    .is_some_and(|s| filename.contains(&s.to_lowercase()))
                {
                    if found.is_some() {
                        return Ok(None);
                    }
                    found = Some(old);
                }
            }
        }
        Ok(found)
    }

    fn merge(&self, c: &Connection, path: &str, session: &str) -> Result<()> {
        if basename(path)
            .to_lowercase()
            .contains(&session.to_lowercase())
        {
            for alias in self.others(path) {
                c.prepare_cached("UPDATE usage_events SET source_file=? WHERE source_file=?")?
                    .execute(params![path, alias])?;
                remove_missing(c, alias)?;
            }
        }
        let mut stmt = c.prepare_cached(
            "SELECT source_file FROM file_state WHERE session_id=? AND source_file!=?",
        )?;
        let paths = stmt
            .query_map(params![session, path], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for alias in paths {
            c.prepare_cached(
                "UPDATE usage_events SET source_file=? WHERE source_file=?
                AND (session_id=? OR session_id IS NULL)",
            )?
            .execute(params![path, alias, session])?;
            remove_missing(c, &alias)?;
        }
        Ok(())
    }
}

fn remove_missing(c: &Connection, path: &str) -> Result<()> {
    // Multiple physical copies can coexist. Never evict an unreadable file.
    if matches!(Path::new(path).try_exists(), Ok(false)) {
        c.prepare_cached("DELETE FROM file_state WHERE source_file=?")?
            .execute([path])?;
    }
    Ok(())
}

pub(super) fn metadata(
    c: &Connection,
    id: &str,
    parent: Option<&str>,
    sub: bool,
    side: bool,
) -> Result<bool> {
    let id = id.trim();
    if id.is_empty() {
        return Ok(false);
    }
    let parent = parent
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(id));
    Ok(c.prepare_cached(INSERT_META)?.execute(params![
        id,
        parent,
        !side && (sub || parent.is_some()),
        side
    ])? > 0)
}

const POSSIBLE_ALIASES: &str = "
    SELECT event_id FROM usage_events INDEXED BY idx_usage_response_id
    WHERE response_id = ?1 AND (session_id = ?2 OR session_id IS NULL)
    UNION ALL
    SELECT event_id FROM usage_events INDEXED BY idx_usage_fallback_identity
    WHERE response_id IS NULL AND (session_id = ?2 OR session_id IS NULL)
      AND ordinal IS NOT NULL AND (session_id = ?2 OR source_file = ?3)
      AND timestamp_utc = ?4 AND turn_id IS ?5
      AND (source_kind = ?6 OR source_kind = 'token_count_fallback')
      AND input_tokens = ?7 AND output_tokens = ?8 AND total_tokens = ?9
      AND (?10 IS NULL OR model IS NULL OR model = ?10)
    LIMIT 2";

/// Resolve all identities against the database *before* inserting this batch,
/// preserving the original event id and its immutable price reference.
fn identities(
    c: &Connection,
    path: &str,
    session: Option<&str>,
    events: &[Value],
    fresh: bool,
) -> Result<Vec<String>> {
    if fresh {
        return events
            .iter()
            .map(|e| {
                e["event_id"]
                    .as_str()
                    .map(str::to_owned)
                    .context("event id")
            })
            .collect();
    }
    let mut exists = c.prepare_cached("SELECT 1 FROM usage_events WHERE event_id=?")?;
    let mut matching = c.prepare_cached(POSSIBLE_ALIASES)?;
    let mut ids = Vec::with_capacity(events.len());
    for e in events {
        let original = e["event_id"].as_str().context("event id")?;
        if exists.exists([original])? {
            ids.push(original.to_owned());
            continue;
        }
        let mut rows = matching.query(params![
            e["response_id"].as_str(),
            session,
            path,
            e["timestamp_utc"].as_str(),
            e["turn_id"].as_str(),
            e["source_kind"].as_str(),
            e["input_tokens"].as_i64(),
            e["output_tokens"].as_i64(),
            e["total_tokens"].as_i64(),
            e["model"].as_str()
        ])?;
        if let Some(first) = rows.next()? {
            let id: String = first.get(0)?;
            if rows.next()?.is_none() {
                ids.push(id);
                continue;
            }
        }
        ids.push(original.to_owned());
    }
    Ok(ids)
}

pub(super) fn persist(
    c: &Connection,
    names: &mut Aliases,
    path: &str,
    mtime_ns: i64,
    file: &FileResult,
    scanned_at: &str,
) -> Result<()> {
    let st = &file.state;
    let session = st.session_id.as_deref();
    if let Some(id) = session {
        metadata(
            c,
            id,
            st.parent_session_id.as_deref(),
            st.is_subagent,
            st.is_sidechat,
        )?;
        names.merge(c, path, id)?;
    }
    let mut quota = c.prepare_cached(INSERT_QUOTA)?;
    for q in &file.quota {
        quota.execute(params![
            q["observation_id"].as_str(),
            session,
            q["timestamp_utc"].as_str(),
            q["limit_id"].as_str(),
            q["limit_name"].as_str(),
            q["slot"].as_str(),
            q["used_percent"].as_f64(),
            q["window_minutes"].as_f64(),
            q["resets_at"].as_str(),
            q["plan_type"].as_str(),
            q["source_kind"].as_str(),
            path,
            q["ordinal"].as_i64()
        ])?;
    }
    let fresh = names.fresh && session.is_none_or(|s| names.seen.insert(s.to_owned()));
    if session.is_none() && !file.events.is_empty() {
        names.fresh = false;
    }
    let ids = identities(c, path, session, &file.events, fresh)?;
    let mut event = c.prepare_cached(INSERT_EVENT)?;
    let mut reactivate = c.prepare_cached(
        "UPDATE usage_event_exclusions SET active=0 WHERE event_id=?
         AND (? != 'token_count_fallback' OR reason != 'superseded_fallback')",
    )?;
    let mut pending =
        c.prepare_cached("INSERT OR IGNORE INTO tier_classification_pending(event_id) VALUES (?)")?;
    for (e, id) in file.events.iter().zip(&ids) {
        let kind = e["source_kind"].as_str();
        event.execute(params![
            id,
            path,
            session,
            e["ordinal"].as_i64(),
            st.is_subagent,
            st.is_sidechat,
            kind,
            e["timestamp_utc"].as_str(),
            e["local_date"].as_str(),
            e["model"].as_str(),
            e["turn_id"].as_str(),
            e["response_id"].as_str(),
            e["estimated_work_seconds"].as_f64(),
            e["input_tokens"].as_i64(),
            e["cached_input_tokens"].as_i64(),
            e["cache_write_input_tokens"].as_i64(),
            e["output_tokens"].as_i64(),
            e["reasoning_output_tokens"].as_i64(),
            e["total_tokens"].as_i64(),
            e["session_service_tier"].as_str(),
            e["project_key"].as_str(),
            e["project_path"].as_str(),
            e["workspace_root"].as_str(),
            e["working_directory"].as_str()
        ])?;
        if !fresh {
            reactivate.execute(params![id, kind])?;
        }
        pending.execute([id])?;
    }
    if !file.superseded.is_empty() {
        let accepted: HashSet<String> = ids.into_iter().collect();
        let mut supersede = c.prepare_cached(
            "INSERT INTO usage_event_exclusions(event_id,reason,active,detected_at)
             VALUES (?,'superseded_fallback',1,?) ON CONFLICT(event_id) DO UPDATE SET
             reason=excluded.reason,active=1,detected_at=excluded.detected_at",
        )?;
        for id in identities(c, path, session, &file.superseded, fresh)? {
            if !accepted.contains(&id) {
                supersede.execute(params![id, scanned_at])?;
            }
        }
    }
    // The parser has already removed copied rows from a new session.
    // Only a reimport can discover stale history below the cutoff.
    if let (false, Some(id), Some(cutoff)) = (fresh, session, st.cutoff()) {
        c.prepare_cached(
            "INSERT INTO usage_event_exclusions(event_id,reason,active,detected_at)
            SELECT event_id,'copied_subagent_history',1,? FROM usage_events WHERE ordinal<?
            AND (session_id=? OR (session_id IS NULL AND source_file=?))
            ON CONFLICT(event_id) DO UPDATE SET reason=excluded.reason,active=1,
            detected_at=excluded.detected_at",
        )?
        .execute(params![scanned_at, cutoff, id, path])?;
    }
    let count = if file.incremental {
        c.prepare_cached("SELECT COUNT(*) FROM usage_events WHERE source_file=?")?
            .query_row([path], |r| r.get::<_, i64>(0))?
    } else {
        file.events.len() as i64
    };
    c.prepare_cached("INSERT INTO file_state(source_file,session_id,mtime_ns,size_bytes,
            event_count,parse_errors,scanned_at,parser_mode,parser_state_json,append_safe)
        VALUES (?,?,?,?,?,?,?,?,?,?) ON CONFLICT(source_file) DO UPDATE SET
            session_id=excluded.session_id,mtime_ns=excluded.mtime_ns,size_bytes=excluded.size_bytes,
            event_count=excluded.event_count,parse_errors=excluded.parse_errors,
            scanned_at=excluded.scanned_at,parser_mode=excluded.parser_mode,
            parser_state_json=excluded.parser_state_json,append_safe=excluded.append_safe")?
        .execute(params![path,session,mtime_ns,file.size,count,file.cumulative_errors,scanned_at,
            file.mode,serde_json::to_string(st)?,file.append_safe])?;
    names.add(path.to_owned());
    Ok(())
}
