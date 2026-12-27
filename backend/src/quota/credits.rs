//! Calibrate observed meter movement using account-isolated, time-aligned usage.
use super::fit::{fit, Sample, POINTS};
use super::history::TOLERANCE;
use super::{iso, n, number, stamp, text};
use crate::report::CreditRates;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

type Amounts = BTreeMap<String, f64>;
type Scope = (String, String, u64);
type Hours = BTreeMap<String, i64>;

#[derive(Clone)]
struct Reading {
    time: f64,
    percent: f64,
    basis: Value,
    origin: Option<String>,
}

struct Cycle {
    scope: Scope,
    start: f64,
    reset: f64,
    readings: Vec<Reading>,
    baselines: Vec<Reading>,
}

#[derive(Default)]
struct Series {
    times: Vec<f64>,
    sums: Vec<f64>,
}

#[derive(Default)]
struct Usage {
    lo: f64,
    hi: f64,
    times: Vec<f64>,
    models: BTreeMap<Option<String>, Series>,
}

#[derive(PartialEq)]
struct Signature {
    account: String,
    rates: CreditRates,
    hours: Hours,
    observation: i64,
    archive: i64,
}

impl Signature {
    fn load(c: &Connection, account: &str) -> Result<Self> {
        let mut query = c.prepare("SELECT hour,version FROM quota_usage_hours")?;
        let hours = query
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Hours>>()?;
        let (observation, archive) = c.query_row(
            "SELECT
            (SELECT coalesce(max(id),0) FROM quota_value_observations),
            (SELECT coalesce(max(id),0) FROM quota_account_reads)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(Self {
            account: account.to_owned(),
            rates: CreditRates::load(c)?,
            hours,
            observation,
            archive,
        })
    }
}

impl Usage {
    fn update(
        &mut self,
        c: &Connection,
        first: f64,
        last: f64,
        sig: &Signature,
        prev: Option<&Signature>,
    ) -> Result<()> {
        let lower = first.floor();
        let hi = last.floor() + 1.;
        let mut lo = lower;
        // Keep the unaffected prefix. The empty marker represents a change in
        // exclusions which may apply to events anywhere in the index.
        if let Some(old) = prev.filter(|p| p.rates == sig.rates && self.lo == lower) {
            lo = hi.min(self.hi);
            let changed = sig.hours.iter().find(|(h, v)| old.hours.get(*h) != Some(v));
            if let Some((hour, _)) = changed {
                let boundary = stamp(&json!(format!("{hour}:00:00+00:00"))).unwrap_or(lower);
                lo = lo.min(boundary).max(lower);
            }
        }
        self.lo = lower;
        self.hi = hi;
        self.times.truncate(self.times.partition_point(|t| *t < lo));
        self.models.retain(|_, series| {
            let keep = series.times.partition_point(|t| *t < lo);
            series.times.truncate(keep);
            series.sums.truncate(keep + 1);
            keep != 0
        });
        if lo >= hi {
            return Ok(());
        }
        let mut q = c.prepare(
            "SELECT timestamp_utc,COALESCE(NULLIF(pricing_model,''),model),service_tier,
            input_tokens,cached_input_tokens,output_tokens FROM reportable_usage_events
            WHERE timestamp_utc>=? AND timestamp_utc<? ORDER BY timestamp_utc",
        )?;
        let mut rows = q.query(params![iso(lo), iso(hi)])?;
        while let Some(row) = rows.next()? {
            let raw = row.get::<_, String>(0)?;
            let Some(t) = stamp(&Value::String(raw.clone())) else {
                continue;
            };
            let name = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            let (model, charge) = sig.rates.charge(
                &name,
                &row.get::<_, String>(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                &raw,
            );
            self.times.push(t);
            let series = self.models.entry(model).or_insert_with(|| Series {
                times: Vec::new(),
                sums: vec![0.],
            });
            series.times.push(t);
            series
                .sums
                .push(series.sums.last().copied().unwrap_or(0.) + charge);
        }
        Ok(())
    }

    fn between(&self, left: &Reading, right: &Reading) -> (Amounts, i64, i64) {
        // Prefer actual event times when older calls are still present. Saved
        // cumulative bases let a partial cycle survive source deletion.
        if let Some(origin) = left
            .origin
            .as_ref()
            .filter(|s| Some(*s) == right.origin.as_ref())
        {
            if let (Some(a), Some(b), Some(start)) = (
                left.basis["models"].as_object(),
                right.basis["models"].as_object(),
                stamp(&json!(origin)),
            ) {
                let retained = self.times.partition_point(|t| *t < right.time) as i64
                    - self.times.partition_point(|t| *t < start) as i64;
                let bc = right.basis["calls"].as_i64().unwrap_or(0);
                let calls = bc - left.basis["calls"].as_i64().unwrap_or(0);
                let unknown = right.basis["unpriced_calls"].as_i64().unwrap_or(0)
                    - left.basis["unpriced_calls"].as_i64().unwrap_or(0);
                if retained < bc && (0..=calls).contains(&unknown) {
                    let mut result = Amounts::new();
                    for (name, v) in b {
                        result.insert(name.clone(), n(v));
                    }
                    for (name, v) in a {
                        *result.entry(name.clone()).or_default() -= n(v);
                    }
                    if result.values().all(|v| *v >= -1e-8) {
                        result.retain(|_, v| *v > 0.);
                        return (result, unknown, calls);
                    }
                }
            }
        }
        let mut result = Amounts::new();
        let mut unknown = 0;
        let mut calls = 0;
        for (model, series) in &self.models {
            let start = series.times.partition_point(|t| *t < left.time);
            let end = series.times.partition_point(|t| *t < right.time);
            if end <= start {
                continue;
            }
            calls += (end - start) as i64;
            if let Some(name) = model {
                result.insert(name.clone(), series.sums[end] - series.sums[start]);
            } else {
                unknown += (end - start) as i64;
            }
        }
        (result, unknown, calls)
    }

    fn samples(&self, segment: &[Reading]) -> Vec<Sample> {
        let mut anchors = vec![0];
        for (i, reading) in segment.iter().enumerate().skip(1) {
            if reading.percent - segment[*anchors.last().unwrap()].percent >= POINTS {
                anchors.push(i);
            }
        }
        if anchors.last() != Some(&(segment.len() - 1)) {
            if anchors.len() > 1 {
                anchors.pop();
            }
            anchors.push(segment.len() - 1);
        }
        anchors
            .windows(2)
            .filter_map(|p| {
                let a = &segment[p[0]];
                let b = &segment[p[1]];
                let points = b.percent - a.percent;
                let (credits, unknown, calls) = self.between(a, b);
                (points >= 2. && calls > unknown && credits.values().sum::<f64>() > 0.).then(|| {
                    Sample {
                        credits,
                        points,
                        end: b.time,
                        priced_fraction: (calls - unknown) as f64 / calls as f64,
                    }
                })
            })
            .collect()
    }
}

fn crosses(times: &[f64], start: f64, end: f64) -> bool {
    times.partition_point(|t| *t <= start) < times.partition_point(|t| *t < end)
}

#[derive(Default)]
pub(super) struct Credits {
    signature: Option<Signature>,
    cycles: BTreeMap<i64, Cycle>,
    fits: BTreeMap<Scope, Value>,
    usage: Usage,
    foreign: Vec<f64>,
    through: f64,
}

impl Credits {
    pub(super) fn prepare(&mut self, c: &Connection, account: &str, through: f64) -> Result<()> {
        let tx = c.unchecked_transaction()?;
        let sig = Signature::load(&tx, account)?;
        if self.signature.as_ref() == Some(&sig) && through <= self.through {
            return Ok(());
        }
        let mut next = Self {
            through,
            ..Default::default()
        };
        let previous = self
            .signature
            .take()
            .filter(|s| s.account == account && s.observation <= sig.observation);
        if previous.is_some() {
            next.cycles = std::mem::take(&mut self.cycles);
            next.usage = std::mem::take(&mut self.usage);
        }
        next.rebuild(&tx, &sig, previous.as_ref())?;
        tx.commit()?;
        next.signature = Some(sig);
        *self = next;
        Ok(())
    }

