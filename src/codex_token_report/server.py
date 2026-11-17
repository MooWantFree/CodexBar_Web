from __future__ import annotations

import errno
import logging
import os
import socket
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import replace
from itertools import chain

from .config import Settings

FALLBACK_PORT_START = 20001
MAX_PORT = 65535


def browser_url(settings: Settings) -> str:
    host = settings.host
    if host in {"0.0.0.0", "::"}:
        host = "127.0.0.1" if host == "0.0.0.0" else "::1"
    if ":" in host:
        host = f"[{host}]"
    return f"http://{host}:{settings.port}"


@contextmanager
def bind_server(settings: Settings) -> Iterator[tuple[Settings, socket.socket]]:
    """Keep the successful binding open until the server has shut down."""
    if not 0 <= settings.port <= MAX_PORT:
        raise ValueError("端口必须在 0 到 65535 之间。")
    family = socket.AF_INET6 if ":" in settings.host else socket.AF_INET
    last_error = None
    listener = None
    for port in chain((settings.port,), range(FALLBACK_PORT_START, MAX_PORT + 1)):
        if last_error is not None and port == settings.port:
            continue
        candidate = socket.socket(family, socket.SOCK_STREAM)
        try:
            # Windows SO_REUSEADDR can steal another application's binding.
            if os.name == "nt":
                candidate.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            else:
                candidate.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            candidate.bind((settings.host, port))
        except OSError as exc:
            candidate.close()
            if exc.errno not in {errno.EACCES, errno.EADDRINUSE} and getattr(
                exc, "winerror", None,
            ) not in {10013, 10048}:
                raise
            if last_error is None:
                logging.getLogger(__name__).warning(
                    "Cannot bind %s:%s (%s); trying ports %s-%s",
                    settings.host, settings.port, exc, FALLBACK_PORT_START, MAX_PORT,
                )
            last_error = exc
            continue
        listener = candidate
        break
    if listener is None:
        raise RuntimeError(
            f"无法绑定端口 {settings.port}，且 {FALLBACK_PORT_START}–{MAX_PORT} 没有可用端口。"
        ) from last_error
    try:
        actual = replace(settings, port=listener.getsockname()[1])
        logging.getLogger(__name__).info("Web service bound to %s", browser_url(actual))
        yield actual, listener
    finally:
        listener.close()
