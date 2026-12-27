//! Estimate relative quota cost using disjoint, metered intervals.
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const REFERENCE: &str = "gpt-6.2-sol";
pub(super) const POINTS: f64 = 4.;

pub(super) struct Sample {
    pub credits: BTreeMap<String, f64>,
    pub points: f64,
    pub end: f64,
    pub priced_fraction: f64,
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

fn remove_projection(vector: &mut [f64], basis: &[Vec<f64>]) {
    for unit in basis {
        let projection = dot(vector, unit);
        for (v, u) in vector.iter_mut().zip(unit) {
            *v -= projection * u;
        }
    }
}

// Modified Gram-Schmidt lets us reject models whose exposure cannot be
// distinguished from a fixed mix of other models.
fn residual(column: &[f64], others: impl Iterator<Item = Vec<f64>>) -> Vec<f64> {
    let mut basis = Vec::new();
    for mut vector in others {
        remove_projection(&mut vector, &basis);
        let norm = dot(&vector, &vector).sqrt();
        if norm > 1e-8 {
            for v in &mut vector {
                *v /= norm;
            }
            basis.push(vector);
        }
    }
    let mut result = column.to_vec();
    remove_projection(&mut result, &basis);
    result
}

fn rates(samples: &[(usize, &Sample)]) -> BTreeMap<String, (f64, f64)> {
    let mut totals = Vec::new();
    let mut scale = Vec::new();
    let mut target = Vec::new();
    let mut by_cycle: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut columns = BTreeMap::new();
    let mut points = 0.;
    for (i, (cycle, s)) in samples.iter().enumerate() {
        let total = s.credits.values().sum::<f64>();
        if total <= 0. || s.priced_fraction <= 0. {
            return BTreeMap::new();
        }
        let factor = (s.priced_fraction / total).sqrt();
        totals.push(total);
        scale.push((total * s.priced_fraction).sqrt());
        target.push(s.points * factor);
        points += s.points * s.priced_fraction;
        by_cycle.entry(*cycle).or_default().push(i);
        for (name, amount) in &s.credits {
            columns
                .entry(name.clone())
                .or_insert_with(|| vec![0.; samples.len()])[i] = amount * factor;
        }
    }
    // Shrink each cycle's slope offset toward zero with a four-point prior.
    let prior = POINTS * dot(&scale, &scale) / points;
    for indices in by_cycle.values() {
        let total = indices.iter().map(|&i| scale[i] * scale[i]).sum::<f64>();
        let adjustment = (1. - (prior / (prior + total)).sqrt()) / total;
        for vector in std::iter::once(&mut target).chain(columns.values_mut()) {
            let offset = adjustment * indices.iter().map(|&i| vector[i] * scale[i]).sum::<f64>();
            for &i in indices {
                vector[i] -= offset * scale[i];
            }
        }
    }
    let mut result = BTreeMap::new();
    for (model, column) in &columns {
        let points = samples
            .iter()
            .zip(&totals)
            .map(|((_, s), total)| {
                s.points * s.priced_fraction * s.credits.get(model).copied().unwrap_or_default()
                    / total
            })
            .sum::<f64>();
        if points < POINTS {
            continue;
        }
        let r = residual(
            column,
            columns
                .iter()
                .filter(|(m, _)| *m != model)
                .map(|(_, v)| v.clone()),
        );
        let norm = dot(&r, &r);
        if norm <= 1e-10f64.max(0.01 * dot(column, column)) {
            continue;
        }
        let rate = dot(&r, &target) / norm;
        if rate.is_finite() && rate > 0. {
            result.insert(model.clone(), (rate, points));
        }
    }
    result
}

pub(super) fn fit(groups: &[(f64, Vec<Sample>)], window_seconds: f64) -> Value {
    let mut exposure = BTreeMap::new();
    let mut indexed = Vec::new();
    let mut ends = Vec::new();
    for (id, (end, group)) in groups.iter().enumerate() {
        if !group.is_empty() {
            ends.push(*end);
        }
        for s in group {
            indexed.push((id, s));
            let total = s.credits.values().sum::<f64>();
            for (model, amount) in &s.credits {
                *exposure.entry(model.clone()).or_insert(0.) +=
                    s.points * s.priced_fraction * amount / total;
            }
        }
    }
    indexed.sort_by(|a, b| a.1.end.total_cmp(&b.1.end));
    ends.sort_by(|a, b| b.total_cmp(a));
    let mut regions = Vec::new();
    for end in ends {
        let earliest = indexed.partition_point(|(_, s)| s.end < end - 2. * window_seconds);
        let stop = indexed.partition_point(|(_, s)| s.end <= end);
        let mut start = stop;
        let mut progress = 0.;
        while start > earliest && progress < 200. {
            start -= 1;
            progress += indexed[start].1.points;
        }
        if start < stop {
            regions.push((end, rates(&indexed[start..stop])));
        }
    }
    let round = |p: f64| (p * 100.).round_ties_even() / 100.;
    let mut models: BTreeMap<String, Value> = exposure
        .into_iter()
        .map(|(m, p)| (m, json!({"weight":null,"sample_points":round(p)})))
        .collect();
    models
        .entry(REFERENCE.into())
        .or_insert_with(|| json!({"sample_points":0.}))["weight"] = json!(1.);
    let mut known = BTreeSet::from([REFERENCE.to_owned()]);
    // Prefer direct comparisons, then link earlier generations through overlapping models.
    while !known.is_empty() {
        let mut added = BTreeSet::new();
        for (end, slopes) in &regions {
            let Some(anchor) = known
                .iter()
                .filter(|m| slopes.contains_key(*m))
                .max_by(|a, b| slopes[*a].1.total_cmp(&slopes[*b].1).then_with(|| b.cmp(a)))
            else {
                continue;
            };
            let base = models[anchor]["weight"].as_f64().unwrap_or(1.) / slopes[anchor].0;
            for (m, (rate, points)) in slopes {
                if models[m]["weight"].is_null() {
                    models.insert(
                        m.clone(),
                        json!({"weight":base*rate,"sample_points":round(*points),
                        "anchor":anchor,"fitted_at":end}),
                    );
                    added.insert(m.clone());
                }
            }
        }
        known = added;
    }
    json!({"reference":REFERENCE,"models":models})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(credits: [(&str, f64); 2], points: f64, end: f64) -> Sample {
        Sample {
            credits: credits
                .into_iter()
                .map(|(m, x)| (m.to_owned(), x))
                .collect(),
            points,
            end,
            priced_fraction: 1.,
        }
    }
    #[test]
    fn bridges_eras_without_disconnected_or_collinear_slopes() {
        let old = "gpt-6.1-sol";
        let astra = "gpt-6.2-astra";
        let groups = vec![
            (
                10.,
                vec![
                    sample([(old, 500.), (astra, 200.)], 8., 5.),
                    sample([(old, 100.), (astra, 800.)], 13., 10.),
                ],
            ),
            (
                110.,
                vec![
                    sample([(REFERENCE, 600.), (astra, 100.)], 7.5, 105.),
                    sample([(REFERENCE, 200.), (astra, 800.)], 14., 110.),
                ],
            ),
            (
                210.,
                vec![
                    sample([("other", 100.), (REFERENCE, 200.)], 8., 205.),
                    sample([("other", 200.), (REFERENCE, 400.)], 13., 210.),
                ],
            ),
        ];
        let result = fit(&groups, 20.);
        let models = &result["models"];
        assert!((models[astra]["weight"].as_f64().unwrap() - 1.5).abs() < 1e-8);
        assert!((models[old]["weight"].as_f64().unwrap() - 1.).abs() < 1e-8);
        assert_eq!(models[old]["anchor"], astra);
        assert!(models["other"]["weight"].is_null());
    }
}
