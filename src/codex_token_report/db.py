from __future__ import annotations

import json
import sqlite3
import sys
from collections.abc import Iterable, Iterator
from contextlib import closing, contextmanager
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from .codex_speed import SPEED_CACHE_KEY
from .credit_rates import CREDIT_CACHE_KEY

SCHEMA = """
PRAGMA journal_mode=WAL;
PRAGMA foreign_keys=ON;

CREATE TABLE IF NOT EXISTS usage_events (
    event_id TEXT PRIMARY KEY,
    source_file TEXT NOT NULL,
    session_id TEXT,
    ordinal INTEGER,
    is_subagent INTEGER NOT NULL DEFAULT 0,
    is_sidechat INTEGER NOT NULL DEFAULT 0,
    source_kind TEXT NOT NULL,
    timestamp_utc TEXT NOT NULL,
    local_date TEXT NOT NULL,
    model TEXT,
    turn_id TEXT,
    response_id TEXT,
    input_tokens INTEGER NOT NULL,
    cached_input_tokens INTEGER NOT NULL,
    cache_write_input_tokens INTEGER NOT NULL,
    estimated_work_seconds REAL,
    output_tokens INTEGER NOT NULL,
    reasoning_output_tokens INTEGER NOT NULL,
    total_tokens INTEGER NOT NULL,
    session_service_tier TEXT,
    service_tier TEXT NOT NULL DEFAULT 'unknown',
    tier_source TEXT,
    pricing_model TEXT,
    project_key TEXT,
    project_path TEXT,
    workspace_root TEXT,
    working_directory TEXT
);

CREATE INDEX IF NOT EXISTS idx_usage_date ON usage_events(local_date);
CREATE INDEX IF NOT EXISTS idx_usage_model ON usage_events(model);
CREATE INDEX IF NOT EXISTS idx_usage_source_file ON usage_events(source_file);
CREATE INDEX IF NOT EXISTS idx_usage_turn_id ON usage_events(turn_id);
CREATE INDEX IF NOT EXISTS idx_usage_timestamp ON usage_events(timestamp_utc);
CREATE INDEX IF NOT EXISTS idx_usage_response_id ON usage_events(response_id);
CREATE INDEX IF NOT EXISTS idx_usage_fallback_identity ON usage_events(
    response_id, timestamp_utc, source_kind, input_tokens, output_tokens, total_tokens
);
CREATE TABLE IF NOT EXISTS usage_event_exclusions (
    event_id TEXT PRIMARY KEY,
    reason TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1,
    detected_at TEXT NOT NULL
);
CREATE VIEW IF NOT EXISTS reportable_usage_events AS
SELECT * FROM usage_events WHERE NOT EXISTS (
    SELECT 1 FROM usage_event_exclusions x
    WHERE x.event_id = usage_events.event_id AND x.active = 1
);
CREATE TABLE IF NOT EXISTS file_state (
    source_file TEXT PRIMARY KEY,
    session_id TEXT,
    mtime_ns INTEGER NOT NULL,
    size_bytes INTEGER NOT NULL,
    event_count INTEGER NOT NULL,
    parse_errors INTEGER NOT NULL,
    scanned_at TEXT NOT NULL,
    parser_mode TEXT NOT NULL DEFAULT 'none',
    parser_state_json TEXT,
    append_safe INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS metadata (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tier_classification_pending (
    event_id TEXT PRIMARY KEY
);

CREATE TABLE IF NOT EXISTS priority_turns (
    source_path TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    thread_id TEXT,
    pricing_model TEXT,
    requested_tier TEXT NOT NULL,
    trace_timestamp_utc TEXT,
    source_row_id INTEGER NOT NULL,
    PRIMARY KEY (source_path, turn_id)
);

CREATE TABLE IF NOT EXISTS trace_state (
    source_path TEXT PRIMARY KEY,
    source_identity TEXT NOT NULL,
    last_row_id INTEGER NOT NULL,
    coverage_start_utc TEXT,
    coverage_end_utc TEXT,
    scanned_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS trace_coverage (
    source_path TEXT NOT NULL,
    source_identity TEXT NOT NULL,
    coverage_start_utc TEXT NOT NULL,
    coverage_end_utc TEXT NOT NULL,
    scanned_at TEXT NOT NULL,
    PRIMARY KEY (source_path, source_identity, coverage_start_utc, coverage_end_utc)
);

CREATE INDEX IF NOT EXISTS idx_trace_coverage_range
ON trace_coverage(source_path, coverage_start_utc, coverage_end_utc);

CREATE TABLE IF NOT EXISTS pricing_catalog (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    payload_json TEXT NOT NULL,
    source TEXT NOT NULL,
    fetched_at TEXT,
    refresh_attempted_at TEXT,
    refresh_error TEXT
);

CREATE TABLE IF NOT EXISTS pricing_overrides (
    model TEXT PRIMARY KEY,
    input_usd TEXT NOT NULL,
    cached_input_usd TEXT NOT NULL,
    cache_write_usd TEXT,
    output_usd TEXT NOT NULL,
    api_fast_multiplier TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS price_revisions (
    id INTEGER PRIMARY KEY,
    observed_at TEXT NOT NULL,
    payload_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS event_price_snapshots (
    event_id TEXT PRIMARY KEY,
    revision_id INTEGER NOT NULL REFERENCES price_revisions(id),
    captured_at TEXT NOT NULL,
    inferred INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS price_snapshot_pending (
    event_id TEXT PRIMARY KEY
);
CREATE TRIGGER IF NOT EXISTS queue_price_snapshot_after_insert AFTER INSERT ON usage_events
BEGIN
    INSERT OR IGNORE INTO price_snapshot_pending(event_id) VALUES (NEW.event_id);
END;
CREATE INDEX IF NOT EXISTS idx_price_revision_time ON price_revisions(observed_at);
CREATE TABLE IF NOT EXISTS session_titles (
    session_id TEXT PRIMARY KEY,
    title TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS session_metadata (
    session_id TEXT PRIMARY KEY,
    parent_session_id TEXT,
    is_subagent INTEGER NOT NULL DEFAULT 0,
    is_sidechat INTEGER NOT NULL DEFAULT 0,
    CHECK (parent_session_id IS NULL OR parent_session_id != session_id)
);
CREATE INDEX IF NOT EXISTS idx_session_metadata_parent
ON session_metadata(parent_session_id);

CREATE TABLE IF NOT EXISTS quota_snapshot_state (
    account_key TEXT PRIMARY KEY,
    payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS quota_reset_events (
    account_key TEXT NOT NULL,
    limit_id TEXT NOT NULL,
    limit_name TEXT NOT NULL,
    window_minutes REAL NOT NULL,
    reset_at REAL NOT NULL,
    detected_at REAL NOT NULL,
    method TEXT NOT NULL,
    PRIMARY KEY (account_key, limit_id, window_minutes, reset_at)
);

CREATE TABLE IF NOT EXISTS quota_value_cycles (
    id INTEGER PRIMARY KEY,
    account_key TEXT NOT NULL,
    plan_type TEXT NOT NULL,
    limit_id TEXT NOT NULL,
    slot TEXT NOT NULL,
    window_minutes REAL NOT NULL,
    cycle_start_at REAL NOT NULL,
    resets_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_quota_value_cycle_scope
ON quota_value_cycles(account_key, plan_type, limit_id, slot, window_minutes, resets_at);

CREATE TABLE IF NOT EXISTS quota_value_observations (
    id INTEGER PRIMARY KEY,
    cycle_id INTEGER NOT NULL REFERENCES quota_value_cycles(id),
    account_key TEXT NOT NULL,
    fetched_at REAL NOT NULL,
    price_mode TEXT NOT NULL CHECK (price_mode IN ('snapshot', 'current')),
    payload_json TEXT NOT NULL,
    UNIQUE (cycle_id, fetched_at, price_mode)
);
CREATE INDEX IF NOT EXISTS idx_quota_value_observation_time
ON quota_value_observations(account_key, fetched_at DESC);
CREATE INDEX IF NOT EXISTS idx_quota_value_observation_cycle
ON quota_value_observations(cycle_id, price_mode, fetched_at DESC, id DESC);

-- In-memory reports and persisted hourly summaries share the same
-- transactional change counters. Legacy hours are seeded on upgrade.
CREATE TABLE IF NOT EXISTS quota_usage_hours (
    hour TEXT PRIMARY KEY,
    version INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS summary_hours (
    price_mode TEXT NOT NULL,
    hour TEXT NOT NULL,
    usage_version INTEGER NOT NULL,
    pricing_key TEXT NOT NULL,
    payload TEXT NOT NULL,
    PRIMARY KEY(price_mode, hour)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS quota_usage_insert AFTER INSERT ON usage_events BEGIN
    INSERT INTO quota_usage_hours VALUES (substr(NEW.timestamp_utc,1,13), 1)
    ON CONFLICT(hour) DO UPDATE SET version=version+1;
END;
CREATE TRIGGER IF NOT EXISTS quota_usage_delete AFTER DELETE ON usage_events BEGIN
    INSERT INTO quota_usage_hours VALUES (substr(OLD.timestamp_utc,1,13), 1)
    ON CONFLICT(hour) DO UPDATE SET version=version+1;
END;
CREATE TRIGGER IF NOT EXISTS quota_usage_update AFTER UPDATE ON usage_events
WHEN (OLD.timestamp_utc, OLD.model, OLD.pricing_model, OLD.service_tier, OLD.input_tokens,
      OLD.cached_input_tokens, OLD.cache_write_input_tokens, OLD.output_tokens,
      OLD.reasoning_output_tokens, OLD.estimated_work_seconds) IS NOT
     (NEW.timestamp_utc, NEW.model, NEW.pricing_model, NEW.service_tier, NEW.input_tokens,
      NEW.cached_input_tokens, NEW.cache_write_input_tokens, NEW.output_tokens,
      NEW.reasoning_output_tokens, NEW.estimated_work_seconds)
BEGIN
    INSERT INTO quota_usage_hours VALUES (substr(OLD.timestamp_utc,1,13), 1),
                                        (substr(NEW.timestamp_utc,1,13), 1)
    ON CONFLICT(hour) DO UPDATE SET version=version+1;
END;
CREATE TRIGGER IF NOT EXISTS usage_report_identity_update
AFTER UPDATE OF local_date, event_id ON usage_events
WHEN OLD.local_date IS NOT NEW.local_date OR OLD.event_id IS NOT NEW.event_id BEGIN
    INSERT INTO quota_usage_hours VALUES (substr(OLD.timestamp_utc,1,13), 1)
    ON CONFLICT(hour) DO UPDATE SET version=version+1;
END;
-- Exclusions can precede the referenced event. The empty key invalidates
-- all hours without requiring a lookup or assuming the event still exists.
CREATE TRIGGER IF NOT EXISTS quota_exclusion_insert AFTER INSERT ON usage_event_exclusions BEGIN
    INSERT INTO quota_usage_hours VALUES ('', 1)
    ON CONFLICT(hour) DO UPDATE SET version=version+1;
END;
CREATE TRIGGER IF NOT EXISTS quota_exclusion_update AFTER UPDATE ON usage_event_exclusions
WHEN OLD.active IS NOT NEW.active OR OLD.event_id IS NOT NEW.event_id BEGIN
    INSERT INTO quota_usage_hours VALUES ('', 1)
    ON CONFLICT(hour) DO UPDATE SET version=version+1;
END;
CREATE TRIGGER IF NOT EXISTS quota_exclusion_delete AFTER DELETE ON usage_event_exclusions BEGIN
    INSERT INTO quota_usage_hours VALUES ('', 1)
    ON CONFLICT(hour) DO UPDATE SET version=version+1;
END;
-- Persisted summaries only need the hours containing a changed event.
-- An exclusion without a matching event is covered by its eventual insert.
CREATE TRIGGER IF NOT EXISTS summary_exclusion_insert AFTER INSERT ON usage_event_exclusions BEGIN
    UPDATE quota_usage_hours SET version=version+1 WHERE hour=(
        SELECT substr(timestamp_utc,1,13) FROM usage_events WHERE event_id=NEW.event_id
    );
END;
CREATE TRIGGER IF NOT EXISTS summary_exclusion_update AFTER UPDATE ON usage_event_exclusions
WHEN OLD.active IS NOT NEW.active OR OLD.event_id IS NOT NEW.event_id BEGIN
    UPDATE quota_usage_hours SET version=version+1 WHERE hour IN (
        SELECT substr(timestamp_utc,1,13) FROM usage_events WHERE event_id IN (OLD.event_id, NEW.event_id)
    );
END;
CREATE TRIGGER IF NOT EXISTS summary_exclusion_delete AFTER DELETE ON usage_event_exclusions BEGIN
    UPDATE quota_usage_hours SET version=version+1 WHERE hour=(
        SELECT substr(timestamp_utc,1,13) FROM usage_events WHERE event_id=OLD.event_id
    );
END;
"""


