//! Effective catalog, immutable per-event snapshots, and manual prices.
use super::{cached, model_base, now, remote, CreditRates, CATALOG_KEY, CREDIT_KEY, SPEED_KEY};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use rust_decimal::{prelude::ToPrimitive, Decimal};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::sync::LazyLock;

pub(super) const AUTO_REVIEW: &str = "codex-auto-review";

pub(super) static BUNDLED: LazyLock<Value> = LazyLock::new(|| {
    let mut catalog: Value = serde_json::from_str(include_str!(
        "../../../src/codex_token_report/data/pricing.json"
    ))
    .expect("valid bundled price catalog");
    // Local USD accounting policy. This does not imply a published credit rate.
    catalog["models"][AUTO_REVIEW] = json!({
        "display_name": AUTO_REVIEW,
        "api_usd": {"input":0, "cached_input":0, "cache_write":0, "output":0},
        "api_fast_multiplier": fast(AUTO_REVIEW),
        "price_source": "bundled"
    });
    catalog
});

const FAST_VERSION: i64 = 4;
pub(super) fn fast(model: &str) -> Value {
    match model {
        AUTO_REVIEW => json!(1.0),
        "gpt-5.5" => json!(2.5),
        "gpt-5.4" | "gpt-5.4-mini" | "gpt-5.6-sol" | "gpt-5.6-terra" | "gpt-5.6-luna"
        | "gpt-6-astra" | "gpt-6-sol" | "gpt-6-luna" | "gpt-6.1-sol" => json!(2.0),
        _ => Value::Null,
    }
}

