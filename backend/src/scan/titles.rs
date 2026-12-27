//! Import only explicitly recorded titles and thread relationships.
use super::{parser, read_only, stamp, storage};
use crate::db::{metadata, set_metadata};
use anyhow::Result;
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Titles {
    titles: HashMap<String, String>,
    relationships: Vec<(String, Option<String>, bool, bool)>,
}

fn title(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.chars().take(500).collect())
}

impl Titles {
    fn index(&mut self, path: &Path) -> Result<()> {
        let f = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        for line in BufReader::new(f).lines() {
            let Ok(row) = serde_json::from_str::<Value>(&line?) else {
                continue;
            };
            let id = row["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| row["thread_id"].as_str());
            let name = row["thread_name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| row["title"].as_str());
            if let (Some(id), Some(name)) = (id, name.and_then(title)) {
                self.titles.insert(id.to_owned(), name);
            }
        }
        Ok(())
    }

    fn state(&mut self, path: &Path) -> Result<()> {
        let c = read_only(path)?;
        let columns = c
            .prepare("PRAGMA table_info(threads)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        let fields = ["source", "parent_thread_id", "attached_thread_parent_id"];
        let relationship = fields.iter().any(|name| columns.contains(*name));
        let cols = fields.map(|name| if columns.contains(name) { name } else { "NULL" });
        let mut stmt = c.prepare(&format!("SELECT id,title,{} FROM threads", cols.join(",")))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let Ok(id) = row.get::<_, String>(0) else {
                continue;
            };
            if let Some(name) = row.get::<_, String>(1).ok().as_deref().and_then(title) {
                self.titles.entry(id.clone()).or_insert(name);
            }
            if !relationship || id.trim().is_empty() {
                continue;
            }
            let p = json!({"id":id,"source":row.get::<_,String>(2).ok(),
                "parent_thread_id":row.get::<_,String>(3).ok(),
                "attached_thread_parent_id":row.get::<_,String>(4).ok()});
            let (parent, sub, side) = parser::relationship(&p);
            self.relationships.push((id, parent, sub, side));
        }
        Ok(())
    }
}

fn sources(home: &Path) -> Result<(Vec<PathBuf>, String)> {
    let mut files = Vec::new();
    for entry in fs::read_dir(home)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|v| v.to_str()) else {
            continue;
        };
        let normalized = if cfg!(windows) {
            name.to_ascii_lowercase()
        } else {
            name.to_owned()
        };
        if normalized.starts_with("state_") && normalized.ends_with(".sqlite") {
            files.push(path);
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    let mut hash = Sha256::new();
    let paths =
        std::iter::once(home.join("session_index.jsonl")).chain(files.iter().flat_map(|p| {
            [
                p.clone(),
                p.with_extension("sqlite-wal"),
                p.with_extension("sqlite-journal"),
            ]
        }));
    for path in paths {
        hash.update(path.to_string_lossy().as_bytes());
        match path.metadata() {
            Ok(m) => hash.update(format!("{:?}", stamp(&m)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => hash.update(b"missing"),
            Err(e) => return Err(e.into()),
        }
    }
    Ok((files, hex::encode(hash.finalize())))
}

pub(super) fn scan(c: &mut Connection, home: &Path, skip_unchanged: bool) -> Result<bool> {
    const KEY: &str = "rust_title_sources_v1";
    let (files, before) = sources(home).unwrap_or_default();
    if skip_unchanged && !before.is_empty() && metadata(c, KEY)?.as_deref() == Some(&before) {
        return Ok(false);
    }
    let mut data = Titles::default();
    let mut readable = data.index(&home.join("session_index.jsonl")).is_ok();
    for path in &files {
        readable &= data.state(path).is_ok();
    }
    let stable =
        readable && !before.is_empty() && sources(home).is_ok_and(|(_, after)| before == after);
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut changed = false;
    {
        let mut insert = tx.prepare(
            "INSERT INTO session_titles(session_id,title) VALUES (?,?)
            ON CONFLICT(session_id) DO UPDATE SET title=excluded.title
            WHERE session_titles.title IS NOT excluded.title",
        )?;
        for (id, name) in data.titles {
            changed |= insert.execute(params![id, name])? > 0;
        }
    }
    for (id, parent, sub, side) in data.relationships {
        changed |= storage::metadata(&tx, &id, parent.as_deref(), sub, side)?;
    }
    set_metadata(&tx, KEY, if stable { &before } else { "" })?;
    tx.commit()?;
    Ok(changed)
}
