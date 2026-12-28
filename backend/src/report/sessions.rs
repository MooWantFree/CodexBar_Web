//! Session ancestry, aggregate trees, and stable paginated request details.
use super::{
    events::{visit, Bucket, Event, Filter},
    store::Catalog,
    summary::Summary,
};
use crate::range::Range;
use anyhow::{ensure, Context, Result};
use chrono_tz::Tz;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashMap, HashSet},
};

#[derive(Default)]
struct Info {
    title: Option<String>,
    parent: Option<String>,
    sub: bool,
    side: bool,
}
#[derive(Default)]
struct Tree {
    entries: HashMap<String, Info>,
    children: HashMap<String, BTreeSet<String>>,
}
impl Tree {
    fn load(c: &Connection) -> Result<Self> {
        let mut tree = Tree::default();
        let mut titles = c.prepare_cached("SELECT session_id,title FROM session_titles")?;
        let mut rows = titles.query([])?;
        while let Some(row) = rows.next()? {
            tree.entries.entry(row.get(0)?).or_default().title =
                row.get::<_, Option<String>>(1)?.filter(|s| !s.is_empty());
        }
        let mut query = c.prepare_cached(
            "SELECT session_id,parent_session_id,is_subagent,is_sidechat FROM session_metadata",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let info = tree.entries.entry(id.clone()).or_default();
            info.parent = row
                .get::<_, Option<String>>(1)?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            info.sub = row.get(2)?;
            info.side = row.get(3)?;
            if let Some(p) = &info.parent {
                tree.children.entry(p.clone()).or_default().insert(id);
            }
        }
        Ok(tree)
    }
    fn subtree(&self, key: &str) -> Vec<String> {
        let mut stack = vec![key.to_owned()];
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if seen.insert(id.clone()) {
                if let Some(children) = self.children.get(&id) {
                    stack.extend(children.iter().cloned());
                }
            }
        }
        seen.into_iter().collect()
    }
    fn lineage(&self, key: &str) -> (String, Vec<String>, bool) {
        let mut cursor = key;
        let mut visited = HashSet::new();
        let mut path = Vec::new();
        while visited.insert(cursor) {
            path.push(cursor.to_owned());
            if let Some(parent) = self.entries.get(cursor).and_then(|i| i.parent.as_deref()) {
                cursor = parent;
            } else {
                path.reverse();
                return (cursor.to_owned(), path, false);
            }
        }
        (key.to_owned(), vec![key.to_owned()], true)
    }
}

#[derive(Default)]
struct Member {
    bucket: Bucket,
    models: BTreeSet<String>,
    projects: BTreeSet<String>,
    model_entries: HashMap<String, String>,
    project_entries: HashMap<String, (String, Option<String>)>,
    last: String,
    sub: bool,
    side: bool,
}
impl Member {
    fn add(&mut self, e: &Event, display: &str) {
        self.bucket.merge(&e.charges);
        self.models.insert(display.to_owned());
        self.projects.insert(e.project_name().to_owned());
        self.model_entries.insert(
            e.model.as_deref().unwrap_or("unknown").to_owned(),
            display.to_owned(),
        );
        self.project_entries.insert(
            e.project.clone(),
            (e.project_name().to_owned(), e.path.clone()),
        );
        if e.stamp > self.last {
            self.last.clone_from(&e.stamp);
        }
        self.sub |= e.is_subagent;
        self.side |= e.is_sidechat;
    }
    fn public(&self, key: &str, tree: &Tree, cycle: bool) -> Value {
        let mut out = self.bucket.public(key);
        let fallback = Info::default();
        let info = tree.entries.get(key).unwrap_or(&fallback);
        let title = info
            .title
            .clone()
            .unwrap_or_else(|| format!("会话 {}", key.chars().take(12).collect::<String>()));
        let side = self.side || info.side;
        let sub = !side && (self.sub || info.sub);
        let mut projects = self
            .project_entries
            .iter()
            .map(|(id, (name, path))| (name, id, path))
            .collect::<Vec<_>>();
        projects.sort();
        let mut models = self
            .model_entries
            .iter()
            .map(|(id, name)| (name, id))
            .collect::<Vec<_>>();
        models.sort();
        let projects = projects
            .into_iter()
            .map(|(name, id, path)| json!({"key":id,"display_name":name,"path":path}))
            .collect::<Vec<_>>();
        let models = models
            .into_iter()
            .map(|(name, id)| json!({"key":id,"display_name":name}))
            .collect::<Vec<_>>();
        out["title"] = json!(title);
        out["title_generated"] = json!(info.title.is_none());
        out["projects"] = json!(self.projects);
        out["models"] = json!(self.models);
        out["model_entries"] = Value::Array(models);
        out["project_entries"] = Value::Array(projects);
        out["last_activity"] = json!(self.last);
        out["parent_session_id"] = json!(info.parent);
        out["is_sidechat"] = json!(side);
        out["is_subagent"] = json!(sub);
        out["parent_unknown"] = json!(cycle || ((side || sub) && info.parent.is_none()));
        out["lineage_cycle"] = json!(cycle);
        out
    }
}

