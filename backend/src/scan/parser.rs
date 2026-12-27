//! Streaming JSONL parser with backward-compatible Python v9 checkpoints.
use super::{extras, storage::Checkpoint};
use anyhow::Result;
use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use chrono_tz::Tz;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

// Deserialize only the fields read by the scanner. IgnoredAny walks text,
// tool output and images in place without building their JSON object trees.
struct Projection<const PAYLOAD: bool>(Value);
struct Fields<const PAYLOAD: bool>;

impl<'de, const PAYLOAD: bool> Visitor<'de> for Fields<PAYLOAD> {
    type Value = Projection<PAYLOAD>;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Self::Value, A::Error> {
        let mut out = Map::new();
        while let Some(key) = fields.next_key::<&'de str>()? {
            let keep = if PAYLOAD {
                matches!(
                    key,
                    "type"
                        | "turn_id"
                        | "response_id"
                        | "call_id"
                        | "usage"
                        | "info"
                        | "rate_limits"
                        | "thread_settings"
                        | "model"
                        | "cwd"
                        | "workspace_roots"
                        | "id"
                        | "session_id"
                        | "source"
                        | "parent_thread_id"
                        | "attached_thread_parent_id"
                        | "attached_thread"
                        | "forked_from_id"
                        | "history_base"
                        | "forked_from_ordinal_exclusive"
                        | "subagent_history_start_ordinal"
                )
            } else {
                matches!(key, "type" | "timestamp" | "ordinal")
            };
            if keep {
                out.insert(key.to_owned(), fields.next_value()?);
            } else if !PAYLOAD && key == "payload" {
                out.insert(key.to_owned(), fields.next_value::<Projection<true>>()?.0);
            } else {
                fields.next_value::<IgnoredAny>()?;
            }
        }
        Ok(Projection(Value::Object(out)))
    }
}

impl<'de, const PAYLOAD: bool> Deserialize<'de> for Projection<PAYLOAD> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_map(Fields::<PAYLOAD>)
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct State {
    pub(super) session_id: Option<String>,
    pub(super) parent_session_id: Option<String>,
    pub(super) is_subagent: bool,
    pub(super) is_sidechat: bool,
    subagent_history_start_ordinal: Option<i64>,
    sidechat_history_start_ordinal: Option<i64>,
    current_model: Option<String>,
    current_turn_id: Option<String>,
    pending_tier_turn_id: Option<String>,
    current_service_tier: Option<String>,
    tier_by_turn: HashMap<String, Option<String>>,
    current_project: Value,
    model_by_turn: HashMap<String, String>,
    project_by_turn: HashMap<String, Value>,
    request_timing: Value,
    line_number: u64,
    prefix_anchor: String,
}

