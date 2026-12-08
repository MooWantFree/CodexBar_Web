from datetime import UTC, datetime, timedelta

import pytest

from codex_token_report.credit_rates import credit_charge
from codex_token_report.db import Database
from codex_token_report.pricing_store import PricingStore
from codex_token_report.quota_archive import QuotaArchive
from codex_token_report.quota_credit_fit import REFERENCE, Sample, fit_weights
from codex_token_report.quota_value_history import QuotaValueHistory

ASTRA = "gpt-6.2-astra"


def test_public_rates_do_not_double_count_cache_reasoning_or_long_context():
    stamp = "2026-12-01T00:00:00+00:00"
    assert credit_charge("openai/gpt-6.2-sol-2026-11-17", "priority",
                         1_000_000, 800_000, 20_000, stamp) == (REFERENCE, 34.0)
    assert credit_charge(ASTRA, "standard", 1_000_000, 800_000, 20_000, stamp) == (ASTRA, 68.0)
    assert credit_charge(ASTRA, "unknown", 100, 0, 1, stamp)[0] is None
    assert credit_charge("codex-auto-review", "standard", 100, 0, 1, stamp)[0] is None


def test_fit_recovers_independent_weights_from_mixed_samples_and_bridges_generations():
    old = "gpt-6.1-sol"
    cycles = [(0, 10, [Sample({old: 500, ASTRA: 200}, 8, 5),
                         Sample({old: 100, ASTRA: 800}, 13, 10)]),
              (100, 110, [Sample({REFERENCE: 600, ASTRA: 100}, 7.5, 105),
                           Sample({REFERENCE: 200, ASTRA: 800}, 14, 110)])]
    fit = fit_weights(cycles, 20)["models"]
    assert fit[REFERENCE]["weight"] == 1.
    assert fit[ASTRA]["weight"] == pytest.approx(1.5)
    assert fit[old]["weight"] == pytest.approx(1.)
    assert fit[old]["anchor"] == ASTRA


def test_a_fixed_mix_and_disconnected_models_do_not_produce_weights():
    samples = [Sample({REFERENCE: 100, ASTRA: 400}, 8, 2),
               Sample({REFERENCE: 200, ASTRA: 800}, 13, 3)]
    fit = fit_weights([(0, 3, samples), (80, 90, [Sample({"other": 800}, 10, 90)])], 10)
    assert fit["models"][ASTRA]["weight"] is None
    assert fit["models"]["other"]["weight"] is None


def test_fit_allows_different_cycle_capacities_and_discounts_unpriced_intervals():
    cycles = []
    for index, speed in enumerate([1.15, .85]):
        models = [REFERENCE] * 6 + [ASTRA] if index == 0 else [ASTRA] * 6 + [REFERENCE]
        start = index * 10
        samples = [Sample({m: 500}, 5 * speed * (1.4 if m == ASTRA else 1.), start + i)
                   for i, m in enumerate(models)]
        cycles.append((start, start + 6, samples))
    cycles.append((20, 24, [Sample({"rare": 100}, 80, 24, priced_fraction=.01)]))
    models = fit_weights(cycles, 100)["models"]
    assert models[ASTRA]["weight"] == pytest.approx(1.4, abs=.07)
    assert models["rare"]["weight"] is None


@pytest.mark.parametrize("source", ["legacy", "saved", "late_scan", "current_only"])
def test_partial_cycle_uses_matched_deltas_in_live_archive_and_reading_details(tmp_path, source):
    db = Database(tmp_path / "usage.sqlite3")
    history = QuotaValueHistory(db, PricingStore(database=db), "UTC")
    start = datetime(2026, 12, 1, tzinfo=UTC)
    reset = (start + timedelta(days=7)).timestamp()

    def reading(hour, used):
        return {"status": "ready", "plan_type": "pro", "fetched_at": (
            start + timedelta(hours=hour)).isoformat(), "windows": [{
                "limit_id": "codex", "window_minutes": 10080, "slot": "primary",
                "resets_at": reset, "used_percent": used,
            }]}
    events = []
    for index, model in enumerate([REFERENCE, REFERENCE, ASTRA, "codex-auto-review"]):
        stamp = start + timedelta(hours=index, minutes=10)
        events.append({
            "event_id": str(index), "ordinal": index, "source_file": "fixture.jsonl",
            "source_kind": "token_usage_record", "timestamp_utc": stamp.isoformat(),
            "local_date": "2026-12-01", "model": model, "pricing_model": model,
            "turn_id": None, "response_id": str(index), "input_tokens": 1_000_000,
            "cached_input_tokens": 0, "cache_write_input_tokens": 0, "output_tokens": 0,
            "reasoning_output_tokens": 0, "total_tokens": 1_000_000,
            "service_tier": "standard", "tier_source": "fixture",
        })
    def save(rows):
        db.replace_file_events(source_file="fixture.jsonl", mtime_ns=1, size_bytes=1, parse_errors=0,
                               scanned_at=start.isoformat(), events=rows)

    save(events[1:] if source == "late_scan" else events)
    history.observe("account", reading(1, 20))
    if source == "late_scan":
        save(events)  # The newly discovered call happened before the 20% baseline.
    for hour, used in [(2, 24), (4, 48)]:
        history.observe("account", reading(hour, used))
    if source == "legacy":
        with db.connect() as con:
            con.execute("UPDATE quota_value_observations SET payload_json="
                        "json_remove(payload_json,'$.credit_basis')")
    elif source == "saved":
        # New samples still have a basis when source events are no longer available.
        with db.connect() as con:
            con.execute("DELETE FROM usage_events")
    elif source == "current_only":
        with db.connect() as con:
            con.execute("DELETE FROM quota_value_observations WHERE price_mode='snapshot'")
    mode = "current" if source == "current_only" else "snapshot"
    report = history.credits.enrich("account", history.records("account", price_mode=mode))
    cycle = report["cycles"][0]
    estimate = cycle["credit_estimate"]
    assert report["credit_fits"][0]["models"][ASTRA]["weight"] == pytest.approx(1.5)
    assert estimate["public_credits"] == 250
    assert estimate["from_percent"] == 20 and estimate["observed_points"] == 28
    assert estimate["full"] == pytest.approx(1250)
    assert estimate["used"] == pytest.approx(600) and estimate["remaining"] == pytest.approx(650)
    assert estimate["unpriced_calls"] == 1
    details = history.credits.enrich("account", history.observations(
        "account", cycle["id"], price_mode=mode,
    ))
    assert details["observations"][0]["credit_estimate"] == estimate
    assert details["observations"][-1]["credit_estimate"]["full"] is None
    saved = history.credits.enrich("account", history.latest_report("account", price_mode="current"))
    assert saved["windows"][0]["credit_estimate"] == estimate
    other = history.credits.enrich("other", {
        "status": "ready", "windows": history.records("account", price_mode=mode)["cycles"],
    })
    assert "credit_estimate" not in other["windows"][0]

    # An account switch can be recorded even when no dollar snapshot was possible.
    QuotaArchive(db, tmp_path).save("other", reading(3, 0))
    after_switch = history.credits.enrich("account", history.records("account", price_mode=mode))
    assert after_switch["cycles"][0]["credit_estimate"]["full"] is None
