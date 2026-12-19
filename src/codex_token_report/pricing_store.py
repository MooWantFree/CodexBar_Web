from __future__ import annotations

import copy
import json
import re
import threading
from collections.abc import Callable
from datetime import UTC, datetime, timedelta
from decimal import Decimal
from typing import Any
from urllib.parse import quote

import httpx

from .codex_speed import SPEED_CACHE_KEY, SPEED_PRICING_SOURCE, parse_speed_multipliers
from .credit_rate_parser import parse_credit_rates
from .credit_rates import CREDIT_CACHE_KEY, CREDIT_PRICING_SOURCE, CreditRates, credit_model
from .db import Database
from .models_dev import CATALOG_CACHE_KEY, CATALOG_URL, fetch_catalog, parse_model, valid_models
from .pricing import API_FAST_MULTIPLIERS, FAST_PRICING_VERSION, PriceCatalog
from .proxy import saved_proxy_url

_DOCS_HOST = "developers.openai.com"
_MODEL_PATTERN = re.compile(r"^[a-z0-9][a-z0-9._-]*$")


def _decimal_text(value: Decimal) -> str:
    normalized = value.normalize()
    return format(normalized, "f")


class PricingStore:
    def __init__(
        self,
        *,
        database: Database,
        fetch_models: Callable[[], dict[str, Any]] | None = None,
        fetch_codex_pricing: Callable[[], str] | None = None,
    ) -> None:
        self.database = database
        self._fetch_models_override = fetch_models
        self._fetch_codex_pricing = fetch_codex_pricing
        self._lock = threading.RLock()
        self._refresh_lock = threading.Lock()
        bundled = PriceCatalog.load_default().payload
        self.database.initialize_pricing_catalog(
            payload_json=json.dumps(bundled, ensure_ascii=False),
            source="bundled",
            fetched_at=str(bundled.get("as_of") or "") or None,
        )
        self.capture()

    def capture(self) -> None:
        with self._lock:
            self._capture(self.catalog())

    def _capture(self, catalog: PriceCatalog, *, pending_only: bool = False) -> None:
        payload = copy.deepcopy(catalog.payload)
        payload["snapshot_source"] = self.database.get_pricing_catalog()["source"]
        payload["snapshot_overrides"] = sorted(self.database.get_pricing_overrides())
        self.database.record_price_revision(payload, datetime.now(UTC).isoformat())
        self.database.capture_price_snapshots(pending_only=pending_only)

    def prepare_events(self, events: list[dict], mode: str) -> list[dict]:
        prepared, _ = self.prepare_report_events(events, mode)
        return prepared

    def prepare_report_events(
        self, events: list[dict], mode: str,
    ) -> tuple[list[dict], PriceCatalog]:
        """Prepare snapshots and return the same current catalog for the report."""
        with self._lock:
            current = self.catalog()
            # Inserts queue their own snapshots. Leave full backfills to explicit captures.
            self._capture(current, pending_only=True)
            # Range queries already joined the immutable snapshot. Only fetch
            # newly captured snapshots or events supplied by other callers.
            snapshots, revisions = self.database.price_snapshot_data(
                [event["event_id"] for event in events if event.get("revision_id") is None],
                revision_ids={event["revision_id"] for event in events if event.get("revision_id") is not None},
            )
            catalogs = {
                key: PriceCatalog(row["payload_json"], credit_rates=current.credit_rates)
                for key, row in revisions.items()
            }
            first_known: dict[str, dict | None] = {}
            first_catalogs: dict[str, PriceCatalog] = {}
            backfilled_catalogs: dict[tuple[int, str], PriceCatalog] = {}
            for event in events:
                event.pop("_price_catalog", None)
                snapshot = event if event.get("revision_id") is not None else snapshots.get(event["event_id"])
                if snapshot:
                    revision = revisions[snapshot["revision_id"]]
                    saved_catalog = catalogs[snapshot["revision_id"]]
                    model = saved_catalog.normalize_model(event.get("pricing_model") or event.get("model"))
                    event["price_snapshot"] = {
                        "revision_id": snapshot["revision_id"],
                        "observed_at": revision["observed_at"],
                        "captured_at": snapshot["captured_at"],
                        "inferred": bool(snapshot["inferred"]),
                        "price_date": catalogs[snapshot["revision_id"]].as_of,
                        "source": "override" if model in saved_catalog.payload.get("snapshot_overrides", [])
                        else saved_catalog.payload.get("snapshot_source", "unknown"),
                    }
                    if mode == "snapshot":
                        event["_price_catalog"] = catalogs[snapshot["revision_id"]]
                        raw_model = event.get("pricing_model") or event.get("model")
                        key = current.normalize_model(raw_model)
                        if model not in saved_catalog.models and current.is_openai_model(key):
                            if key not in first_known:
                                first_known[key] = (
                                    self.database.first_model_price_revision(key)
                                    if _MODEL_PATTERN.fullmatch(key) else None
                                )
                            first = first_known[key]
                            if first:
                                if key not in first_catalogs:
                                    first_catalogs[key] = PriceCatalog(first["payload_json"])
                                known = first_catalogs[key]
                                cache_key = (snapshot["revision_id"], key)
                                if cache_key not in backfilled_catalogs:
                                    payload = copy.deepcopy(saved_catalog.payload)
                                    payload["models"][key] = copy.deepcopy(known.models[key])
                                    raw_key = str(raw_model or "").strip().lower().removeprefix("openai/")
                                    payload.setdefault("aliases", {})[raw_key] = key
                                    # Keep a manual price decision from the first known revision.
                                    if key in known.payload.get("snapshot_overrides", []):
                                        payload.setdefault("snapshot_overrides", []).append(key)
                                    backfilled_catalogs[cache_key] = PriceCatalog(
                                        payload, credit_rates=current.credit_rates,
                                    )
                                event["_price_catalog"] = backfilled_catalogs[cache_key]
                                event["price_snapshot"].update(
                                    inferred=True, backfilled_revision_id=first["id"],
                                    price_date=known.as_of, observed_at=first["observed_at"],
                                    source="override" if key in known.payload.get("snapshot_overrides", [])
                                    else known.payload.get("snapshot_source", "unknown"),
                                )
                if "revision_id" in event:
                    del event["revision_id"], event["captured_at"], event["inferred"]
            return events, current

    def _base_payload(self) -> dict[str, Any]:
        row = self.database.get_pricing_catalog()
        saved = json.loads(str(row["payload_json"]))
        bundled = PriceCatalog.load_default()
        payload = copy.deepcopy(bundled.payload)
        # Legacy document prices are no longer a fallback source. Keep previous
        # models.dev entries until the complete catalog has been acquired.
        for model, entry in saved["models"].items():
            if entry.get("price_source") == "models_dev":
                payload["models"][model] = entry
                payload["as_of"] = saved["as_of"]
        cache = self._cached_models()
        if cache:
            models = set(payload["models"]) | {
                self._canonical_model(model, bundled) for model in self.database.distinct_models()
            }
            for model in models:
                try:
                    parsed = parse_model(model, cache["catalog"])
                except (TypeError, ValueError):
                    continue
                self._apply_model(payload, model, parsed, cache["fetched_at"], bundled=bundled)
            payload["as_of"] = cache["fetched_at"][:10]
        for model, entry in payload["models"].items():
            entry["api_fast_multiplier"] = API_FAST_MULTIPLIERS.get(model)
        return payload

    @staticmethod
    def _canonical_model(model: str, bundled: PriceCatalog | None = None) -> str:
        raw = model.strip().lower()
        raw = raw.removeprefix("openai/")
        catalog = bundled if bundled is not None else PriceCatalog.load_default()
        return catalog.normalize_model(raw)

    def _cached_models(self) -> dict[str, Any] | None:
        cached = self.database.get_metadata(CATALOG_CACHE_KEY)
        if cached is None:
            return None
        return json.loads(cached)

    def _cached_speed_multipliers(self) -> dict[str, Any] | None:
        cached = self.database.get_metadata(SPEED_CACHE_KEY)
        return json.loads(cached) if cached is not None else None

    def _cached_credit_rates(self) -> dict[str, Any] | None:
        cached = self.database.get_metadata(CREDIT_CACHE_KEY)
        return json.loads(cached) if cached is not None else None

    @staticmethod
    def _apply_model(
        payload: dict, model: str, parsed: dict, fetched_at: str,
        *, bundled: PriceCatalog | None = None,
    ) -> None:
        entry = payload["models"].setdefault(
            model, {"codex_credits": None, "credit_fast_multiplier": None},
        )
        # CodexBar supplements missing cache rates with bundled prices, never
        # a previous model card's rates or a different provider's same-name row.
        catalog = bundled if bundled is not None else PriceCatalog.load_default()
        bundled_entry = catalog.models.get(model, {})
        for field in ("cached_input", "cache_write"):
            if parsed["api_usd"][field] is None:
                parsed["api_usd"][field] = bundled_entry.get("api_usd", {}).get(field)
        entry.update(parsed)
        entry.update(api_fast_multiplier=API_FAST_MULTIPLIERS.get(model),
                     source_url=CATALOG_URL, price_source="models_dev", fetched_at=fetched_at)

    def catalog(self) -> PriceCatalog:
        with self._lock:
            payload = copy.deepcopy(self._base_payload())
            payload["fast_pricing_version"] = FAST_PRICING_VERSION
            overrides = self.database.get_pricing_overrides()
            for model, override in overrides.items():
                entry = payload["models"].setdefault(
                    model,
                    {
                        "display_name": model,
                        "codex_credits": None,
                        "credit_fast_multiplier": 1.0,
                    },
                )
                entry["api_usd"] = {
                    "input": float(override["input_usd"]),
                    "cached_input": float(override["cached_input_usd"]),
                    "cache_write": (
                        float(override["cache_write_usd"])
                        if override["cache_write_usd"] is not None
                        else None
                    ),
                    "output": float(override["output_usd"]),
                }
                multiplier = override["api_fast_multiplier"]
                entry["api_fast_multiplier"] = float(multiplier) if multiplier != "unknown" else None
                entry.pop("api_usd_long_context", None)
                entry["manual_price_override"] = True
            speed = self._cached_speed_multipliers()
            subscription_fast = {
                model: rates["fast"]["included_usage"]
                for model, rates in (speed or {}).get("models", {}).items()
                if "fast" in rates
            }
            return PriceCatalog(
                payload, subscription_fast_multipliers=subscription_fast,
                credit_rates=CreditRates.from_cache(self._cached_credit_rates(), speed),
            )

    @staticmethod
    def _rates(entry: dict[str, Any] | None) -> dict[str, Any] | None:
        if not entry or not entry.get("api_usd"):
            return None
        api = entry["api_usd"]
        return {
            "input": api.get("input"),
            "cached_input": api.get("cached_input"),
            "cache_write": api.get("cache_write"),
            "output": api.get("output"),
            "api_fast_multiplier": entry.get("api_fast_multiplier"),
        }

    def public_state(self) -> dict[str, Any]:
        with self._lock:
            row = self.database.get_pricing_catalog()
            base = self._base_payload()
            overrides = self.database.get_pricing_overrides()
            effective = self.catalog().payload
            discovered = {
                self._canonical_model(model)
                for model in self.database.distinct_models()
                if model.strip()
            }
            models = sorted(set(base["models"]) | set(overrides) | discovered)
            items = []
            for model in models:
                base_entry = base["models"].get(model)
                effective_entry = effective["models"].get(model)
                override = overrides.get(model)
                items.append(
                    {
                        "model": model,
                        "display_name": (
                            effective_entry or base_entry or {}
                        ).get("display_name", model),
                        "official": self._rates(base_entry),
                        "override": (
                            {
                                "input": override["input_usd"],
                                "cached_input": override["cached_input_usd"],
                                "cache_write": override["cache_write_usd"],
                                "output": override["output_usd"],
                                "api_fast_multiplier": (override["api_fast_multiplier"] if override["api_fast_multiplier"] != "unknown" else None),
                            }
                            if override
                            else None
                        ),
                        "effective": self._rates(effective_entry),
                        "source": (base_entry or {}).get("price_source", row["source"]),
                        "source_url": (
                            base_entry or {}
                        ).get(
                            "source_url",
                            f"https://{_DOCS_HOST}/api/docs/models/{quote(model, safe='')}",
                        ),
                        "fetched_at": (base_entry or {}).get("fetched_at"),
                        "override_updated_at": override["updated_at"] if override else None,
                    }
                )
            return {
                "as_of": base.get("as_of"),
                "currency": base.get("currency", "USD"),
                "basis_tokens": base.get("basis_tokens", 1_000_000),
                "source": row["source"],
                "fetched_at": row["fetched_at"],
                "refresh_attempted_at": row["refresh_attempted_at"],
                "refresh_error": row["refresh_error"],
                "models": items,
                "speed_multipliers": self._cached_speed_multipliers(),
                "credit_rates": self._cached_credit_rates(),
            }

    def set_override(self, model: str, values: dict[str, Decimal | None]) -> None:
        with self._lock:
            self.capture()
            self._set_override(model, values)
            self.capture()

    def _set_override(self, model: str, values: dict[str, Decimal | None]) -> None:
        normalized = model.strip().lower()
        if not _MODEL_PATTERN.fullmatch(normalized):
            raise ValueError("模型 ID 只能包含小写字母、数字、点、下划线和连字符")
        now = datetime.now(UTC).isoformat()
        self.database.set_pricing_override(
            model=normalized,
            values={
                "input_usd": _decimal_text(values["input"]),
                "cached_input_usd": _decimal_text(values["cached_input"]),
                "cache_write_usd": (
                    _decimal_text(values["cache_write"])
                    if values["cache_write"] is not None
                    else None
                ),
                "output_usd": _decimal_text(values["output"]),
                "api_fast_multiplier": (_decimal_text(values["api_fast_multiplier"]) if values["api_fast_multiplier"] is not None else "unknown"),
                "updated_at": now,
            },
        )

    def delete_override(self, model: str) -> bool:
        with self._lock:
            self.capture()
            deleted = self.database.delete_pricing_override(model.strip().lower())
            self.capture()
            return deleted

    def _fetch_models(self) -> dict[str, Any]:
        if self._fetch_models_override is not None:
            return self._fetch_models_override()
        return fetch_catalog(proxy_url=saved_proxy_url(self.database))

    def _refresh_codex_pricing(self, now: datetime, failed: dict[str, str]) -> dict[str, bool]:
        """Download once and keep each last good table if the other changes format."""
        updated = {"speed_multipliers_updated": False, "credit_rates_updated": False}
        if self._fetch_codex_pricing is None:
            return updated
        try:
            document = self._fetch_codex_pricing()
        except (httpx.HTTPError, UnicodeError, ValueError, TypeError) as exc:
            failed["ChatGPT Learn"] = str(exc)
            return updated

        tables = {}
        try:
            tables[SPEED_CACHE_KEY] = {
                "source_url": SPEED_PRICING_SOURCE, "models": parse_speed_multipliers(document),
            }
            updated["speed_multipliers_updated"] = True
        except (ValueError, TypeError) as exc:
            failed["ChatGPT Learn"] = str(exc)
        try:
            rates = parse_credit_rates(document)
            # A model can disappear from the live page while its calls are retained.
            previous = (self._cached_credit_rates() or {}).get("models", {})
            tables[CREDIT_CACHE_KEY] = {
                "source_url": CREDIT_PRICING_SOURCE, "models": previous | rates,
            }
            updated["credit_rates_updated"] = True
        except (ValueError, TypeError) as exc:
            failed["ChatGPT Learn (credits)"] = str(exc)
        if tables:
            with self._lock:
                self.database.set_metadata_many({
                    key: json.dumps({**table, "fetched_at": now.isoformat()}, ensure_ascii=False)
                    for key, table in tables.items()
                })
        return updated

    def refresh_on_startup(
        self, timezone: str, *, now: datetime | None = None,
    ) -> dict[str, Any] | None:
        instant = now or datetime.now(UTC)

        def fresh(entry):
            return entry is not None and timedelta(0) <= (
                instant - datetime.fromisoformat(entry["fetched_at"])
            ) < timedelta(hours=24)

        cache = self._cached_models()
        prices_current = fresh(cache)
        if prices_current:
            discovered = self.database.distinct_models()
            for model in discovered:
                try:
                    parse_model(self._canonical_model(model), cache["catalog"])
                except (TypeError, ValueError):
                    prices_current = False
                    break
        if prices_current:
            if self._fetch_codex_pricing is None:
                return None
            speeds = self._cached_speed_multipliers()
            tokens = self._cached_credit_rates()
            rates = CreditRates.from_cache(tokens, speeds)
            if fresh(speeds) and fresh(tokens) and all(
                credit_model(model) in rates.models for model in discovered
            ):
                return None
        if not self.database.claim_pricing_refresh(instant):
            return None
        if prices_current:
            # A new credit rate may be published later than its API dollar price.
            with self._refresh_lock:
                failed = {}
                updated = self._refresh_codex_pricing(instant, failed)
                return {
                    "updated_models": [], "failed_models": failed, "unavailable_models": [],
                    "fetched_at": cache["fetched_at"], **updated,
                }
        return self.refresh(now=instant)

    def refresh(self, *, now: datetime | None = None) -> dict[str, Any]:
        with self._refresh_lock:
            with self._lock:
                self.capture()
                row = self.database.get_pricing_catalog()
            payload = self._base_payload()
            models = set(payload["models"])
            for model in self.database.distinct_models():
                models.add(self._canonical_model(model))

            now = now or datetime.now(UTC)
            self.database.set_metadata("models_dev_last_attempt", now.isoformat())
            updated: list[str] = []
            failed: dict[str, str] = {}
            unavailable: list[str] = []
            try:
                remote = self._fetch_models()
                downloaded = valid_models(remote)
                cached = self._cached_models()
                merged = cached["catalog"]["openai"]["models"].copy() if cached else {}
                merged.update(downloaded)
                remote = {"openai": {"models": merged}}
                self.database.set_metadata(CATALOG_CACHE_KEY, json.dumps({
                    "fetched_at": now.isoformat(), "catalog": remote,
                }, ensure_ascii=False))
            except (httpx.HTTPError, UnicodeError, ValueError, TypeError) as exc:
                remote = None
                failed["models.dev"] = str(exc)
            for model in sorted(models):
                if remote is None or not _MODEL_PATTERN.fullmatch(model):
                    continue
                if model not in remote["openai"]["models"]:
                    unavailable.append(model)
                    continue
                try:
                    parsed = parse_model(model, remote)
                    self._apply_model(payload, model, parsed, now.isoformat())
                    updated.append(model)
                except (TypeError, ValueError) as exc:
                    failed[model] = str(exc)

            codex_updated = self._refresh_codex_pricing(now, failed)

            fetched_at = now.isoformat() if updated else row["fetched_at"]
            if updated:
                payload["as_of"] = now.date().isoformat()
            error = "; ".join(f"{model}: {message}" for model, message in failed.items()) or None
            with self._lock:
                self.capture()
                self.database.save_pricing_catalog(
                    payload_json=json.dumps(payload, ensure_ascii=False),
                    source="models_dev" if updated else str(row["source"]),
                    fetched_at=fetched_at,
                    refresh_attempted_at=now.isoformat(),
                    refresh_error=error,
                )
                self.capture()
            return {
                "updated_models": updated,
                "failed_models": failed,
                "unavailable_models": unavailable,
                "fetched_at": fetched_at,
                **codex_updated,
            }