pub(super) fn integer(v: &Value) -> Option<i64> {
    match v {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

fn text(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn subagent(v: &Value) -> bool {
    match v {
        Value::Object(m) => m
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("subagent") || subagent(v)),
        Value::Array(a) => a.iter().any(subagent),
        Value::String(s) if s.trim_start().starts_with(['{', '[']) => {
            serde_json::from_str::<Value>(s).is_ok_and(|v| subagent(&v))
        }
        Value::String(s) => s.eq_ignore_ascii_case("subagent"),
        _ => false,
    }
}

impl State {
    pub(super) fn cutoff(&self) -> Option<i64> {
        self.sidechat_history_start_ordinal
            .or(self.subagent_history_start_ordinal)
    }

    fn accept_meta(&mut self, p: &Value) {
        if self.session_id.is_some() {
            return;
        }
        self.session_id = text(&p["id"])
            .or_else(|| text(&p["session_id"]))
            .map(str::to_owned);
        let id = self.session_id.as_deref().unwrap_or_default();
        let decoded = p["source"]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let source = decoded.as_ref().unwrap_or(&p["source"]);
        let attached = &p["attached_thread_parent_id"];
        let base = &p["history_base"];
        self.is_sidechat =
            p["attached_thread"] == true || attached.as_str().is_some_and(|s| !s.trim().is_empty());
        let parents = if self.is_sidechat {
            [
                attached,
                &p["forked_from_id"],
                &p["parent_thread_id"],
                &base["thread_id"],
            ]
        } else {
            [
                &source["subagent"]["thread_spawn"]["parent_thread_id"],
                &p["parent_thread_id"],
                &Value::Null,
                &Value::Null,
            ]
        };
        self.parent_session_id = parents
            .into_iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .find(|s| !s.is_empty() && !s.eq_ignore_ascii_case(id))
            .map(str::to_owned);
        self.is_subagent =
            !self.is_sidechat && (self.parent_session_id.is_some() || subagent(source));
        let raw = if self.is_sidechat {
            let fork = &p["forked_from_ordinal_exclusive"];
            if fork.is_null()
                && base.is_object()
                && base["thread_id"].as_str() == self.parent_session_id.as_deref()
            {
                &base["end_ordinal_exclusive"]
            } else {
                fork
            }
        } else {
            &p["subagent_history_start_ordinal"]
        };
        let cutoff = integer(raw).filter(|&n| n >= 0 && !raw.is_boolean());
        self.subagent_history_start_ordinal = if self.is_subagent { cutoff } else { None };
        self.sidechat_history_start_ordinal = if self.is_sidechat { cutoff } else { None };
    }

    fn context(&mut self, p: &Value, owns: bool) {
        let turn = text(&p["turn_id"]);
        if let Some(key) = turn.filter(|_| owns) {
            if self.current_turn_id.as_deref() != Some(key) {
                self.pending_tier_turn_id = Some(key.to_owned());
            }
            self.current_turn_id = Some(key.to_owned());
            self.tier_by_turn
                .entry(key.to_owned())
                .or_insert_with(|| self.current_service_tier.clone());
        }
        self.current_model = text(&p["model"]).map(str::to_owned);
        self.current_project = extras::project(p);
        if let Some(key) = turn {
            if let Some(model) = &self.current_model {
                self.model_by_turn.insert(key.to_owned(), model.clone());
            }
            if !self.current_project.is_null() {
                self.project_by_turn
                    .insert(key.to_owned(), self.current_project.clone());
            }
        }
    }

    fn event(&mut self, p: &Value, event: &str) {
        match event {
            "task_started" => {
                self.current_turn_id = text(&p["turn_id"]).map(str::to_owned);
                self.pending_tier_turn_id = self.current_turn_id.clone();
                if let Some(key) = &self.current_turn_id {
                    self.tier_by_turn
                        .insert(key.clone(), self.current_service_tier.clone());
                }
            }
            "thread_settings_applied" => {
                let tier = p["thread_settings"]["service_tier"]
                    .as_str()
                    .unwrap_or_default();
                self.current_service_tier = Some(super::tier(tier).unwrap_or("unknown").to_owned());
                if let Some(key) = &self.pending_tier_turn_id {
                    self.tier_by_turn
                        .insert(key.clone(), self.current_service_tier.clone());
                }
            }
            "task_complete" => self.pending_tier_turn_id = None,
            _ => (),
        }
    }
}

pub(super) fn relationship(payload: &Value) -> (Option<String>, bool, bool) {
    let mut state = State::default();
    state.accept_meta(payload);
    (
        state.parent_session_id,
        state.is_subagent,
        state.is_sidechat,
    )
}

pub(super) fn parse_stamp(s: &str) -> Option<DateTime<Utc>> {
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Utc));
    }
    if let Ok(d) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f"))
    {
        return Some(d.and_utc());
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()?
        .and_hms_opt(0, 0, 0)
        .map(|d| d.and_utc())
}