pub(super) fn valid_name(model: &str) -> bool {
    model.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && model
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

pub(super) fn normalize(payload: &Value, name: &str) -> String {
    let raw = name.trim().to_lowercase();
    let raw = raw.strip_prefix("openai/").unwrap_or(&raw);
    let name = payload["aliases"][raw].as_str().unwrap_or(raw);
    let base = model_base(name);
    if payload["models"].get(name).is_none() && payload["models"].get(base).is_some() {
        base.to_owned()
    } else {
        name.to_owned()
    }
}
pub(super) fn openai(payload: &Value, model: &str) -> bool {
    if model.contains('/') || payload["models"].get(model).is_none() {
        return false;
    }
    let bytes = model.as_bytes();
    payload["models"][model]["price_source"] == "models_dev"
        || model.starts_with("gpt-")
        || model.starts_with("chatgpt-")
        || (bytes.first() == Some(&b'o')
            && matches!(bytes.get(1), Some(b'1'..=b'9'))
            && matches!(bytes.get(2), None | Some(b'-')))
}

pub(super) fn overridden(payload: &Value, model: &str) -> bool {
    payload["snapshot_overrides"]
        .as_array()
        .is_some_and(|a| a.iter().any(|m| m == model))
}
pub(super) fn repair_fast(payload: &mut Value) {
    let version = payload["fast_pricing_version"].as_i64().unwrap_or_default();
    if payload["snapshot_source"].is_null() || version >= FAST_VERSION {
        return;
    }
    let overrides = payload["snapshot_overrides"].clone();
    if let Some(models) = payload["models"].as_object_mut() {
        for (model, entry) in models {
            if overrides
                .as_array()
                .is_some_and(|a| a.iter().any(|m| m == model.as_str()))
            {
                continue;
            }
            if version == 0 || (entry["api_fast_multiplier"].is_null() && !fast(model).is_null()) {
                entry["api_fast_multiplier"] = fast(model);
            }
        }
    }
}

pub(super) fn discovered(c: &Connection) -> Result<BTreeSet<String>> {
    let mut query = c.prepare_cached(
        "
        WITH RECURSIVE candidate(model) AS (
            SELECT MIN(COALESCE(pricing_model, model))
            FROM usage_events WHERE COALESCE(pricing_model, model) > ''
            UNION ALL
            SELECT (SELECT MIN(COALESCE(pricing_model, model)) FROM usage_events
                    WHERE COALESCE(pricing_model, model) > candidate.model)
            FROM candidate WHERE model IS NOT NULL
        )
        SELECT model FROM candidate WHERE model IS NOT NULL AND EXISTS (
            SELECT 1 FROM reportable_usage_events AS event
            WHERE COALESCE(event.pricing_model,event.model)=candidate.model
        )",
    )?;
    let rows = query.query_map([], |r| r.get::<_, String>(0))?;
    let mut seen = BTreeSet::new();
    for name in rows {
        let name = name?;
        if !name.trim().is_empty() {
            seen.insert(normalize(&BUNDLED, &name));
        }
    }
    Ok(seen)
}

pub(super) use crate::db::set_metadata as put;

pub(super) fn apply(base: &mut Value, model: &str, mut parsed: Value, fetched: &Value) {
    for key in ["cached_input", "cache_write"] {
        if parsed["api_usd"][key].is_null() {
            parsed["api_usd"][key] = BUNDLED["models"][model]["api_usd"][key].clone();
        }
    }
    let entry = &mut base["models"][model];
    if !entry.is_object() {
        *entry = json!({"codex_credits": null,"credit_fast_multiplier":null});
    }
    entry
        .as_object_mut()
        .unwrap()
        .extend(parsed.as_object().unwrap().clone());
    entry["api_fast_multiplier"] = fast(model);
    entry["source_url"] = json!(remote::MODELS_URL);
    entry["price_source"] = json!("models_dev");
    entry["fetched_at"] = fetched.clone();
}

pub(super) struct Catalog {
    pub base: Value,
    pub effective: Value,
    pub status: Value,
    pub overrides: Map<String, Value>,
    pub speed: Value,
    pub credits: Value,
    pub rates: CreditRates,
    pub seen: BTreeSet<String>,
    pub version: PriceVersion,
}

/// Cache keys use raw metadata so importing a Python database does not
/// invalidate old hourly summaries due to JSON formatting differences.
#[derive(PartialEq)]
pub(super) struct PriceVersion {
    pub revision: Option<i64>,
    pub speed: Option<String>,
    pub credits: Option<String>,
}
impl PriceVersion {
    pub fn read(c: &Connection) -> Result<Self> {
        Ok(Self {
            revision: c.query_row("SELECT MAX(id) FROM price_revisions", [], |r| r.get(0))?,
            speed: crate::db::metadata(c, SPEED_KEY)?,
            credits: crate::db::metadata(c, CREDIT_KEY)?,
        })
    }
}

impl Catalog {
    pub(super) fn load(c: &Connection) -> Result<Self> {
        let (raw, status) = c.query_row(
            "SELECT payload_json,source,fetched_at,refresh_attempted_at,refresh_error
            FROM pricing_catalog WHERE singleton=1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    json!({
                        "source":r.get::<_,String>(1)?,
                        "fetched_at":r.get::<_,Option<String>>(2)?,
                        "refresh_attempted_at":r.get::<_,Option<String>>(3)?,
                        "refresh_error":r.get::<_,Option<String>>(4)?
                    }),
                ))
            },
        )?;
        let saved: Value = serde_json::from_str(&raw)?;
        let mut base = BUNDLED.clone();
        if let Some(rows) = saved["models"].as_object() {
            for (id, entry) in rows {
                if id != AUTO_REVIEW && entry["price_source"] == "models_dev" {
                    base["models"][id] = entry.clone();
                    base["as_of"] = saved["as_of"].clone();
                }
            }
        }
        let seen = discovered(c)?;
        let cache = cached(c, CATALOG_KEY)?;
        if let Some(stamp) = cache["fetched_at"].as_str() {
            let mut names = seen.clone();
            names.extend(
                base["models"]
                    .as_object()
                    .context("missing models")?
                    .keys()
                    .cloned(),
            );
            for model in names {
                if model == AUTO_REVIEW {
                    continue;
                }
                if let Ok(parsed) = remote::parse_model(&model, &cache["catalog"]) {
                    apply(&mut base, &model, parsed, &cache["fetched_at"]);
                }
            }
            base["as_of"] = json!(stamp.get(..10).unwrap_or(stamp));
        }
        for (model, entry) in base["models"].as_object_mut().unwrap() {
            entry["api_fast_multiplier"] = fast(model);
        }
        let mut effective = base.clone();
        effective["fast_pricing_version"] = json!(FAST_VERSION);
        let mut overrides = Map::new();
        let mut query = c.prepare_cached(
            "SELECT model,input_usd,cached_input_usd,cache_write_usd,
            output_usd,api_fast_multiplier,updated_at FROM pricing_overrides ORDER BY model",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let model: String = row.get(0)?;
            let mut values = json!({"input":row.get::<_,String>(1)?,"cached_input":row.get::<_,String>(2)?,
                "cache_write":row.get::<_,Option<String>>(3)?,"output":row.get::<_,String>(4)?,
                "api_fast_multiplier":row.get::<_,String>(5)?,"updated_at":row.get::<_,String>(6)?});
            if values["api_fast_multiplier"] == "unknown" {
                values["api_fast_multiplier"] = Value::Null;
            }
            let entry = &mut effective["models"][&model];
            if entry.is_null() {
                *entry =
                    json!({"display_name":model,"codex_credits":null,"credit_fast_multiplier":1.0});
            }
            for field in [
                "input",
                "cached_input",
                "cache_write",
                "output",
                "api_fast_multiplier",
            ] {
                let number = values[field].as_str().map(str::parse::<f64>).transpose()?;
                if field == "api_fast_multiplier" {
                    entry[field] = json!(number);
                } else {
                    entry["api_usd"][field] = json!(number);
                }
            }
            entry
                .as_object_mut()
                .context("invalid model entry")?
                .remove("api_usd_long_context");
            entry["manual_price_override"] = json!(true);
            overrides.insert(model, values);
        }
        let version = PriceVersion::read(c)?;
        let speed = serde_json::from_str(version.speed.as_deref().unwrap_or("null"))?;
        let credits = serde_json::from_str(version.credits.as_deref().unwrap_or("null"))?;
        let rates = CreditRates::from_cache(&credits, &speed);
        Ok(Self {
            base,
            effective,
            status,
            overrides,
            speed,
            credits,
            rates,
            seen,
            version,
        })
    }

    pub(super) fn display(&self, model: Option<&str>) -> String {
        let Some(name) = model.filter(|m| !m.is_empty()) else {
            return "未知模型".to_owned();
        };
        let key = normalize(&self.effective, name);
        self.effective["models"][key]["display_name"]
            .as_str()
            .unwrap_or(name)
            .to_owned()
    }

    pub(super) fn public(&self) -> Value {
        let mut meta = json!({});
        for key in [
            "as_of",
            "currency",
            "basis_tokens",
            "service_tiers",
            "sources",
            "context",
            "models",
        ] {
            meta[key] = self.effective[key].clone();
        }
        meta
    }

    pub(super) fn state(&self) -> Value {
        let rates = |entry: &Value| {
            if !entry["api_usd"].is_object() {
                return Value::Null;
            }
            let api = &entry["api_usd"];
            json!({"input":api["input"],"cached_input":api["cached_input"],"cache_write":api["cache_write"],
                "output":api["output"],"api_fast_multiplier":entry["api_fast_multiplier"]})
        };
        let mut names = self.seen.clone();
        names.extend(
            self.effective["models"]
                .as_object()
                .unwrap()
                .keys()
                .cloned(),
        );
        let mut items = Vec::new();
        for model in names {
            let base = &self.base["models"][&model];
            let effective = &self.effective["models"][&model];
            let mut manual = self.overrides.get(&model).cloned().unwrap_or_default();
            let updated = manual.as_object_mut().and_then(|m| m.remove("updated_at"));
            let url = base["source_url"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
                    const ESCAPE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
                        .remove(b'-')
                        .remove(b'.')
                        .remove(b'_')
                        .remove(b'~');
                    format!(
                        "https://developers.openai.com/api/docs/models/{}",
                        utf8_percent_encode(&model, ESCAPE)
                    )
                });
            items.push(json!({"model":model,"display_name":effective["display_name"].as_str().unwrap_or(&model),
                "official":rates(base),"effective":rates(effective),"override":manual,"override_updated_at":updated,
                "source":base.get("price_source").unwrap_or(&self.status["source"]),"source_url":url,
                "fetched_at":base["fetched_at"]}));
        }
        let mut state = self.status.clone();
        for k in ["as_of", "currency", "basis_tokens"] {
            state[k] = self.base[k].clone();
        }
        state["models"] = Value::Array(items);
        state["speed_multipliers"] = self.speed.clone();
        state["credit_rates"] = self.credits.clone();
        state
    }
}

