import json
from datetime import UTC, datetime, timedelta

import pytest

from codex_token_report.db import Database
from codex_token_report.pricing import PriceCatalog
from codex_token_report.reports import build_report
from codex_token_report.request_timing import observe_request_timing
from codex_token_report.scanner import SessionScanner


def row(seconds, kind, **payload):
    stamp = datetime(2026, 11, 17, tzinfo=UTC) + timedelta(seconds=seconds)
    return {"timestamp": stamp.isoformat(), "type": kind, "payload": payload}


def start(seconds=0, turn="turn"):
    return row(seconds, "event_msg", type="task_started", turn_id=turn)


def usage(seconds, response="r1", turn="turn", output=100):
    return row(seconds, "token_usage_record", response_id=response, turn_id=turn,
               usage={"input_tokens": 100, "output_tokens": output, "reasoning_output_tokens": 50})


def observe(state, record):
    return observe_request_timing(state, record, record["payload"].get("turn_id", "turn"))


def test_hour_with_thirty_minutes_of_requests_excludes_tool_wait():
    state = {}
    observe(state, start())
    observe(state, row(599, "response_item", type="custom_tool_call", call_id="tool"))
    assert observe(state, usage(600)) == 600
    observe(state, row(2400, "response_item", type="custom_tool_call_output", call_id="tool"))
    assert observe(state, usage(3600, "r2")) == 1200


def test_parallel_tools_wait_for_last_result_and_keep_state_across_serialization():
    state = {}
    observe(state, start())
    for call in ["a", "b"]:
        observe(state, row(9, "response_item", type="function_call", call_id=call))
    assert observe(state, usage(10)) == 10
    state = json.loads(json.dumps(state))
    observe(state, row(20, "response_item", type="function_call_output", call_id="a"))
    observe(state, row(30, "response_item", type="function_call_output", call_id="b"))
    assert observe(state, usage(35, "r2")) == 5
    assert observe(state, usage(35, "r2")) == 5  # Duplicate does not reset the next interval.
    assert observe(state, usage(40, "r3")) == 5


def test_missing_boundaries_overlap_and_between_turn_idle_are_not_counted():
    state = {}
    assert observe(state, usage(10)) is None
    observe(state, start(20))
    observe(state, row(21, "response_item", type="custom_tool_call", call_id="tool"))
    assert observe(state, usage(25)) == 5
    assert observe(state, usage(30, "overlap")) is None
    observe(state, row(40, "response_item", type="custom_tool_call_output", call_id="unknown"))
    assert observe(state, usage(45, "missing")) is None
    observe(state, row(50, "event_msg", type="task_complete", turn_id="turn"))
    assert observe(state, usage(300, "late")) is None
    observe(state, start(400, "new"))
    assert observe(state, usage(410, "new", "new")) == 10


def test_clock_reversal_fallback_and_compaction_do_not_invent_time():
    state = {}
    observe(state, start(10))
    assert observe(state, usage(5)) is None
    observe(state, row(6, "compacted"))
    assert observe(state, usage(20, "r2")) is None
    observe(state, start(30, "fallback"))
    assert observe_request_timing(state, row(35, "event_msg", type="token_count"), "fallback") is None


def test_scanner_incremental_timing_survives_restart_and_database_roundtrip(tmp_path):
    home = tmp_path / ".codex"
    sessions = home / "sessions"
    sessions.mkdir(parents=True)
    path = sessions / "rollout.jsonl"
    records = [row(0, "session_meta", id="session"), start(),
               row(0, "turn_context", turn_id="turn", model="gpt-6.1-sol"),
               row(9, "response_item", type="custom_tool_call", call_id="tool"), usage(10)]
    path.write_text("".join(json.dumps(r) + "\n" for r in records), encoding="utf-8")
    db = Database(tmp_path / "data/usage.sqlite3")
    scanner = SessionScanner(codex_home=home, database=db, timezone="UTC")
    scanner.scan()
    assert db.fetch_events()[0]["estimated_work_seconds"] == 10
    with path.open("a", encoding="utf-8") as stream:
        for record in [row(30, "response_item", type="custom_tool_call_output", call_id="tool"),
                       usage(35, "r2")]:
            stream.write(json.dumps(record) + "\n")
    scanner = SessionScanner(codex_home=home, database=db, timezone="UTC")
    result = scanner.scan()
    assert result.incremental_files == 1
    assert [r["estimated_work_seconds"] for r in db.fetch_events()] == [10, 5]
    scanner.scan()
    assert len(db.fetch_events()) == 2
    # Saved timing remains queryable after the raw source is removed.
    path.unlink()
    scanner.scan()
    assert [r["estimated_work_seconds"] for r in db.fetch_events()] == [10, 5]


def test_report_weights_durations_excludes_unknowns_and_groups_by_completion():
    base = {"local_date": "2026-11-17", "model": "gpt-6.1-sol", "input_tokens": 100,
            "cached_input_tokens": 0, "cache_write_input_tokens": 0,
            "output_tokens": 100, "reasoning_output_tokens": 50}
    events = [dict(base, timestamp_utc="2026-11-17T00:59:00+00:00", estimated_work_seconds=10),
              dict(base, timestamp_utc="2026-11-17T01:00:00+00:00", estimated_work_seconds=30,
                   output_tokens=900),
              dict(base, timestamp_utc="2026-11-17T01:01:00+00:00", output_tokens=5000)]
    report = build_report(events, PriceCatalog.load_default(), start=None, end=None, timezone="UTC")
    for bucket in [report["total"], report["models"][0], report["daily"][0],
                   report["daily"][0]["models"][0]]:
        assert bucket["output_tokens_per_second"] == 25
        assert bucket["timed_output_tokens"] == 1000  # No reasoning double-count.
        assert bucket["estimated_work_seconds"] == 40
        assert bucket["timing_coverage_percent"] == 66.67
    assert [r["output_tokens_per_second"] for r in report["hourly"]] == [10, 30]
    assert report["hourly"][1]["models"][0]["timed_calls"] == 1


@pytest.mark.parametrize("duration", [None, 0, -1, float("nan"), float("inf"), True])
def test_no_valid_timing_is_unknown_not_zero(duration):
    event = {"local_date": "2026-11-17", "input_tokens": 0, "cached_input_tokens": 0,
             "cache_write_input_tokens": 0, "output_tokens": 0, "reasoning_output_tokens": 0,
             "estimated_work_seconds": duration}
    total = build_report([event], PriceCatalog.load_default(), start=None, end=None)["total"]
    assert total["output_tokens_per_second"] is None
    assert total["timed_calls"] == 0
