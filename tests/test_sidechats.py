import json
import sqlite3

import pytest
from fastapi.testclient import TestClient

from codex_token_report.config import Settings
from codex_token_report.db import Database
from codex_token_report.main import create_app
from codex_token_report.pricing import PriceCatalog
from codex_token_report.reports import build_sessions_report
from codex_token_report.scanner import ParserState, SessionScanner


@pytest.fixture
def scanner(tmp_path):
    home = tmp_path / "codex"
    (home / "sessions").mkdir(parents=True)
    return SessionScanner(
        codex_home=home, database=Database(tmp_path / "data" / "usage.sqlite3"), timezone="UTC"
    )


def _row(kind, ordinal, payload):
    return {
        "type": kind, "ordinal": ordinal, "timestamp": "2026-11-14T01:00:00Z", "payload": payload,
    }


def _usage(response, ordinal, tokens=100):
    return _row("token_usage_record", ordinal, {
        "response_id": response,
        "usage": {"input_tokens": tokens, "cached_input_tokens": 20, "output_tokens": 10},
    })


def _write(scanner, identity, metadata, rows):
    path = scanner.codex_home / "sessions" / f"{identity}.jsonl"
    records = [
        _row("session_meta", 0, {"id": identity, "source": "vscode", **metadata}),
        _row("turn_context", 1, {"model": "gpt-5.6-terra", "turn_id": f"turn-{identity}"}),
        *rows,
    ]
    path.write_text("".join(json.dumps(row) + "\n" for row in records), encoding="utf-8")
    return path


@pytest.mark.parametrize(("metadata", "sidechat", "parent"), [
    ({"attached_thread": True, "forked_from_id": "parent"}, True, "parent"),
    ({"attached_thread_parent_id": " parent "}, True, "parent"),
    ({"attached_thread": True, "history_base": {"thread_id": "parent"}}, True, "parent"),
    ({"attached_thread": True, "forked_from_id": "CHILD"}, True, None),
    ({"attached_thread": True, "forked_from_id": ["parent"]}, True, None),
    ({"attached_thread": True}, True, None),
    ({"forked_from_id": "parent"}, False, None),
    ({"attached_thread": False, "forked_from_id": "parent"}, False, None),
    ({"attached_thread": "true", "forked_from_id": "parent"}, False, None),
])
def test_sidechat_requires_attached_evidence(scanner, metadata, sidechat, parent):
    _write(scanner, "child", metadata, [])
    scanner.scan()
    assert scanner.database.session_metadata()["child"] == {
        "parent_session_id": parent, "is_subagent": False, "is_sidechat": sidechat,
    }


def test_sidechat_own_usage_survives_incremental_scan_and_source_removal(scanner):
    path = _write(scanner, "side", {
        "attached_thread": True, "forked_from_id": "parent",
        "forked_from_ordinal_exclusive": 10,
    }, [
        _row("event_msg", 3, {
            "type": "thread_settings_applied", "thread_settings": {"service_tier": "priority"},
        }),
        _usage("inherited", 4, 1000),
        _usage("own-1", 10),
    ])
    first = scanner.scan()
    assert first.skipped_copied_events == 1
    assert [event["response_id"] for event in scanner.database.fetch_events()] == ["own-1"]
    with path.open("a", encoding="utf-8") as stream:
        stream.write(json.dumps(_usage("own-2", 11)) + "\n")
    second = scanner.scan()
    assert second.incremental_files == 1
    state = scanner.database.get_file_state(str(path.resolve()))
    parser = ParserState.from_json(state["parser_state_json"])
    assert parser.is_sidechat and not parser.is_subagent
    assert parser.history_start_ordinal == 10
    events = scanner.database.fetch_events()
    assert len(events) == 2
    assert all(event["is_sidechat"] and not event["is_subagent"] for event in events)
    assert all(event["service_tier"] == "unknown" for event in events)
    path.unlink()
    scanner.scan()
    reopened = Database(scanner.database.path)
    row = build_sessions_report(
        reopened.fetch_events(), PriceCatalog.load_default(), {}, reopened.session_metadata()
    )[0]
    assert row["key"] == "parent"
    assert row["total_tokens"] == 220
    side = row["members"][1]
    assert side["is_sidechat"] and not side["is_subagent"]
    assert side["total_tokens"] == 220
    assert side["api_usd_known"] > 0


