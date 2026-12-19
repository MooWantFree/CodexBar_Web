import asyncio
import json
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import httpx
import pytest
from fastapi.testclient import TestClient

from codex_token_report import main
from codex_token_report.config import Settings
from codex_token_report.main import create_app


@pytest.mark.parametrize("path,builder", [
    ("summary", "build_report"),
    ("projects", "build_projects_report"),
    ("sessions", "build_sessions_report"),
    ("export.csv", "build_report"),
])
def test_reports_do_not_block_other_requests(tmp_path, monkeypatch, path, builder):
    app = create_app(Settings(codex_home=tmp_path, data_dir=tmp_path / "data"))
    # Exercise concurrent HTTP requests without starting the log scanner.
    app.state.scan_status = {"state": "idle"}
    started, release = threading.Event(), threading.Event()
    original = getattr(main, builder)

    def slow_report(*args, **kwargs):
        started.set()
        if not release.wait(5):
            raise RuntimeError(f"{path} blocked the server")
        return original(*args, **kwargs)

    monkeypatch.setattr(main, builder, slow_report)

    async def requests():
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=app), base_url="http://testserver",
        ) as client:
            report = asyncio.create_task(client.get(f"/api/{path}"))
            try:
                assert await asyncio.to_thread(started.wait, 2)
                health = await asyncio.wait_for(client.get("/api/health"), timeout=1)
                assert health.status_code == 200
                assert not report.done()
            finally:
                release.set()
                response = await report
            assert response.status_code == 200
            if path == "summary":
                assert response.json()["total"]["calls"] == 0

    asyncio.run(requests())


def test_usage_endpoints_build_current_catalog_once(tmp_path, monkeypatch):
    app = create_app(Settings(codex_home=tmp_path, data_dir=tmp_path / "data"))
    original = app.state.pricing.catalog
    calls = []

    def catalog():
        calls.append(True)
        return original()

    monkeypatch.setattr(app.state.pricing, "catalog", catalog)
    client = TestClient(app)
    for endpoint in ("summary", "sessions", "projects", "export.csv"):
        calls.clear()
        response = client.get(f"/api/{endpoint}")
        assert response.status_code == 200
        assert calls == [True], endpoint


def test_startup_pricing_waits_for_scan_without_blocking_pages(tmp_path):
    app = create_app(Settings(codex_home=tmp_path, data_dir=tmp_path / "data", scan_interval_minutes=0))
    scanned = threading.Event()
    fetching = threading.Event()
    release = threading.Event()
    finished = threading.Event()
    scan = app.state.scanner.scan
    refresh = app.state.pricing.refresh_on_startup

    def initial_scan():
        result = scan()
        scanned.set()
        return result

    def fetch():
        assert scanned.is_set()
        fetching.set()
        if not release.wait(5):
            raise ValueError("Test did not release pricing fetch")
        return {"openai": {"models": {"gpt-5.6-sol": {"cost": {"input": 8, "cache_read": 0.8, "output": 40}}}}}

    def startup_refresh(timezone):
        try:
            return refresh(timezone)
        finally:
            finished.set()

    app.state.scanner.scan = initial_scan
    app.state.pricing._fetch_models_override = fetch
    app.state.pricing.refresh_on_startup = startup_refresh
    with TestClient(app) as client, ThreadPoolExecutor(max_workers=1) as executor:
        try:
            assert fetching.wait(2)
            assert client.get("/api/health").json()["pricing_refresh"]["state"] == "running"
            assert executor.submit(client.get, "/overview").result(timeout=2).status_code == 200
            assert executor.submit(client.get, "/api/pricing").result(timeout=2).json()["source"] == "bundled"
            response = executor.submit(client.put, "/api/pricing/models/gpt-5.6-sol/override",
                                       json={"input": 7, "cached_input": 0.7, "output": 35,
                                             "cache_write": None, "api_fast_multiplier": 3}).result(timeout=2)
            assert response.status_code == 200
        finally:
            release.set()
        assert finished.wait(2)
        model = app.state.pricing.catalog().models["gpt-5.6-sol"]
        assert model["api_usd"]["input"] == 7
        assert model["api_fast_multiplier"] == 3


