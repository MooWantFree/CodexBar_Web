"""Calibrate quota credits from aligned, account-scoped meter readings and local calls."""

from __future__ import annotations

import json
from bisect import bisect_left, bisect_right
from collections import defaultdict
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from itertools import chain, pairwise
from threading import Lock

from .codex_speed import SPEED_CACHE_KEY
from .credit_rates import CREDIT_CACHE_KEY, CreditRates, credit_charge
from .quota_credit_fit import SAMPLE_POINTS, Sample, fit_weights
from .quota_history import BOUNDARY_TOLERANCE


@dataclass
class Reading:
    time: float
    percent: float
    basis: dict | None = None
    origin: str | None = None


@dataclass
class Cycle:
    scope: tuple
    start: float
    reset: float
    earlier: Reading | None = None
    readings: list[Reading] = field(default_factory=list)
    baselines: list[Reading] = field(default_factory=list)


class UsageIndex:
    """Prefix sums make a month of historical snapshots a single pass over usage."""

    def __init__(self, connection, first, last, rates: CreditRates, hours, previous=None):
        self.series = {}
        self.times = []
        self.lo = lo = datetime.fromtimestamp(first, UTC).replace(microsecond=0)
        self.hi = hi = datetime.fromtimestamp(last, UTC).replace(microsecond=0) + timedelta(seconds=1)
        self.hours = hours
        self.rates = rates
        if previous and previous.lo == lo and previous.rates == rates:
            # Scans may correct older calls. Copy the unchanged prefix so an
            # in-flight response can keep using its original index.
            changed = min((h for h in hours if hours[h] != previous.hours.get(h)), default=None)
            if changed != "":  # An exclusion change can affect any hour.
                lo = min(previous.hi, hi)
                if changed:
                    lo = max(self.lo, min(lo, datetime.fromisoformat(changed + ":00:00+00:00")))
                cutoff = lo.timestamp()
                self.times = previous.times[:bisect_left(previous.times, cutoff)]
                for model, (times, sums) in previous.series.items():
                    count = bisect_left(times, cutoff)
                    if count:
                        self.series[model] = times[:count], sums[:count + 1]
                if lo >= hi:
                    return
        for row in connection.execute("""
            SELECT timestamp_utc, COALESCE(NULLIF(pricing_model,''),model), service_tier,
                   input_tokens, cached_input_tokens, output_tokens FROM reportable_usage_events
            WHERE timestamp_utc >= ? AND timestamp_utc < ? ORDER BY timestamp_utc
        """, (lo.isoformat(), hi.isoformat())):
            stamp, name, tier, inputs, cached, output = row
            model, amount = credit_charge(name, tier, inputs, cached, output, stamp, rates)
            times, sums = self.series.setdefault(model, ([], [0.]))
            instant = datetime.fromisoformat(stamp).timestamp()
            self.times.append(instant)
            times.append(instant)
            sums.append(sums[-1] + amount)

    def between(self, left, right):
        a, b = left.basis, right.basis
        if a and b and left.origin and left.origin == right.origin:
            # Late scans can add pre-baseline calls to a cumulative snapshot.
            # Prefer actual event times whenever the saved calls are still present.
            origin = datetime.fromisoformat(left.origin).timestamp()
            retained = bisect_left(self.times, right.time) - bisect_left(self.times, origin)
            amounts = {m: b["models"].get(m, 0.) - a["models"].get(m, 0.)
                       for m in a["models"].keys() | b["models"].keys()}
            unknown = b["unpriced_calls"] - a["unpriced_calls"]
            calls = b["calls"] - a["calls"]
            if (retained < b["calls"] and 0 <= unknown <= calls
                    and all(v >= -1e-8 for v in amounts.values())):
                return {m: v for m, v in amounts.items() if v > 0}, unknown, calls
        amounts, unknown, calls = {}, 0, 0
        for model, (times, sums) in self.series.items():
            start, end = bisect_left(times, left.time), bisect_left(times, right.time)
            if end <= start:
                continue
            calls += end - start
            if model is None:
                unknown += end - start
            else:
                amounts[model] = sums[end] - sums[start]
        return amounts, unknown, calls


def _samples(index, readings):
    # Disjoint intervals. Merge a short tail into the preceding interval so
    # integer meter rounding is not amplified by fitting many 0–1 point moves.
    anchors = [readings[0]]
    for read in readings[1:]:
        if read.percent - anchors[-1].percent >= SAMPLE_POINTS:
            anchors.append(read)
    if anchors[-1] is not readings[-1]:
        if len(anchors) > 1:
            anchors.pop()
        anchors.append(readings[-1])
    samples = []
    for left, right in pairwise(anchors):
        points = right.percent - left.percent
        amounts, unknown, calls = index.between(left, right)
        if points >= 2 and sum(amounts.values()) > 0:
            samples.append(Sample(amounts, points, right.time, (calls - unknown) / calls))
    return samples


