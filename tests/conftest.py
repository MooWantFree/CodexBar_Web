import json

import pytest

from codex_token_report import quota
from codex_token_report.codex_speed import SPEED_CACHE_KEY, SPEED_PRICING_SOURCE


@pytest.fixture(autouse=True)
def isolate_pricing_network(monkeypatch):
    def disabled_catalog(**_):
        raise ValueError("Pricing network is disabled in tests")

    monkeypatch.setattr("codex_token_report.pricing_store.fetch_catalog", disabled_catalog)
    monkeypatch.setattr("codex_token_report.main.fetch_speed_multipliers", lambda **_: {
        "gpt-6.1-sol": {
            "display_name": "GPT-6.1 Sol",
            "fast": {"included_usage": 2.5, "credits": 2.0},
        },
    })


@pytest.fixture
def published_fast_rates():
    def install(database, rates):
        database.set_metadata(SPEED_CACHE_KEY, json.dumps({
            "fetched_at": "2026-11-21T00:00:00+00:00",
            "source_url": SPEED_PRICING_SOURCE,
            "models": {
                model: {"fast": {"included_usage": multiplier, "credits": 2}}
                for model, multiplier in rates.items()
            },
        }))

    return install


@pytest.fixture(autouse=True)
def isolate_quota_rpc(monkeypatch):
    def disabled_commands():
        return [["test-codex"]]

    monkeypatch.setattr(quota, "_codex_commands", disabled_commands)
    enter = quota.CodexRPC.__enter__

    def mocked_enter(self):
        # Explicit fake CLI tests replace the command; ordinary lifespan tests
        # must never launch a real client or query the developer's account.
        if quota._codex_commands is disabled_commands:
            raise quota.QuotaError("Quota RPC is disabled in tests")
        return enter(self)

    monkeypatch.setattr(quota.CodexRPC, "__enter__", mocked_enter)
