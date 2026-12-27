"""Time both scan-only commands on one frozen set of JSONL files.

This copies private session files to a temporary directory under .data. Make sure
there is enough disk space. No account RPC, pricing downloads, titles, trace DB
or existing report database are involved. Times exclude copying and validation.
"""

import argparse
import datetime
import gc
import json
import math
import os
import shutil
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time
import uuid
from contextlib import closing
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TABLES = {
    "usage_events": (),
    "usage_event_exclusions": ("detected_at",),
    "session_quota_observations": (),
    "session_metadata": (),
    "session_titles": (),
    "file_state": ("scanned_at",),
    "event_price_snapshots": ("captured_at",),
    "price_snapshot_pending": (),
    "tier_classification_pending": (),
    "quota_usage_hours": (),
}


def freeze(source, home, limit):
    count = size = 0
    for name in ("sessions", "archived_sessions"):
        (home / name).mkdir(parents=True)
        for path in sorted((source / name).rglob("*.jsonl")):
            if path.is_symlink() or not path.is_file():
                continue
            target = home / path.relative_to(source)
            target.parent.mkdir(parents=True, exist_ok=True)
            before = path.stat()
            shutil.copy2(path, target)
            after = path.stat()
            if before.st_mtime_ns != after.st_mtime_ns or before.st_size != target.stat().st_size:
                target.unlink()
                continue
            count += 1
            size += before.st_size
            if limit and count >= limit:
                break
        if limit and count >= limit:
            break
    if not count:
        raise ValueError("No stable session files found")
    print(f"{count} files, {size} bytes", flush=True)


def timed(name, work, command):
    args = [
        "--scan-only",
        "--data-dir",
        str(work / name),
        "--codex-home",
        str(work / "home"),
        "--timezone",
        "Asia/Taipei",
    ]
    start = time.perf_counter()
    proc = subprocess.run(
        [*command, *args],
        cwd=ROOT / "src",
        capture_output=True,
        check=True,
        env={**os.environ, "PYTHONUTF8": "1"},
    )
    elapsed = time.perf_counter() - start
    obj = json.loads(proc.stdout)
    print(
        name,
        f"wall={elapsed:.3f}s",
        {
            k: obj[k]
            for k in ("duration_seconds", "stored_events", "parse_errors", "timings_seconds")
        },
        flush=True,
    )
    return elapsed


def same(a, b):
    if isinstance(a, float) and isinstance(b, float):
        return math.isclose(a, b, rel_tol=0, abs_tol=1e-6)
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(same(a[k], b[k]) for k in a)
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(same(i, j) for i, j in zip(a, b))
    return a == b


def compare(work):
    paths = [work / name / "usage.sqlite3" for name in ("Python", "Rust")]
    with closing(sqlite3.connect(paths[0].as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("ATTACH DATABASE ? AS rust", (paths[1].as_uri() + "?mode=ro",))
        db.execute("PRAGMA query_only = 1")
        db.execute("PRAGMA main.mmap_size = 1073741824")
        db.execute("PRAGMA rust.mmap_size = 1073741824")
        for table, ignore in TABLES.items():
            info = list(db.execute(f'PRAGMA main.table_info("{table}")'))
            keys = ",".join(r[1] for r in info if r[5])
            fields = [r[1] for r in info if r[1] not in ignore]
            suffix = f'{",".join(fields)} FROM {{}}."{table}" ORDER BY {keys}'
            left, right = [db.execute("SELECT " + suffix.format(s)) for s in ("main", "rust")]
            count = 0
            for x, y in zip(left, right, strict=True):
                count += 1
                if x == y:
                    continue
                for field, a, b in zip(fields, x, y, strict=True):
                    if field == "parser_state_json":
                        a, b = json.loads(a or "null"), json.loads(b or "null")
                    if not same(a, b):
                        raise ValueError(f"Mismatch in {table}.{field} at row {count}")
            print(f"{table} {count} OK", flush=True)


def appended(work, binary, history):
    """Alternate both scanners against the same disposable WAL and checkpoint."""
    from verify_rust_backend import server

    from codex_token_report.db import Database
    from codex_token_report.pricing_store import PricingStore
    from codex_token_report.scanner import SessionScanner

    home = work / "home"
    report = work / "append"
    report.mkdir()
    db = report / "usage.sqlite3"
    with (
        closing(
            sqlite3.connect(history.resolve(strict=True).as_uri() + "?mode=ro", uri=True)
        ) as src,
        closing(sqlite3.connect(db)) as dst,
    ):
        src.execute("BEGIN")
        src.backup(dst)
    session = str(uuid.uuid4())
    path = home / "sessions" / f"probe-{session}.jsonl"
    path.write_text(
        json.dumps({"type": "session_meta", "payload": {"id": session}}) + "\n",
        encoding="utf8",
    )

    def append(i):
        row = {
            "type": "token_usage_record",
            "timestamp": datetime.datetime.now(datetime.UTC).isoformat(),
            "payload": {
                "response_id": f"{session}-{i}",
                "usage": {"input_tokens": i + 1, "output_tokens": 3},
            },
        }
        with path.open("a", encoding="utf8") as stream:
            stream.write(json.dumps(row) + "\n")

    append(0)
    samples = {"Python": [], "Rust": []}
    with server(binary, report, home) as client:
        database = Database(db)
        PricingStore(database=database)
        scanner = SessionScanner(codex_home=home, database=database, timezone="Asia/Taipei")
        count = 0
        for i in range(9):
            for name in ("Python", "Rust") if i % 2 else ("Rust", "Python"):
                count += 1
                append(count)
                if name == "Rust":
                    response = client.post("/api/scan", json={"background_prices": True})
                    result = response.raise_for_status().json()
                else:
                    result = scanner.scan(incremental_tiers=True).to_dict()
                for field in ("stored_events", "scanned_files", "incremental_files"):
                    if result[field] != 1:
                        raise ValueError(f"{name} expected one {field}")
                if i:  # Each scanner gets one warm-up round.
                    samples[name].append(1000 * result["duration_seconds"])
        with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as c:
            n = c.execute(
                "SELECT count(*) FROM usage_events WHERE session_id=?", (session,)
            ).fetchone()[0]
            if n != count + 1:
                raise ValueError("Cross-scanner event count mismatch")
        for name, times in samples.items():
            print(name, "one append, median internal ms", round(statistics.median(times), 2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codex-home", type=Path, required=True)
    parser.add_argument("--limit", type=int, help="Upper bound on files to copy")
    parser.add_argument("--rust-first", action="store_true")
    parser.add_argument(
        "--append-history",
        type=Path,
        help="Instead measure single-record appends on a copy of this history database",
    )
    args = parser.parse_args()
    exe = "codex-token-report.exe" if os.name == "nt" else "codex-token-report"
    commands = {
        "Python": [sys.executable, "-c", "from codex_token_report.cli import main; main()"],
        "Rust": [str((ROOT / "backend/target/release" / exe).resolve(strict=True)), "--offline"],
    }
    base = ROOT / ".data"
    base.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="scan-compare-", dir=base) as tmp:
        work = Path(tmp)
        freeze(args.codex_home.resolve(strict=True), work / "home", args.limit)
        if args.append_history:
            appended(work, commands["Rust"][0], args.append_history)
            gc.collect()
            return
        order = ["Rust", "Python"] if args.rust_first else ["Python", "Rust"]
        for label in ("empty", "repeat"):
            durations = {name: timed(name, work, commands[name]) for name in order}
            print(f"{label}: {durations['Python'] / durations['Rust']:.2f}x", flush=True)
            compare(work)


if __name__ == "__main__":
    main()