    fn rebuild(&mut self, c: &Connection, sig: &Signature, prev: Option<&Signature>) -> Result<()> {
        let mut query = c.prepare(
            "SELECT id,plan_type,slot,window_minutes,cycle_start_at,resets_at
            FROM quota_value_cycles WHERE account_key=? AND limit_id='codex'",
        )?;
        let mut rows = query.query([&sig.account])?;
        let mut old = std::mem::take(&mut self.cycles);
        while let Some(r) = rows.next()? {
            let id = r.get::<_, i64>(0)?;
            let readings = old.remove(&id).map(|v| v.readings).unwrap_or_default();
            self.cycles.insert(
                id,
                Cycle {
                    scope: (r.get(1)?, r.get(2)?, r.get::<_, f64>(3)?.to_bits()),
                    start: r.get(4)?,
                    reset: r.get(5)?,
                    readings,
                    baselines: Vec::new(),
                },
            );
        }
        if self.cycles.is_empty() {
            return Ok(());
        }
        let after = prev.map_or(0, |s| s.observation);
        let mut query=c.prepare("SELECT o.cycle_id,o.fetched_at,json_extract(o.payload_json,'$.used_percent'),
            json_extract(o.payload_json,'$.credit_basis'),json_extract(o.payload_json,'$.cycle_start_at')
            FROM quota_value_observations o NOT INDEXED JOIN quota_value_cycles c ON c.id=o.cycle_id
            WHERE o.id>? AND o.account_key=? AND c.account_key=o.account_key AND c.limit_id='codex'
              AND (o.price_mode='snapshot' OR NOT EXISTS (
                SELECT 1 FROM quota_value_observations s WHERE s.cycle_id=o.cycle_id
                  AND s.fetched_at=o.fetched_at AND s.price_mode='snapshot'))")?;
        let mut rows = query.query(params![after, sig.account])?;
        while let Some(r) = rows.next()? {
            let Some(cycle) = self.cycles.get_mut(&r.get::<_, i64>(0)?) else {
                continue;
            };
            let time = r.get::<_, f64>(1)?;
            let list = &mut cycle.readings;
            let pos = list.partition_point(|v| v.time < time);
            if list.get(pos).is_some_and(|v| v.time == time) {
                list.remove(pos);
            }
            if let Some(percent) = r
                .get::<_, Option<f64>>(2)?
                .filter(|v| (0. ..=100.).contains(v))
            {
                let basis = r
                    .get::<_, Option<String>>(3)?
                    .map(|v| serde_json::from_str(&v))
                    .transpose()?
                    .unwrap_or(Value::Null);
                list.insert(
                    pos,
                    Reading {
                        time,
                        percent,
                        basis,
                        origin: r.get(4)?,
                    },
                );
            }
        }
        self.cycles.retain(|_, v| !v.readings.is_empty());
        if self.cycles.is_empty() {
            return Ok(());
        }
        let mut first = f64::INFINITY;
        // Recover an actual zero baseline from the public archive when dollar
        // observations only began partway into a cycle.
        let mut prior = c.prepare(
            "SELECT r.fetched_at,json_extract(w.value,'$.used_percent')
            FROM quota_account_reads r,json_each(r.payload_json,'$.windows') w
            WHERE r.home_key IN(SELECT DISTINCT home_key FROM quota_account_reads)
             AND r.account_key=? AND r.fetched_at BETWEEN ? AND ?
             AND COALESCE(json_extract(r.payload_json,'$.plan_type'),'')=?
             AND json_extract(w.value,'$.limit_id')='codex'
             AND json_extract(w.value,'$.slot')=? AND json_extract(w.value,'$.window_minutes')=?
             AND abs(json_extract(w.value,'$.resets_at')-?)<=?
             AND json_extract(w.value,'$.used_percent') BETWEEN 0 AND ?
             ORDER BY r.fetched_at LIMIT 1",
        )?;
        let mut earlier = BTreeMap::new();
        for (id, cycle) in &self.cycles {
            let start = &cycle.readings[0];
            first = first.min(cycle.start).min(start.time);
            self.through = self.through.max(cycle.readings.last().unwrap().time);
            if start.percent == 0. {
                continue;
            }
            let (plan, slot, minutes) = &cycle.scope;
            let old = prior
                .query_row(
                    params![
                        sig.account,
                        cycle.start - TOLERANCE,
                        start.time,
                        plan,
                        slot,
                        f64::from_bits(*minutes),
                        cycle.reset,
                        TOLERANCE,
                        start.percent
                    ],
                    |r| {
                        Ok(Reading {
                            time: r.get(0)?,
                            percent: r.get(1)?,
                            basis: Value::Null,
                            origin: None,
                        })
                    },
                )
                .optional()?;
            if let Some(old) = old.filter(|r| r.time < start.time) {
                first = first.min(old.time);
                earlier.insert(*id, old);
            }
        }
        self.usage.update(c, first, self.through, sig, prev)?;
        let mut query = c.prepare(
            "SELECT fetched_at FROM quota_value_observations
            WHERE account_key!=?1 AND fetched_at BETWEEN ?2 AND ?3
            UNION SELECT fetched_at FROM quota_account_reads
            WHERE account_key!=?1 AND fetched_at BETWEEN ?2 AND ?3 ORDER BY 1",
        )?;
        self.foreign = query
            .query_map(params![sig.account, first, self.through], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<f64>>>()?;
        let mut groups = BTreeMap::<Scope, Vec<(f64, Vec<Sample>)>>::new();
        for (id, cycle) in &mut self.cycles {
            let group = groups.entry(cycle.scope.clone()).or_default();
            let reads = &mut cycle.readings;
            let prepend = earlier.remove(id);
            let inserted = prepend.is_some();
            if let Some(read) = prepend {
                reads.insert(0, read);
            }
            let mut start = 0;
            for i in 1..=reads.len() {
                if i == reads.len()
                    || reads[i].percent < reads[i - 1].percent
                    || crosses(&self.foreign, reads[i - 1].time, reads[i].time)
                {
                    cycle.baselines.push(reads[start].clone());
                    group.push((reads[i - 1].time, self.usage.samples(&reads[start..i])));
                    start = i;
                }
            }
            if inserted {
                reads.remove(0);
            }
        }
        for (scope, groups) in groups {
            let seconds = f64::from_bits(scope.2) * 60.;
            self.fits.insert(scope, fit(&groups, seconds));
        }
        Ok(())
    }

    pub(super) fn enrich(&mut self, c: &Connection, key: &str, report: &mut Value) -> Result<()> {
        if report["status"] != "ready" {
            return Ok(());
        }
        let fetched = stamp(&report["fetched_at"]);
        self.prepare(c, key, fetched.unwrap_or(0.))?;
        let plan = text(&report["plan_type"]).unwrap_or("").to_owned();
        let mut scopes = BTreeSet::new();
        let field = if report["windows"].is_array() {
            "windows"
        } else if report["cycles"].is_array() {
            "cycles"
        } else {
            "observations"
        };
        for row in report[field].as_array_mut().into_iter().flatten() {
            if row["limit_id"] != "codex"
                || matches!(
                    row["status"].as_str(),
                    Some("unavailable" | "unsupported" | "expired")
                )
            {
                continue;
            }
            let Some(reset) = stamp(&row["resets_at"]) else {
                continue;
            };
            let scope = (
                text(&row["plan_type"]).unwrap_or(&plan).to_owned(),
                text(&row["slot"]).unwrap_or("").to_owned(),
                n(&row["window_minutes"]).to_bits(),
            );
            let cycle = row["id"]
                .as_i64()
                .and_then(|id| self.cycles.get(&id))
                .or_else(|| {
                    self.cycles
                        .values()
                        .filter(|v| v.scope == scope && (v.reset - reset).abs() <= TOLERANCE)
                        .min_by(|a, b| (a.reset - reset).abs().total_cmp(&(b.reset - reset).abs()))
                });
            let Some(cycle) = cycle.filter(|v| v.scope == scope) else {
                continue;
            };
            scopes.insert(scope.clone());
            let Some(time) = stamp(&row["fetched_at"]).or(fetched) else {
                continue;
            };
            let Some(percent) = number(&row["used_percent"]).filter(|v| (0. ..=100.).contains(v))
            else {
                continue;
            };
            let idx = cycle.baselines.partition_point(|v| v.time <= time);
            if idx == 0 {
                continue;
            }
            let left = &cycle.baselines[idx - 1];
            let points = percent - left.percent;
            if points < 0. || crosses(&self.foreign, left.time, time) {
                continue;
            }
            let right = Reading {
                time,
                percent,
                basis: row["credit_basis"].clone(),
                origin: text(&row["cycle_start_at"]).map(str::to_owned),
            };
            let (amounts, unknown, calls) = self.usage.between(left, &right);
            let weights = &self.fits[&scope]["models"];
            let mut weighted = 0.;
            let mut parity = Vec::new();
            for (model, amount) in &amounts {
                let weight = number(&weights[model]["weight"]).unwrap_or_else(|| {
                    parity.push(model);
                    1.
                });
                weighted += weight * amount;
            }
            let per = (points > 0. && calls > unknown && weighted > 0.).then(|| weighted / points);
            let used = if left.percent == 0. && (calls > unknown || (percent == 0. && calls == 0)) {
                Some(weighted)
            } else {
                per.map(|p| p * percent)
            };
            row["credit_estimate"] = json!({
                "used":used,"per_percent":per,"full":per.map(|p|p*100.),
                "remaining":if percent==100. {Some(0.)} else {per.map(|p|p*(100.-percent))},
                "observed_points":points,"from_percent":left.percent,
                "limited_coverage":per.is_some() && points<POINTS,
                "public_credits":(calls>unknown).then(||amounts.values().sum::<f64>()),
                "unpriced_calls":unknown,"parity_models":parity
            });
        }
        if field == "observations" && !report["observations"][0].is_null() {
            report["cycle"] = report["observations"][0].clone();
        }
        let mut fits = Vec::new();
        for scope in scopes {
            let mut fit = self.fits[&scope].clone();
            fit["plan_type"] = json!(scope.0);
            fit["slot"] = json!(scope.1);
            fit["window_minutes"] = json!(f64::from_bits(scope.2));
            fits.push(fit);
        }
        report["credit_fits"] = Value::Array(fits);
        Ok(())
    }
}