class CreditAnalysis:
    def __init__(self, connection, account, through, rates, hours, observation_id, previous):
        self.cycles = {}
        self.fits = {}
        self.through = through
        self.observation_id = observation_id
        self.usage = None
        for row in connection.execute("""
            SELECT id, plan_type, slot, window_minutes, cycle_start_at, resets_at
            FROM quota_value_cycles WHERE account_key = ? AND limit_id = 'codex'
        """, (account,)):
            cid, plan, slot, minutes, start, reset = row
            self.cycles[cid] = Cycle((plan, slot, minutes), start, reset)
        if not self.cycles:
            return
        # Observations are immutable. Only decode new payloads when appending
        # readings, but retain snapshot precedence for out-of-order imports.
        after = previous.observation_id if previous else 0
        if previous:
            for cid, cycle in self.cycles.items():
                if cid in previous.cycles:
                    cycle.readings = previous.cycles[cid].readings.copy()
        for row in connection.execute("""
            SELECT o.cycle_id, o.fetched_at, json_extract(o.payload_json,'$.used_percent'),
                   json_extract(o.payload_json,'$.credit_basis'),
                   json_extract(o.payload_json,'$.cycle_start_at')
            FROM quota_value_observations o NOT INDEXED JOIN quota_value_cycles c ON c.id = o.cycle_id
            WHERE o.id > ? AND o.account_key = ? AND c.account_key = o.account_key AND c.limit_id = 'codex'
              AND (o.price_mode = 'snapshot' OR NOT EXISTS (
                  SELECT 1 FROM quota_value_observations s WHERE s.cycle_id=o.cycle_id
                  AND s.fetched_at=o.fetched_at AND s.price_mode='snapshot'
              ))
        """, (after, account)):
            cid, stamp, percent, basis, origin = row
            readings = self.cycles[cid].readings
            pos = bisect_left(readings, stamp, key=lambda r: r.time)
            if pos < len(readings) and readings[pos].time == stamp:
                readings.pop(pos)
            if percent is not None and 0 <= percent <= 100:
                readings.insert(pos, Reading(
                    stamp, percent, json.loads(basis) if basis else None, origin,
                ))
        self.cycles = {cid: c for cid, c in self.cycles.items() if c.readings}
        if not self.cycles:
            return
        # Zero-use windows sometimes have no dollar snapshot yet. Recover an
        # actual earlier reading with the same reset, never invent a zero baseline.
        has_archive = connection.execute(
            "SELECT 1 FROM sqlite_schema WHERE name='quota_account_reads'"
        ).fetchone()
        if has_archive:
            for cycle in self.cycles.values():
                first = cycle.readings[0]
                if first.percent == 0:
                    continue
                plan, slot, minutes = cycle.scope
                earlier = connection.execute("""
                    SELECT r.fetched_at, json_extract(w.value,'$.used_percent')
                    FROM quota_account_reads r, json_each(r.payload_json,'$.windows') w
                    WHERE r.home_key IN (SELECT DISTINCT home_key FROM quota_account_reads)
                      AND r.account_key=? AND r.fetched_at BETWEEN ? AND ?
                      AND COALESCE(json_extract(r.payload_json,'$.plan_type'),'')=?
                      AND json_extract(w.value,'$.limit_id')='codex'
                      AND json_extract(w.value,'$.slot')=? AND json_extract(w.value,'$.window_minutes')=?
                      AND abs(json_extract(w.value,'$.resets_at') - ?) <= ?
                      AND json_extract(w.value,'$.used_percent') BETWEEN 0 AND ?
                    ORDER BY r.fetched_at LIMIT 1
                """, (account, cycle.start - BOUNDARY_TOLERANCE, first.time, plan, slot, minutes,
                      cycle.reset, BOUNDARY_TOLERANCE, first.percent)).fetchone()
                if earlier and earlier[0] < first.time:
                    cycle.earlier = Reading(*earlier)
        first = min(min(c.start, (c.earlier or c.readings[0]).time) for c in self.cycles.values())
        self.through = max(through, max(c.readings[-1].time for c in self.cycles.values()))
        self.usage = UsageIndex(connection, first, self.through, rates, hours,
                                previous.usage if previous else None)
        foreign = {r[0] for r in connection.execute("""
            SELECT DISTINCT fetched_at FROM quota_value_observations
            WHERE account_key != ? AND fetched_at BETWEEN ? AND ?
        """, (account, first, self.through))}
        if has_archive:
            foreign.update(r[0] for r in connection.execute("""
                SELECT fetched_at FROM quota_account_reads
                WHERE account_key != ? AND fetched_at BETWEEN ? AND ?
            """, (account, first, self.through)))
        self.foreign_times = sorted(foreign)
        groups = defaultdict(list)
        for cycle in self.cycles.values():
            segment = []
            readings = chain((cycle.earlier,), cycle.readings) if cycle.earlier else cycle.readings
            for read in readings:
                if segment and (read.percent < segment[-1].percent or
                                self.crosses_account(segment[-1].time, read.time)):
                    groups[cycle.scope].append((segment[0].time, segment[-1].time,
                                                _samples(self.usage, segment)))
                    segment = []
                if not segment:
                    cycle.baselines.append(read)
                segment.append(read)
            groups[cycle.scope].append((segment[0].time, segment[-1].time,
                                        _samples(self.usage, segment)))
        self.fits = {scope: fit_weights(group, scope[2] * 60) for scope, group in groups.items()}

    def crosses_account(self, start, end):
        return bisect_right(self.foreign_times, start) < bisect_left(self.foreign_times, end)

    def attach(self, report):
        rows = report.get("windows") or report.get("cycles") or report.get("observations") or []
        scopes = set()
        for row in rows:
            if (row.get("limit_id") != "codex" or not row.get("resets_at")
                    or row.get("status") in {"expired", "unsupported", "unavailable"}):
                continue
            scope = (row.get("plan_type") or report.get("plan_type") or "",
                     row.get("slot"), row.get("window_minutes"))
            cycle = self.cycles.get(row.get("id"))
            if cycle is None:
                reset = datetime.fromisoformat(row["resets_at"]).timestamp()
                cycle = min((c for c in self.cycles.values() if c.scope == scope and
                             abs(c.reset - reset) <= BOUNDARY_TOLERANCE),
                            key=lambda c: abs(c.reset - reset), default=None)
            if cycle is None or cycle.scope != scope:
                continue
            scopes.add(scope)
            stamp = datetime.fromisoformat(row.get("fetched_at") or report["fetched_at"]).timestamp()
            percent = row.get("used_percent")
            baseline_idx = bisect_right(cycle.baselines, stamp, key=lambda r: r.time) - 1
            if baseline_idx < 0 or percent is None or not 0 <= percent <= 100:
                continue
            baseline = cycle.baselines[baseline_idx]
            points = percent - baseline.percent
            if points < 0 or self.crosses_account(baseline.time, stamp):
                continue
            right = Reading(stamp, percent, row.get("credit_basis"), row.get("cycle_start_at"))
            amounts, unknown, calls = self.usage.between(baseline, right)
            weights = self.fits[scope]["models"]
            weighted = 0.
            parity = []
            for m, amount in sorted(amounts.items()):
                weight = weights.get(m, {}).get("weight")
                if weight is None:
                    parity.append(m)
                    weight = 1.
                weighted += amount * weight
            per = weighted / points if points > 0 and calls > unknown and weighted > 0 else None
            used = per * percent if per is not None else None
            if baseline.percent == 0 and (calls > unknown or percent == 0 and calls == 0):
                used = weighted
            remaining = per * (100 - percent) if per is not None else None
            row["credit_estimate"] = {
                "used": used, "per_percent": per, "full": per * 100 if per is not None else None,
                "remaining": 0. if percent == 100 else remaining,
                "observed_points": points, "from_percent": baseline.percent,
                "limited_coverage": per is not None and points < SAMPLE_POINTS,
                "public_credits": sum(amounts.values()) if calls > unknown else None,
                "unpriced_calls": unknown, "parity_models": parity,
            }
        if report.get("observations"):
            report["cycle"] = report["observations"][0]
        report["credit_fits"] = [
            {"plan_type": s[0], "slot": s[1], "window_minutes": s[2], **self.fits[s]}
            for s in sorted(scopes)
        ]
        return report