pub fn init(c: &mut Connection) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO pricing_catalog(singleton,payload_json,source,fetched_at)
        VALUES (1,?,'bundled',?)",
        params![BUNDLED.to_string(), BUNDLED["as_of"].as_str()],
    )?;
    prepare(c, false)?;
    Ok(())
}

/// Match revisions by observation time, taking the greatest qualifying ID
/// even if the wall clock moved backwards. Build a small ordered lookup once
/// per import rather than walking every full price payload for each old event.
pub fn capture_snapshots(c: &Connection, pending_only: bool) -> Result<()> {
    if pending_only
        && c.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM price_snapshot_pending)",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(());
    }
    let tx = if c.is_autocommit() {
        Some(Transaction::new_unchecked(
            c,
            TransactionBehavior::Immediate,
        )?)
    } else {
        None
    };
    let first = c
        .query_row(
            "SELECT id,julianday(observed_at) FROM price_revisions ORDER BY id LIMIT 1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<f64>>(1)?)),
        )
        .optional()?;
    if let Some((first_id, first_jd)) = first {
        let source = if pending_only {
            "price_snapshot_pending p CROSS JOIN usage_events e ON e.event_id=p.event_id"
        } else {
            "usage_events e"
        };
        // A live append generally postdates the last successful refresh.
        // In that case a pair of endpoint seeks is enough, even for a catalog
        // with thousands of large historic JSON payloads.
        let (last_id, last_jd): (i64, Option<f64>) = c.query_row(
            "SELECT id,julianday(observed_at) FROM price_revisions ORDER BY id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let recent = first_id == last_id
            || (pending_only
                && c.query_row(
                    "SELECT NOT EXISTS (SELECT 1 FROM price_snapshot_pending p
             CROSS JOIN usage_events e ON e.event_id=p.event_id
             WHERE (julianday(e.timestamp_utc)>=?1) IS NOT TRUE)",
                    [last_jd],
                    |r| r.get::<_, bool>(0),
                )?);
        let lookup = if recent {
            "?1"
        } else {
            c.execute_batch("CREATE TEMP TABLE IF NOT EXISTS report_price_lookup(
                jd REAL PRIMARY KEY, revision INTEGER NOT NULL) WITHOUT ROWID;
                DELETE FROM temp.report_price_lookup;
                INSERT INTO temp.report_price_lookup
                SELECT julianday(observed_at),MAX(MAX(id)) OVER(ORDER BY julianday(observed_at))
                FROM price_revisions WHERE julianday(observed_at) IS NOT NULL GROUP BY julianday(observed_at);")?;
            "COALESCE((SELECT revision FROM temp.report_price_lookup
                WHERE jd<=julianday(e.timestamp_utc) ORDER BY jd DESC LIMIT 1),?1)"
        };
        c.execute(&format!("INSERT OR IGNORE INTO event_price_snapshots(event_id,revision_id,captured_at,inferred)
            SELECT e.event_id,{lookup},?2,
                CASE WHEN julianday(e.timestamp_utc)<?3 THEN 1 ELSE 0 END
            FROM {source} LEFT JOIN event_price_snapshots s ON s.event_id=e.event_id
            WHERE s.event_id IS NULL"),params![if recent {last_id}else{first_id},now(),first_jd])?;
        c.execute("DELETE FROM price_snapshot_pending", [])?;
    }
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(())
}

