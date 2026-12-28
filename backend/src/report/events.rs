//! Stream range queries and evaluate a request once for all report groupings.
use super::{
    credits::credit_model,
    model_base,
    store::{self, Catalog},
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params_from_iter, Connection, OptionalExtension};
use rust_decimal::Decimal as D;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Bucket {
    pub calls: i64,
    timed_calls: i64,
    timed_output_tokens: i64,
    pub estimated_work_seconds: f64,
    pub input_tokens: i64,
    uncached_input_tokens: i64,
    pub cached_input_tokens: i64,
    cache_write_input_tokens: i64,
    pub output_tokens: i64,
    reasoning_output_tokens: i64,
    pub total_tokens: i64,
    long_context_calls: i64,
    standard_calls: i64,
    fast_calls: i64,
    unknown_tier_calls: i64,
    fast_tokens: i64,
    pub priced_calls: i64,
    unpriced_tokens: i64,
    pub api_usd_known: D,
    standard_api_usd_known: D,
    pub fast_surcharge_usd: D,
    pub unknown_fast_price_calls: i64,
    pub fast_standard_fallback_calls: i64,
    fast_standard_fallback_usd: D,
    credits_known: D,
    standard_credits_known: D,
    credit_priced_calls: i64,
    inferred_price_calls: i64,
}

fn percent(part: i64, total: i64) -> f64 {
    if total == 0 {
        return 0.;
    }
    // Rust formatting, like Python round(), uses ties to even.
    format!("{:.2}", part as f64 / total as f64 * 100.)
        .parse()
        .unwrap_or_default()
}

impl Bucket {
    /// For an individual call or a tier-specific hourly subtotal.
    pub(super) fn is_fast(&self) -> bool {
        self.fast_calls > 0
    }

    pub fn merge(&mut self, other: &Self) {
        macro_rules! add { ($($key:ident),+)=>{$(self.$key+=other.$key;)+} }
        add!(
            calls,
            timed_calls,
            timed_output_tokens,
            estimated_work_seconds,
            input_tokens,
            uncached_input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning_output_tokens,
            total_tokens,
            long_context_calls,
            standard_calls,
            fast_calls,
            unknown_tier_calls,
            fast_tokens,
            priced_calls,
            unpriced_tokens,
            api_usd_known,
            standard_api_usd_known,
            fast_surcharge_usd,
            unknown_fast_price_calls,
            fast_standard_fallback_calls,
            fast_standard_fallback_usd,
            credits_known,
            standard_credits_known,
            credit_priced_calls,
            inferred_price_calls
        );
    }
    pub fn public(&self, key: &str) -> Value {
        let mut out = serde_json::to_value(self).expect("finite bucket");
        out["key"] = json!(key);
        for field in [
            "api_usd_known",
            "standard_api_usd_known",
            "fast_surcharge_usd",
            "fast_standard_fallback_usd",
            "credits_known",
            "standard_credits_known",
        ] {
            if let Some(n) = out[field].as_str() {
                out[field] = json!(n.parse::<f64>().unwrap_or_default());
            }
        }
        if self.estimated_work_seconds > 0. {
            out["output_tokens_per_second"] =
                json!(self.timed_output_tokens as f64 / self.estimated_work_seconds);
        } else {
            out["output_tokens_per_second"] = Value::Null;
        }
        let confirmed = self.priced_calls - self.fast_standard_fallback_calls;
        out["timing_coverage_percent"] = json!(percent(self.timed_calls, self.calls));
        out["unknown_price_calls"] = json!(self.calls - confirmed);
        out["unknown_credit_calls"] = json!(self.calls - self.credit_priced_calls);
        out["price_coverage_percent"] = json!(percent(confirmed, self.calls));
        out["tier_coverage_percent"] =
            json!(percent(self.calls - self.unknown_tier_calls, self.calls));
        out
    }
}