def test_server_startup_does_not_wait_for_initial_scan(tmp_path: Path) -> None:
    codex_home = tmp_path / ".codex"
    (codex_home / "sessions").mkdir(parents=True)
    app = create_app(
        Settings(codex_home=codex_home, data_dir=tmp_path / "data", scan_interval_minutes=0)
    )
    started = threading.Event()
    release = threading.Event()
    original_scan = app.state.scanner.scan

    def slow_scan():
        started.set()
        if not release.wait(2):
            raise RuntimeError("startup waited for the initial scan")
        return original_scan()

    app.state.scanner.scan = slow_scan

    with TestClient(app) as client:
        assert started.wait(1)
        health = client.get("/api/health")
        assert health.status_code == 200
        assert health.json()["scan"]["state"] == "running"
        release.set()


def test_log_watcher_ingests_new_usage_and_publishes_a_revision(tmp_path: Path) -> None:
    home = tmp_path / ".codex"
    (home / "sessions").mkdir(parents=True)
    (home / "sessions" / "unchanged.jsonl").touch()
    app = create_app(Settings(codex_home=home, data_dir=tmp_path / "data"))

    def next_revision(client, previous):
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            current = client.get("/api/health").json()["usage_revision"]
            if current != previous:
                return current
            time.sleep(0.05)
        raise AssertionError("Usage revision did not change")

    def write_usage(path, tokens, second):
        event = {
            "timestamp": f"2026-10-02T02:00:{second:02d}Z",
            "type": "token_usage_record",
            "payload": {"usage": {"input_tokens": tokens, "total_tokens": tokens}},
        }
        with path.open("a", encoding="utf-8") as stream:
            stream.write(json.dumps(event) + "\n")

    with TestClient(app) as client:
        revision = next_revision(client, None)
        # The archive tree may appear after the service has started.
        archived = home / "archived_sessions"
        archived.mkdir()
        rollout = archived / "rollout-2026-10-02T02-00-00-11111111-1111-1111-1111-111111111111.jsonl"
        write_usage(rollout, 23, 1)
        revision = next_revision(client, revision)
        summary = "/api/summary?start=2026-10-02&end=2026-10-02"
        assert client.get(summary).json()["total"]["total_tokens"] == 23
        write_usage(rollout, 31, 2)
        revision = next_revision(client, revision)
        data = client.get(summary).json()
        assert data["total"]["total_tokens"] == 54
        assert data["last_scan"]["discovered_files"] == 1

        rollout = rollout.rename(home / "sessions" / rollout.name)
        revision = next_revision(client, revision)
        data = client.get(summary).json()
        assert data["total"]["total_tokens"] == 54
        assert data["last_scan"]["discovered_files"] == 2

        selected = tmp_path / "other-codex-home"
        (selected / "sessions").mkdir(parents=True)
        assert client.put("/api/settings", json={"codex_home": str(selected)}).status_code == 200
        write_usage(rollout, 101, 3)
        new_rollout = selected / "sessions" / rollout.name.replace("11111111", "22222222", 1)
        write_usage(new_rollout, 42, 4)
        next_revision(client, revision)
        assert client.get(summary).json()["total"]["total_tokens"] == 96


def test_log_watcher_reconciles_writes_during_restart(tmp_path: Path, monkeypatch) -> None:
    home = tmp_path / ".codex"
    sessions = home / "sessions"
    sessions.mkdir(parents=True)
    interrupt = threading.Event()
    watched = 0

    async def fake_watch(*_, stop_event, **__):
        nonlocal watched
        watched += 1
        yield set()
        if watched == 1:
            while not interrupt.is_set():
                await asyncio.sleep(0.01)
            raise OSError("simulated watch interruption")
        await stop_event.wait()

    monkeypatch.setattr(main, "awatch", fake_watch)
    monkeypatch.setattr(main, "LOG_WATCH_RETRY_SECONDS", 0.01)
    app = create_app(Settings(codex_home=home, data_dir=tmp_path / "data"))
    with TestClient(app) as client:
        deadline = time.monotonic() + 6
        while client.get("/api/health").json()["scan"]["state"] != "complete":
            assert time.monotonic() < deadline
            time.sleep(0.03)
        (sessions / "during-interruption.jsonl").write_text(json.dumps({
            "timestamp": "2026-10-02T02:00:01Z",
            "type": "token_usage_record",
            "payload": {"usage": {"input_tokens": 23, "total_tokens": 23}},
        }) + "\n", encoding="utf-8")
        interrupt.set()

        summary = "/api/summary?start=2026-10-02&end=2026-10-02"
        deadline = time.monotonic() + 6
        while client.get(summary).json()["total"]["total_tokens"] != 23:
            assert time.monotonic() < deadline
            time.sleep(0.03)
        assert watched == 2