@pytest.mark.parametrize("include_source", [True, False])
def test_state_database_recovers_sidechat_when_rollout_is_gone(scanner, include_source):
    path = _write(scanner, "side", {}, [_usage("own", 3)])
    scanner.scan()
    path.unlink()
    source_column = ", source TEXT" if include_source else ""
    with sqlite3.connect(scanner.codex_home / "state_5.sqlite") as source:
        source.execute(
            "CREATE TABLE threads(id TEXT, title TEXT, attached_thread_parent_id TEXT"
            f"{source_column})"
        )
        values = ["side", "Saved sidechat", "parent"] + (["vscode"] if include_source else [])
        source.execute(f"INSERT INTO threads VALUES ({','.join('?' for _ in values)})", values)
    scanner.scan()
    assert scanner.database.session_metadata()["side"] == {
        "parent_session_id": "parent", "is_subagent": False, "is_sidechat": True,
    }
    rows = build_sessions_report(
        scanner.database.fetch_events(), PriceCatalog.load_default(),
        scanner.database.session_titles(), scanner.database.session_metadata(),
    )
    assert rows[0]["key"] == "parent"
    assert rows[0]["members"][1]["title"] == "Saved sidechat"
    assert rows[0]["members"][1]["is_sidechat"]


def test_sidechat_schema_upgrade_keeps_existing_relationships(tmp_path):
    path = tmp_path / "usage.sqlite3"
    with sqlite3.connect(path) as connection:
        connection.execute("""CREATE TABLE session_metadata(
            session_id TEXT PRIMARY KEY, parent_session_id TEXT, is_subagent INTEGER DEFAULT 0
        )""")
        connection.execute("INSERT INTO session_metadata VALUES ('agent', 'root', 1)")
    database = Database(path)
    database.save_session_metadata({"side": {"parent_session_id": "root", "is_sidechat": True}})
    database.save_session_metadata({"side": {"parent_session_id": None, "is_sidechat": False}})
    assert Database(path).session_metadata() == {
        "agent": {"parent_session_id": "root", "is_subagent": True, "is_sidechat": False},
        "side": {"parent_session_id": "root", "is_subagent": False, "is_sidechat": True},
    }


def test_sidechat_parser_upgrade_keeps_usage_and_saved_prices(scanner):
    _write(scanner, "side", {"attached_thread": True, "forked_from_id": "root"}, [_usage("own", 3)])
    scanner.database.record_price_revision({"test-price": "1"}, "2026-11-13T00:00:00+00:00")
    scanner.scan()
    original = scanner.database.fetch_events()
    prices = scanner.database.price_snapshot_data([original[0]["event_id"]])
    with scanner.database.connect() as connection:
        connection.execute("UPDATE session_metadata SET parent_session_id=NULL, is_sidechat=0")
        connection.execute("UPDATE usage_events SET is_sidechat=0")
    scanner.database.set_metadata("scanner_parser_version", "7")
    upgraded = SessionScanner(
        codex_home=scanner.codex_home, database=scanner.database, timezone="UTC"
    )
    assert upgraded.scan().scanned_files == 1
    assert scanner.database.fetch_events() == original
    assert scanner.database.price_snapshot_data([original[0]["event_id"]]) == prices
    assert scanner.database.session_metadata()["side"]["parent_session_id"] == "root"


def test_session_api_rolls_up_sidechat_and_its_subagent_once(tmp_path):
    home = tmp_path / "codex"
    (home / "sessions").mkdir(parents=True)
    app = create_app(Settings(codex_home=home, data_dir=tmp_path / "data", timezone="UTC"))
    scanner = app.state.scanner
    _write(scanner, "root", {}, [_usage("root-call", 3)])
    _write(scanner, "side", {
        "attached_thread": True, "forked_from_id": "root", "forked_from_ordinal_exclusive": 10,
    }, [_usage("copied-root-call", 4), _usage("side-1", 10), _usage("side-2", 11)])
    _write(scanner, "agent", {
        "source": {"subagent": {"thread_spawn": {"parent_thread_id": "side"}}},
    }, [_usage("agent-call", 3)])
    _write(scanner, "fork", {"forked_from_id": "root"}, [_usage("fork-call", 3)])
    scanner.scan()
    client = TestClient(app)
    groups = client.get("/api/sessions").json()["sessions"]
    assert {row["key"] for row in groups} == {"root", "fork"}
    root = next(row for row in groups if row["key"] == "root")
    assert root["session_ids"] == ["root", "side", "agent"]
    assert root["calls"] == 4 and root["total_tokens"] == 440
    assert not root["is_sidechat"]
    members = {member["key"]: member for member in root["members"]}
    assert members["side"]["is_sidechat"] and not members["side"]["is_subagent"]
    assert members["side"]["depth"] == 1 and members["agent"]["depth"] == 2
    assert members["agent"]["is_subagent"] and not members["agent"]["is_sidechat"]
    own = client.get("/api/sessions/detail?session=side&scope=self").json()
    tree = client.get("/api/sessions/detail?session=root&scope=tree").json()
    assert own["session"]["is_sidechat"]
    assert own["total"]["calls"] == 2 and own["total"]["total_tokens"] == 220
    assert own["total"]["api_usd_known"] == members["side"]["api_usd_known"] > 0
    assert tree["total"]["api_usd_known"] == pytest.approx(
        sum(member["api_usd_known"] for member in members.values())
    )
    assert tree["request_count"] == 4
    summary = client.get("/api/summary").json()["total"]
    assert summary["calls"] == 5 and summary["total_tokens"] == 550
    assert summary["api_usd_known"] == pytest.approx(sum(row["api_usd_known"] for row in groups))


