from __future__ import annotations

import os
from typing import TYPE_CHECKING
from urllib.parse import urlsplit

if TYPE_CHECKING:
    from .db import Database

PROXY_URL_METADATA_KEY = "settings.proxy_url"
_PROXY_VARIABLES = ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "WS_PROXY", "WSS_PROXY")
_INVALID_URL = "请输入有效的 HTTP 或 HTTPS 代理地址，例如 http://127.0.0.1:7890。"


def validate_proxy_url(value: str | None) -> str | None:
    address = (value or "").strip()
    if not address:
        return None
    if any(char.isspace() or ord(char) < 32 or char == "\\" for char in address):
        raise ValueError(_INVALID_URL)
    if "://" not in address:
        address = f"http://{address}"
    try:
        url = urlsplit(address)
        valid = (
            url.scheme in {"http", "https"}
            and url.hostname
            and url.username is None
            and url.password is None
            and url.port != 0
            and not url.netloc.endswith(":")
            and url.path in {"", "/"}
            and "?" not in address
            and "#" not in address
        )
    except ValueError as exc:
        raise ValueError(_INVALID_URL) from exc
    if not valid:
        raise ValueError(_INVALID_URL)
    return f"{url.scheme}://{url.netloc}"


def saved_proxy_url(database: Database) -> str | None:
    return database.get_metadata(PROXY_URL_METADATA_KEY) or None


def proxy_environment(env: dict[str, str], proxy_url: str) -> dict[str, str]:
    overrides = dict.fromkeys(_PROXY_VARIABLES, proxy_url)
    overrides["NO_PROXY"] = "localhost,127.0.0.1,::1"
    configured = {name: value for name, value in env.items() if name.upper() not in overrides}
    configured.update(overrides)
    if os.name != "nt":
        configured.update({name.lower(): value for name, value in overrides.items()})
    return configured
