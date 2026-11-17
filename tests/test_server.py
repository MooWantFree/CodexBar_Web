import errno
import socket

import pytest

from codex_token_report import server
from codex_token_report.config import Settings


@pytest.fixture
def occupied_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        yield listener.getsockname()[1]


def test_fallback_keeps_socket_bound_until_shutdown(tmp_path, occupied_port):
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path, port=occupied_port)
    with server.bind_server(settings) as (actual, listener):
        assert actual.port >= 20001 and actual.port != occupied_port
        assert listener.getsockname() == (settings.host, actual.port)
        assert settings.port == occupied_port
        with socket.socket() as competitor, pytest.raises(OSError):
            competitor.bind((settings.host, actual.port))
    assert listener.fileno() == -1
    with socket.socket() as replacement:
        replacement.bind((settings.host, actual.port))


@pytest.mark.parametrize("failures", [
    [PermissionError(errno.EACCES, "denied"), OSError(errno.EADDRINUSE, "busy")],
    [OSError(10013, "Windows denied"), OSError(10048, "Windows busy")],
])
def test_skips_denied_and_occupied_ports_in_order(tmp_path, monkeypatch, failures):
    for exc in failures:
        if exc.errno in {10013, 10048}:
            exc.winerror = exc.errno
    attempts, sockets = [], []

    class Socket:
        closed = False

        def __init__(self, *_):
            sockets.append(self)

        def setsockopt(self, *_):
            pass

        def bind(self, address):
            attempts.append(address[1])
            if failures:
                raise failures.pop(0)
            self.address = address

        def getsockname(self):
            return self.address

        def close(self):
            self.closed = True

    monkeypatch.setattr(server.socket, "socket", Socket)
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path, port=28765)
    with server.bind_server(settings) as (actual, listener):
        assert attempts == [28765, 20001, 20002]
        assert actual.port == 20002
        assert all(sock.closed for sock in sockets[:-1])
        assert not listener.closed
    assert all(sock.closed for sock in sockets)


def test_unrelated_bind_error_does_not_trigger_port_scan(tmp_path, monkeypatch):
    attempts = []

    class Socket:
        closed = False

        def setsockopt(self, *_):
            pass

        def bind(self, address):
            attempts.append(address)
            raise OSError(errno.EADDRNOTAVAIL, "invalid host")

        def close(self):
            self.closed = True

    listener = Socket()
    monkeypatch.setattr(server.socket, "socket", lambda *_: listener)
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path)
    with pytest.raises(OSError, match="invalid host"), server.bind_server(settings):
        pytest.fail("must not start")
    assert len(attempts) == 1 and listener.closed


def test_exhaustion_reports_range_and_preserves_last_error(tmp_path, monkeypatch):
    attempts, closed = [], []

    class Socket:
        def setsockopt(self, *_):
            pass

        def bind(self, address):
            attempts.append(address[1])
            raise PermissionError(errno.EACCES, "denied")

        def close(self):
            closed.append(True)

    monkeypatch.setattr(server.socket, "socket", lambda *_: Socket())
    monkeypatch.setattr(server, "MAX_PORT", 20003)
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path, port=20002)
    with (
        pytest.raises(RuntimeError, match="20001–20003") as error,
        server.bind_server(settings),
    ):
        pytest.fail("must not start")
    assert attempts == [20002, 20001, 20003]
    assert len(closed) == 3
    assert isinstance(error.value.__cause__, PermissionError)


@pytest.mark.parametrize("port", [-1, 65536])
def test_invalid_port_is_not_silently_replaced(tmp_path, port):
    settings = Settings(codex_home=tmp_path, data_dir=tmp_path, port=port)
    with pytest.raises(ValueError, match="65535"), server.bind_server(settings):
        pytest.fail("must not start")