pub(super) fn prepare(c: &Connection, pending: bool) -> Result<Catalog> {
    // Reports with no pending work only need a WAL read snapshot. If we
    // discover work, restart under the write lock so no concurrent rate
    // refresh can attach stale prices to a newly inserted revision.
    let mut tx = if c.is_autocommit() {
        Some(Transaction::new_unchecked(
            c,
            if pending {
                TransactionBehavior::Deferred
            } else {
                TransactionBehavior::Immediate
            },
        )?)
    } else {
        None
    };
    let mut catalog = Catalog::load(c)?;
    let mut payload = catalog.effective.clone();
    payload["snapshot_source"] = catalog.status["source"].clone();
    payload["snapshot_overrides"] = json!(catalog.overrides.keys().collect::<Vec<_>>());
    let previous = c
        .query_row(
            "SELECT payload_json FROM price_revisions ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    // Python and Rust format whitespace, key order and escaping differently.
    let changed = previous
        .as_deref()
        .and_then(|v| serde_json::from_str::<Value>(v).ok())
        .as_ref()
        != Some(&payload);
    if pending {
        if let Some(tx) = tx.take() {
            let work: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM price_snapshot_pending)",
                [],
                |r| r.get(0),
            )?;
            tx.commit()?;
            if !changed && !work {
                return Ok(catalog);
            }
            let write = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
            let current = prepare(&write, true)?;
            write.commit()?;
            return Ok(current);
        }
    }
    if changed {
        c.execute(
            "INSERT INTO price_revisions(observed_at,payload_json) VALUES(?,?)",
            params![now(), payload.to_string()],
        )?;
        catalog.version.revision = Some(c.last_insert_rowid());
    }
    capture_snapshots(c, pending)?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(catalog)
}

