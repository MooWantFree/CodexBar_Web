from datetime import UTC, datetime, timedelta
from decimal import Decimal

import pytest

from codex_token_report.codex_speed import parse_speed_multipliers
from codex_token_report.credit_rates import credit_charge
from codex_token_report.db import Database
from codex_token_report.pricing_store import PricingStore
from codex_token_report.quota_value import build_quota_value_report
from codex_token_report.quota_value_history import QuotaValueHistory

MARKDOWN = r"""
## Speed multipliers

Fast

| Model | Included usage | Credits / PAYG |
| --- | --- | --- |
| GPT-6.2 Astra<br />GPT-6.2 Sol | 2x | 2x |
| GPT-6.1 Sol<br />GPT-6.1 Terra | 2.5x | 2x |

Ultrafast

| Model | Included usage | Credits / PAYG |
| --- | --- | --- |
| GPT-6.2 Astra<br />GPT-6.2 Sol | 6x | 3x\* / 6x |

\* For GPT-6.2 Astra and GPT-6.2 Sol, eligible overages paid with purchased
credits and eligible Enterprise pay-as-you-go usage cost 3x the Standard rate
through February 28, 2027. Both cost 6x starting March 1, 2027 (Pacific time).

## Token rates
| Credits per 1M tokens | Input Tokens | Cached input tokens | Output Tokens |
| --- | --- | --- | --- |
| GPT-6.1 Sol | 50 credits | 2.5 credits | 250 credits |
"""


def test_parse_included_usage_credits_and_scheduled_price() -> None:
    rows = parse_speed_multipliers(MARKDOWN)
    assert rows["gpt-6.1-terra"] == {
        "display_name": "GPT-6.1 Terra",
        "fast": {"included_usage": 2.5, "credits": 2},
    }
    assert rows["gpt-6.2-astra"]["ultrafast"] == rows["gpt-6.2-sol"]["ultrafast"] == {
        "included_usage": 6,
        "credits": 3,
        "credits_change": {"multiplier": 6, "effective_at": "2027-03-01T08:00:00+00:00"},
    }
    with pytest.raises(ValueError, match="Credits change date"):
        parse_speed_multipliers(MARKDOWN.replace("March 1, 2027", "an unspecified date"))


def test_speed_refresh_is_independent_of_source_prices_and_manual_overrides(tmp_path) -> None:
    database = Database(tmp_path / "usage.sqlite3")
    now = datetime(2026, 11, 21, tzinfo=UTC)
    model = "gpt-6.1-sol"
    models_dev = {"openai": {"models": {model: {
        "cost": {"input": 2, "output": 10, "cache_read": 0.1, "cache_write": 2.5},
    }}}}
    store = PricingStore(database=database, fetch_models=lambda: models_dev)
    store.refresh(now=now)
    store.set_override(model, {
        "input": Decimal(2), "cached_input": Decimal("0.1"), "cache_write": Decimal("2.5"),
        "output": Decimal(10), "api_fast_multiplier": Decimal("2.5"),
    })
    overrides = database.get_pricing_overrides()
    document = MARKDOWN

    store = PricingStore(
        database=database, fetch_models=lambda: models_dev, fetch_codex_pricing=lambda: document,
    )
    assert store.refresh_on_startup(
        "Asia/Taipei", now=now + timedelta(minutes=16),
    )["speed_multipliers_updated"]
    assert store.refresh_on_startup("Asia/Taipei", now=now + timedelta(hours=1)) is None
    cached = store.public_state()["speed_multipliers"]
    assert cached["models"][model]["fast"]["credits"] == 2
    assert database.get_pricing_overrides() == overrides

    document = ""
    models_dev["openai"]["models"][model]["cost"]["input"] = 4
    refresh = store.refresh(now=now + timedelta(hours=1))
    assert model in refresh["updated_models"]
    assert "ChatGPT Learn" in refresh["failed_models"]
    assert store.public_state()["speed_multipliers"] == cached
    assert database.get_pricing_overrides() == overrides