fn candidate(
    state: &mut State,
    row: &Value,
    usage: &Value,
    source_kind: &str,
    ordinal: i64,
    seconds: Value,
    tz: Tz,
) -> Option<Value> {
    let stamp = row["timestamp"].as_str()?;
    let utc = parse_stamp(stamp)?;
    let precision = if utc.timestamp_subsec_micros() == 0 {
        SecondsFormat::Secs
    } else {
        SecondsFormat::Micros
    };
    let payload = &row["payload"];
    let turn = text(&payload["turn_id"]).or(state.current_turn_id.as_deref());
    let tier = turn
        .and_then(|k| state.tier_by_turn.get(k))
        .unwrap_or(&state.current_service_tier)
        .as_deref();
    let model = turn
        .and_then(|k| state.model_by_turn.get(k))
        .or(state.current_model.as_ref());
    let project = turn
        .and_then(|k| state.project_by_turn.get(k))
        .unwrap_or(&state.current_project);
    if turn == state.pending_tier_turn_id.as_deref() {
        state.pending_tier_turn_id = None;
    }

    let tokens = |k: &str| integer(&usage[k]).unwrap_or(0).max(0);
    let input = tokens("input_tokens");
    let output = tokens("output_tokens");
    let cached = tokens("cached_input_tokens")
        .max(tokens("cache_read_input_tokens"))
        .min(input);
    let total = tokens("total_tokens");
    let tier_source = if matches!(tier, Some("standard" | "priority")) {
        Some("session_settings")
    } else {
        None
    };
    Some(json!({
        "source_kind": source_kind,
        "timestamp_utc": utc.to_rfc3339_opts(precision, false),
        "local_date": utc.with_timezone(&tz).date_naive().to_string(),
        "model": model,
        "turn_id": turn,
        "response_id": text(&payload["response_id"]),
        "ordinal": ordinal,
        "input_tokens": input,
        "cached_input_tokens": cached,
        "cache_write_input_tokens": tokens("cache_write_input_tokens"),
        "output_tokens": output,
        "reasoning_output_tokens": tokens("reasoning_output_tokens").min(output),
        "total_tokens": if total == 0 { input.saturating_add(output) } else { total },
        "session_service_tier": tier,
        "service_tier": tier.unwrap_or("unknown"),
        "tier_source": tier_source,
        "pricing_model": model,
        "project_key": project["key"],
        "project_path": project["path"],
        "workspace_root": project["workspace_root"],
        "working_directory": project["working_directory"],
        "_timestamp_value": stamp,
        "estimated_work_seconds": seconds,
    }))
}

fn finalize(candidates: Vec<Value>, file: &str, state: &State) -> (Vec<Value>, u64) {
    let mut events = Vec::with_capacity(candidates.len());
    let mut indices = HashMap::with_capacity(candidates.len());
    let mut skipped = 0;
    let root = state.session_id.as_deref().unwrap_or(file);
    for mut c in candidates {
        let ordinal = c["ordinal"].as_i64().unwrap();
        if state.cutoff().is_some_and(|cutoff| ordinal < cutoff) {
            skipped += 1;
            continue;
        }
        let stamp = c
            .as_object_mut()
            .unwrap()
            .remove("_timestamp_value")
            .unwrap();
        let mut hasher = Sha256::new();
        hasher.update(root.as_bytes());
        hasher.update(b"|");
        if let Some(response) = c["response_id"].as_str() {
            hasher.update(response.as_bytes());
        } else {
            let identity = format!(
                "{}:{}:{}",
                ordinal,
                stamp.as_str().unwrap(),
                c["source_kind"].as_str().unwrap()
            );
            hasher.update(identity.as_bytes());
        }
        let digest = hasher.finalize();
        let id = hex::encode(digest);
        c["event_id"] = Value::String(id);
        c["source_file"] = Value::String(file.to_owned());
        c["session_id"] = json!(state.session_id);
        c["is_subagent"] = Value::from(state.is_subagent as u8);
        c["is_sidechat"] = Value::from(state.is_sidechat as u8);
        // Same insertion order and last-write-wins semantics as Python dict.
        if let Some(&i) = indices.get(&digest) {
            events[i] = c;
        } else {
            indices.insert(digest, events.len());
            events.push(c);
        }
    }
    (events, skipped)
}

