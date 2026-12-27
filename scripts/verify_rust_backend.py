"""Compare the Rust HTTP API with the previous Python implementation offline.

Optional --history must refer to a statistics SQLite file. Only a read-only
SQLite backup of it is used. Never emit titles, credentials, or response bodies.
"""

import argparse
import gc
import json
import math
import os
import sqlite3
import subprocess
import sys
import tempfile
import time
from collections import Counter
from contextlib import closing, contextmanager
from pathlib import Path
from urllib.parse import quote

import httpx
from fastapi.testclient import TestClient

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))
from codex_token_report.config import Settings
from codex_token_report.main import create_app
from codex_token_report.quota import QuotaService


def seed(home):
    log = home / "sessions/rollout.jsonl"
    log.parent.mkdir(parents=True)
    data = [
        ("session_meta", {"id": "test-scan"}),
        ("turn_context", {"cwd": str(home), "turn_id": "turn", "model": "gpt-5.6-sol"}),
        (
            "event_msg",
            {"type": "thread_settings_applied", "thread_settings": {"service_tier": "priority"}},
        ),
        ("event_msg", {"type": "task_started", "turn_id": "turn"}),
        (
            "token_usage_record",
            {
                "response_id": "sample",
                "usage": {"input_tokens": 121, "cached_input_tokens": 5, "output_tokens": 8},
            },
        ),
        (
            "event_msg",
            {
                "type": "token_count",
                "info": {"last_token_usage": {"input_tokens": 121, "output_tokens": 8}},
                "rate_limits": {
                    "limit_id": "codex",
                    "primary": {"window_minutes": 300, "used_percent": 5, "resets_at": 1800000000},
                },
            },
        ),
    ]
    log.write_text(
        "".join(
            json.dumps(
                {"timestamp": f"2026-12-15T01:02:{i:02d}Z", "type": kind, "payload": payload}
            )
            + "\n"
            for i, (kind, payload) in enumerate(data)
        ),
        encoding="utf-8",
    )


@contextmanager
def server(binary, work, home):
    cmd = [
        str(binary),
        "--data-dir",
        str(work),
        "--codex-home",
        str(home),
        "--offline",
        "--port",
        "0",
        "--no-browser",
        "--scan-interval-minutes",
        "0",
    ]
    flags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0
    proc = subprocess.Popen(
        cmd, creationflags=flags, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE
    )
    try:
        until = time.monotonic() + 180
        ready = work / ".instance.json"
        while not ready.is_file():
            if proc.poll() is not None or time.monotonic() > until:
                raise RuntimeError("Rust server unavailable")
            time.sleep(0.1)
        info = json.loads(ready.read_text("utf-8"))
        assert info["pid"] == proc.pid
        with httpx.Client(base_url=info["url"], timeout=120, trust_env=False) as client:
            while True:
                state = client.get("/api/health").json()["scan"]["state"]
                if state == "complete":
                    break
                if state == "error" or time.monotonic() > until:
                    raise RuntimeError("Rust initial scan failed")
                time.sleep(0.1)
            yield client
    finally:
        if proc.poll() is None:
            proc.terminate()
        proc.wait(timeout=20)
        proc.stderr.close()


def compare(a, b, errors, field="root"):
    if isinstance(a, dict) and isinstance(b, dict):
        for key in a.keys() | b.keys():
            if key in ("reset_history_scope", "checked_at", "last_scan"):
                continue
            name = f"{field}.{key}" if field.count(".") < 5 else field
            if key not in a or key not in b:
                errors[name + " missing"] += 1
            else:
                compare(a[key], b[key], errors, name)
    elif isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            errors[field + " length"] += 1
        for i, j in zip(a, b):
            compare(i, j, errors, field + "[]")
    elif type(a) in (int, float) and type(b) in (int, float):
        if not math.isclose(a, b, rel_tol=1e-11, abs_tol=1e-6):
            errors[field] += 1
    elif a != b:
        errors[field] += 1