class Database:
    def __init__(self, path: Path) -> None:
        self.path = path
        self._tiers: tuple[str, int, dict[str, int]] | None = None
        self._coverage: tuple[int, dict[str, Any]] | None = None
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with self.connect() as connection:
            connection.executescript(SCHEMA)
            self._migrate_usage_events(connection)
            self._migrate_session_metadata(connection)
            self._migrate_file_state(connection)
            self._migrate_trace_coverage(connection)
            self._migrate_priority_turn_ids(connection)
            self._seed_price_snapshot_queue(connection)
            # Older installations only recorded hours touched since the last
            # upgrade. Seed missing hours once using the narrow timestamp index.
            if connection.execute(
                "INSERT OR IGNORE INTO metadata VALUES ('summary_hours_seeded', '1')"
            ).rowcount:
                connection.execute("""
                    INSERT OR IGNORE INTO quota_usage_hours(hour, version)
                    SELECT DISTINCT substr(timestamp_utc, 1, 13), 0 FROM usage_events
                """)

    @staticmethod
    def _seed_price_snapshot_queue(connection: sqlite3.Connection) -> None:
        initialized = connection.execute(
            "INSERT OR IGNORE INTO metadata(key, value) VALUES ('price_snapshot_queue_ready', '1')"
        ).rowcount
        if initialized:
            connection.execute(
                """INSERT OR IGNORE INTO price_snapshot_pending(event_id)
                SELECT e.event_id FROM usage_events e LEFT JOIN event_price_snapshots s USING(event_id)
                WHERE s.event_id IS NULL"""
            )

    @staticmethod
    def _migrate_usage_events(connection: sqlite3.Connection) -> None:
        columns = {
            str(row["name"])
            for row in connection.execute("PRAGMA table_info(usage_events)").fetchall()
        }
        additions = {
            "estimated_work_seconds": "REAL",
            "session_id": "TEXT",
            "ordinal": "INTEGER",
            "is_subagent": "INTEGER NOT NULL DEFAULT 0",
            "is_sidechat": "INTEGER NOT NULL DEFAULT 0",
            "session_service_tier": "TEXT",
            "service_tier": "TEXT NOT NULL DEFAULT 'unknown'",
            "tier_source": "TEXT",
            "pricing_model": "TEXT",
            "project_key": "TEXT",
            "project_path": "TEXT",
            "workspace_root": "TEXT",
            "working_directory": "TEXT",
        }
        project_columns = {
            "project_key",
            "project_path",
            "workspace_root",
            "working_directory",
        }
        requires_project_backfill = any(name not in columns for name in project_columns)
        for name, declaration in additions.items():
            if name not in columns:
                connection.execute(f"ALTER TABLE usage_events ADD COLUMN {name} {declaration}")
        if requires_project_backfill:
            # Invalidate offsets without forgetting identities when a source has
            # subsequently been truncated and no longer contains session_meta.
            connection.execute("UPDATE file_state SET mtime_ns = -1")
        connection.execute(
            "CREATE INDEX IF NOT EXISTS idx_usage_project ON usage_events(project_key)"
        )
        connection.execute(
            "CREATE INDEX IF NOT EXISTS idx_usage_session_id ON usage_events(session_id)"
        )
        # Cover report metadata and snapshot checks without reading every wide
        # event row. These columns must exist before indexing older databases.
        connection.execute(
            "CREATE INDEX IF NOT EXISTS idx_usage_report_model "
            "ON usage_events(COALESCE(pricing_model, model), event_id)"
        )
        connection.execute(
            "CREATE INDEX IF NOT EXISTS idx_usage_report_tier "
            "ON usage_events(service_tier, event_id, timestamp_utc)"
        )
        connection.execute(
            "CREATE INDEX IF NOT EXISTS idx_usage_unclassified_time ON usage_events(timestamp_utc) "
            "WHERE tier_source IS NULL AND turn_id IS NOT NULL AND turn_id != ''"
        )

    @staticmethod
    def _migrate_session_metadata(connection: sqlite3.Connection) -> None:
        columns = {row["name"] for row in connection.execute("PRAGMA table_info(session_metadata)")}
        if "is_sidechat" not in columns:
            connection.execute(
                "ALTER TABLE session_metadata ADD COLUMN is_sidechat INTEGER NOT NULL DEFAULT 0"
            )

    @staticmethod
    def _migrate_file_state(connection: sqlite3.Connection) -> None:
        columns = {
            str(row["name"])
            for row in connection.execute("PRAGMA table_info(file_state)").fetchall()
        }
        additions = {
            "session_id": "TEXT",
            "parser_mode": "TEXT NOT NULL DEFAULT 'none'",
            "parser_state_json": "TEXT",
            "append_safe": "INTEGER NOT NULL DEFAULT 0",
        }
        for name, declaration in additions.items():
            if name not in columns:
                connection.execute(f"ALTER TABLE file_state ADD COLUMN {name} {declaration}")
        connection.execute(
            "CREATE INDEX IF NOT EXISTS idx_file_state_session_id ON file_state(session_id)"
        )

    @staticmethod
    def _migrate_trace_coverage(connection: sqlite3.Connection) -> None:
        connection.execute(
            """
            INSERT OR IGNORE INTO trace_coverage (
                source_path, source_identity, coverage_start_utc, coverage_end_utc, scanned_at
            )
            SELECT source_path, source_identity, coverage_start_utc, coverage_end_utc, scanned_at
            FROM trace_state
            WHERE coverage_start_utc IS NOT NULL AND coverage_end_utc IS NOT NULL
            """
        )

    @staticmethod
    def _migrate_priority_turn_ids(connection: sqlite3.Connection) -> None:
        # Repair saved IDs even when the original trace rows have been pruned.
        # A correctly normalized row already in the cache takes precedence.
        connection.execute(
            """
            INSERT OR IGNORE INTO priority_turns (
                source_path, turn_id, thread_id, pricing_model, requested_tier,
                trace_timestamp_utc, source_row_id
            )
            SELECT source_path, trim(turn_id, '"'), trim(thread_id, '"'),
                   pricing_model, requested_tier, trace_timestamp_utc, source_row_id
            FROM priority_turns
            WHERE substr(turn_id, 1, 1) = '"' AND substr(turn_id, -1, 1) = '"'
              AND length(turn_id) > 2
            """
        )
        connection.execute(
            """DELETE FROM priority_turns
            WHERE substr(turn_id, 1, 1) = '"' AND substr(turn_id, -1, 1) = '"'
              AND length(turn_id) > 2"""
        )

    def connect(self) -> sqlite3.Connection:
        connection = sqlite3.connect(self.path, timeout=30)
        connection.row_factory = sqlite3.Row
        return connection

    @contextmanager
    def history_reader(self) -> Iterator[sqlite3.Connection]:
        # Quota history follows indexes into many scattered observation and usage
        # pages. Map up to 1 GiB on demand and release the mapping after each read.
        with closing(self.connect()) as connection:
            if sys.maxsize > 2**32:
                connection.execute("PRAGMA mmap_size = 1073741824")
            yield connection

    def file_is_current(self, source_file: str, mtime_ns: int, size_bytes: int) -> bool:
        with self.connect() as connection:
            row = connection.execute(
                "SELECT mtime_ns, size_bytes FROM file_state WHERE source_file = ?",
                (source_file,),
            ).fetchone()
        return bool(
            row
            and row["mtime_ns"] == mtime_ns
            and row["size_bytes"] == size_bytes
        )

    def file_fingerprints(self) -> dict[str, tuple[int, int]]:
        """Load scan checkpoints once instead of opening a connection per file."""
        with self.connect() as connection:
            return {
                str(row["source_file"]): (int(row["mtime_ns"]), int(row["size_bytes"]))
                for row in connection.execute(
                    "SELECT source_file, mtime_ns, size_bytes FROM file_state"
                )
            }

    def get_file_state(self, source_file: str) -> dict[str, Any] | None:
        with self.connect() as connection:
            row = connection.execute(
                "SELECT * FROM file_state WHERE source_file = ?", (source_file,)
            ).fetchone()
        return dict(row) if row else None

    def get_moved_file_state(self, source_file: str) -> dict[str, Any] | None:
        """Recover confirmed ownership for a headerless archived rollout."""
        filename = Path(source_file).name
        with self.connect() as connection:
            rows = connection.execute(
                "SELECT * FROM file_state WHERE session_id IS NOT NULL AND source_file != ?",
                (source_file,),
            ).fetchall()
        matches = [
            row for row in rows
            if Path(str(row["source_file"])).name == filename
            and str(row["session_id"]).casefold() in filename.casefold()
        ]
        return dict(matches[0]) if len(matches) == 1 else None

    def prepare_scanner_version(self, version: str) -> bool:
        """Force existing sources to reparse while retaining unavailable history."""
        with self.connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            row = connection.execute(
                "SELECT value FROM metadata WHERE key = 'scanner_parser_version'"
            ).fetchone()
            if row and str(row["value"]) == version:
                return False
            connection.execute("UPDATE file_state SET mtime_ns = -1, append_safe = 0")
            connection.execute(
                """
                INSERT INTO metadata(key, value) VALUES ('scanner_parser_version', ?)
                ON CONFLICT(key) DO UPDATE SET value=excluded.value
                """,
                (version,),
            )
        return True

    @staticmethod
    def _event_list(events: Iterable[dict[str, Any]]) -> list[dict[str, Any]]:
        defaults = {
            "estimated_work_seconds": None,
            "session_id": None,
            "ordinal": None,
            "is_subagent": 0,
            "is_sidechat": 0,
            "session_service_tier": None,
            "project_key": None,
            "project_path": None,
            "workspace_root": None,
            "working_directory": None,
        }
        return [{**defaults, **event} for event in events]

    @staticmethod
    def _remove_missing_file_states(connection: sqlite3.Connection, alias_paths: list[str]) -> None:
        missing = []
        for path in alias_paths:
            try:
                if not Path(path).exists():
                    missing.append((path,))
            except OSError:
                # An unreadable source may return; keep its parser state.
                continue
        connection.executemany("DELETE FROM file_state WHERE source_file = ?", missing)

    @staticmethod
    def _merge_session_aliases(
        connection: sqlite3.Connection, *, session_id: str | None, source_file: str
    ) -> None:
        if not session_id:
            return
        aliases = connection.execute(
            """
            SELECT source_file FROM file_state
            WHERE session_id = ? AND source_file != ?
            """,
            (session_id, source_file),
        ).fetchall()
        alias_paths = [str(row["source_file"]) for row in aliases]
        connection.executemany(
            """UPDATE usage_events SET source_file = ? WHERE source_file = ?
            AND (session_id = ? OR session_id IS NULL)""",
            [(source_file, path, session_id) for path in alias_paths],
        )
        # Multiple physical rollouts can share one session. Keep their offsets
        # independently so each scan does not invalidate the other live files.
        Database._remove_missing_file_states(connection, alias_paths)

    @staticmethod
    def _merge_filename_aliases(
        connection: sqlite3.Connection, *, session_id: str | None, source_file: str
    ) -> None:
        if not session_id:
            return
        filename = Path(source_file).name
        if session_id.casefold() not in filename.casefold():
            return
        # Walk distinct paths via idx_usage_source_file, skipping all calls
        # from the same file. Keep Path.name as the exact platform-specific test.
        rows = connection.execute(
            """
            WITH RECURSIVE files(path) AS (
                SELECT MIN(source_file) FROM usage_events
                UNION ALL
                SELECT (SELECT MIN(source_file) FROM usage_events WHERE source_file > files.path)
                FROM files WHERE path IS NOT NULL
            )
            SELECT path AS source_file FROM files
            WHERE path != :source AND instr(path, :filename)
            UNION
            SELECT source_file FROM file_state
            WHERE source_file != :source AND instr(source_file, :filename)
            """,
            {"source": source_file, "filename": filename},
        ).fetchall()
        aliases = [
            str(row["source_file"])
            for row in rows
            if Path(str(row["source_file"])).name == filename
        ]
        connection.executemany(
            "UPDATE usage_events SET source_file = ? WHERE source_file = ?",
            [(source_file, path) for path in aliases],
        )
        Database._remove_missing_file_states(connection, aliases)

    @staticmethod
    def _merge_event_aliases(
        connection: sqlite3.Connection,
        *,
        session_id: str | None,
        source_file: str,
        event_list: list[dict[str, Any]],
    ) -> None:
        # Keep the first stored ID and price reference across metadata imports,
        # archive moves and fallback line-number changes. Explicitly different
        # sessions may have inherited the same response and stay separate.
        for event in event_list:
            parameters = {"session_id": session_id, "source_file": source_file, **event}
            existing = connection.execute(
                "SELECT * FROM usage_events WHERE event_id = :event_id", parameters
            ).fetchone()
            if existing is None:
                matches = connection.execute(
                    # Keep the response and fallback lookups separate so a NULL
                    # turn_id cannot make SQLite scan every legacy fallback row.
                    """
                    SELECT * FROM usage_events
                    INDEXED BY idx_usage_response_id
                    WHERE response_id = :response_id
                      AND (session_id = :session_id OR session_id IS NULL)
                    UNION ALL
                    SELECT * FROM usage_events
                    INDEXED BY idx_usage_fallback_identity
                    WHERE response_id IS NULL
                      AND (session_id = :session_id OR session_id IS NULL)
                      AND :ordinal IS NOT NULL AND ordinal IS NOT NULL
                      AND (session_id = :session_id OR source_file = :source_file)
                      AND timestamp_utc = :timestamp_utc
                      AND turn_id IS :turn_id
                      AND (source_kind = :source_kind OR
                           source_kind = 'token_count_fallback')
                      AND input_tokens = :input_tokens
                      AND output_tokens = :output_tokens
                      AND total_tokens = :total_tokens
                      AND (:model IS NULL OR model IS NULL OR model = :model)
                    LIMIT 2
                    """,
                    parameters,
                ).fetchall()
                if len(matches) == 1:
                    existing = matches[0]
            if existing is not None:
                event["event_id"] = str(existing["event_id"])

    @staticmethod
    def _mark_superseded_events(
        connection: sqlite3.Connection,
        *,
        source_file: str,
        session_id: str | None,
        event_list: list[dict[str, Any]],
        superseded_events: Iterable[dict[str, Any]],
        copied_history_before_ordinal: int | None,
        scanned_at: str,
    ) -> None:
        # Exclusions affect totals only; original usage and price snapshots are
        # retained, and a later confirmed import can reactivate the request.
        accepted = {event["event_id"] for event in event_list}
        superseded = Database._event_list(superseded_events)
        Database._merge_event_aliases(
            connection, source_file=source_file, session_id=session_id, event_list=superseded
        )
        upsert = """INSERT INTO usage_event_exclusions(event_id, reason, active, detected_at)
            VALUES (?, ?, 1, ?) ON CONFLICT(event_id) DO UPDATE SET
            reason=excluded.reason, active=1, detected_at=excluded.detected_at"""
        connection.executemany(
            upsert,
            [(event["event_id"], "superseded_fallback", scanned_at)
             for event in superseded if event["event_id"] not in accepted],
        )
        if session_id and copied_history_before_ordinal is not None:
            connection.execute(
                """INSERT INTO usage_event_exclusions(event_id, reason, active, detected_at)
                SELECT event_id, 'copied_subagent_history', 1, ? FROM usage_events
                WHERE ordinal < ? AND
                    (session_id = ? OR (session_id IS NULL AND source_file = ?))
                ON CONFLICT(event_id) DO UPDATE SET
                    reason=excluded.reason, active=1, detected_at=excluded.detected_at""",
                (scanned_at, copied_history_before_ordinal, session_id, source_file),
            )

    @staticmethod
    def _insert_events(
        connection: sqlite3.Connection,
        event_list: list[dict[str, Any]],
    ) -> None:
        event_list = [dict(event, estimated_work_seconds=event.get("estimated_work_seconds"))
                      for event in event_list]
        connection.executemany(
            """
            INSERT INTO usage_events (
                event_id, source_file, session_id, ordinal, is_subagent, is_sidechat,
                source_kind, timestamp_utc, local_date,
                model, turn_id, response_id, estimated_work_seconds, input_tokens, cached_input_tokens,
                cache_write_input_tokens, output_tokens, reasoning_output_tokens, total_tokens,
                session_service_tier, service_tier, tier_source, pricing_model, project_key, project_path,
                workspace_root, working_directory
            ) VALUES (
                :event_id, :source_file, :session_id, :ordinal, :is_subagent, :is_sidechat,
                :source_kind, :timestamp_utc, :local_date,
                :model, :turn_id, :response_id, :estimated_work_seconds, :input_tokens, :cached_input_tokens,
                :cache_write_input_tokens, :output_tokens, :reasoning_output_tokens,
                :total_tokens, :session_service_tier, :service_tier, :tier_source,
                :pricing_model, :project_key,
                :project_path, :workspace_root, :working_directory
            )
            ON CONFLICT(event_id) DO UPDATE SET
                source_file=excluded.source_file,
                session_id=COALESCE(excluded.session_id, usage_events.session_id),
                ordinal=excluded.ordinal,
                is_subagent=CASE
                    WHEN MAX(excluded.is_sidechat, usage_events.is_sidechat) = 1 THEN 0
                    ELSE MAX(excluded.is_subagent, usage_events.is_subagent) END,
                is_sidechat=MAX(excluded.is_sidechat, usage_events.is_sidechat),
                source_kind=excluded.source_kind,
                timestamp_utc=excluded.timestamp_utc,
                local_date=excluded.local_date,
                model=COALESCE(excluded.model, usage_events.model),
                turn_id=COALESCE(excluded.turn_id, usage_events.turn_id),
                response_id=COALESCE(excluded.response_id, usage_events.response_id),
                estimated_work_seconds=COALESCE(
                    excluded.estimated_work_seconds, usage_events.estimated_work_seconds),
                input_tokens=excluded.input_tokens,
                cached_input_tokens=excluded.cached_input_tokens,
                cache_write_input_tokens=excluded.cache_write_input_tokens,
                output_tokens=excluded.output_tokens,
                reasoning_output_tokens=excluded.reasoning_output_tokens,
                total_tokens=excluded.total_tokens,
                session_service_tier=COALESCE(
                    excluded.session_service_tier, usage_events.session_service_tier),
                service_tier=CASE WHEN excluded.service_tier = 'unknown'
                    THEN usage_events.service_tier ELSE excluded.service_tier END,
                tier_source=COALESCE(excluded.tier_source, usage_events.tier_source),
                pricing_model=CASE WHEN excluded.service_tier = 'unknown'
                    AND usage_events.service_tier = 'priority'
                    THEN COALESCE(usage_events.pricing_model, excluded.pricing_model)
                    ELSE COALESCE(excluded.pricing_model, usage_events.pricing_model) END,
                project_key=COALESCE(excluded.project_key, usage_events.project_key),
                project_path=COALESCE(excluded.project_path, usage_events.project_path),
                workspace_root=COALESCE(excluded.workspace_root, usage_events.workspace_root),
                working_directory=COALESCE(
                    excluded.working_directory, usage_events.working_directory)
            """,
            event_list,
        )
        connection.executemany(
            """UPDATE usage_event_exclusions SET active = 0 WHERE event_id = ?
            AND (? != 'token_count_fallback' OR reason != 'superseded_fallback')""",
            [(event["event_id"], event["source_kind"]) for event in event_list],
        )
        connection.executemany(
            "INSERT OR IGNORE INTO tier_classification_pending(event_id) VALUES (?)",
            [(event["event_id"],) for event in event_list],
        )

    @staticmethod
    def _save_file_state(
        connection: sqlite3.Connection,
        *,
        source_file: str,
        session_id: str | None,
        mtime_ns: int,
        size_bytes: int,
        event_count: int,
        parse_errors: int,
        scanned_at: str,
        parser_mode: str,
        parser_state_json: str | None,
        append_safe: bool,
    ) -> None:
        connection.execute(
            """
            INSERT INTO file_state (
                source_file, session_id, mtime_ns, size_bytes, event_count,
                parse_errors, scanned_at, parser_mode, parser_state_json, append_safe
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(source_file) DO UPDATE SET
                session_id=excluded.session_id,
                mtime_ns=excluded.mtime_ns,
                size_bytes=excluded.size_bytes,
                event_count=excluded.event_count,
                parse_errors=excluded.parse_errors,
                scanned_at=excluded.scanned_at,
                parser_mode=excluded.parser_mode,
                parser_state_json=excluded.parser_state_json,
                append_safe=excluded.append_safe
            """,
            (
                source_file,
                session_id,
                mtime_ns,
                size_bytes,
                event_count,
                parse_errors,
                scanned_at,
                parser_mode,
                parser_state_json,
                int(append_safe),
            ),
        )

    def replace_file_events(
        self,
        *,
        source_file: str,
        mtime_ns: int,
        size_bytes: int,
        events: Iterable[dict[str, Any]],
        parse_errors: int,
        scanned_at: str,
        session_id: str | None = None,
        parser_mode: str = "none",
        parser_state_json: str | None = None,
        append_safe: bool = False,
        superseded_events: Iterable[dict[str, Any]] = (),
        copied_history_before_ordinal: int | None = None,
    ) -> int:
        """Merge a full parse without treating absent log rows as deleted usage."""
        event_list = self._event_list(events)
        with self.connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            self._merge_filename_aliases(
                connection, session_id=session_id, source_file=source_file
            )
            self._merge_session_aliases(
                connection, session_id=session_id, source_file=source_file
            )
            self._merge_event_aliases(
                connection,
                session_id=session_id,
                source_file=source_file,
                event_list=event_list,
            )
            self._insert_events(connection, event_list)
            self._mark_superseded_events(
                connection, source_file=source_file, session_id=session_id,
                event_list=event_list, superseded_events=superseded_events,
                copied_history_before_ordinal=copied_history_before_ordinal,
                scanned_at=scanned_at,
            )
            self._save_file_state(
                connection,
                source_file=source_file,
                session_id=session_id,
                mtime_ns=mtime_ns,
                size_bytes=size_bytes,
                event_count=len(event_list),
                parse_errors=parse_errors,
                scanned_at=scanned_at,
                parser_mode=parser_mode,
                parser_state_json=parser_state_json,
                append_safe=append_safe,
            )
        return len(event_list)

    def append_file_events(
        self,
        *,
        source_file: str,
        session_id: str | None,
        mtime_ns: int,
        size_bytes: int,
        events: Iterable[dict[str, Any]],
        parse_errors: int,
        scanned_at: str,
        parser_mode: str,
        parser_state_json: str | None,
        append_safe: bool,
        superseded_events: Iterable[dict[str, Any]] = (),
        copied_history_before_ordinal: int | None = None,
    ) -> int:
        event_list = self._event_list(events)
        with self.connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            self._merge_filename_aliases(
                connection, session_id=session_id, source_file=source_file
            )
            self._merge_session_aliases(
                connection, session_id=session_id, source_file=source_file
            )
            self._merge_event_aliases(
                connection,
                session_id=session_id,
                source_file=source_file,
                event_list=event_list,
            )
            self._insert_events(connection, event_list)
            self._mark_superseded_events(
                connection, source_file=source_file, session_id=session_id,
                event_list=event_list, superseded_events=superseded_events,
                copied_history_before_ordinal=copied_history_before_ordinal,
                scanned_at=scanned_at,
            )
            event_count = int(
                connection.execute(
                    "SELECT COUNT(*) FROM usage_events WHERE source_file = ?", (source_file,)
                ).fetchone()[0]
            )
            self._save_file_state(
                connection,
                source_file=source_file,
                session_id=session_id,
                mtime_ns=mtime_ns,
                size_bytes=size_bytes,
                event_count=event_count,
                parse_errors=parse_errors,
                scanned_at=scanned_at,
                parser_mode=parser_mode,
                parser_state_json=parser_state_json,
                append_safe=append_safe,
            )
        return len(event_list)

    def set_metadata(self, key: str, value: str) -> None:
        self.set_metadata_many({key: value})

    def set_metadata_many(self, values: dict[str, str]) -> None:
        with self.connect() as connection:
            connection.executemany(
                """
                INSERT INTO metadata(key, value) VALUES (?, ?)
                ON CONFLICT(key) DO UPDATE SET value=excluded.value
                """,
                values.items(),
            )

    def get_metadata(self, key: str) -> str | None:
        with self.connect() as connection:
            row = connection.execute("SELECT value FROM metadata WHERE key = ?", (key,)).fetchone()
        return str(row["value"]) if row else None

    def claim_pricing_refresh(self, now: datetime) -> bool:
        """Coordinate catalog retries across processes sharing this database."""
        with self.connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            row = connection.execute(
                "SELECT value FROM metadata WHERE key = 'models_dev_last_attempt'"
            ).fetchone()
            if row:
                elapsed = (now - datetime.fromisoformat(row["value"])).total_seconds()
                if 0 <= elapsed < 15 * 60:
                    return False
            connection.execute(
                "INSERT INTO metadata(key, value) VALUES ('models_dev_last_attempt', ?) "
                "ON CONFLICT(key) DO UPDATE SET value=excluded.value", (now.isoformat(),),
            )
        return True

    def claim_daily_pricing_refresh(self, day: str, timezone: str) -> bool:
        with self.connect() as connection:
            result = connection.execute(
                """
                INSERT INTO metadata(key, value) VALUES (?, ?)
                ON CONFLICT(key) DO UPDATE SET value=excluded.value
                WHERE metadata.value != excluded.value
                """,
                (f"pricing_startup_refresh_day:{timezone}", day),
            )
        return result.rowcount > 0

    def get_trace_state(self, source_path: str) -> dict[str, Any] | None:
        with self.connect() as connection:
            row = connection.execute(
                "SELECT * FROM trace_state WHERE source_path = ?", (source_path,)
            ).fetchone()
        return dict(row) if row else None

    def save_priority_trace(
        self,
        *,
        source_path: str,
        source_identity: str,
        last_row_id: int,
        coverage_start_utc: str | None,
        coverage_end_utc: str | None,
        scanned_at: str,
        turns: Iterable[dict[str, Any]],
        reset: bool,
    ) -> None:
        tier_requests = []
        model_requests = []
        for turn in turns:
            if turn["requested_tier"] == "unknown":
                model_requests.append(turn)
            else:
                tier_requests.append(turn)
        with self.connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            insert_turn = """
                INSERT INTO priority_turns (
                    source_path, turn_id, thread_id, pricing_model, requested_tier,
                    trace_timestamp_utc, source_row_id
                ) VALUES (
                    :source_path, :turn_id, :thread_id, :pricing_model, :requested_tier,
                    :trace_timestamp_utc, :source_row_id
                )
            """
            upsert = insert_turn + """
                ON CONFLICT(source_path, turn_id) DO UPDATE SET
                    thread_id=excluded.thread_id,
                    pricing_model=COALESCE(excluded.pricing_model, priority_turns.pricing_model),
                    requested_tier=excluded.requested_tier,
                    trace_timestamp_utc=excluded.trace_timestamp_utc,
                    source_row_id=excluded.source_row_id
            """
            if not reset:
                upsert += (
                    " WHERE excluded.source_row_id >= priority_turns.source_row_id"
                    " OR priority_turns.requested_tier = 'unknown'"
                )
            connection.executemany(upsert, tier_requests)
            # A request without a tier supplies the model even if the tier was
            # recorded separately. Keep the tier's chronology and model evidence.
            connection.executemany(
                insert_turn + """
                ON CONFLICT(source_path, turn_id) DO UPDATE SET
                    pricing_model=excluded.pricing_model
                WHERE priority_turns.pricing_model IS NULL
                """,
                reversed(model_requests),
            )
            if reset:
                connection.execute("DELETE FROM metadata WHERE key = 'tier_classification_source'")
            else:
                # A newly parsed trace can correct any older request in the turn.
                connection.executemany(
                    """INSERT OR IGNORE INTO tier_classification_pending(event_id)
                    SELECT event_id FROM usage_events WHERE turn_id = ?""",
                    [(turn["turn_id"],) for turn in tier_requests + model_requests],
                )
            if coverage_start_utc and coverage_end_utc:
                inserted = connection.execute(
                    """
                    INSERT OR IGNORE INTO trace_coverage (
                        source_path, source_identity, coverage_start_utc,
                        coverage_end_utc, scanned_at
                    ) VALUES (?, ?, ?, ?, ?)
                    """,
                    (
                        source_path,
                        source_identity,
                        coverage_start_utc,
                        coverage_end_utc,
                        scanned_at,
                    ),
                ).rowcount
                if inserted and not reset:
                    # Extra coverage changes absence-based evidence only for
                    # previously unclassified calls with a valid turn ID.
                    connection.execute(
                        """INSERT OR IGNORE INTO tier_classification_pending(event_id)
                        SELECT event_id FROM usage_events
                        WHERE tier_source IS NULL AND turn_id IS NOT NULL AND turn_id != ''
                          AND timestamp_utc BETWEEN ? AND ?""",
                        (coverage_start_utc, coverage_end_utc),
                    )
            connection.execute(
                """
                INSERT INTO trace_state (
                    source_path, source_identity, last_row_id, coverage_start_utc,
                    coverage_end_utc, scanned_at
                ) VALUES (?, ?, ?, ?, ?, ?)
                ON CONFLICT(source_path) DO UPDATE SET
                    source_identity=excluded.source_identity,
                    last_row_id=excluded.last_row_id,
                    coverage_start_utc=excluded.coverage_start_utc,
                    coverage_end_utc=excluded.coverage_end_utc,
                    scanned_at=excluded.scanned_at
                """,
                (
                    source_path,
                    source_identity,
                    last_row_id,
                    coverage_start_utc,
                    coverage_end_utc,
                    scanned_at,
                ),
            )

    def classify_service_tiers(
        self,
        *,
        source_path: str,
        coverage_start_utc: str | None,
        coverage_end_utc: str | None,
        incremental: bool = False,
    ) -> dict[str, int]:
        with self.connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            previous = connection.execute(
                "SELECT value FROM metadata WHERE key = 'tier_classification_source'"
            ).fetchone()
            event_source = "usage_events AS event"
            if incremental and previous and previous["value"] == source_path:
                # Put the worklist first even when SQLite has no statistics for
                # its size. Persist it alongside each write so retries are safe.
                event_source = (
                    "tier_classification_pending AS pending CROSS JOIN usage_events AS event "
                    "ON event.event_id = pending.event_id"
                )
            connection.execute(
                f"""
                WITH evidence AS MATERIALIZED (
                    SELECT
                        event.event_id,
                        event.model,
                        event.session_service_tier,
                        trace.requested_tier,
                        trace.pricing_model AS trace_model,
                        CASE
                            WHEN trace.requested_tier IN ('standard', 'priority') THEN 3
                            WHEN event.session_service_tier IN ('standard', 'priority') THEN 2
                            WHEN event.turn_id IS NOT NULL AND event.turn_id != ''
                                AND EXISTS (
                                    SELECT 1 FROM trace_coverage AS coverage
                                    WHERE coverage.source_path = ?
                                      AND event.timestamp_utc >= coverage.coverage_start_utc
                                      AND event.timestamp_utc <= coverage.coverage_end_utc
                                ) THEN 1
                            ELSE 0
                        END AS evidence_level
                    FROM {event_source}
                    LEFT JOIN priority_turns AS trace
                      ON trace.source_path = ?
                     AND trace.turn_id = event.turn_id
                ), targets AS (
                    SELECT
                        event_id,
                        CASE evidence_level
                            WHEN 3 THEN requested_tier
                            WHEN 2 THEN session_service_tier
                            WHEN 1 THEN 'standard'
                            ELSE 'unknown'
                        END AS new_tier,
                        CASE evidence_level
                            WHEN 3 THEN 'logs_2_request'
                            WHEN 2 THEN 'session_settings'
                            WHEN 1 THEN 'logs_2_absence'
                            ELSE NULL
                        END AS new_source,
                        CASE WHEN evidence_level = 3 OR NULLIF(TRIM(model), '') IS NULL
                            THEN COALESCE(trace_model, model)
                            ELSE model
                        END AS new_model
                    FROM evidence
                )
                UPDATE usage_events AS event
                SET service_tier = target.new_tier,
                    tier_source = target.new_source,
                    pricing_model = target.new_model
                FROM targets AS target
                WHERE target.event_id = event.event_id
                  AND (event.service_tier IS NOT target.new_tier
                       OR event.tier_source IS NOT target.new_source
                       OR event.pricing_model IS NOT target.new_model)
                """,
                (source_path, source_path),
            )
            connection.execute("DELETE FROM tier_classification_pending")
            connection.execute(
                """INSERT INTO metadata(key, value) VALUES ('tier_classification_source', ?)
                ON CONFLICT(key) DO UPDATE SET value=excluded.value
                WHERE metadata.value IS NOT excluded.value""",
                (source_path,),
            )
            tiers, counts = self._tier_counts(connection)
        # Only publish counts after the classification transaction commits.
        self._tiers = tiers
        return counts

    def _tier_counts(
        self, connection: sqlite3.Connection,
    ) -> tuple[tuple[str, int, dict[str, int]], dict[str, int]]:
        hour = datetime.now(UTC).isoformat()[:13]
        version = connection.execute(
            "SELECT COALESCE(SUM(version), 0) FROM quota_usage_hours WHERE hour < ?", (hour,)
        ).fetchone()[0]
        cached = self._tiers
        if not cached or cached[:2] != (hour, version):
            earlier = {"standard": 0, "priority": 0, "unknown": 0}
            earlier.update(connection.execute(
                "SELECT service_tier, COUNT(*) FROM reportable_usage_events "
                "WHERE timestamp_utc < ? GROUP BY service_tier", (hour,)
            ))
            cached = hour, version, earlier
        counts = cached[2].copy()
        # GROUP BY service_tier here would scan the entire tier index to avoid
        # sorting. Read just the current hour through idx_usage_timestamp.
        for (tier,) in connection.execute(
            "SELECT service_tier FROM reportable_usage_events WHERE timestamp_utc >= ?", (hour,)
        ):
            counts[tier] = counts.get(tier, 0) + 1
        return cached, counts

    def report_versions(self, hour: str) -> tuple[int | None, tuple]:
        """Version the current UTC hour separately from earlier usage and rates."""
        with self.history_reader() as connection:
            current, *earlier = connection.execute("""
                SELECT (SELECT version FROM quota_usage_hours WHERE hour = ?),
                       (SELECT SUM(version) FROM quota_usage_hours WHERE hour < ?),
                       (SELECT MAX(id) FROM price_revisions),
                       (SELECT value FROM metadata WHERE key=?),
                       (SELECT value FROM metadata WHERE key=?)
            """, (hour, hour, SPEED_CACHE_KEY, CREDIT_CACHE_KEY)).fetchone()
        return current, (hour, *earlier)

    def fetch_events(
        self,
        start: str | None = None,
        end: str | None = None,
        project_key: str | None = None,
        *, start_at: str | None = None, end_before: str | None = None,
        session_ids: set[str] | None = None, report_only: bool = False,
    ) -> list[dict[str, Any]]:
        clauses: list[str] = [
            ("NOT EXISTS (SELECT 1 FROM usage_event_exclusions x "
             "WHERE x.event_id = usage_events.event_id AND x.active = 1)")
        ]
        values: list[str] = []
        if start:
            clauses.append("local_date >= ?")
            values.append(start)
        if end:
            clauses.append("local_date <= ?")
            values.append(end)
        if start_at:
            clauses.append("timestamp_utc >= ?")
            values.append(start_at)
        if end_before:
            clauses.append("timestamp_utc < ?")
            values.append(end_before)
        if project_key == "unknown":
            clauses.append("(project_key IS NULL OR project_key = '')")
        elif project_key:
            clauses.append("project_key = ?")
            values.append(project_key)
        if session_ids is not None:
            # Keep the session_id index usable, even for a tree larger than
            # SQLite's parameter limit. Legacy logs fall back to file:<path>.
            matches = "session_id IN (SELECT value FROM json_each(?))"
            values.append(json.dumps(sorted(session_ids)))
            files = [key[5:] for key in session_ids if key.startswith("file:")]
            if files:
                matches += """ OR ((session_id IS NULL OR session_id = '') AND
                    COALESCE(NULLIF(source_file, ''), usage_events.event_id)
                        IN (SELECT value FROM json_each(?)))"""
                values.append(json.dumps(files))
            clauses.append(f"({matches})")
        where = f"WHERE {' AND '.join(clauses)}" if clauses else ""
        fields, source = "*", "usage_events"
        if report_only:
            # Read immutable snapshots in the same traversal as the calls.
            # A new call can still be awaiting capture, so keep unmatched rows.
            source += " LEFT JOIN event_price_snapshots AS s USING(event_id)"
            fields = """event_id, session_id, is_subagent, is_sidechat,
                CASE WHEN session_id IS NULL OR session_id = '' THEN source_file END AS source_file,
                timestamp_utc, local_date, model, pricing_model, service_tier, input_tokens,
                cached_input_tokens, cache_write_input_tokens, output_tokens, reasoning_output_tokens,
                estimated_work_seconds, project_key, project_path,
                s.revision_id, s.captured_at, s.inferred"""
        query = f"SELECT {fields} FROM {source} {where} ORDER BY timestamp_utc, usage_events.rowid"
        with self.history_reader() as connection:
            cursor = connection.cursor()
            cursor.row_factory = None
            cursor.execute(query, values)
            columns = tuple(column[0] for column in cursor.description)
            # sqlite3.Row performs a name lookup per column when converted to a
            # dict; pair tuple values with the shared column names instead.
            return [dict(zip(columns, row)) for row in cursor]

    def project_identity(self, project_key: str) -> dict[str, str | None] | None:
        if project_key == "unknown":
            where = "project_key IS NULL OR project_key = ''"
            values: tuple[str, ...] = ()
        else:
            where = "project_key = ?"
            values = (project_key,)
        with self.connect() as connection:
            row = connection.execute(
                f"""
                SELECT project_key, project_path
                FROM usage_events
                WHERE {where}
                LIMIT 1
                """,
                values,
            ).fetchone()
        return dict(row) if row else None

    def record_price_revision(self, payload: dict, observed_at: str) -> None:
        encoded = json.dumps(payload, ensure_ascii=False, sort_keys=True)
        with self.connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            latest = connection.execute(
                "SELECT payload_json FROM price_revisions ORDER BY id DESC LIMIT 1"
            ).fetchone()
            if not latest or latest["payload_json"] != encoded:
                connection.execute(
                    "INSERT INTO price_revisions(observed_at, payload_json) VALUES (?, ?)",
                    (observed_at, encoded),
                )

    def capture_price_snapshots(self, *, pending_only: bool = False) -> None:
        """Pin each request to our last observed price at its timestamp, once only.

        Older imports use the earliest available price and are explicitly inferred.
        Snapshots survive source reparsing, archiving, deletion and price changes.
        """
        with self.connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            if connection.execute("SELECT 1 FROM price_revisions LIMIT 1").fetchone() is None:
                # A later price refresh can snapshot the outstanding events.
                return
            event_source = (
                "price_snapshot_pending AS p CROSS JOIN usage_events AS e ON e.event_id = p.event_id"
                if pending_only else "usage_events AS e"
            )
            connection.execute(
                f"""INSERT OR IGNORE INTO event_price_snapshots
                (event_id, revision_id, captured_at, inferred)
                SELECT e.event_id,
                    COALESCE((SELECT id FROM price_revisions
                        WHERE julianday(observed_at) <= julianday(e.timestamp_utc)
                        ORDER BY id DESC LIMIT 1),
                        (SELECT id FROM price_revisions ORDER BY id LIMIT 1)),
                    ?, CASE WHEN julianday(e.timestamp_utc) <
                        (SELECT julianday(observed_at) FROM price_revisions ORDER BY id LIMIT 1)
                        THEN 1 ELSE 0 END
                FROM {event_source} LEFT JOIN event_price_snapshots s ON s.event_id = e.event_id
                WHERE s.event_id IS NULL""",
                (datetime.now(UTC).isoformat(),),
            )
            connection.execute("DELETE FROM price_snapshot_pending")

    def price_snapshot_data(
        self, event_ids: list[str], *, revision_ids: set[int] | None = None,
    ) -> tuple[dict, dict]:
        # Query the bounded selection in chunks to stay below SQLite's variable limit.
        snapshots, revisions = {}, {}
        with self.history_reader() as connection:
            for offset in range(0, len(event_ids), 500):
                chunk = event_ids[offset:offset + 500]
                marks = ",".join("?" for _ in chunk)
                for row in connection.execute(
                    f"SELECT * FROM event_price_snapshots WHERE event_id IN ({marks})", chunk,
                ):
                    snapshots[row["event_id"]] = dict(row)
            needed = {row["revision_id"] for row in snapshots.values()}
            needed.update(revision_ids or ())
            for revision in needed:
                row = connection.execute(
                    "SELECT * FROM price_revisions WHERE id = ?", (revision,),
                ).fetchone()
                revisions[revision] = dict(row)
        return snapshots, revisions

    def first_model_price_revision(self, model: str) -> dict | None:
        path = '$.models.' + json.dumps(model)
        with self.connect() as connection:
            row = connection.execute(
                """SELECT * FROM price_revisions
                WHERE json_extract(payload_json, ?) IS NOT NULL
                  AND json_extract(payload_json, ?) IS NOT NULL
                ORDER BY id LIMIT 1""",
                (path + '.api_usd.input', path + '.api_usd.output'),
            ).fetchone()
        return dict(row) if row else None

    def save_session_titles(self, titles: dict[str, str]) -> bool:
        with self.connect() as connection:
            return connection.executemany(
                """INSERT INTO session_titles VALUES (?, ?) ON CONFLICT(session_id)
                DO UPDATE SET title = excluded.title
                WHERE session_titles.title IS NOT excluded.title""", titles.items(),
            ).rowcount > 0

    def session_titles(self) -> dict[str, str]:
        with self.connect() as connection:
            return dict(connection.execute("SELECT session_id, title FROM session_titles"))

    def save_session_metadata(self, metadata: dict[str, dict[str, Any]]) -> bool:
        rows = []
        for session_id, values in metadata.items():
            if not isinstance(session_id, str) or not session_id.strip():
                continue
            session_id = session_id.strip()
            parent = values.get("parent_session_id")
            parent = parent.strip() if isinstance(parent, str) else None
            if not parent or parent.casefold() == session_id.casefold():
                parent = None
            is_sidechat = bool(values.get("is_sidechat"))
            is_subagent = not is_sidechat and bool(values.get("is_subagent") or parent)
            rows.append((session_id, parent, int(is_subagent), int(is_sidechat)))
        with self.connect() as connection:
            return connection.executemany(
                """
                INSERT INTO session_metadata(
                    session_id, parent_session_id, is_subagent, is_sidechat
                ) VALUES (?, ?, ?, ?)
                ON CONFLICT(session_id) DO UPDATE SET
                    parent_session_id=COALESCE(
                        session_metadata.parent_session_id, excluded.parent_session_id
                    ),
                    is_subagent=CASE
                        WHEN MAX(session_metadata.is_sidechat, excluded.is_sidechat) = 1 THEN 0
                        ELSE MAX(session_metadata.is_subagent, excluded.is_subagent) END,
                    is_sidechat=MAX(session_metadata.is_sidechat, excluded.is_sidechat)
                WHERE (session_metadata.parent_session_id, session_metadata.is_subagent,
                       session_metadata.is_sidechat) IS NOT (
                    COALESCE(session_metadata.parent_session_id, excluded.parent_session_id),
                    CASE WHEN MAX(session_metadata.is_sidechat, excluded.is_sidechat) = 1 THEN 0
                         ELSE MAX(session_metadata.is_subagent, excluded.is_subagent) END,
                    MAX(session_metadata.is_sidechat, excluded.is_sidechat)
                )
                """,
                rows,
            ).rowcount > 0

    def session_metadata(self) -> dict[str, dict[str, Any]]:
        with self.connect() as connection:
            rows = connection.execute("SELECT * FROM session_metadata").fetchall()
        return {
            str(row["session_id"]): {
                "parent_session_id": row["parent_session_id"],
                "is_subagent": bool(row["is_subagent"]),
                "is_sidechat": bool(row["is_sidechat"]),
            }
            for row in rows
        }

    def date_bounds(self) -> tuple[str | None, str | None]:
        with self.connect() as connection:
            # Separate index walks can stop at the first visible row on either
            # end. Combining MIN and MAX scans every event and its exclusion.
            row = connection.execute(
                """SELECT
                    (SELECT local_date FROM reportable_usage_events ORDER BY local_date LIMIT 1),
                    (SELECT local_date FROM reportable_usage_events ORDER BY local_date DESC LIMIT 1)
                """
            ).fetchone()
        return row[0], row[1]

    def distinct_models(self) -> list[str]:
        # Seek past the previous model in idx_usage_report_model. DISTINCT
        # walks every call even when there are only a handful of models.
        with self.history_reader() as connection:
            rows = connection.execute(
                """
                WITH RECURSIVE candidate(model) AS (
                    SELECT MIN(COALESCE(pricing_model, model))
                    FROM usage_events WHERE COALESCE(pricing_model, model) > ''
                    UNION ALL
                    SELECT (SELECT MIN(COALESCE(pricing_model, model)) FROM usage_events
                            WHERE COALESCE(pricing_model, model) > candidate.model)
                    FROM candidate WHERE model IS NOT NULL
                )
                SELECT model FROM candidate
                WHERE model IS NOT NULL AND EXISTS (
                    SELECT 1 FROM reportable_usage_events AS event
                    WHERE COALESCE(event.pricing_model, event.model) = candidate.model
                )
                ORDER BY candidate.model
                """
            ).fetchall()
        return [str(row["model"]) for row in rows]

    def initialize_pricing_catalog(
        self, *, payload_json: str, source: str, fetched_at: str | None
    ) -> None:
        with self.connect() as connection:
            connection.execute(
                """
                INSERT OR IGNORE INTO pricing_catalog (
                    singleton, payload_json, source, fetched_at
                ) VALUES (1, ?, ?, ?)
                """,
                (payload_json, source, fetched_at),
            )

    def get_pricing_catalog(self) -> dict[str, Any]:
        with self.connect() as connection:
            row = connection.execute(
                "SELECT * FROM pricing_catalog WHERE singleton = 1"
            ).fetchone()
        if row is None:
            raise RuntimeError("pricing catalog is not initialized")
        return dict(row)

    def save_pricing_catalog(
        self,
        *,
        payload_json: str,
        source: str,
        fetched_at: str | None,
        refresh_attempted_at: str,
        refresh_error: str | None,
    ) -> None:
        with self.connect() as connection:
            connection.execute(
                """
                UPDATE pricing_catalog
                SET payload_json = ?, source = ?, fetched_at = ?,
                    refresh_attempted_at = ?, refresh_error = ?
                WHERE singleton = 1
                """,
                (payload_json, source, fetched_at, refresh_attempted_at, refresh_error),
            )

    def get_pricing_overrides(self) -> dict[str, dict[str, Any]]:
        with self.connect() as connection:
            rows = connection.execute("SELECT * FROM pricing_overrides ORDER BY model").fetchall()
        return {str(row["model"]): dict(row) for row in rows}

    def set_pricing_override(self, *, model: str, values: dict[str, str | None]) -> None:
        with self.connect() as connection:
            connection.execute(
                """
                INSERT INTO pricing_overrides (
                    model, input_usd, cached_input_usd, cache_write_usd,
                    output_usd, api_fast_multiplier, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(model) DO UPDATE SET
                    input_usd=excluded.input_usd,
                    cached_input_usd=excluded.cached_input_usd,
                    cache_write_usd=excluded.cache_write_usd,
                    output_usd=excluded.output_usd,
                    api_fast_multiplier=excluded.api_fast_multiplier,
                    updated_at=excluded.updated_at
                """,
                (
                    model,
                    values["input_usd"],
                    values["cached_input_usd"],
                    values["cache_write_usd"],
                    values["output_usd"],
                    values["api_fast_multiplier"],
                    values["updated_at"],
                ),
            )

    def delete_pricing_override(self, model: str) -> bool:
        with self.connect() as connection:
            cursor = connection.execute("DELETE FROM pricing_overrides WHERE model = ?", (model,))
        return bool(cursor.rowcount)

    def _trace_coverage_stats(self, connection: sqlite3.Connection) -> dict[str, Any]:
        rows = connection.execute(
            """
            SELECT coverage_start_utc, coverage_end_utc
            FROM trace_coverage
            ORDER BY coverage_start_utc, coverage_end_utc
            """
        ).fetchall()
        if not rows:
            return {
                "trace_coverage_intervals": 0,
                "max_trace_gap_hours": 0.0,
                "last_trace_coverage_end": None,
            }
        merged_end = datetime.fromisoformat(str(rows[0]["coverage_end_utc"]))
        max_gap_seconds = 0.0
        for row in rows[1:]:
            start = datetime.fromisoformat(str(row["coverage_start_utc"]))
            end = datetime.fromisoformat(str(row["coverage_end_utc"]))
            if start > merged_end:
                max_gap_seconds = max(max_gap_seconds, (start - merged_end).total_seconds())
            merged_end = max(merged_end, end)
        return {
            "trace_coverage_intervals": len(rows),
            "max_trace_gap_hours": round(max_gap_seconds / 3600, 2),
            "last_trace_coverage_end": merged_end.isoformat(),
        }

    def storage_stats(self) -> dict[str, Any]:
        with self.history_reader() as connection:
            # Read invalidation markers and aggregates from one SQLite snapshot.
            connection.execute("BEGIN")
            files = connection.execute(
                "SELECT COUNT(*) AS files, COALESCE(SUM(parse_errors), 0) AS parse_errors "
                "FROM file_state"
            ).fetchone()
            tiers, counts = self._tier_counts(connection)
            self._tiers = tiers
            # Trace imports only append intervals (INSERT OR IGNORE).
            latest = connection.execute(
                "SELECT COALESCE(MAX(rowid), 0) FROM trace_coverage"
            ).fetchone()[0]
            coverage = self._coverage
            if not coverage or coverage[0] != latest:
                coverage = latest, self._trace_coverage_stats(connection)
                self._coverage = coverage
        result = {
            "events": sum(counts.values()),
            "files": int(files["files"]),
            "parse_errors": int(files["parse_errors"]),
        }
        result.update({f"{tier}_events": count for tier, count in counts.items()})
        result.update(coverage[1])
        return result