#[derive(Default)]
struct Group {
    total: Member,
    depths: HashMap<String, usize>,
    cycle: bool,
}
#[derive(Default)]
struct Groups {
    own: HashMap<String, Member>,
    roots: HashMap<String, String>,
    groups: HashMap<String, Group>,
}
impl Groups {
    fn add(&mut self, e: &Event, cat: &Catalog, tree: &Tree) {
        if !self.roots.contains_key(&e.session) {
            let (root, path, cycle) = tree.lineage(&e.session);
            self.roots.insert(e.session.clone(), root.clone());
            let group = self.groups.entry(root).or_default();
            group.cycle |= cycle;
            for (depth, id) in path.into_iter().enumerate() {
                group.depths.insert(id, depth);
            }
        }
        let model = cat.display(e.model.as_deref());
        self.own
            .entry(e.session.clone())
            .or_default()
            .add(e, &model);
        self.groups
            .get_mut(&self.roots[&e.session])
            .unwrap()
            .total
            .add(e, &model);
    }
    fn finish(self, tree: &Tree) -> Vec<Value> {
        let mut rows = Vec::new();
        let empty = Member::default();
        for (root, group) in self.groups {
            let mut stack = vec![root.clone()];
            let mut ordered = Vec::new();
            let mut members = Vec::new();
            while let Some(id) = stack.pop() {
                if let Some(children) = tree.children.get(&id) {
                    stack.extend(
                        children
                            .iter()
                            .rev()
                            .filter(|k| **k != root && group.depths.contains_key(*k))
                            .cloned(),
                    );
                }
                let mut row = self
                    .own
                    .get(&id)
                    .unwrap_or(&empty)
                    .public(&id, tree, group.cycle);
                row["scope"] = json!("self");
                row["depth"] = json!(group.depths[&id]);
                ordered.push(id);
                members.push(row);
            }
            let mut row = group.total.public(&root, tree, group.cycle);
            for k in ["is_sidechat", "is_subagent", "parent_unknown"] {
                row[k] = members[0][k].clone();
            }
            row["scope"] = json!("tree");
            row["session_ids"] = json!(ordered);
            row["has_children"] = json!(members.len() > 1);
            row["members"] = Value::Array(members);
            rows.push(row);
        }
        rows.sort_by(|a, b| {
            let key = |v: &Value| {
                (
                    v["priced_calls"] != 0,
                    v["api_usd_known"].as_f64().unwrap_or_default(),
                    v["total_tokens"].as_i64(),
                )
            };
            key(b)
                .partial_cmp(&key(a))
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    b["last_activity"]
                        .as_str()
                        .cmp(&a["last_activity"].as_str())
                })
                .then_with(|| b["key"].as_str().cmp(&a["key"].as_str()))
        });
        rows
    }
}

pub(super) fn list(c: &Connection, cat: &Catalog, range: &Range) -> Result<Value> {
    let tree = Tree::load(c)?;
    let mut groups = Groups::default();
    visit(c, cat, &range.price_mode, Filter::range(range), |e| {
        groups.add(&e, cat, &tree);
        Ok(())
    })?;
    let rows = groups.finish(&tree);
    let inferred: i64 = rows
        .iter()
        .filter_map(|s| s["inferred_price_calls"].as_i64())
        .sum();
    Ok(json!({"sessions":rows,"inferred_price_calls":inferred}))
}

fn request(e: &Event, cat: &Catalog) -> Value {
    let mut row = e.charges.public(&e.id);
    row["timestamp"] = json!(e.stamp);
    row["api_standard_fallback"] = json!(e.charges.fast_standard_fallback_calls > 0);
    row["api_cost_unknown"] = json!(row["unknown_price_calls"] != 0);
    row["model"] = json!(cat.display(e.model.as_deref()));
    row["model_id"] = json!(e.model.as_deref().unwrap_or("unknown"));
    row["service_tier"] = json!(e.tier);
    row["price_snapshot"] = e.snapshot.clone();
    row
}