def test_pricing_override_api_round_trip(tmp_path: Path) -> None:
    codex_home = tmp_path / ".codex"
    (codex_home / "sessions").mkdir(parents=True)
    app = create_app(
        Settings(
            codex_home=codex_home,
            data_dir=tmp_path / "data",
            scan_interval_minutes=0,
        )
    )

    with TestClient(app) as client:
        invalid = client.put(
            "/api/pricing/models/gpt-5.6-sol/override",
            json={
                "input": -1,
                "cached_input": 0.4,
                "cache_write": None,
                "output": 20,
                "api_fast_multiplier": 2,
            },
        )
        assert invalid.status_code == 400

        response = client.put(
            "/api/pricing/models/gpt-5.6-sol/override",
            json={
                "input": 7,
                "cached_input": 0.7,
                "cache_write": None,
                "output": 35,
                "api_fast_multiplier": 3,
            },
        )
        assert response.status_code == 200
        state = client.get("/api/pricing").json()
        model = next(item for item in state["models"] if item["model"] == "gpt-5.6-sol")
        assert model["effective"]["input"] == 7.0
        assert model["override"]["api_fast_multiplier"] == "3"

        assert client.delete("/api/pricing/models/gpt-5.6-sol/override").status_code == 200
        restored = client.get("/api/pricing").json()
        model = next(item for item in restored["models"] if item["model"] == "gpt-5.6-sol")
        assert model["override"] is None
        assert model["effective"]["input"] == 4.0


def test_page_routes_and_project_api(tmp_path: Path) -> None:
    codex_home = tmp_path / ".codex"
    (codex_home / "sessions").mkdir(parents=True)
    app = create_app(
        Settings(codex_home=codex_home, data_dir=tmp_path / "data", scan_interval_minutes=0)
    )
    app.state.database.replace_file_events(
        source_file="missing-rollout.jsonl",
        mtime_ns=1,
        size_bytes=1,
        parse_errors=0,
        scanned_at="2026-09-20T02:00:00+00:00",
        events=[
            {
                "event_id": "project-event",
                "source_file": "missing-rollout.jsonl",
                "source_kind": "token_usage_record",
                "timestamp_utc": "2026-09-20T01:00:00+00:00",
                "local_date": "2026-09-20",
                "model": "gpt-5.6-sol",
                "turn_id": "turn-1",
                "response_id": "response-1",
                "input_tokens": 100,
                "cached_input_tokens": 40,
                "cache_write_input_tokens": 0,
                "output_tokens": 10,
                "reasoning_output_tokens": 2,
                "total_tokens": 110,
                "service_tier": "standard",
                "tier_source": "logs_2_absence",
                "pricing_model": "gpt-5.6-sol",
                "project_key": "e:/code/example",
                "project_path": "E:\\Code\\example",
                "workspace_root": "E:\\Code\\example",
                "working_directory": "E:\\Code\\example",
            }
        ],
    )

    with TestClient(app) as client:
        for path in ("/", "/overview", "/pricing", "/daily", "/projects", "/resets",
                     "/sessions", "/quota-value"):
            response = client.get(path)
            assert response.status_code == 200
            assert "Codex Report" in response.text
            assert '<div id="root"></div>' in response.text
            assert '/static/webui/app.js?v=' in response.text
            assert 'data-timezone=' in response.text
        assert client.get("/static/webui/app.js").status_code == 200
        assert client.get("/static/webui/styles.css").status_code == 200
        config = client.get("/api/ui-config").json()
        assert config["minimumDate"] == "2026-09-20"
        assert config["timezone"] == app.state.settings.timezone
        assert config["codexHome"] == str(codex_home)

        projects = client.get("/api/projects?start=2026-09-20&end=2026-09-20")
        assert projects.status_code == 200
        assert projects.json()["projects"][0]["total_tokens"] == 110

        daily = client.get(
            "/api/projects/daily",
            params={"project": "e:/code/example", "start": "2026-09-20"},
        )
        assert daily.status_code == 200
        assert daily.json()["project"]["display_name"] == "example"
        assert client.get("/api/projects/daily", params={"project": "missing"}).status_code == 404
