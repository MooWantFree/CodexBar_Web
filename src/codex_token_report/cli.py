from __future__ import annotations

from . import launcher

if __name__ == "__main__":
    raise SystemExit(launcher.main())

import argparse
import json
import logging
import threading
import webbrowser
from pathlib import Path

import uvicorn

from .config import SERVER_GRACEFUL_SHUTDOWN_SECONDS, Settings, load_saved_settings
from .db import Database
from .instance import InstanceLock, single_instance
from .main import create_app
from .pricing_store import PricingStore
from .scanner import SessionScanner
from .server import bind_server, browser_url


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Codex token usage local dashboard")
    parser.add_argument("--codex-home", type=Path, help="Codex home directory")
    parser.add_argument("--data-dir", type=Path, help="Application data directory")
    parser.add_argument("--timezone", help="IANA timezone, default: Asia/Taipei")
    parser.add_argument("--host", default=None, help="Bind host, default: 127.0.0.1")
    parser.add_argument(
        "--port", type=int, default=None,
        help="Preferred port, default: 8765; if unavailable, try ports from 20001",
    )
    parser.add_argument(
        "--scan-interval-minutes",
        type=int,
        default=None,
        help="Periodic scan interval in minutes (default: 60); 0 also disables log watching",
    )
    parser.add_argument("--no-browser", action="store_true", help="Do not open the browser")
    parser.add_argument("--tray", action="store_true", help="Run in the system tray / menu bar")
    parser.add_argument("--scan-only", action="store_true", help="Scan logs and exit")
    return parser


def _settings(args: argparse.Namespace) -> Settings:
    return Settings.from_env().with_overrides(
        codex_home=args.codex_home,
        data_dir=args.data_dir,
        timezone=args.timezone,
        host=args.host,
        port=args.port,
        scan_interval_minutes=args.scan_interval_minutes,
    )


def main() -> None:
    if launcher.is_console_script("codex-token-report"):
        raise SystemExit(launcher.main())
    _python_main()


def _python_main() -> None:
    args = _parser().parse_args()
    settings = _settings(args)
    if args.scan_only:
        database = Database(settings.database_path)
        settings = load_saved_settings(settings, database)
        PricingStore(database=database)
        scanner = SessionScanner(
            codex_home=settings.codex_home,
            database=database,
            timezone=settings.timezone,
        )
        print(json.dumps(scanner.scan().to_dict(), ensure_ascii=False, indent=2))
        return

    if args.tray:
        from .tray import run_tray

        run_tray(settings, open_browser=not args.no_browser)
        return

    with single_instance(settings, open_browser=not args.no_browser) as instance:
        if instance is None:
            return
        _run_web(settings, instance, open_browser=not args.no_browser)


def _run_web(settings: Settings, instance: InstanceLock, *, open_browser: bool) -> None:
    with bind_server(settings) as (actual, listener):
        server = uvicorn.Server(uvicorn.Config(
            create_app(actual), host=actual.host, port=actual.port, log_level="info",
            timeout_graceful_shutdown=SERVER_GRACEFUL_SHUTDOWN_SECONDS,
        ))
        logging.getLogger("uvicorn.error").info("Web service bound to %s", browser_url(actual))
        finished = threading.Event()

        def open_when_ready():
            while not finished.wait(0.1):
                if server.started and not server.should_exit:
                    instance.publish(actual)
                    if open_browser:
                        webbrowser.open(browser_url(actual))
                    return

        opener = threading.Thread(target=open_when_ready, name="codex-report-browser", daemon=True)
        opener.start()
        try:
            server.run(sockets=[listener])
        finally:
            finished.set()
            opener.join()