def test_orphan_sidechat_is_labelled_without_guessing_a_parent(scanner):
    _write(scanner, "orphan", {"attached_thread": True}, [_usage("own", 3)])
    scanner.scan()
    row = build_sessions_report(
        scanner.database.fetch_events(), PriceCatalog.load_default(), {},
        scanner.database.session_metadata(),
    )[0]
    assert row["key"] == "orphan" and row["is_sidechat"]
    assert row["parent_unknown"] and not row["is_subagent"]
    assert row["calls"] == 1 and row["total_tokens"] == 110


@pytest.mark.parametrize("mode", ["records", "fallback"])
@pytest.mark.parametrize("boundary", ["fork", "history_base"])
def test_sidechat_upgrade_rescans_and_archives_do_not_recount_copied_usage(
    scanner, monkeypatch, mode, boundary,
):
    def usage(response, ordinal):
        if mode == "records":
            return _usage(response, ordinal)
        return _row("event_msg", ordinal, {
            "type": "token_count",
            "info": {"last_token_usage": {
                "input_tokens": 100, "cached_input_tokens": 20, "output_tokens": 10,
            }},
        })

    metadata = {"attached_thread": True, "forked_from_id": "root"}
    if boundary == "fork":
        metadata["forked_from_ordinal_exclusive"] = 10
    else:
        metadata["history_base"] = {"thread_id": "root", "end_ordinal_exclusive": 10}
    _write(scanner, "root", {}, [usage("root-call", 4)])
    path = _write(scanner, "side", metadata, [
        usage("root-call", 4), usage("side-call", 10),
    ])
    scanner.database.record_price_revision({"test-price": "1"}, "2026-11-13T00:00:00+00:00")
    relationship = SessionScanner._session_relationship

    def legacy_relationship(payload, identity):
        return relationship({
            key: value for key, value in payload.items()
            if key not in {"attached_thread", "attached_thread_parent_id"}
        }, identity)

    # Version 7 ignored attached markers and included the copied parent request.
    # Keep the source files unchanged throughout the actual parser upgrade.
    with monkeypatch.context() as legacy:
        legacy.setattr(SessionScanner, "_session_relationship", staticmethod(legacy_relationship))
        scanner.scan()
    original = scanner.database.fetch_events()
    assert len(original) == 3
    assert sum(event["total_tokens"] for event in original) == 330
    snapshots = scanner.database.price_snapshot_data([event["event_id"] for event in original])
    scanner.database.set_metadata("scanner_parser_version", "7")
    upgraded = SessionScanner(
        codex_home=scanner.codex_home, database=scanner.database, timezone="UTC"
    )

    def assert_own_usage_only():
        events = scanner.database.fetch_events()
        assert len(events) == 2
        assert {event["session_id"] for event in events} == {"root", "side"}
        assert sum(event["total_tokens"] for event in events) == 220
        row = build_sessions_report(
            events, PriceCatalog.load_default(), {}, scanner.database.session_metadata(),
        )[0]
        assert row["key"] == "root" and row["calls"] == 2 and row["total_tokens"] == 220
        assert [member["total_tokens"] for member in row["members"]] == [110, 110]
        assert row["api_usd_known"] == pytest.approx(
            sum(member["api_usd_known"] for member in row["members"])
        )
        with scanner.database.connect() as connection:
            assert connection.execute("SELECT COUNT(*) FROM usage_events").fetchone()[0] == 3
            assert connection.execute(
                "SELECT COUNT(*) FROM usage_event_exclusions WHERE active=1"
            ).fetchone()[0] == 1
        assert scanner.database.price_snapshot_data(
            [event["event_id"] for event in original]
        ) == snapshots

    assert upgraded.scan().skipped_copied_events == 1
    assert_own_usage_only()
    assert upgraded.scan().scanned_files == 0
    assert_own_usage_only()
    archive = scanner.codex_home / "archived_sessions"
    archive.mkdir()
    path = path.replace(archive / path.name)
    upgraded.scan()
    assert_own_usage_only()
    # A second physical rollout of the same sidechat must not create new calls.
    (scanner.codex_home / "sessions" / "side-copy.jsonl").write_bytes(path.read_bytes())
    upgraded.scan()
    assert_own_usage_only()
    scanner.database.set_metadata("scanner_parser_version", "7")
    upgraded = SessionScanner(
        codex_home=scanner.codex_home, database=scanner.database, timezone="UTC"
    )
    upgraded.scan()
    assert_own_usage_only()
