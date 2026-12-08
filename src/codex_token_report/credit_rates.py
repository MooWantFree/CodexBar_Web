"""Public Codex purchased-credit rates, independent of API dollars and quota weights."""

from __future__ import annotations

import re
from collections import Counter
from functools import lru_cache

# Credits per million uncached input / cached input / output tokens.
# https://learn.chatgpt.com/docs/pricing#token-rates (verified 2026-12-09)
_RATES = {
    "gpt-6.2-sol": (50, 2.5, 250), "gpt-6.2-astra": (200, 10, 1000),
    "gpt-6.1-sol": (50, 2.5, 250), "gpt-6.1-terra": (25, 1.25, 125),
    "gpt-6-astra": (250, 25, 1250), "gpt-6-sol": (50, 5, 250),
    "gpt-6-luna": (2.5, .25, 12.5), "gpt-5.6-sol": (125, 12.5, 750),
    "gpt-5.6-terra": (50, 5, 300), "gpt-5.6-luna": (5, .5, 30),
    "gpt-5.5": (125, 12.5, 750), "gpt-5.4": (62.5, 6.25, 375),
}
_FAST = {name for name in _RATES if name.startswith("gpt-6")}


@lru_cache(maxsize=256)
def _model(name: str) -> str:
    name = name.lower().strip().removeprefix("openai/")
    name = re.sub(r"-\d{4}-\d{2}-\d{2}$", "", name)
    return "gpt-5.6-sol" if name in {"gpt-5.6", "gpt-5.6-fast", "gpt-5.6-priority"} else name


def credit_charge(name, tier, inputs, cached, output, timestamp):
    model = _model(name or "")
    rates = _RATES.get(model)
    if rates is None:
        return None, 0.
    if model == "gpt-5.6-sol":
        if timestamp[:10] <= "2026-11-21":
            rates = (100, 10, 500)
        elif timestamp[:10] < "2026-12-09":
            # The exact end of the earlier promotion was not published.
            return None, 0.
    if tier == "standard":
        multiplier = 1
    elif tier in {"priority", "fast"} and model in _FAST:
        multiplier = 2
    else:
        return None, 0.
    # Input includes cache reads/writes. Credit billing has no separate write fee.
    charge = (max(0, inputs - cached) * rates[0] + min(cached, inputs) * rates[1]
              + output * rates[2]) * multiplier / 1_000_000
    return model, charge


def credit_basis(events: list[dict]) -> dict:
    amounts = Counter()
    unknown = 0
    for event in events:
        model, charge = credit_charge(
            event.get("pricing_model") or event.get("model"), event.get("service_tier"),
            event["input_tokens"], event["cached_input_tokens"], event["output_tokens"],
            event["timestamp_utc"],
        )
        if model is None:
            unknown += 1
        else:
            amounts[model] += charge
    return {"models": dict(amounts), "unpriced_calls": unknown, "calls": len(events)}
