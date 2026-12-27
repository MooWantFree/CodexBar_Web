use super::parser::{integer, parse_stamp};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

fn text(v: &Value) -> &str {
    v.as_str().map(str::trim).unwrap_or_default()
}

thread_local! {
    static PROJECTS: RefCell<HashMap<(String,Vec<String>),Value>>=RefCell::new(HashMap::new());
}
fn normalize(p: &str) -> String {
    let p = if let Some(end) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        PathBuf::from(
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .unwrap_or_default(),
        )
        .join(end)
    } else {
        PathBuf::from(p)
    };
    let abs = std::path::absolute(&p).unwrap_or(p);
    let mut clean = PathBuf::new();
    for component in abs.components() {
        match component {
            std::path::Component::ParentDir => {
                clean.pop();
            }
            std::path::Component::CurDir => (),
            _ => clean.push(component),
        }
    }
    clean.to_string_lossy().into_owned()
}
fn clean(p: &Path) -> String {
    super::resolved(p).to_string_lossy().into_owned()
}
fn path_key(p: &str) -> String {
    if cfg!(windows) {
        p.to_lowercase().replace('\\', "/")
    } else {
        p.to_owned()
    }
}

fn git_root(p: &str) -> Option<String> {
    // Do not initiate remote filesystem accesses from arbitrary log contents.
    if p.starts_with(r"\\") && !p.starts_with(r"\\?\") {
        return None;
    }
    let p = Path::new(p);
    if !p.exists() {
        return None;
    }
    let p = if p.is_file() { p.parent()? } else { p };
    for d in p.ancestors() {
        let marker = d.join(".git");
        if marker.is_dir() {
            return Some(clean(d));
        }
        if !marker.is_file() {
            continue;
        }
        let Some(target) = std::fs::read_to_string(marker).ok().and_then(|v| {
            v.trim()
                .strip_prefix("gitdir:")
                .map(|s| s.trim().to_owned())
        }) else {
            return Some(clean(d));
        };
        let git = d.join(target);
        if let Ok(common) = std::fs::read_to_string(git.join("commondir")) {
            let common = git.join(common.trim());
            let common = super::resolved(&common);
            if common.ends_with(".git") {
                return common.parent().map(clean);
            }
        }
        for a in git.ancestors() {
            if a.ends_with("worktrees") {
                if let Some(parent) = a.parent().filter(|dir| dir.ends_with(".git")) {
                    return parent.parent().map(clean);
                }
            }
        }
        return Some(clean(d));
    }
    None
}
pub(super) fn project(payload: &Value) -> Value {
    let roots: Vec<String> = payload["workspace_roots"]
        .as_array()
        .into_iter()
        .flatten()
        .map(text)
        .filter(|s| !s.is_empty())
        .map(normalize)
        .collect();
    let cwd = text(&payload["cwd"]);
    let cwd = if !cwd.is_empty() {
        normalize(cwd)
    } else if let Some(r) = roots.first() {
        r.to_string()
    } else {
        return Value::Null;
    };
    PROJECTS.with(|cache|{
        let mut cache=cache.borrow_mut();
        let key=(cwd.clone(),roots);
        if let Some(v)=cache.get(&key) {return v.clone()}
        let lower=path_key(&cwd);
        let root=key.1.iter().filter(|r|Path::new(&lower).starts_with(path_key(r)))
                .max_by_key(|r|r.len()).or_else(||key.1.first()).unwrap_or(&cwd);
        let path=git_root(root).unwrap_or_else(||root.clone());
        let result=json!({"key":path_key(&path),"path":path,"working_directory":cwd,"workspace_root":root});
        cache.insert(key,result.clone());
        result
    })
}

pub(super) fn iso(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(
        if t.timestamp_subsec_micros() == 0 {
            SecondsFormat::Secs
        } else {
            SecondsFormat::Micros
        },
        false,
    )
}
pub(super) fn quota(out: &mut Vec<Value>, row: &Value, source_file: &str, line: u64) {
    let p = &row["payload"];
    if row["type"] != "event_msg" || p["type"] != "token_count" {
        return;
    }
    let Some(l) = p.get("rate_limits").filter(|v| v.is_object()) else {
        return;
    };
    let Some(t) = row["timestamp"].as_str().and_then(parse_stamp) else {
        return;
    };
    let id = text(&l["limit_id"]);
    let id = if id.is_empty() { "unknown" } else { id };
    let name = text(&l["limit_name"]);
    let plan = text(&l["plan_type"]);
    let ord = integer(&row["ordinal"]).unwrap_or(line as i64);
    for slot in ["primary", "secondary"] {
        let w = &l[slot];
        let (Some(used), Some(mins), Some(reset)) = (
            w["used_percent"].as_f64(),
            w["window_minutes"].as_f64(),
            w["resets_at"].as_f64(),
        ) else {
            continue;
        };
        if !(0.0..=100.0).contains(&used) || mins <= 0.0 || !(0.0..253402300800.0).contains(&reset)
        {
            continue;
        }
        let Some(reset) =
            DateTime::<Utc>::from_timestamp_micros((reset * 1e6).round_ties_even() as i64)
        else {
            continue;
        };
        out.push(json!({"timestamp_utc":iso(t),"limit_id":id,"limit_name":(!name.is_empty()).then_some(name),"slot":slot,"used_percent":used,"window_minutes":mins,"resets_at":iso(reset),"plan_type":(!plan.is_empty()).then_some(plan),"source_kind":"session_log","source_file":source_file,"ordinal":ord}));
    }
}
// IDs must be byte-for-byte compatible with Python's json.dumps(...,
// separators=(",", ":"), ensure_ascii=True) across a database migration.
fn json_number(value: f64) -> String {
    let printed = format!("{value:?}");
    if let Some((mantissa, exp)) = printed.split_once('e') {
        if let Ok(exp) = exp.parse::<i32>() {
            return format!("{mantissa}e{exp:+03}");
        }
    }
    printed
}