pub(super) struct Event {
    pub id: String,
    pub session: String,
    pub is_subagent: bool,
    pub is_sidechat: bool,
    pub stamp: String,
    pub instant: DateTime<Utc>,
    pub day: String,
    pub model: Option<String>,
    pub project: String,
    pub path: Option<String>,
    pub tier: String,
    pub snapshot: Value,
    pub charges: Bucket,
    pub pinned: bool,
    pub credit_basis: Option<(String, f64)>,
}
impl Event {
    pub fn project_name(&self) -> &str {
        project_name(self.path.as_deref())
    }
}
pub(super) fn project_name(path: Option<&str>) -> &str {
    path.filter(|s| !s.is_empty())
        .map(|s| {
            s.trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(s)
        })
        .unwrap_or("未知项目")
}

fn decimal(value: &Value) -> Option<D> {
    match value {
        Value::Number(n) => n.to_string().parse().ok(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn dec(v: f64) -> D {
    v.to_string().parse().unwrap_or_default()
}

#[derive(Clone)]
struct UnitPrice {
    threshold: i64,
    standard: [Option<D>; 4],
    long: [Option<D>; 4],
    fallback: bool,
    subscription: Option<D>,
    backfill: bool,
    snapshot: Value,
}
impl UnitPrice {
    fn build(
        payload: &Value,
        key: &str,
        entry: &Value,
        manual: bool,
        subscription: Option<D>,
        backfill: bool,
        snapshot: Value,
    ) -> Self {
        let context = &payload["context"];
        let threshold = entry["context_threshold"]
            .as_i64()
            .or_else(|| context["long_context_threshold"].as_i64())
            .unwrap_or(272000);
        let mut standard = [None; 4];
        let mut long = [None; 4];
        let basis = decimal(&payload["basis_tokens"])
            .filter(|d| !d.is_zero())
            .unwrap_or(D::from(1_000_000));
        for (i, name) in ["input", "cached_input", "cache_write", "output"]
            .iter()
            .enumerate()
        {
            let cost = decimal(&entry["api_usd"][*name]);
            standard[i] = cost.map(|n| n / basis);
            long[i] = if entry["api_usd_long_context"].is_object() {
                decimal(&entry["api_usd_long_context"][*name])
                    .or(cost)
                    .map(|n| n / basis)
            } else {
                let m = decimal(&context[format!("long_{name}_multiplier")]).unwrap_or(D::ONE);
                cost.map(|n| n * m / basis)
            };
        }
        Self {
            threshold,
            standard,
            long,
            // A free review costs zero even if no subscription Fast rate is available.
            subscription: if key == store::AUTO_REVIEW
                && !manual
                && entry["manual_price_override"] != true
            {
                Some(D::ONE)
            } else {
                subscription
            },
            backfill,
            snapshot,
            fallback: !manual
                && entry["manual_price_override"] != true
                && store::openai(payload, key),
        }
    }

    fn evaluate(
        &self,
        b: &mut Bucket,
        model: &str,
        tier: &str,
        stamp: &str,
        cat: &Catalog,
        fallback: bool,
    ) -> Option<(String, f64)> {
        let (i, c, w, o) = (
            b.input_tokens,
            b.cached_input_tokens,
            b.cache_write_input_tokens,
            b.output_tokens,
        );
        b.calls = 1;
        b.uncached_input_tokens = (i - c - w).max(0);
        b.total_tokens = i + o;
        b.inferred_price_calls |= self.backfill as i64;
        let fast = tier == "priority";
        if fast {
            b.fast_calls = 1;
            b.fast_tokens = b.total_tokens;
        } else if tier == "standard" {
            b.standard_calls = 1;
        } else {
            b.unknown_tier_calls = 1;
        }
        let rates = if i > self.threshold {
            b.long_context_calls = 1;
            self.long
        } else {
            self.standard
        };
        let complete = rates[0].is_some()
            && rates[3].is_some()
            && (w == 0 || rates[2].is_some())
            && (c == 0 || rates[1].is_some());
        if complete {
            b.standard_api_usd_known = [b.uncached_input_tokens, c, w, o]
                .into_iter()
                .zip(rates)
                .map(|(count, price)| D::from(count) * price.unwrap_or_default())
                .sum();
        }
        let multiplier = if fast {
            self.subscription
        } else {
            Some(D::ONE)
        };
        if let (true, Some(mult)) = (complete, multiplier) {
            b.priced_calls = 1;
            b.api_usd_known = b.standard_api_usd_known * mult;
            b.fast_surcharge_usd = b.api_usd_known - b.standard_api_usd_known;
        } else {
            b.unpriced_tokens = b.total_tokens;
            b.unknown_fast_price_calls = fast as i64;
            if fallback && complete && self.fallback {
                b.priced_calls = 1;
                b.fast_standard_fallback_calls = 1;
                b.fast_standard_fallback_usd = b.standard_api_usd_known;
                b.api_usd_known = b.standard_api_usd_known;
            }
        }
        let m = credit_model(model);
        let [a, read, out] = cat.rates.rate(&m, stamp)?;
        let mult = cat.rates.multiplier(&m, tier)?;
        b.standard_credits_known = (D::from((i - c).max(0)) * dec(a)
            + D::from(c.min(i)) * dec(read)
            + D::from(o) * dec(out))
            / D::from(1_000_000);
        b.credits_known = b.standard_credits_known * dec(mult);
        b.credit_priced_calls = 1;
        // Preserve the Python credit_basis float arithmetic independently
        // from the exact decimal totals on the dashboard.
        let basis = ((i - c).max(0) as f64 * a + c.min(i) as f64 * read + o as f64 * out) * mult
            / 1_000_000.;
        Some((m, basis))
    }
}

struct Revision {
    id: i64,
    time: String,
    payload: Value,
}

fn revision(c: &Connection, id: i64) -> Result<Revision> {
    let (time, raw) = c
        .prepare_cached("SELECT observed_at,payload_json FROM price_revisions WHERE id=?")?
        .query_row([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
    let mut payload: Value = serde_json::from_str(&raw)?;
    // Supply the missing default in memory only. Keep the original revision,
    // including any explicit price that was pinned to this event.
    if let Some(models) = payload["models"].as_object_mut() {
        models
            .entry(store::AUTO_REVIEW)
            .or_insert_with(|| store::BUNDLED["models"][store::AUTO_REVIEW].clone());
    }
    store::repair_fast(&mut payload);
    Ok(Revision { id, time, payload })
}

#[derive(Default)]
struct Book {
    // Usually thousands of revisions, each with a complete catalog. Keep the
    // last payload and cache only the rates for model/revision pairs used.
    last: Option<Revision>,
    first: HashMap<String, Option<Revision>>,
    rates: HashMap<i64, HashMap<String, UnitPrice>>,
}

impl Book {
    fn lookup(
        &mut self,
        c: &Connection,
        cat: &Catalog,
        raw: &str,
        revision_id: Option<i64>,
        historic: bool,
        detail: bool,
    ) -> Result<&UnitPrice> {
        let id = if historic || detail {
            revision_id.unwrap_or_default()
        } else {
            0
        };
        let map = self.rates.entry(id).or_default();
        if !map.contains_key(raw) {
            let current = store::normalize(&cat.effective, raw);
            let speed = |name: &str| decimal(&cat.speed["models"][name]["fast"]["included_usage"]);
            let subscription = speed(&current).or_else(|| speed(model_base(&current)));
            let mut selected = &cat.effective;
            let mut key = current.clone();
            let mut snapshot = Value::Null;
            let mut backfill = false;
            if id != 0 {
                if self.last.as_ref().is_none_or(|r| r.id != id) {
                    self.last = Some(revision(c, id)?);
                }
                let pinned = self.last.as_ref().unwrap();
                let mut saved = pinned;
                let mut saved_key = store::normalize(&pinned.payload, raw);
                if historic
                    && pinned.payload["models"].get(&saved_key).is_none()
                    && store::openai(&cat.effective, &current)
                    && store::valid_name(&current)
                {
                    if !self.first.contains_key(&current) {
                        let path = format!("$.models.\"{current}\"");
                        let rev=c.prepare_cached("SELECT id FROM price_revisions
                            WHERE json_extract(payload_json,?) IS NOT NULL AND json_extract(payload_json,?) IS NOT NULL
                            ORDER BY id LIMIT 1")?.query_row([format!("{path}.api_usd.input"),format!("{path}.api_usd.output")],
                                |r|r.get::<_,i64>(0)).optional()?;
                        self.first
                            .insert(current.clone(), rev.map(|i| revision(c, i)).transpose()?);
                    }
                    if let Some(known) = &self.first[&current] {
                        saved = known;
                        saved_key = current;
                        backfill = true;
                    }
                }
                if detail {
                    let source = if store::overridden(&saved.payload, &saved_key) {
                        "override"
                    } else {
                        saved.payload["snapshot_source"]
                            .as_str()
                            .unwrap_or("unknown")
                    };
                    snapshot = json!({"revision_id":id,"observed_at":saved.time,"price_date":saved.payload["as_of"],"source":source});
                    if backfill {
                        snapshot["backfilled_revision_id"] = json!(saved.id);
                    }
                }
                if historic {
                    selected = &saved.payload;
                    key = saved_key;
                }
            }
            let mut price = UnitPrice::build(
                selected,
                &key,
                &selected["models"][&key],
                store::overridden(selected, &key),
                subscription,
                backfill,
                snapshot,
            );
            // A first-known model supplies its own rates, but retains the
            // original snapshot's context policy and accounting unit.
            if backfill {
                let pinned = &self.last.as_ref().unwrap().payload;
                let mut context_price = UnitPrice::build(
                    pinned,
                    &key,
                    &selected["models"][&key],
                    store::overridden(selected, &key),
                    subscription,
                    true,
                    price.snapshot,
                );
                context_price.fallback = price.fallback;
                price = context_price;
            }
            map.insert(raw.to_owned(), price);
        }
        Ok(&map[raw])
    }
}

#[derive(Default)]
pub(super) struct Filter<'a> {
    pub start: Option<&'a str>,
    pub end: Option<&'a str>,
    pub lower: Option<&'a str>,
    pub upper: Option<&'a str>,
    pub project: Option<&'a str>,
    pub sessions: Option<&'a [String]>,
    pub quota: bool,
}
impl<'a> Filter<'a> {
    pub fn range(range: &'a crate::range::Range) -> Self {
        Self {
            start: range.start.as_deref(),
            end: range.end.as_deref(),
            lower: range.start_at.as_deref(),
            upper: range.end_before.as_deref(),
            ..Self::default()
        }
    }
}

pub(super) fn visit(
    c: &Connection,
    cat: &Catalog,
    mode: &str,
    filter: Filter<'_>,
    mut handle: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    let mut query=String::from("SELECT e.event_id,e.session_id,e.is_subagent,e.is_sidechat,
        CASE WHEN e.session_id IS NULL OR e.session_id='' THEN e.source_file END,
        e.timestamp_utc,e.local_date,e.model,e.pricing_model,e.service_tier,e.input_tokens,
        e.cached_input_tokens,e.cache_write_input_tokens,e.output_tokens,e.reasoning_output_tokens,
        e.estimated_work_seconds,e.project_key,e.project_path,s.revision_id,s.captured_at,s.inferred
        FROM usage_events e LEFT JOIN event_price_snapshots s ON s.event_id=e.event_id
        WHERE NOT EXISTS (SELECT 1 FROM usage_event_exclusions x WHERE x.event_id=e.event_id AND x.active=1)");
    let mut args = Vec::<String>::new();
    for (field, bound) in [
        ("e.local_date>=?", filter.start),
        ("e.local_date<=?", filter.end),
        ("e.timestamp_utc>=?", filter.lower),
        ("e.timestamp_utc<?", filter.upper),
    ] {
        if let Some(s) = bound {
            query.push_str(" AND ");
            query.push_str(field);
            args.push(s.to_owned());
        }
    }
    if let Some(key) = filter.project {
        if key == "unknown" {
            query.push_str(" AND (e.project_key IS NULL OR e.project_key='')");
        } else {
            query.push_str(" AND e.project_key=?");
            args.push(key.to_owned());
        }
    }
    if let Some(ids) = filter.sessions {
        query.push_str(" AND (e.session_id IN (SELECT value FROM json_each(?))");
        args.push(serde_json::to_string(ids)?);
        let paths = ids
            .iter()
            .filter_map(|s| s.strip_prefix("file:"))
            .collect::<Vec<_>>();
        if !paths.is_empty() {
            query.push_str(" OR ((e.session_id IS NULL OR e.session_id='') AND COALESCE(NULLIF(e.source_file,''),e.event_id)
                IN (SELECT value FROM json_each(?)))");
            args.push(serde_json::to_string(&paths)?);
        }
        query.push(')');
    }
    query.push_str(" ORDER BY e.timestamp_utc,e.rowid");
    let mut stmt = c.prepare_cached(&query)?;
    let mut rows = stmt.query(params_from_iter(args))?;
    let mut book = Book::default();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let session = row
            .get::<_, Option<String>>(1)?
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                format!(
                    "file:{}",
                    row.get::<_, Option<String>>(4)
                        .ok()
                        .flatten()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| id.clone())
                )
            });
        let stamp: String = row.get(5)?;
        let instant = DateTime::parse_from_rfc3339(&stamp)
            .context("Invalid timestamp_utc")?
            .with_timezone(&Utc);
        let model: Option<String> = row.get(7)?;
        let pricing_model: Option<String> = row.get(8)?;
        let raw = pricing_model
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(model.as_deref())
            .unwrap_or_default();
        let mut tier = row.get::<_, String>(9)?.trim().to_lowercase();
        tier = match tier.as_str() {
            "priority" | "standard" => tier,
            "fast" => "priority".into(),
            _ => "unknown".into(),
        };
        let mut charges = Bucket {
            input_tokens: row.get(10)?,
            cached_input_tokens: row.get(11)?,
            cache_write_input_tokens: row.get(12)?,
            output_tokens: row.get(13)?,
            reasoning_output_tokens: row.get(14)?,
            inferred_price_calls: row.get::<_, Option<i64>>(20)?.unwrap_or_default(),
            ..Bucket::default()
        };
        if let Some(t) = row
            .get::<_, Option<f64>>(15)?
            .filter(|t| t.is_finite() && *t > 0.)
        {
            charges.estimated_work_seconds = t;
            charges.timed_calls = 1;
            charges.timed_output_tokens = charges.output_tokens;
        }
        let revision_id = row.get(18)?;
        let price = book.lookup(
            c,
            cat,
            raw,
            revision_id,
            mode == "snapshot",
            filter.sessions.is_some(),
        )?;
        let credit_basis = price.evaluate(&mut charges, raw, &tier, &stamp, cat, !filter.quota);
        let mut snapshot = price.snapshot.clone();
        if !snapshot.is_null() {
            snapshot["inferred"] = json!(charges.inferred_price_calls != 0);
            snapshot["captured_at"] = json!(row.get::<_, Option<String>>(19)?);
        }
        let nonblank = |v: Option<String>| v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let model = model
            .filter(|m| !m.trim().is_empty())
            .or_else(|| nonblank(pricing_model));
        handle(Event {
            id,
            session,
            is_subagent: row.get(2)?,
            is_sidechat: row.get(3)?,
            stamp,
            instant,
            day: row.get(6)?,
            model,
            project: nonblank(row.get(16)?).unwrap_or_else(|| "unknown".into()),
            path: nonblank(row.get(17)?),
            tier,
            snapshot,
            charges,
            pinned: revision_id.is_some(),
            credit_basis,
        })?;
    }
    Ok(())
}

#[derive(Default, Clone)]
pub(super) struct QuotaAggregate {
    pub total: Bucket,
    models: HashMap<String, f64>,
}
impl QuotaAggregate {
    pub fn add(&mut self, event: Event) {
        if let Some((model, amount)) = event.credit_basis {
            *self.models.entry(model).or_default() += amount;
        }
        self.total.merge(&event.charges);
    }
    pub fn result(self) -> (Value, Value) {
        let basis = json!({"models":self.models,"unpriced_calls":self.total.calls-self.total.credit_priced_calls,"calls":self.total.calls});
        (self.total.public("total"), basis)
    }
}
