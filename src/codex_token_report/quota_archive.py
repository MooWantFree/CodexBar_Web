"""Keep public account quota reads independently of the live connection."""

from __future__ import annotations

import hashlib
import json
import os
from datetime import UTC, datetime
from pathlib import Path

from .db import Database
from .quota_history import BOUNDARY_TOLERANCE, IDLE_BOUNDARY_TOLERANCE


class QuotaArchive:
    def __init__(self, database: Database, codex_home: Path):
        self.database = database
        self.home_key = hashlib.sha256(
            os.path.normcase(str(codex_home.resolve())).encode(),
        ).hexdigest()
        with database.connect() as connection:
            connection.executescript("""
                CREATE TABLE IF NOT EXISTS quota_account_reads (
                    id INTEGER PRIMARY KEY,
                    home_key TEXT NOT NULL,
                    account_key TEXT NOT NULL,
                    fetched_at REAL NOT NULL,
                    payload_json TEXT NOT NULL,
                    UNIQUE(home_key, account_key, fetched_at)
                );
                CREATE INDEX IF NOT EXISTS idx_quota_account_read_home
                ON quota_account_reads(home_key, fetched_at DESC, id DESC);
                CREATE INDEX IF NOT EXISTS idx_quota_account_read_identity
                ON quota_account_reads(home_key, account_key, fetched_at DESC, id DESC);
            """)

    def save(self, key: str, quota: dict) -> None:
        # Persist only our normalized public fields, never the RPC account or secrets.
        fields = (
            "source", "plan_type", "windows", "credits", "reset_credits_available",
            "reset_credits", "reset_credits_details_available", "fetched_at", "checked_at",
        )
        payload = {field: quota.get(field) for field in fields}
        payload.update(status="ready", message=None)
        fetched = datetime.fromisoformat(quota["fetched_at"]).timestamp()
        with self.database.connect() as connection:
            connection.execute(
                """INSERT OR IGNORE INTO quota_account_reads
                (home_key, account_key, fetched_at, payload_json) VALUES (?, ?, ?, ?)""",
                (self.home_key, key, fetched, json.dumps(payload, allow_nan=False)),
            )

    def reset_timeline(self, key: str, records: list[dict]) -> list[dict]:
        """Omit a rolling timer's first-use estimate after a scheduled reset."""
        previous = {}
        visible = []
        for record in reversed(records):  # Oldest first, independently for each quota.
            lane = record["limit_id"], record["window_minutes"]
            prior = previous.get(lane)
            previous[lane] = record
            if (prior and prior["method"] == "scheduled" and record["method"] == "estimated"
                    and self._idle_until_first_use(key, lane, prior, record)):
                continue
            visible.append(record)
        return visible[::-1]

    def _idle_until_first_use(
        self, key: str, lane: tuple[str, float], scheduled: dict, estimate: dict,
    ) -> bool:
        start = datetime.fromisoformat(scheduled["reset_at"]).timestamp()
        end = datetime.fromisoformat(estimate["reset_at"]).timestamp()
        duration = lane[1] * 60
        if end - start >= duration:
            return False
        last = start
        first_deadline = deadline = credits = None
        with self.database.connect() as connection:
            rows = connection.execute(
                """SELECT fetched_at, payload_json FROM quota_account_reads
                WHERE home_key = ? AND account_key = ? AND fetched_at >= ? AND fetched_at < ?
                ORDER BY fetched_at""", (self.home_key, key, start, end),
            )
            for row in rows:
                stamp = row["fetched_at"]
                if stamp - last > BOUNDARY_TOLERANCE:
                    return False
                payload = json.loads(row["payload_json"])
                window = next((w for w in payload.get("windows") or []
                               if (w.get("limit_id"), w.get("window_minutes")) == lane), None)
                # A real second reset, a fixed deadline or incomplete evidence
                # must remain visible. Idle deadlines advance with the clock.
                if not window or window.get("used_percent") != 0:
                    return False
                deadline = window.get("resets_at")
                if not deadline or abs(deadline - duration - stamp) > IDLE_BOUNDARY_TOLERANCE:
                    return False
                if first_deadline is None:
                    first_deadline = deadline
                    credits = payload.get("reset_credits_available")
                elif credits != payload.get("reset_credits_available"):
                    return False
                last = stamp
        return (
            first_deadline is not None and deadline - first_deadline > IDLE_BOUNDARY_TOLERANCE
            and end - last <= BOUNDARY_TOLERANCE
        )

    def usage_history(self, key: str, through: datetime) -> dict:
        """Keep the last valid reading per interval, without filling unsampled gaps."""
        end = through.timestamp()
        max_span = 28 * 86400
        intervals = 64
        series = {}
        newer = {}

        def previous_page(older: float | None, span: float) -> str | None:
            if older is None:
                return None
            # Adjacent pages share an endpoint. Skip entirely empty pages.
            boundary = end - span if older > end - 2 * span else older
            return datetime.fromtimestamp(boundary, UTC).isoformat()

        with self.database.history_reader() as connection:
            def previous_read(boundary: float) -> float | None:
                return connection.execute(
                    """SELECT MAX(fetched_at) FROM quota_account_reads
                    WHERE home_key = ? AND account_key = ? AND fetched_at <= ?""",
                    (self.home_key, key, boundary),
                ).fetchone()[0]

            # Include one earlier sample to detect a change across a page boundary.
            previous = previous_read(end - max_span)
            rows = connection.execute(
                """SELECT fetched_at, payload_json FROM quota_account_reads
                WHERE home_key = ? AND account_key = ? AND fetched_at >= ? AND fetched_at <= ?
                ORDER BY fetched_at DESC""",
                (self.home_key, key, previous if previous is not None else end - max_span, end),
            )
            for row in rows:
                for window in json.loads(row["payload_json"]).get("windows") or []:
                    minutes = window.get("window_minutes")
                    remaining = window.get("remaining_percent")
                    if not minutes or minutes <= 0 or remaining is None or not 0 <= remaining <= 100:
                        continue
                    # Four cycles, so short windows don't pile up on a monthly axis.
                    span = min(max_span, minutes * 60 * 4)
                    age = end - row["fetched_at"]
                    identity = (window["limit_id"], minutes)
                    deadline = window.get("resets_at")
                    if identity in newer:
                        stamp, after, next_deadline = newer[identity]
                        if (after > remaining and deadline and deadline == next_deadline
                                and stamp < deadline):
                            series[identity]["increases"].append({
                                "fetched_at": datetime.fromtimestamp(stamp, UTC).isoformat(),
                                "before": remaining, "after": after,
                            })
                    if age >= span:
                        newer.pop(identity, None)
                        continue
                    newer[identity] = row["fetched_at"], remaining, deadline
                    if identity not in series:
                        older = previous if span == max_span else previous_read(end - span)
                        series[identity] = {
                            "limit_id": window["limit_id"], "limit_name": window.get("limit_name"),
                            "window_minutes": minutes, "intervals": [None] * intervals, "increases": [],
                            "start_at": datetime.fromtimestamp(end - span, UTC).isoformat(),
                            "end_at": through.isoformat(),
                            "previous_at": previous_page(older, span),
                        }
                    index = intervals - 1 - int(age * intervals / span)
                    if series[identity]["intervals"][index] is not None:
                        continue
                    series[identity]["intervals"][index] = {
                        "fetched_at": datetime.fromtimestamp(row["fetched_at"], UTC).isoformat(),
                        "remaining_percent": remaining,
                    }
        return {
            "windows": list(series.values()),
            "previous_at": previous_page(previous, max_span),
        }

    def latest(self, key: str | None = None) -> tuple[str, dict] | None:
        where = "home_key = ?"
        params: tuple = (self.home_key,)
        if key:
            where += " AND account_key = ?"
            params += (key,)
        with self.database.connect() as connection:
            row = connection.execute(
                f"""SELECT account_key, payload_json FROM quota_account_reads
                WHERE {where} ORDER BY fetched_at DESC, id DESC LIMIT 1""", params,
            ).fetchone()
        if row:
            return row["account_key"], json.loads(row["payload_json"])
        # Older versions saved quota history before the directory index existed.
        # These local records are never evidence of the current login or directory.
        params = (key,) if key else ()
        identity = "AND account_key = ?" if key else ""
        with self.database.connect() as connection:
            row = connection.execute(
                f"""SELECT account_key, fetched_at AS observed_at FROM quota_value_observations
                WHERE account_key NOT IN (SELECT account_key FROM quota_account_reads)
                {identity} ORDER BY fetched_at DESC, id DESC LIMIT 1""", params,
            ).fetchone()
            if row is None:
                row = connection.execute(
                    f"""SELECT account_key, detected_at AS observed_at FROM quota_reset_events
                    WHERE account_key NOT IN (SELECT account_key FROM quota_account_reads)
                    {identity} ORDER BY detected_at DESC LIMIT 1""", params,
                ).fetchone()
        if row is None:
            return None
        return row["account_key"], {
            "legacy": True,
            "fetched_at": datetime.fromtimestamp(row["observed_at"], UTC).isoformat(),
        }