fn decimal_text(value: &Value) -> Result<String> {
    let text = match value {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        _ => bail!("400:请求参数无效"),
    };
    let d = text
        .parse::<Decimal>()
        .or_else(|_| Decimal::from_scientific(&text))
        .map_err(|_| anyhow::anyhow!("400:请求参数无效"))?;
    ensure!(
        d >= Decimal::ZERO && d.to_f64().is_some(),
        "400:请求参数无效"
    );
    Ok(d.normalize().to_string())
}

pub(super) fn change(c: &mut Connection, method: &str, model: &str, body: &Value) -> Result<Value> {
    let model = model.trim().to_lowercase();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    prepare(&tx, false)?;
    let result = match method {
        "DELETE" => {
            let n = tx.execute("DELETE FROM pricing_overrides WHERE model=?", [&model])?;
            json!({"model":model,"deleted":n!=0})
        }
        "PUT" => {
            ensure!(
                valid_name(&model),
                "400:模型 ID 只能包含小写字母、数字、点、下划线和连字符"
            );
            ensure!(body.get("cache_write").is_some(), "400:请求参数无效");
            let cw = (!body["cache_write"].is_null())
                .then(|| decimal_text(&body["cache_write"]))
                .transpose()?;
            let fast = if body["api_fast_multiplier"].is_null() {
                "unknown".to_owned()
            } else {
                decimal_text(&body["api_fast_multiplier"])?
            };
            tx.execute("INSERT INTO pricing_overrides(model,input_usd,cached_input_usd,cache_write_usd,
                output_usd,api_fast_multiplier,updated_at) VALUES(?,?,?,?,?,?,?) ON CONFLICT(model) DO UPDATE SET
                input_usd=excluded.input_usd,cached_input_usd=excluded.cached_input_usd,
                cache_write_usd=excluded.cache_write_usd,output_usd=excluded.output_usd,
                api_fast_multiplier=excluded.api_fast_multiplier,updated_at=excluded.updated_at",
                params![model,decimal_text(&body["input"])?,decimal_text(&body["cached_input"])?,cw,
                decimal_text(&body["output"])?,fast,now()])?;
            json!({"model":model,"updated":true})
        }
        _ => bail!("405:请求方法不受支持"),
    };
    prepare(&tx, false)?;
    tx.commit()?;
    Ok(result)
}
