from __future__ import annotations

import re
from datetime import UTC, datetime
from math import isfinite
from typing import Any
from zoneinfo import ZoneInfo

import httpx

SPEED_PRICING_URL = "https://learn.chatgpt.com/docs/pricing.md"
SPEED_PRICING_SOURCE = "https://learn.chatgpt.com/docs/pricing#speed-multipliers"
SPEED_CACHE_KEY = "codex_speed_multipliers_v1"
_SECTION = re.compile(r"^## Speed multipliers[ \t]*\n(.*?)(?=^## |\Z)", re.MULTILINE | re.DOTALL)
_MODE = re.compile(r"^[ \t]*(Fast|Ultrafast)[ \t]*$", re.MULTILINE)
_NUMBER = r"\d+(?:\.\d+)?"
_RATE = re.compile(rf"({_NUMBER})[x×]")
_CREDITS = re.compile(rf"({_NUMBER})[x×](?:\\?\*\s*/\s*({_NUMBER})[x×])?")
_PROMOTION_END = re.compile(
    rf"\\?\* For (?P<models>.+?), .*?\b(?:cost|costs) (?P<rate>{_NUMBER})[x×] "
    r"starting (?P<date>[A-Z][a-z]+ \d{1,2}, \d{4}) \(Pacific time\)",
)
_MODEL_BREAK = re.compile(r"<br\s*/?>", re.IGNORECASE)
_MODEL = re.compile(r"[a-z0-9][a-z0-9.-]*(?: [a-z0-9][a-z0-9.-]*)*", re.IGNORECASE)
_HEADER = ("Model", "Included usage", "Credits / PAYG")


def _positive_rate(value: str) -> float:
    rate = float(value)
    if not isfinite(rate) or rate <= 0:
        raise ValueError("OpenAI speed multiplier must be a positive finite number")
    return rate


def parse_speed_multipliers(markdown: str) -> dict[str, Any]:
    section = _SECTION.search(markdown)
    if section is None:
        raise ValueError("OpenAI pricing page is missing the speed multiplier section")
    body = section[1]
    blocks = _MODE.split(body)
    if blocks[1::2] != ["Fast", "Ultrafast"]:
        raise ValueError("OpenAI pricing page is missing a Fast or Ultrafast table")

    scheduled = {}
    for change in _PROMOTION_END.finditer(" ".join(body.split())):
        start = datetime.strptime(change["date"], "%B %d, %Y").replace(
            tzinfo=ZoneInfo("America/Los_Angeles"),
        )
        for name in re.split(r",\s*(?:and\s+)?|\s+and\s+", change["models"]):
            scheduled[name] = {
                "multiplier": _positive_rate(change["rate"]),
                "effective_at": start.astimezone(UTC).isoformat(),
            }

    models: dict[str, Any] = {}
    for mode, table in zip(blocks[1::2], blocks[2::2], strict=True):
        mode = mode.lower()
        rows = (
            tuple(cell.strip() for cell in line.strip().strip("|").split("|"))
            for line in table.splitlines()
            if line.lstrip().startswith("|")
        )
        if next(rows, None) != _HEADER:
            raise ValueError(f"OpenAI {mode} table has unexpected columns")
        separator = next(rows, ())
        if len(separator) != len(_HEADER) or not all(
            re.fullmatch(r":?-+:?", cell) for cell in separator
        ):
            raise ValueError(f"OpenAI {mode} table is missing its Markdown header separator")

        seen = set()
        for cells in rows:
            if len(cells) != len(_HEADER):
                raise ValueError(f"OpenAI {mode} table has an invalid row")
            names, included, credits = cells
            included_rate = _RATE.fullmatch(included)
            credit_rate = _CREDITS.fullmatch(credits)
            if included_rate is None or credit_rate is None:
                raise ValueError(f"OpenAI {mode} table has an invalid multiplier")
            for name in _MODEL_BREAK.split(names):
                name = " ".join(name.split())
                if not _MODEL.fullmatch(name) or name.lower() in seen:
                    raise ValueError(f"OpenAI {mode} table has an invalid or duplicate model")
                seen.add(name.lower())
                rates: dict[str, Any] = {
                    "included_usage": _positive_rate(included_rate[1]),
                    "credits": _positive_rate(credit_rate[1]),
                }
                if credit_rate[2]:
                    change = scheduled.get(name)
                    if change is None or change["multiplier"] != _positive_rate(credit_rate[2]):
                        raise ValueError(f"OpenAI {mode} table is missing the Credits change date")
                    rates["credits_change"] = change
                model_id = name.lower().replace(" ", "-")
                models.setdefault(model_id, {"display_name": name})[mode] = rates
        if not seen:
            raise ValueError(f"OpenAI {mode} table contains no model prices")
    return models


def fetch_speed_multipliers(*, proxy_url: str | None = None) -> dict[str, Any]:
    with httpx.Client(timeout=10.0, proxy=proxy_url) as client, client.stream(
        "GET", SPEED_PRICING_URL, headers={"User-Agent": "codex-token-report"},
    ) as response:
        response.raise_for_status()
        body = bytearray()
        for chunk in response.iter_bytes():
            body.extend(chunk)
            if len(body) > 1_000_000:
                raise ValueError("OpenAI speed pricing document is too large")
    return parse_speed_multipliers(body.decode("utf-8"))
