import socket
import sys
import threading

import pytest

from codex_token_report import cli
from codex_token_report.config import Settings


@pytest.mark.parametrize("open_browser", [True, False])
def test_cli_serves_and_opens_actual_fallback_address(tmp_path, monkeypatch, open_browser):
    opened = []
    opened_event = threading.Event()
    actual_settings, listeners = [], []

    def open_page(url):
        opened.append(url)
        opened_event.set()

    class Server:
        started = False
        should_exit = False

        def __init__(self, _):
            pass

        def run(self, *, sockets):
            listeners.extend(sockets)
            self.started = True
            if open_browser:
                assert opened_event.wait(3)

    with socket.socket() as occupied:
        occupied.bind(("127.0.0.1", 0))
        occupied.listen()
        settings = Settings(codex_home=tmp_path, data_dir=tmp_path, port=occupied.getsockname()[1])
        monkeypatch.setattr(cli.Settings, "from_env", classmethod(lambda _: settings))
        monkeypatch.setattr(cli, "create_app", lambda actual: actual_settings.append(actual))
        monkeypatch.setattr(cli.uvicorn, "Config", lambda *_, **kw: kw)
        monkeypatch.setattr(cli.uvicorn, "Server", Server)
        monkeypatch.setattr(cli.webbrowser, "open", open_page)
        monkeypatch.setattr(sys, "argv", [
            "codex-token-report", *([] if open_browser else ["--no-browser"]),
        ])
        cli.main()
    actual = actual_settings[0]
    assert actual.port >= 20001 and actual.port != settings.port
    assert opened == ([f"http://127.0.0.1:{actual.port}"] if open_browser else [])
    assert listeners[0].fileno() == -1
    assert not any(t.name == "codex-report-browser" for t in threading.enumerate())


def test_cli_failure_does_not_open_browser_and_releases_socket(tmp_path, monkeypatch):
    opened, listeners = [], []
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path, port=0)

    class Server:
        started = False
        should_exit = False

        def __init__(self, _):
            pass

        def run(self, *, sockets):
            listeners.extend(sockets)
            raise RuntimeError("startup failed")

    monkeypatch.setattr(cli.Settings, "from_env", classmethod(lambda _: settings))
    monkeypatch.setattr(cli, "create_app", lambda _: None)
    monkeypatch.setattr(cli.uvicorn, "Config", lambda *_, **kw: kw)
    monkeypatch.setattr(cli.uvicorn, "Server", Server)
    monkeypatch.setattr(cli.webbrowser, "open", opened.append)
    monkeypatch.setattr(sys, "argv", ["codex-token-report"])
    with pytest.raises(RuntimeError, match="startup failed"):
        cli.main()
    assert opened == []
    assert listeners[0].fileno() == -1
    assert not any(t.name == "codex-report-browser" for t in threading.enumerate())
