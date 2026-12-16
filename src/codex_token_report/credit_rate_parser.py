"""Parse the Standard purchased-credit table in ChatGPT Learn's pricing document."""

from __future__ import annotations

import re
from html.parser import HTMLParser
from math import isfinite

_SECTION = re.compile(r"^## Token rates[ \t]*\n(.*?)(?=^## |\Z)", re.MULTILINE | re.DOTALL)
_HEADER = ("credits per 1m tokens", "input tokens", "cached input tokens", "output tokens")
_RATE = re.compile(r"((?:[0-9]+|[0-9]{1,3}(?:,[0-9]{3})+)(?:\.[0-9]+)?) credits?")


class _TokenTable(HTMLParser):
    """The Markdown document embeds an HTML table with notes in its footer."""

    def __init__(self):
        super().__init__()
        self.rows: list[list[str]] = []
        self.row: list[str] | None = None
        self.cell: list[str] | None = None
        self.footer = False

    def handle_starttag(self, tag, attrs):
        if tag == "tfoot":
            self.footer = True
        elif not self.footer and tag == "tr":
            if self.row is not None:
                raise ValueError("Unclosed credit rate row")
            self.row = []
        elif not self.footer and tag in {"th", "td"}:
            if self.row is None or self.cell is not None:
                raise ValueError("Malformed credit rate cell")
            self.cell = []

    def handle_data(self, data):
        if self.cell is not None:
            self.cell.append(data)

    def handle_endtag(self, tag):
        if tag == "tfoot":
            self.footer = False
        elif not self.footer and tag in {"th", "td"}:
            if self.row is None or self.cell is None:
                raise ValueError("Malformed credit rate cell")
            self.row.append("".join(self.cell))
            self.cell = None
        elif not self.footer and tag == "tr":
            if self.row is None or self.cell is not None:
                raise ValueError("Malformed credit rate row")
            self.rows.append(self.row)
            self.row = None


def _table_rows(section: str) -> list[list[str]]:
    if re.search(r"<table\b", section, re.IGNORECASE):
        tables = re.findall(r"<table\b[^>]*>(.*?)</table>", section, re.IGNORECASE | re.DOTALL)
        if len(tables) != 1:
            raise ValueError("Expected one complete credit rate table")
        parser = _TokenTable()
        parser.feed(tables[0])
        parser.close()
        if parser.row is not None or parser.footer:
            raise ValueError("Incomplete credit rate table")
        return parser.rows

    rows = [line.strip()[1:].removesuffix("|").split("|") for line in section.splitlines()
            if line.lstrip().startswith("|")]
    if len(rows) < 2 or len(rows[1]) != 4 or not all(
        re.fullmatch(r":?-+:?", cell.strip()) for cell in rows[1]
    ):
        raise ValueError("Missing credit rate table")
    return rows[:1] + rows[2:]


def _rate(text: str) -> float:
    match = _RATE.fullmatch(text)
    if match is None:
        raise ValueError("Invalid credit rate or unit")
    value = float(match[1].replace(",", ""))
    if not isfinite(value) or value <= 0:
        raise ValueError("Credit rate must be positive and finite")
    return value


def parse_credit_rates(markdown: str) -> dict[str, tuple[float, float, float]]:
    """Return credits per million input, cached input and output tokens by model."""
    section = _SECTION.search(markdown.replace("\r\n", "\n"))
    if not section:
        raise ValueError("OpenAI pricing page is missing the token rates section")
    rows = [tuple(" ".join(cell.split()).lower() for cell in row)
            for row in _table_rows(section[1])]
    if not rows or rows[0] != _HEADER:
        raise ValueError("Unexpected credit rate columns")
    rates = {}
    for row in rows[1:]:
        if len(row) != 4:
            raise ValueError("Invalid credit rate row")
        name, inputs, cached, output = row
        name = re.sub(r"\s*\\?\*$", "", name).replace("\u2011", "-")
        if re.search(r" \((?:image|text|audio|video)\)$", name):
            # A split by modality cannot be valued from a single usage token count.
            continue
        model = name.replace(" ", "-")
        if not re.fullmatch(r"[a-z0-9]+(?:[.-][a-z0-9]+)*", model) or model in rates:
            raise ValueError("Invalid or duplicate credit rate model")
        rates[model] = (_rate(inputs), _rate(cached), _rate(output))
    if not rates:
        raise ValueError("Credit rate table contains no text models")
    return rates
