CREATE INDEX IF NOT EXISTS idx_usage_project ON usage_events(project_key);
CREATE INDEX IF NOT EXISTS idx_usage_session_id ON usage_events(session_id);
CREATE INDEX IF NOT EXISTS idx_usage_report_model ON usage_events(COALESCE(pricing_model, model),event_id);
CREATE INDEX IF NOT EXISTS idx_usage_report_tier ON usage_events(service_tier,event_id,timestamp_utc);
CREATE INDEX IF NOT EXISTS idx_usage_unclassified_time ON usage_events(timestamp_utc)
WHERE tier_source IS NULL AND turn_id IS NOT NULL AND turn_id != '';
CREATE INDEX IF NOT EXISTS idx_file_state_session_id ON file_state(session_id);
-- A candidate filter for archived rollouts. Exact basename and session checks
-- still run before a file is treated as an alias.
CREATE INDEX IF NOT EXISTS idx_usage_filename_suffix ON usage_events(substr(source_file,-18));
CREATE INDEX IF NOT EXISTS idx_file_filename_suffix ON file_state(substr(source_file,-18));

INSERT OR IGNORE INTO trace_coverage(source_path,source_identity,coverage_start_utc,coverage_end_utc,scanned_at)
SELECT source_path,source_identity,coverage_start_utc,coverage_end_utc,scanned_at FROM trace_state
WHERE coverage_start_utc IS NOT NULL AND coverage_end_utc IS NOT NULL;

-- Old loggers quoted the turn and thread IDs. Keep the normalized row on conflict.
INSERT OR IGNORE INTO priority_turns(source_path,turn_id,thread_id,pricing_model,requested_tier,trace_timestamp_utc,source_row_id)
SELECT source_path,trim(turn_id,'"'),trim(thread_id,'"'),pricing_model,requested_tier,trace_timestamp_utc,source_row_id
FROM priority_turns WHERE substr(turn_id,1,1)='"' AND substr(turn_id,-1,1)='"' AND length(turn_id)>2;
DELETE FROM priority_turns WHERE substr(turn_id,1,1)='"' AND substr(turn_id,-1,1)='"' AND length(turn_id)>2;