class QuotaCredits:
    def __init__(self, database):
        self.database = database
        self.lock = Lock()
        self.signature = None
        self.analysis = None

    def enrich(self, account, report):
        if not account or report.get("status") != "ready":
            return report
        fetched = report.get("fetched_at")
        through = datetime.fromisoformat(fetched).timestamp() if fetched else 0.
        return self.prepare(account, through).attach(report)

    def prepare(self, account, through=0.) -> CreditAnalysis:
        with self.lock, self.database.history_reader() as connection:
            connection.execute("BEGIN")
            # Rates can arrive after a scan, without any new quota readings.
            cached = {key: json.loads(value) for key, value in connection.execute(
                "SELECT key, value FROM metadata WHERE key IN (?, ?)",
                (CREDIT_CACHE_KEY, SPEED_CACHE_KEY),
            )}
            rates = CreditRates.from_cache(cached.get(CREDIT_CACHE_KEY), cached.get(SPEED_CACHE_KEY))
            hours = dict(connection.execute("SELECT hour, version FROM quota_usage_hours"))
            observation_id = connection.execute(
                "SELECT COALESCE(MAX(id), 0) FROM quota_value_observations"
            ).fetchone()[0]
            signature = (account, rates, hours, observation_id)
            has_archive = connection.execute(
                "SELECT 1 FROM sqlite_schema WHERE name='quota_account_reads'"
            ).fetchone()
            if has_archive:
                signature += (connection.execute("SELECT MAX(id) FROM quota_account_reads").fetchone()[0],)
            if signature != self.signature or through > self.analysis.through:
                previous = self.analysis if self.signature and self.signature[0] == account else None
                if previous and previous.observation_id > observation_id:
                    previous = None
                self.analysis = CreditAnalysis(
                    connection, account, through, rates, hours, observation_id, previous,
                )
                self.signature = signature
            return self.analysis
