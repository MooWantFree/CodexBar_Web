from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

import pytest
from fastapi.testclient import TestClient

from codex_token_report.codex_speed import fetch_speed_multipliers
from codex_token_report.config import Settings
from codex_token_report.main import create_app
from codex_token_report.models_dev import fetch_catalog
from codex_token_report.proxy import validate_proxy_url


@pytest.mark.parametrize(("value", "expected"), [
    (" 127.0.0.1:7890 ", "http://127.0.0.1:7890"),
    ("https://[::1]:9000/", "https://[::1]:9000"),
    (" ", None),
    (None, None),
])
def test_proxy_address_normalization(value, expected):
    assert validate_proxy_url(value) == expected


@pytest.mark.parametrize("value", [
    "http://", "http://127.0.0.1:0", "127.0.0.1:not-a-port",
    "http://127.0.0.1:7890/path", "http://user:pass@localhost",
    "socks5://127.0.0.1:1080", "http://localhost:7890?query",
    "http://local\thost:7890",
])
def test_proxy_address_rejects_invalid_or_unsupported_values(value):
    with pytest.raises(ValueError):
        validate_proxy_url(value)


def test_save_proxy_persists_and_routes_both_pricing_sources(tmp_path, monkeypatch):
    connections = []

    class RejectingProxy(BaseHTTPRequestHandler):
        def do_CONNECT(self):
            connections.append(self.path)
            self.send_error(502)

        def log_message(self, *_):
            pass

    monkeypatch.setenv("NO_PROXY", "*")
    monkeypatch.setattr("codex_token_report.pricing_store.fetch_catalog", fetch_catalog)
    monkeypatch.setattr("codex_token_report.main.fetch_speed_multipliers", fetch_speed_multipliers)
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path / "data")
    with ThreadingHTTPServer(("127.0.0.1", 0), RejectingProxy) as listener:
        worker = Thread(target=listener.serve_forever, daemon=True)
        worker.start()
        try:
            client = TestClient(create_app(settings))
            address = f"http://127.0.0.1:{listener.server_port}"
            payload = {"proxy_url": address}
            assert client.get("/api/settings").json()["proxy_url"] is None
            assert client.put("/api/settings/proxy", json=payload).json() == payload
            assert client.put(
                "/api/settings/proxy", json={"proxy_url": None},
                headers={"Origin": "https://unrelated.invalid"},
            ).status_code == 403
            restarted = TestClient(create_app(settings))
            assert restarted.get("/api/settings").json()["proxy_url"] == address
            refresh = restarted.post("/api/pricing/refresh").json()
            assert set(refresh["failed_models"]) == {"models.dev", "ChatGPT Learn"}
            assert connections == ["models.dev:443", "learn.chatgpt.com:443"]
            assert restarted.put("/api/settings/proxy", json={"proxy_url": None}).json() == {
                "proxy_url": None,
            }
            assert client.get("/api/settings").json()["proxy_url"] is None
        finally:
            listener.shutdown()
            worker.join()