fn quota_id(session_id: &str, r: &Value) -> String {
    let identity = format!(
        "[{},{},{},{},{},{},{},{}]",
        json!(session_id),
        r["timestamp_utc"],
        r["limit_id"],
        r["slot"],
        json_number(r["used_percent"].as_f64().unwrap_or_default()),
        json_number(r["window_minutes"].as_f64().unwrap_or_default()),
        r["resets_at"],
        r["plan_type"]
    );
    let mut escaped = String::with_capacity(identity.len());
    for c in identity.encode_utf16() {
        if c > 126 {
            write!(&mut escaped, "\\u{c:04x}").unwrap();
        } else {
            escaped.push(c as u8 as char);
        }
    }
    hex::encode(Sha256::digest(escaped.as_bytes()))
}

pub(super) fn finalize_quota(
    records: Vec<Value>,
    session_id: &str,
    cutoff: Option<i64>,
) -> Vec<Value> {
    let mut out = Vec::with_capacity(records.len());
    if session_id.trim().is_empty() {
        return out;
    }
    let mut seen = HashMap::new();
    for mut r in records {
        if cutoff.is_some_and(|n| r["ordinal"].as_i64().unwrap_or_default() < n) {
            continue;
        }
        let id = quota_id(session_id, &r);
        r["session_id"] = Value::String(session_id.to_string());
        r["observation_id"] = Value::String(id.clone());
        if let Some(&i) = seen.get(&id) {
            out[i] = r;
        } else {
            seen.insert(id, out.len());
            out.push(r);
        }
    }
    out
}

pub(super) fn timing(turns: &mut Value, row: &Value, turn_id: &str) -> Value {
    if turn_id.is_empty() {
        return Value::Null;
    }
    let Some(map) = turns.as_object_mut() else {
        return Value::Null;
    };
    let p = &row["payload"];
    let kind = text(&row["type"]);
    let event = text(&p["type"]);
    let timestamp = row["timestamp"].as_str().unwrap_or_default();
    let Ok(t) = DateTime::parse_from_rfc3339(timestamp) else {
        if parse_stamp(timestamp).is_none() {
            map.shift_remove(turn_id);
        }
        return Value::Null;
    };
    let now = t.timestamp_micros() as f64 / 1e6;
    if kind == "event_msg" {
        if event == "task_started" {
            map.entry(turn_id)
                .or_insert_with(|| json!({"boundary":now,"pending":[],"seen":{}}));
            return Value::Null;
        }
        if matches!(event, "task_complete" | "turn_aborted") {
            map.remove(turn_id);
            return Value::Null;
        }
    }
    let Some(s) = map.get_mut(turn_id) else {
        return Value::Null;
    };
    if kind == "response_item" {
        let call = &p["call_id"];
        let pending = s["pending"].as_array_mut().unwrap();
        if matches!(event, "function_call" | "custom_tool_call") {
            if text(call).is_empty() {
                s["boundary"] = Value::Null
            } else if !pending.contains(call) {
                pending.push(call.clone())
            }
        } else if matches!(event, "function_call_output" | "custom_tool_call_output")
            && !text(call).is_empty()
        {
            if let Some(i) = pending.iter().position(|v| v == call) {
                pending.remove(i);
                s["boundary"] = if pending.is_empty() {
                    json!(now)
                } else {
                    Value::Null
                };
            } else {
                s["boundary"] = Value::Null
            }
        }
    } else if kind == "compacted" {
        s["boundary"] = Value::Null
    } else if kind == "token_usage_record" {
        let id = text(&p["response_id"]);
        if id.is_empty() {
            s["boundary"] = Value::Null;
            return Value::Null;
        }
        if let Some(v) = s["seen"].get(id) {
            return v.clone();
        }
        let duration = json!(s["boundary"].as_f64().map(|b| now - b).filter(|v| *v > 0.0));
        s["boundary"] = if s["pending"].as_array().unwrap().is_empty() {
            json!(now)
        } else {
            Value::Null
        };
        let seen = s["seen"].as_object_mut().unwrap();
        seen.insert(id.to_owned(), duration.clone());
        if seen.len() > 32 {
            let key = seen.keys().next().unwrap().to_owned();
            seen.shift_remove(&key);
        }
        return duration;
    }
    Value::Null
}
