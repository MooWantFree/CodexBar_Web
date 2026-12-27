"""Compare Python and Rust, or two Rust builds, on frozen JSONL files.

This copies private session files to a temporary directory under .data. Make sure
there is enough disk space. No account RPC, pricing downloads, titles or trace DB.
Only --append-history reads a real report database, to make a private snapshot.
Times exclude copying and validation.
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


def timed(name, work, command, home):
    args = [
        "--scan-only",
        "--data-dir",
        str(work / name),
        "--codex-home",
        str(home),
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


def compare(work, names=("Python", "Rust")):
    paths = [work / name / "usage.sqlite3" for name in names]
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


def snapshot(history, db):
    db.parent.mkdir()
    with (
        closing(
            sqlite3.connect(history.resolve(strict=True).as_uri() + "?mode=ro", uri=True)
        ) as src,
        closing(sqlite3.connect(db)) as dst,
    ):
        src.execute("BEGIN")
        src.backup(dst)


def probe(home):
    session = str(uuid.uuid4())
    path = home / "sessions" / f"probe-{session}.jsonl"
    path.write_text(
        json.dumps({"type": "session_meta", "payload": {"id": session}}) + "\n",
        encoding="utf8",
    )
    return session, path


def append_events(path, prefix, count=1):
    with path.open("a", encoding="utf8") as stream:
        for j in range(count):
            row = {
                "type": "token_usage_record",
                "timestamp": datetime.datetime.now(datetime.UTC).isoformat(),
                "payload": {
                    "response_id": f"{prefix}-{j}",
                    "usage": {"input_tokens": j + 3, "output_tokens": 42},
                },
            }
            stream.write(json.dumps(row) + "\n")


def appended(work, binary, history):
    """Alternate both scanners against the same disposable WAL and checkpoint."""
    from verify_rust_backend import server

    from codex_token_report.db import Database
    from codex_token_report.pricing_store import PricingStore
    from codex_token_report.scanner import SessionScanner

    home = work / "home"
    report = work / "append"
    db = report / "usage.sqlite3"
    snapshot(history, db)
    session, path = probe(home)
    append_events(path, f"{session}-0")
    samples = {"Python": [], "Rust": []}
    with server(binary, report, home) as client:
        database = Database(db)
        PricingStore(database=database)
        scanner = SessionScanner(codex_home=home, database=database, timezone="Asia/Taipei")
        count = 0
        for i in range(9):
            for name in ("Python", "Rust") if i % 2 else ("Rust", "Python"):
                count += 1
                append_events(path, f"{session}-{count}")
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


def rust_writes(work, baseline, binary, history):
    """Compare two isolated offline servers with identical incremental input."""
    from verify_rust_backend import server

    home = work / "home"
    a, b = work / "Baseline", work / "Rust"
    snapshot(history, a / "usage.sqlite3")
    # Both copies are made before starting either server, with the backup closed.
    b.mkdir()
    shutil.copyfile(a / "usage.sqlite3", b / "usage.sqlite3")
    session, path = probe(home)
    with server(baseline, a, home) as old, server(binary, b, home) as new:
        clients = {"Baseline": old, "Rust": new}
        for size, runs in [(0, 36), (1, 36), (500, 12), (2000, 6)]:
            samples = {name: [] for name in clients}
            for i in range(runs + 2):
                if size:
                    append_events(path, f"{session}-{size}-{i}", size)
                for name in clients if i % 2 else reversed(clients):
                    start = time.perf_counter()
                    response = clients[name].post("/api/scan", json={"background_prices": True})
                    result = response.raise_for_status().json()
                    wall = time.perf_counter() - start
                    if (
                        result["stored_events"] != size
                        or result["scanned_files"] != int(bool(size))
                        or result["incremental_files"] != int(bool(size))
                        or result["discovered_files"]
                        != result["unchanged_files"] + result["scanned_files"]
                        or result["retry_required"]
                    ):
                        raise ValueError(f"{name} unexpected scan for {size} new events")
                    if i >= 2:
                        times = result["timings_seconds"]
                        samples[name].append((wall, times["session_files"], times["discovery"]))
            for name, rows in samples.items():
                ms = [round(1000 * statistics.median(col), 2) for col in zip(*rows, strict=True)]
                p90 = statistics.quantiles([row[0] for row in rows], n=10, method="inclusive")[8]
                print(
                    name,
                    size,
                    "events,",
                    runs,
                    "runs, median ms (HTTP, files, discovery)",
                    ms,
                    f"HTTP p90={1000 * p90:.2f}ms",
                    flush=True,
                )
    compare(work, ("Baseline", "Rust"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codex-home", type=Path, required=True)
    parser.add_argument("--limit", type=int, help="Upper bound on files to copy")
    parser.add_argument("--rust-first", action="store_true")
    parser.add_argument("--binary", type=Path, help="Rust executable to measure")
    parser.add_argument(
        "--baseline-binary",
        type=Path,
        help="Compare against an earlier Rust build instead of Python",
    )
    parser.add_argument(
        "--append-history",
        type=Path,
        help="Measure incremental scans on disposable copies of this history database",
    )
    args = parser.parse_args()
    exe = "codex-token-report.exe" if os.name == "nt" else "codex-token-report"
    binary = (args.binary or ROOT / "backend/target/release" / exe).resolve(strict=True)
    baseline = args.baseline_binary.resolve(strict=True) if args.baseline_binary else None
    reference = "Baseline" if baseline else "Python"
    commands = {
        reference: [str(baseline), "--offline"]
        if baseline
        else [sys.executable, "-c", "from codex_token_report.cli import main; main()"],
        "Rust": [str(binary), "--offline"],
    }
    base = ROOT / ".data"
    base.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="scan-compare-", dir=base) as tmp:
        work = Path(tmp)
        home = work / "home"
        freeze(args.codex_home.resolve(strict=True), home, args.limit)
        if args.append_history:
            if baseline:
                rust_writes(work, baseline, binary, args.append_history)
            else:
                appended(work, binary, args.append_history)
            gc.collect()
            return
        order = ["Rust", reference] if args.rust_first else [reference, "Rust"]
        samples = {name: [] for name in commands}
        for _ in range(4 if baseline else 1):
            with tempfile.TemporaryDirectory(dir=work) as tmp:
                trial = Path(tmp)
                for label in ("empty", "repeat"):
                    durations = {name: timed(name, trial, commands[name], home) for name in order}
                    print(f"{label}: {durations[reference] / durations['Rust']:.2f}x", flush=True)
                    compare(trial, commands)
                    if label == "empty":
                        for name in order:
                            samples[name].append(durations[name])
            order.reverse()
        if baseline:
            for name, values in samples.items():
                print(name, "empty median seconds", round(statistics.median(values), 3))


if __name__ == "__main__":
    main()