def test_credit_tables_survive_partial_refresh_and_restart(tmp_path):
    db = Database(tmp_path / "usage.sqlite3")
    document = MARKDOWN.replace("GPT-6.1 Sol", "GPT-9 Test")

    def offline():
        raise ValueError("models.dev is offline")

    store = PricingStore(database=db, fetch_models=offline, fetch_codex_pricing=lambda: document)
    assert store.refresh()["credit_rates_updated"]
    tokens = store.public_state()["credit_rates"]
    assert tokens["models"]["gpt-9-test"] == [50, 2.5, 250]
    document = document.replace("50 credits", "$50").replace("2.5x | 2x", "2.5x | 3x")
    result = store.refresh()
    assert result["speed_multipliers_updated"] and not result["credit_rates_updated"]
    assert store.public_state()["credit_rates"] == tokens
    document = MARKDOWN.replace("GPT-6.1 Sol", "GPT-9 Test").replace(
        "50 credits", "70 credits", 1,
    ).replace("## Speed multipliers", "## Other")
    result = store.refresh()
    assert result["credit_rates_updated"] and not result["speed_multipliers_updated"]
    reopened = PricingStore(database=Database(db.path))
    card = reopened.catalog().credit_rates
    assert credit_charge("gpt-9-test", "priority", 1_000_000, 0, 0, "2026-12-15", card) == (
        "gpt-9-test", 210,
    )
    assert credit_charge("other/gpt-9-test", "standard", 1, 0, 0, "2026-12-15", card) == (None, 0)


def test_new_credit_rate_reprices_retained_calls_without_new_scan_or_quota_read(tmp_path):
    db = Database(tmp_path / "usage.sqlite3")
    start = datetime(2026, 12, 15, tzinfo=UTC)
    model = "gpt-9-test"
    document = MARKDOWN
    requests = []

    def fetch_prices():
        requests.append("usd")
        return {"openai": {"models": {model: {"cost": {"input": 4, "output": 10}}}}}

    def fetch_document():
        requests.append("learn")
        return document

    store = PricingStore(database=db, fetch_models=fetch_prices, fetch_codex_pricing=fetch_document)
    history = QuotaValueHistory(db, store, "UTC")
    store.refresh(now=start)
    db.replace_file_events(
        source_file="test", mtime_ns=1, size_bytes=1, parse_errors=0, scanned_at=start.isoformat(),
        events=[{
            "event_id": str(i), "source_file": "test", "source_kind": "token_usage_record",
            "timestamp_utc": (start + timedelta(minutes=minute)).isoformat(),
            "local_date": start.date().isoformat(), "model": model, "pricing_model": model,
            "turn_id": None, "response_id": str(i), "service_tier": "priority",
            "tier_source": "fixture", "input_tokens": 100_000, "cached_input_tokens": 0,
            "cache_write_input_tokens": 0, "output_tokens": 0, "reasoning_output_tokens": 0,
            "total_tokens": 100_000,
        } for i, minute in enumerate((1, 6))],
    )

    def reading(minute):
        return {
            "status": "ready", "plan_type": "pro",
            "fetched_at": (start + timedelta(minutes=minute)).isoformat(),
            "windows": [{"limit_id": "codex", "slot": "primary", "window_minutes": 300,
                         "resets_at": (start + timedelta(hours=5)).timestamp(), "used_percent": minute}],
        }

    for minute in (5, 10):
        history.observe("alice", reading(minute))
    saved = history.latest_report("alice")
    assert saved["windows"][0]["credit_basis"]["unpriced_calls"] == 2

    def latest_estimate():
        result = history.credits.enrich("alice", history.records("alice"))
        return result["cycles"][0]["credit_estimate"]

    assert latest_estimate()["unpriced_calls"] == 1
    assert store.refresh_on_startup("UTC", now=start + timedelta(minutes=14)) is None
    document = MARKDOWN.replace("GPT-6.1 Sol", "GPT-9 Test")
    assert store.refresh_on_startup("UTC", now=start + timedelta(minutes=16))["credit_rates_updated"]
    assert store.refresh_on_startup("UTC", now=start + timedelta(hours=1)) is None
    assert requests == ["usd", "learn", "learn"]
    assert latest_estimate()["public_credits"] == 10  # 100k tokens at 50 credits/M, Fast 2x.
    assert latest_estimate()["unpriced_calls"] == 0
    assert history.latest_report("alice") == saved
    document = document.replace("2.5x | 2x", "2.5x | 3x")
    store.refresh(now=start + timedelta(hours=2))
    assert latest_estimate()["public_credits"] == 15
    for mode in ("snapshot", "current"):
        live = build_quota_value_report(reading(10), db, store, price_mode=mode)
        window = live["windows"][0]
        assert window["credit_basis"]["models"] == {model: 30}
        assert window["total"]["credits_known"] == 30
        assert history.credits.enrich("alice", live)["windows"][0]["credit_estimate"] == latest_estimate()
