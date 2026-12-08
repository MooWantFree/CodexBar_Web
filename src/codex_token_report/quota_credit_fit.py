"""Estimate relative quota consumption, keeping GPT-6.2 Sol's credit as the unit."""

from __future__ import annotations

from bisect import bisect_left, bisect_right
from collections import Counter
from dataclasses import dataclass
from math import isfinite, sqrt, sumprod

REFERENCE = "gpt-6.2-sol"
SAMPLE_POINTS = 4


@dataclass
class Sample:
    credits: dict[str, float]
    points: float
    end: float
    priced_fraction: float = 1.


def _residual(column, others):
    """Project out the other columns (modified Gram-Schmidt, few model columns)."""
    basis = []
    for other in others:
        vector = other.copy()
        for unit in basis:
            projection = sumprod(vector, unit)
            vector = [v - projection * u for v, u in zip(vector, unit)]
        norm = sqrt(sumprod(vector, vector))
        if norm > 1e-8:
            basis.append([v / norm for v in vector])
    result = column.copy()
    for unit in basis:
        projection = sumprod(result, unit)
        result = [v - projection * u for v, u in zip(result, unit)]
    return result


def _rates(samples, cycle_ids):
    """Regress observed points on each model's public credits, through the origin.

    Weighting by inverse total credits prevents a long interval from counting
    quadratically. Each cycle can have its own baseline consumption rate.
    Shrink the cycle offset toward zero with one 4-point interval of evidence.
    """
    totals = [sum(s.credits.values()) for s in samples]
    # An incompletely priced interval also includes meter movement from calls
    # absent from its credits. Give it less influence than a fully priced one.
    factors = [sqrt(s.priced_fraction / total) for s, total in zip(samples, totals)]
    exposure = [total * s.priced_fraction for s, total in zip(samples, totals)]
    scale = [sqrt(amount) for amount in exposure]
    target = [s.points * f for s, f in zip(samples, factors)]
    models = sorted({m for s in samples for m in s.credits})
    columns = {m: [s.credits.get(m, 0.) * f for s, f in zip(samples, factors)]
               for m in models}
    by_cycle = {}
    for index, cid in enumerate(cycle_ids):
        by_cycle.setdefault(cid, []).append(index)
    prior_credits = SAMPLE_POINTS * sum(exposure) / sum(s.points * s.priced_fraction for s in samples)
    # Partial demeaning is weighted least squares with a penalized cycle
    # intercept in points per public credit. Model-mix changes within a cycle
    # retain full weight; between-cycle differences carry less information.
    for indices in by_cycle.values():
        total = sum(exposure[i] for i in indices)
        adjustment = (1 - sqrt(prior_credits / (prior_credits + total))) / total
        for vector in [target, *columns.values()]:
            offset = adjustment * sum(vector[i] * scale[i] for i in indices)
            for i in indices:
                vector[i] -= offset * scale[i]
    rates = {}
    for model, column in columns.items():
        points = sum(s.points * s.priced_fraction * s.credits.get(model, 0.) / total
                     for s, total in zip(samples, totals))
        residual = _residual(column, [v for k, v in columns.items() if k != model])
        norm = sumprod(residual, residual)
        if points < SAMPLE_POINTS or norm <= max(1e-10, 0.01 * sumprod(column, column)):
            continue
        rate = sumprod(residual, target) / norm
        if isfinite(rate) and rate > 0:
            rates[model] = (rate, points)
    return rates


def fit_weights(cycles: list[tuple[float, float, list[Sample]]], window_seconds: float) -> dict:
    """Use nearby periods to fit slopes. Normalize through overlapping models.

    Older generations can share the reference unit via a model observed in
    both eras. Prefer direct comparisons, then the most recent supported fit.
    The fit supplies relative weights only; capacity is measured per cycle.
    """
    exposure = Counter()
    indexed = sorted(((s, cid) for cid, (_, _, group) in enumerate(cycles) for s in group),
                     key=lambda item: item[0].end)
    samples = [s for s, _ in indexed]
    cycle_ids = [cid for _, cid in indexed]
    times = [s.end for s in samples]
    for sample in samples:
        total = sum(sample.credits.values())
        for model, amount in sample.credits.items():
            exposure[model] += sample.points * sample.priced_fraction * amount / total
    regions = []
    for _, end, group in sorted(cycles, key=lambda c: c[1], reverse=True):
        if group:
            earliest = bisect_left(times, end - 2 * window_seconds)
            stop = bisect_right(times, end)
            start, progress = stop, 0.
            # Early resets can fit many budgets into a few days. Limit both
            # calendar age and observed consumption to two nominal windows.
            while start > earliest and progress < 200:
                start -= 1
                progress += samples[start].points
            if start < stop:
                regions.append((end, _rates(samples[start:stop], cycle_ids[start:stop])))

    models = {m: {"weight": None, "sample_points": round(p, 2)} for m, p in exposure.items()}
    models.setdefault(REFERENCE, {"sample_points": 0.})["weight"] = 1.
    known = {REFERENCE}
    while known:
        added = set()
        for end, rates in regions:
            anchors = known.intersection(rates)
            if not anchors:
                continue
            anchor = (REFERENCE if REFERENCE in anchors
                      else max(sorted(anchors), key=lambda m: rates[m][1]))
            for m, (rate, points) in rates.items():
                if models[m]["weight"] is None:
                    models[m].update(weight=models[anchor]["weight"] * rate / rates[anchor][0],
                                     sample_points=round(points, 2), anchor=anchor, fitted_at=end)
                    added.add(m)
        known = added
    return {"reference": REFERENCE, "models": dict(sorted(models.items()))}
