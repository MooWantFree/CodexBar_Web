-- SQLite layout shared with Codex Token Report 0.5.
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

CREATE TABLE IF NOT EXISTS session_quota_observations (
    observation_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    timestamp_utc TEXT NOT NULL,
    limit_id TEXT NOT NULL,
    limit_name TEXT,
    slot TEXT NOT NULL CHECK (slot IN ('primary', 'secondary')),
    used_percent REAL NOT NULL CHECK (used_percent BETWEEN 0 AND 100),
    window_minutes REAL NOT NULL CHECK (window_minutes > 0),
    resets_at TEXT NOT NULL,
    plan_type TEXT,
    source_kind TEXT NOT NULL,
    source_file TEXT NOT NULL,
    ordinal INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_quota_session_time
ON session_quota_observations(session_id, timestamp_utc DESC);
CREATE INDEX IF NOT EXISTS idx_session_quota_reset
ON session_quota_observations(limit_id, slot, window_minutes, resets_at);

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
