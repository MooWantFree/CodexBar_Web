//! Purchased credits, kept separate from subscription Fast multipliers.
use super::{cached, model_base, CREDIT_KEY, SPEED_KEY};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub struct CreditRates {
    pub(super) rates: HashMap<String, [f64; 3]>,
    fast: HashMap<String, f64>,
}

pub(super) fn credit_model(name: &str) -> String {
    let raw = name.trim().to_lowercase();
    match model_base(raw.strip_prefix("openai/").unwrap_or(&raw)) {
        "gpt-6.2-sol-work" => "gpt-6.2-sol".into(),
        "gpt-5.6" | "gpt-5.6-fast" | "gpt-5.6-priority" => "gpt-5.6-sol".into(),
        other => other.to_owned(),
    }
}

impl CreditRates {
    pub fn load(c: &Connection) -> Result<Self> {
        Ok(Self::from_cache(
            &cached(c, CREDIT_KEY)?,
            &cached(c, SPEED_KEY)?,
        ))
    }
    pub(super) fn from_cache(tokens: &Value, speeds: &Value) -> Self {
        let bundled = [
            ("gpt-6.3-astra", [200., 10., 1000.]),
            ("gpt-6.2-sol", [50., 2.5, 250.]),
            ("gpt-6.2-astra", [200., 10., 1000.]),
            ("gpt-6.1-sol", [50., 2.5, 250.]),
            ("gpt-6.1-terra", [25., 1.25, 125.]),
            ("gpt-6-astra", [250., 25., 1250.]),
            ("gpt-6-sol", [50., 5., 250.]),
            ("gpt-6-luna", [2.5, 0.25, 12.5]),
            ("gpt-5.6-sol", [125., 12.5, 750.]),
            ("gpt-5.6-terra", [50., 5., 300.]),
            ("gpt-5.6-luna", [5., 0.5, 30.]),
            ("gpt-5.5", [125., 12.5, 750.]),
            ("gpt-5.4", [62.5, 6.25, 375.]),
        ];
        let mut rates: HashMap<_, _> = bundled.iter().map(|(k, r)| (k.to_string(), *r)).collect();
        let mut fast: HashMap<_, _> = rates
            .keys()
            .filter(|m| m.starts_with("gpt-6"))
            .map(|m| (m.clone(), 2.))
            .collect();
        if let Some(rows) = tokens["models"].as_object() {
            for (m, r) in rows {
                if let Ok(a) = serde_json::from_value::<[f64; 3]>(r.clone()) {
                    rates.insert(m.clone(), a);
                }
            }
        }
        if let Some(rows) = speeds["models"].as_object() {
            for (m, r) in rows {
                if let Some(v) = r["fast"]["credits"].as_f64() {
                    fast.insert(m.clone(), v);
                }
            }
        }
        Self { rates, fast }
    }
    pub(super) fn rate(&self, model: &str, stamp: &str) -> Option<[f64; 3]> {
        if model == "gpt-5.6-sol" && !stamp.is_empty() {
            let day = stamp.get(..10).unwrap_or(stamp);
            if day <= "2026-11-21" {
                return Some([100., 10., 500.]);
            }
            if day < "2026-12-09" {
                return None;
            }
        }
        self.rates.get(model).copied()
    }
    pub(super) fn multiplier(&self, model: &str, tier: &str) -> Option<f64> {
        match tier {
            "standard" => Some(1.),
            "priority" | "fast" => self.fast.get(model).copied(),
            _ => None,
        }
    }
    pub fn charge(
        &self,
        name: &str,
        tier: &str,
        inputs: i64,
        cached: i64,
        output: i64,
        timestamp: &str,
    ) -> (Option<String>, f64) {
        let model = credit_model(name);
        match (self.rate(&model, timestamp), self.multiplier(&model, tier)) {
            (Some([i, c, o]), Some(mult)) => {
                let amount = ((inputs - cached).max(0) as f64 * i
                    + cached.min(inputs) as f64 * c
                    + output as f64 * o)
                    * mult
                    / 1_000_000.;
                (Some(model), amount)
            }
            _ => (None, 0.),
        }
    }
}
