"""Reusable UTC-hour aggregates for summaries and CSV exports."""

from __future__ import annotations

import hashlib
import json
from datetime import datetime, timedelta
from decimal import Decimal
from itertools import groupby
from zoneinfo import ZoneInfo

from .db import Database
from .pricing import PriceCatalog
from .pricing_store import PricingStore
from .reports import (
    ReportBuckets,
    _add_event,
    _empty_bucket,
    _local_hour,
    _report_model,
    _report_targets,
    accumulate_report,
)


def _pricing_key(timezone: str, version: tuple) -> str:
    # Bump the format version if pricing rules or bucket semantics change.
    # Exclude the moving cutoff and sum of usage versions. Each hour checks
    # its own usage version, even after a restart or a late import.
    data = json.dumps([1, timezone, *version[2:]])
    return hashlib.sha256(data.encode()).hexdigest()


def _next_hour(hour: str) -> str:
    return (datetime.fromisoformat(hour) + timedelta(hours=1)).isoformat()[:13]


def _aggregate(events: list[dict], catalog: PriceCatalog, zone: ZoneInfo) -> str:
    # A UTC hour can span two local hours or dates in fractional-offset zones.
    groups = {}
    timings = []
    for event in events:
        stamp = event["timestamp_utc"]
        key = (event["local_date"], _local_hour(stamp, zone), _report_model(event))
        if key not in groups:
            groups[key] = len(groups), _empty_bucket("")
        index, bucket = groups[key]
        timed = bucket["timed_calls"]
        _add_event(bucket, event, catalog)
        if bucket["timed_calls"] != timed:
            # Preserve the original order of floating-point additions, even
            # for interleaved models. All other counters are ints or Decimal.
            timings.append((index, event["estimated_work_seconds"]))
    rows = []
    for key, (_, bucket) in groups.items():
        del bucket["key"], bucket["estimated_work_seconds"]
        rows.append((*key, bucket))
    return json.dumps([rows, timings], default=str, separators=(",", ":"))


def _merge(
    report: ReportBuckets, payload: str, catalog: PriceCatalog,
    start: str | None, end: str | None,
) -> None:
    rows, timings = json.loads(payload)
    targets = []
    for day, hour, model, values in rows:
        if (start and day < start) or (end and day > end):
            targets.append(())
            continue
        buckets = (report.total, *_report_targets(report, day, model, hour, catalog))
        targets.append(buckets)
        for key, value in values.items():
            if isinstance(value, str):
                value = Decimal(value)
            if value:
                for bucket in buckets:
                    bucket[key] += value
    for index, seconds in timings:
        for bucket in targets[index]:
            bucket["estimated_work_seconds"] += seconds


class SummaryHours:
    def __init__(self, database: Database, pricing: PricingStore, timezone: str):
        self.db = database
        self.pricing = pricing
        self.timezone = timezone
        self.zone = ZoneInfo(timezone)

    def _hours(self, mode: str, key: str, lower: str, upper: str, *, check_only=False):
        field = "s.usage_version" if check_only else "s.payload"
        with self.db.history_reader() as connection:
            return connection.execute(f"""
                SELECT u.hour, u.version, {field} AS payload
                FROM quota_usage_hours u LEFT JOIN summary_hours s
                  ON s.price_mode = ? AND s.hour = u.hour
                 AND s.usage_version = u.version AND s.pricing_key = ?
                WHERE u.hour != '' AND u.hour >= ? AND u.hour < ?
                ORDER BY u.hour
            """, (mode, key, lower, upper)).fetchall()

    def warm_ranges(self, mode: str, cutoff: str) -> list[tuple[str, str]]:
        """Prepare recent history first, yielding between small batches."""
        version = self.db.report_versions(cutoff)[1]
        key = _pricing_key(self.timezone, version)
        rows = self._hours(mode, key, "", cutoff, check_only=True)
        if len(rows) < 24:
            return []
        ranges = []
        for offset in range(len(rows), 0, -96):
            hours = [row[0] for row in rows[max(0, offset - 96):offset] if row[2] is None]
            if hours:
                ranges.append((hours[0], _next_hour(hours[-1])))
        return ranges

    def warm(self, mode: str, cutoff: str, lower: str, upper: str) -> None:
        version = self.db.report_versions(cutoff)[1]
        self.load(mode, version, None, None, lower, upper, warm=True)

    def _save(self, updates: list[tuple]) -> None:
        if updates:
            with self.db.connect() as connection:
                connection.executemany("""
                    INSERT OR REPLACE INTO summary_hours
                        (price_mode, hour, usage_version, pricing_key, payload)
                    VALUES (?, ?, ?, ?, ?)
                """, updates)

    def load(
        self, mode: str, version: tuple, start: str | None, end: str | None,
        start_at: str | None, end_before: str | None, *, warm: bool = False,
    ) -> tuple[ReportBuckets, list[dict], PriceCatalog] | None:
        """Return completed hours and the raw tail. Partial hours never enter the cache."""
        cutoff = version[0]
        lower = start_at[:13] if start_at else ""
        upper = min(end_before[:13], cutoff) if end_before else cutoff
        leading = []
        if start_at and start_at > lower + ":00:00+00:00" and lower < upper:
            lower = _next_hour(lower)
            leading = self.db.fetch_events(
                start, end, start_at=start_at, end_before=lower, report_only=True,
            )
        key = _pricing_key(self.timezone, version)
        rows = self._hours(mode, key, lower, upper)
        # Combine adjacent misses into a single indexed range read. In
        # particular, a first import should never issue one query per hour.
        missing = []
        for needed, chunk in groupby(rows, key=lambda row: row["payload"] is None):
            if needed:
                span = list(chunk)
                missing.extend(self.db.fetch_events(
                    start_at=span[0]["hour"], end_before=_next_hour(span[-1]["hour"]),
                    report_only=True,
                ))
        tail_start = max(start_at or "", upper + ":00:00+00:00")
        tail = []
        if not end_before or tail_start < end_before:
            tail = self.db.fetch_events(
                start, end, start_at=tail_start, end_before=end_before, report_only=True,
            )
        _, catalog = self.pricing.prepare_report_events(leading + missing + tail, mode)
        if version != self.db.report_versions(cutoff)[1]:
            # An import or rate change raced these reads. The caller retries
            # with one raw query and no persisted state from this attempt.
            return None
        pending = {hour: list(group) for hour, group in groupby(
            missing, key=lambda event: event["timestamp_utc"][:13],
        )}
        report = ReportBuckets()
        accumulate_report(report, leading, catalog, timezone=self.timezone)
        updates = []
        for hour, usage_version, payload in rows:
            if payload is None:
                payload = _aggregate(pending.get(hour, []), catalog, self.zone)
                updates.append((mode, hour, usage_version, key, payload))
            if not warm:
                _merge(report, payload, catalog, start, end)
        self._save(updates)
        if upper < cutoff:
            accumulate_report(report, tail, catalog, timezone=self.timezone)
            tail = []
        return report, tail, catalog
