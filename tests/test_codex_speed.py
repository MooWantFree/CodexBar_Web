from datetime import UTC, datetime, timedelta
from decimal import Decimal

import pytest

from codex_token_report.codex_speed import parse_speed_multipliers
from codex_token_report.db import Database
from codex_token_report.pricing_store import PricingStore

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

    def fetch():
        return parse_speed_multipliers(document)

    store = PricingStore(
        database=database, fetch_models=lambda: models_dev, fetch_speed_multipliers=fetch,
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