fn session_from_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let core = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    if !core.is_ascii() || core.len() != 56 {
        return None;
    }
    for (i, b) in core.bytes().enumerate() {
        let ok = match i {
            4 | 7 | 13 | 16 | 19 | 28 | 33 | 38 | 43 => b == b'-',
            10 => b == b't',
            0..=18 => b.is_ascii_digit(),
            _ => b.is_ascii_hexdigit(),
        };
        if !ok {
            return None;
        }
    }
    Some(core[20..].to_owned())
}

#[derive(Default)]
struct Parsed {
    state: State,
    records: Vec<Value>,
    fallbacks: Vec<Value>,
    quota: Vec<Value>,
    errors: u64,
}

impl Parsed {
    fn line(&mut self, raw: &[u8], file: &str, tz: Tz) {
        let st = &mut self.state;
        st.line_number += 1;
        if raw.iter().all(|b| b.is_ascii_whitespace()) {
            return;
        }
        let row = match serde_json::from_slice::<Projection<false>>(raw) {
            Ok(Projection(v)) => v,
            // Handle escaped keys, non-object rows, non-dict payloads, and
            // invalid UTF-8 with the same replacement policy as Python.
            Err(_) => match serde_json::from_str::<Value>(&String::from_utf8_lossy(raw)) {
                Ok(v) if v.is_object() => v,
                Ok(_) => return,
                Err(_) => {
                    self.errors += 1;
                    st.request_timing = json!({});
                    return;
                }
            },
        };
        let p = &row["payload"];
        if !p.is_object() && !p.is_null() {
            return;
        }
        let kind = row["type"].as_str().unwrap_or("");
        let action = p["type"].as_str().unwrap_or("");
        if kind == "session_meta" {
            st.accept_meta(p);
            return;
        }
        if kind == "event_msg" && action == "token_count" {
            extras::quota(&mut self.quota, &row, file, st.line_number);
        }
        let ordinal = integer(&row["ordinal"]).unwrap_or(st.line_number as i64);
        let owns = st.cutoff().is_none_or(|n| ordinal >= n);
        let turn = text(&p["turn_id"])
            .or(st.current_turn_id.as_deref())
            .unwrap_or("");
        let seconds = if owns && !turn.is_empty() {
            extras::timing(&mut st.request_timing, &row, turn)
        } else {
            Value::Null
        };
        let (usage, tag, dest) = match kind {
            "turn_context" => {
                st.context(p, owns);
                return;
            }
            "token_usage_record" => (&p["usage"], "token_usage_record", &mut self.records),
            "event_msg" if action == "token_count" => (
                &p["info"]["last_token_usage"],
                "token_count_fallback",
                &mut self.fallbacks,
            ),
            "event_msg" if owns => {
                st.event(p, action);
                return;
            }
            _ => return,
        };
        if usage["input_tokens"].is_null() {
            return;
        }
        if let Some(c) = candidate(st, &row, usage, tag, ordinal, seconds, tz) {
            dest.push(c);
        } else {
            self.errors += 1;
        }
    }
}

pub(super) struct FileResult {
    pub events: Vec<Value>,
    pub superseded: Vec<Value>,
    pub quota: Vec<Value>,
    pub state: State,
    pub mode: &'static str,
    pub append_safe: bool,
    pub size: u64,
    pub incremental: bool,
    pub skipped: u64,
    pub errors: u64,
    pub cumulative_errors: u64,
}

fn anchor(input: &mut BufReader<File>, end: u64) -> Result<String> {
    let mut tail = [0u8; 4096];
    let length = end.min(tail.len() as u64);
    input.seek(SeekFrom::Start(end - length))?;
    input.read_exact(&mut tail[..length as usize])?;
    Ok(hex::encode(Sha256::digest(&tail[..length as usize])))
}