fn compare(a: &Event, b: &Event, key: &str, descending: bool) -> Ordering {
    let missing = |e: &Event| match key {
        "api_usd_known" => e.charges.priced_calls == 0,
        "fast_surcharge_usd" => e.charges.unknown_fast_price_calls > 0,
        _ => false,
    };
    if missing(a) != missing(b) {
        return missing(a).cmp(&missing(b));
    }
    let tier = |e: &Event| match e.tier.as_str() {
        "priority" => "Fast",
        "standard" => "Standard",
        _ => "未知",
    };
    let source = |e: &Event| {
        if e.snapshot.is_null() {
            "无快照"
        } else if e.snapshot["inferred"] == true {
            "首次采集回填"
        } else {
            "当时已保存价格"
        }
    };
    let cmp = match key {
        "service_tier" => tier(a).cmp(tier(b)),
        "input_tokens" => a.charges.input_tokens.cmp(&b.charges.input_tokens),
        "cached_input_tokens" => a
            .charges
            .cached_input_tokens
            .cmp(&b.charges.cached_input_tokens),
        "output_tokens" => a.charges.output_tokens.cmp(&b.charges.output_tokens),
        "api_usd_known" => a.charges.api_usd_known.cmp(&b.charges.api_usd_known),
        "fast_surcharge_usd" => a
            .charges
            .fast_surcharge_usd
            .cmp(&b.charges.fast_surcharge_usd),
        "price_snapshot" => source(a).cmp(source(b)),
        _ => a.instant.cmp(&b.instant),
    };
    if descending {
        cmp.reverse()
    } else {
        cmp
    }
}

pub(super) fn detail(
    c: &Connection,
    cat: &Catalog,
    range: &Range,
    tz: Tz,
    query: &HashMap<String, String>,
) -> Result<Value> {
    let field = |name: &str| query.get(name).map(String::as_str);
    let id = field("session")
        .filter(|s| !s.is_empty())
        .context("400:请求参数无效")?;
    let offset = field("offset")
        .unwrap_or("0")
        .parse::<usize>()
        .context("400:请求参数无效")?;
    let limit = field("limit")
        .unwrap_or("50")
        .parse::<usize>()
        .context("400:请求参数无效")?;
    let key = field("sort_by").unwrap_or("timestamp");
    let scope = field("scope").unwrap_or("self");
    let direction = field("sort_direction").unwrap_or("descending");
    ensure!(
        (1..=200).contains(&limit)
            && matches!(scope, "self" | "tree")
            && matches!(direction, "ascending" | "descending")
            && matches!(
                key,
                "timestamp"
                    | "service_tier"
                    | "input_tokens"
                    | "cached_input_tokens"
                    | "output_tokens"
                    | "api_usd_known"
                    | "fast_surcharge_usd"
                    | "price_snapshot"
            ),
        "400:请求参数无效"
    );

    let tree = Tree::load(c)?;
    let ids = tree.subtree(id);
    let mut groups = Groups::default();
    let mut events = Vec::new();
    visit(
        c,
        cat,
        &range.price_mode,
        Filter {
            sessions: Some(&ids),
            ..Filter::range(range)
        },
        |e| {
            groups.add(&e, cat, &tree);
            events.push(e);
            Ok(())
        },
    )?;
    let rows = groups.finish(&tree);
    let selected = if scope == "tree" {
        rows.iter().find(|r| r["key"] == id)
    } else {
        rows.iter()
            .flat_map(|r| r["members"].as_array().unwrap())
            .find(|r| r["key"] == id)
    }
    .context("404:所选范围内没有该会话的调用")?;
    let included: HashSet<_> = if scope == "tree" {
        selected["session_ids"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect()
    } else {
        HashSet::from([id])
    };
    events.retain(|e| included.contains(e.session.as_str()));
    let mut summary = Summary::default();
    for event in &events {
        summary.add(event, tz, range);
    }
    let mut out = summary.public(cat);
    out["scope"] = json!(scope);
    out["session"] = selected.clone();
    out["request_count"] = json!(events.len());
    out["offset"] = json!(offset);
    events.reverse();
    events.sort_by(|a, b| compare(a, b, key, direction == "descending"));
    out["requests"] = Value::Array(
        events
            .iter()
            .skip(offset)
            .take(limit)
            .map(|e| request(e, cat))
            .collect(),
    );
    Ok(out)
}