def run(work, binary, history, day):
    if history:
        home = Path.home() / ".codex"
        with (
            closing(
                sqlite3.connect(history.resolve(strict=True).as_uri() + "?mode=ro", uri=True)
            ) as source,
            closing(sqlite3.connect(work / "usage.sqlite3")) as target,
        ):
            source.execute("BEGIN")
            source.backup(target)
    else:
        home = work / "home"
        seed(home)
    with server(binary, work, home) as rust:
        # Reference reads the same disposable copy. No Python lifespan, workers or network.
        app = create_app(
            Settings(
                codex_home=home, data_dir=work, scan_interval_minutes=0, codex_home_explicit=True
            )
        )
        app.state.quota._fetch = lambda: QuotaService._empty(
            "unavailable", "离线模式已启用，显示本地保存的额度历史。"
        )
        old = TestClient(app, raise_server_exceptions=True)
        failures = 0

        def check(path, params=None):
            nonlocal failures
            a = old.get(path, params=params)
            b = rust.get(path, params=params)
            errors = Counter()
            if a.status_code != b.status_code or a.status_code >= 500:
                errors["status"] += 1
            elif path.endswith(".csv"):
                import csv
                import io

                def parse(text):
                    return [
                        [float(x) if x.replace(".", "", 1).isdigit() else x for x in row]
                        for row in csv.reader(io.StringIO(text))
                    ]

                compare(parse(a.text), parse(b.text), errors)
            else:
                compare(a.json(), b.json(), errors)
            if errors:
                failures += 1
            label = (
                "/api/sessions/{key}/quota"
                if path.endswith("/quota") and path.startswith("/api/sessions/")
                else path
            )
            print(
                label,
                a.status_code,
                b.status_code,
                "OK" if not errors else list(errors.items())[:14],
                flush=True,
            )
            return a.json() if not path.endswith(".csv") else None

        check("/api/ui-config")
        check("/api/settings")
        check("/api/pricing")
        for mode in ("snapshot", "current"):
            args = {"start": day, "end": day, "price_mode": mode}
            check("/api/summary", args)
            projects = check("/api/projects", args)["projects"]
            if projects:
                check("/api/projects/daily", {**args, "project": projects[0]["key"]})
            sessions = check("/api/sessions", args)["sessions"]
            if sessions:
                key = sessions[0]["key"]
                check(
                    "/api/sessions/detail", {**args, "session": key, "scope": "tree", "limit": 30}
                )
                check(
                    "/api/sessions/detail",
                    {**args, "session": key, "sort_by": "api_usd_known", "limit": 15},
                )
                check(
                    "/api/sessions/" + quote(key, safe="") + "/quota", {"include_children": "true"}
                )
            check("/api/export.csv", {**args, "grain": "hourly"})
        check("/api/summary", {"start": "bad"})
        check("/api/quota")
        check("/api/quota/usage")
        check("/api/quota/value", {"include_credits": "false"})
        values = check("/api/quota/value/history", {"include_credits": "false", "limit": 5})
        if values.get("cycles"):
            check(
                "/api/quota/value/history/" + str(values["cycles"][0]["id"]),
                {"include_credits": "false"},
            )
        check("/api/quota/value")
        old.close()
        app.state.quota.close()
        return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary",
        type=Path,
        default=ROOT
        / "backend/target/release"
        / ("codex-token-report.exe" if os.name == "nt" else "codex-token-report"),
    )
    parser.add_argument("--history", type=Path)
    parser.add_argument("--day", default="2026-12-15")
    args = parser.parse_args()
    base = ROOT / ".data"
    base.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="api-parity-", dir=base) as tmp:
        failures = run(Path(tmp), args.binary, args.history, args.day)
        gc.collect()
    print(f"Different responses: {failures}")
    return int(failures != 0)


if __name__ == "__main__":
    raise SystemExit(main())