fn restored(old: Option<&Checkpoint>) -> Option<State> {
    let mut s: State = serde_json::from_str(old?.state.as_deref()?).ok()?;
    if !s.request_timing.is_object() {
        s.request_timing = json!({});
    }
    if let Some(map) = s.request_timing.as_object_mut() {
        map.retain(|_, t| t["pending"].is_array() && t["seen"].is_object());
    }
    for tier in std::iter::once(&mut s.current_service_tier)
        .chain(s.tier_by_turn.values_mut())
        .flatten()
    {
        *tier = super::tier(tier).unwrap_or("unknown").to_owned();
    }
    Some(s)
}

/// A complete line boundary, an intact checkpoint and an unchanged 4 KiB
/// tail are all required for an append. Unknown data is always reparsed.
pub(super) fn parse(
    path: &Path,
    tz: Tz,
    expected_size: u64,
    old: Option<&Checkpoint>,
) -> Result<FileResult> {
    let source_file = path.to_string_lossy();
    let mut input = BufReader::with_capacity(128 * 1024, File::open(path)?);
    let mut retained = restored(old);
    let mut incremental = false;
    let mut offset = 0;
    let mut previous = "none";
    if let (Some(prev), Some(st)) = (old, retained.as_ref()) {
        if prev.safe
            && expected_size > prev.size
            && !st.prefix_anchor.is_empty()
            && anchor(&mut input, prev.size)? == st.prefix_anchor
        {
            offset = prev.size;
            previous = prev.mode.as_str();
            incremental = true;
        }
    }
    let mut line = Vec::new();
    loop {
        input.seek(SeekFrom::Start(offset))?;
        let mut parsed = Parsed::default();
        if incremental {
            parsed.state = retained.take().expect("validated checkpoint");
        } else {
            parsed.state.request_timing = json!({});
        }
        let had_identity = parsed.state.session_id.is_some();
        let mut size = offset;
        let mut append_safe = true;
        loop {
            line.clear();
            let n = input.read_until(b'\n', &mut line)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            append_safe = line.ends_with(b"\n");
            parsed.line(&line, &source_file, tz);
        }
        let mut st = parsed.state;
        if incremental
            && offset > 0
            && ((!had_identity && st.session_id.is_some())
                || (previous == "fallback" && !parsed.records.is_empty()))
        {
            // New metadata or an authoritative record can change earlier lines.
            incremental = false;
            offset = 0;
            previous = "none";
            retained = restored(old);
            continue;
        }
        st.prefix_anchor = anchor(&mut input, size)?;
        if st.session_id.is_none() {
            if let Some(prior) = retained {
                st.session_id = prior.session_id;
                st.parent_session_id = prior.parent_session_id;
                st.is_subagent = prior.is_subagent;
                st.is_sidechat = prior.is_sidechat;
                st.subagent_history_start_ordinal = prior.subagent_history_start_ordinal;
                st.sidechat_history_start_ordinal = prior.sidechat_history_start_ordinal;
            }
            if st.session_id.is_none() {
                st.session_id = session_from_name(path);
            }
        }
        let (mode, selected, superseded) = if previous == "records" || !parsed.records.is_empty() {
            (
                "records",
                parsed.records,
                finalize(parsed.fallbacks, &source_file, &st).0,
            )
        } else if previous == "fallback" || !parsed.fallbacks.is_empty() {
            ("fallback", parsed.fallbacks, Vec::new())
        } else {
            ("none", Vec::new(), Vec::new())
        };
        let (events, skipped) = finalize(selected, &source_file, &st);
        let quota = extras::finalize_quota(
            parsed.quota,
            st.session_id.as_deref().unwrap_or(""),
            st.cutoff(),
        );
        let carried = old.filter(|_| incremental).map_or(0, |o| o.errors);
        return Ok(FileResult {
            events,
            superseded,
            quota,
            state: st,
            mode,
            append_safe,
            size,
            incremental,
            skipped,
            errors: parsed.errors,
            cumulative_errors: carried.saturating_add(parsed.errors),
        });
    }
}
