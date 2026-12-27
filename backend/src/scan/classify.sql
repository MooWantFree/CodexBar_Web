WITH evidence AS MATERIALIZED (
    SELECT
        event.{event_key} AS lookup_id,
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
        lookup_id,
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
WHERE target.lookup_id = event.{event_key}
  AND (event.service_tier IS NOT target.new_tier
       OR event.tier_source IS NOT target.new_source
       OR event.pricing_model IS NOT target.new_model)
