from __future__ import annotations

from . import launcher

if __name__ == "__main__":
    raise SystemExit(launcher.desktop_main())

import socket
import threading
import time

import uvicorn

from .config import SERVER_GRACEFUL_SHUTDOWN_SECONDS, Settings
from .instance import InstanceLock, single_instance
from .main import create_app
from .server import bind_server, browser_url


def _wait_for_port(host: str, port: int, timeout: float = 15.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((host, port), timeout=0.25):
                return
        except OSError:
            time.sleep(0.1)
    raise RuntimeError("本地 Web 服务启动超时")


def main() -> None:
    if launcher.is_console_script("codex-token-report-desktop"):
        raise SystemExit(launcher.desktop_main())
    _python_main()


def _python_main() -> None:
    settings = Settings.from_env()
    with single_instance(settings) as instance:
        if instance is not None:
            _run_desktop(settings, instance)


def _run_desktop(settings: Settings, instance: InstanceLock) -> None:
    try:
        import webview
    except ImportError as exc:
        raise SystemExit("请先运行：uv sync --extra desktop") from exc

    with bind_server(settings) as (actual, listener):
        config = uvicorn.Config(
            create_app(actual), host=actual.host, port=actual.port, log_level="warning",
            timeout_graceful_shutdown=SERVER_GRACEFUL_SHUTDOWN_SECONDS,
        )
        server = uvicorn.Server(config)
        thread = threading.Thread(target=server.run, kwargs={"sockets": [listener]}, daemon=True)
        thread.start()
        try:
            host = actual.host
            if host in {"0.0.0.0", "::"}:
                host = "127.0.0.1" if host == "0.0.0.0" else "::1"
            _wait_for_port(host, actual.port)
            instance.publish(actual)
            webview.create_window(
                "Codex Token Report",
                browser_url(actual),
                width=1320,
                height=880,
                min_size=(980, 680),
            )
            webview.start()
        finally:
            server.should_exit = True
            # Allow the HTTP grace period and native chooser termination to finish.
            thread.join(timeout=10)
