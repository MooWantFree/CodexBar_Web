from __future__ import annotations

from collections import defaultdict
from dataclasses import dataclass, field
from datetime import datetime
from decimal import Decimal
from math import isfinite
from typing import Any
from zoneinfo import ZoneInfo

from .credit_rates import BUNDLED_RATES, credit_basis
from .pricing import PriceCatalog, PriceResult


def _report_model(event: dict[str, Any]) -> str | None:
    model = event.get("model")
    if model and model.strip():
        return model
    # For a blank usage model, the pricing model comes from the matched request.
    return (event.get("pricing_model") or "").strip() or None


def _empty_bucket(key: str) -> dict[str, Any]:
    return {
        "key": key,
        "calls": 0,
        "timed_calls": 0,
        "timed_output_tokens": 0,
        "estimated_work_seconds": 0.0,
        "input_tokens": 0,
        "uncached_input_tokens": 0,
        "cached_input_tokens": 0,
        "cache_write_input_tokens": 0,
        "output_tokens": 0,
        "reasoning_output_tokens": 0,
        "total_tokens": 0,
        "long_context_calls": 0,
        "standard_calls": 0,
        "fast_calls": 0,
        "unknown_tier_calls": 0,
        "fast_tokens": 0,
        "priced_calls": 0,
        "unpriced_tokens": 0,
        "api_usd_known": Decimal(0),
        "standard_api_usd_known": Decimal(0),
        "fast_surcharge_usd": Decimal(0),
        "unknown_fast_price_calls": 0,
        "fast_standard_fallback_calls": 0,
        "fast_standard_fallback_usd": Decimal(0),
        "credits_known": Decimal(0),
        "standard_credits_known": Decimal(0),
        "credit_priced_calls": 0,
        "inferred_price_calls": 0,
    }


def _add_event(
    primary_bucket: dict[str, Any], event: dict[str, Any], catalog: PriceCatalog,
    *, fast_standard_fallback: bool = True, prices: dict[str, PriceResult] | None = None,
    additional_buckets: tuple[dict[str, Any], ...] = (),
) -> None:
    input_tokens = int(event["input_tokens"])
    cached = int(event["cached_input_tokens"])
    cache_write = int(event["cache_write_input_tokens"])
    output = int(event["output_tokens"])
    service_tier = str(event.get("service_tier") or "unknown")
    event_catalog = event.get("_price_catalog", catalog)
    pricing_model = event.get("pricing_model") or event.get("model")
    result = prices.get(event["event_id"]) if prices is not None else None
    if result is None:
        result = event_catalog.calculate(
            model=pricing_model,
            input_tokens=input_tokens,
            cached_input_tokens=cached,
            cache_write_input_tokens=cache_write,
            output_tokens=output,
            service_tier=service_tier,
            timestamp_utc=event.get("timestamp_utc"),
        )
        if prices is not None:
            prices[event["event_id"]] = result
    service_tier = result.service_tier
    inferred = int(event.get("price_snapshot", {}).get("inferred", False))
    uncached = max(0, input_tokens - cached - cache_write)
    reasoning = int(event["reasoning_output_tokens"])
    tokens = input_tokens + output
    long_context = int(result.is_long_context)
    base_usd = result.standard_api_usd
    # Price modes select the base rates. Apply the published subscription Fast
    # multiplier to both current and historical requests.
    multiplier = (
        catalog.subscription_fast_multiplier(pricing_model)
        if service_tier == "priority" else Decimal(1)
    )
    equivalent_usd = None
    surcharge = Decimal(0)
    if base_usd is not None and multiplier is not None:
        equivalent_usd = base_usd * multiplier
        surcharge = equivalent_usd - base_usd
    fallback = (
        fast_standard_fallback
        and multiplier is None
        and base_usd is not None
        and event_catalog.can_estimate_fast_from_standard(pricing_model)
    )
    standard_credits = result.standard_codex_credits or Decimal(0)
    # Normalize and evaluate a request once, while retaining event-order Decimal
    # additions in every grouping (rolling up subtotals changes rounding order).
    duration = event.get("estimated_work_seconds")
    has_timing = (
        isinstance(duration, (int, float)) and not isinstance(duration, bool)
        and isfinite(duration) and duration > 0
    )
    for bucket in (primary_bucket, *additional_buckets):
        bucket["calls"] += 1
        if has_timing:
            bucket["timed_calls"] += 1
            bucket["timed_output_tokens"] += output
            bucket["estimated_work_seconds"] += duration
        bucket["inferred_price_calls"] += inferred
        bucket["input_tokens"] += input_tokens
        bucket["uncached_input_tokens"] += uncached
        bucket["cached_input_tokens"] += cached
        bucket["cache_write_input_tokens"] += cache_write
        bucket["output_tokens"] += output
        bucket["reasoning_output_tokens"] += reasoning
        bucket["total_tokens"] += tokens
        bucket["long_context_calls"] += long_context
        if service_tier == "priority":
            bucket["fast_calls"] += 1
            bucket["fast_tokens"] += tokens
        elif service_tier == "standard":
            bucket["standard_calls"] += 1
        else:
            bucket["unknown_tier_calls"] += 1
        if base_usd is not None:
            bucket["standard_api_usd_known"] += base_usd
        if service_tier == "priority" and equivalent_usd is None:
            bucket["unknown_fast_price_calls"] += 1
        if equivalent_usd is not None:
            bucket["priced_calls"] += 1
            # Preserve the report field used by clients and CSV exports.
            bucket["api_usd_known"] += equivalent_usd
            bucket["fast_surcharge_usd"] += surcharge
        else:
            bucket["unpriced_tokens"] += tokens
            if fallback:
                # Count a displayable Standard base without claiming the Fast rate
                # is known, adding a surcharge, or increasing price coverage.
                bucket["priced_calls"] += 1
                bucket["api_usd_known"] += base_usd
                bucket["fast_standard_fallback_calls"] += 1
                bucket["fast_standard_fallback_usd"] += base_usd
        if result.codex_credits is not None:
            bucket["credit_priced_calls"] += 1
            bucket["credits_known"] += result.codex_credits
            bucket["standard_credits_known"] += standard_credits


def _serialize_bucket(bucket: dict[str, Any]) -> dict[str, Any]:
    result = dict(bucket)
    duration = bucket["estimated_work_seconds"]
    result["output_tokens_per_second"] = (
        bucket["timed_output_tokens"] / duration if duration > 0 else None
    )
    result["timing_coverage_percent"] = (
        round(bucket["timed_calls"] / bucket["calls"] * 100, 2) if bucket["calls"] else 0
    )
    result["api_usd_known"] = float(bucket["api_usd_known"])
    result["standard_api_usd_known"] = float(bucket["standard_api_usd_known"])
    result["fast_surcharge_usd"] = float(bucket["fast_surcharge_usd"])
    result["fast_standard_fallback_usd"] = float(bucket["fast_standard_fallback_usd"])
    result["credits_known"] = float(bucket["credits_known"])
    result["standard_credits_known"] = float(bucket["standard_credits_known"])
    confirmed_priced_calls = bucket["priced_calls"] - bucket["fast_standard_fallback_calls"]
    result["unknown_price_calls"] = bucket["calls"] - confirmed_priced_calls
    result["unknown_credit_calls"] = bucket["calls"] - bucket["credit_priced_calls"]
    result["price_coverage_percent"] = (
        round(confirmed_priced_calls / bucket["calls"] * 100, 2) if bucket["calls"] else 0
    )
    result["tier_coverage_percent"] = (
        round((bucket["calls"] - bucket["unknown_tier_calls"]) / bucket["calls"] * 100, 2)
        if bucket["calls"]
        else 0
    )
    return result


class QuotaTotals:
    """Continue in event order from unrounded totals for completed hours."""

    def __init__(self, events: list[dict], catalog: PriceCatalog, prior: QuotaTotals | None = None):
        self.bucket = prior.bucket.copy() if prior else _empty_bucket("total")
        for event in events:
            _add_event(self.bucket, event, catalog, fast_standard_fallback=False)
        self.basis = credit_basis(
            events, catalog.credit_rates or BUNDLED_RATES, prior=prior.basis if prior else None,
        )

    def total(self) -> dict:
        return _serialize_bucket(self.bucket)


@dataclass
class ReportBuckets:
    """Unrounded totals, in event order, up to an exclusive UTC boundary."""

    total: dict = field(default_factory=lambda: _empty_bucket("total"))
    daily: dict = field(default_factory=dict)
    models: dict = field(default_factory=dict)
    daily_models: dict = field(default_factory=dict)
    hourly: dict = field(default_factory=dict)
    hourly_models: dict = field(default_factory=dict)

    def copy(self) -> ReportBuckets:
        # Each bucket contains only immutable scalars (including Decimal).
        def buckets(group):
            return {key: bucket.copy() for key, bucket in group.items()}

        return ReportBuckets(
            self.total.copy(), buckets(self.daily), buckets(self.models),
            {key: buckets(group) for key, group in self.daily_models.items()},
            buckets(self.hourly),
            {key: buckets(group) for key, group in self.hourly_models.items()},
        )


def _report_targets(
    report: ReportBuckets, date_key: str, model: str | None, hour_key: str | None,
    catalog: PriceCatalog,
) -> tuple[dict, ...]:
    daily, models, daily_models = report.daily, report.models, report.daily_models
    hourly, hourly_models = report.hourly, report.hourly_models

    model_key = model or "unknown"
    if date_key not in daily:
        daily[date_key] = _empty_bucket(date_key)
        daily_models[date_key] = {}
    if model_key not in models:
        models[model_key] = _empty_bucket(model_key)
        models[model_key]["display_name"] = catalog.display_name(model)
    if model_key not in daily_models[date_key]:
        daily_models[date_key][model_key] = _empty_bucket(model_key)
        daily_models[date_key][model_key]["model"] = model_key
        daily_models[date_key][model_key]["display_name"] = catalog.display_name(model)
    buckets = (daily[date_key], models[model_key], daily_models[date_key][model_key])
    if hour_key:
        if hour_key not in hourly:
            hourly[hour_key] = _empty_bucket(hour_key)
            hourly_models[hour_key] = {}
            hourly[hour_key]["label"] = datetime.fromisoformat(hour_key).strftime("%m-%d %H:00")
        if model_key not in hourly_models[hour_key]:
            hourly_models[hour_key][model_key] = _empty_bucket(model_key)
            hourly_models[hour_key][model_key]["model"] = model_key
            hourly_models[hour_key][model_key]["display_name"] = catalog.display_name(model)
        buckets += (hourly[hour_key], hourly_models[hour_key][model_key])
    return buckets


def _local_hour(timestamp: str, zone: ZoneInfo) -> str:
    # Include UTC offset to keep the two repeated DST hours distinct.
    stamp = datetime.fromisoformat(timestamp).astimezone(zone)
    return stamp.replace(minute=0, second=0, microsecond=0).isoformat()


def accumulate_report(
    report: ReportBuckets,
    events: list[dict[str, Any]],
    catalog: PriceCatalog,
    *,
    timezone: str = "Asia/Taipei",
    fast_standard_fallback: bool = True,
    prices: dict[str, PriceResult] | None = None,
) -> None:
    zone = ZoneInfo(timezone)
    for event in events:
        stamp = event.get("timestamp_utc")
        buckets = _report_targets(
            report, str(event["local_date"]), _report_model(event),
            _local_hour(stamp, zone) if stamp else None, catalog,
        )
        _add_event(report.total, event, catalog, fast_standard_fallback=fast_standard_fallback,
                   additional_buckets=buckets, prices=prices)


def build_report(
    events: list[dict[str, Any]],
    catalog: PriceCatalog,
    *,
    start: str | None,
    end: str | None,
    timezone: str = "Asia/Taipei",
    fast_standard_fallback: bool = True,
    prices: dict[str, PriceResult] | None = None,
    completed: ReportBuckets | None = None,
) -> dict[str, Any]:
    report = completed or ReportBuckets()
    if events:
        if completed:
            report = completed.copy()
        accumulate_report(report, events, catalog, timezone=timezone,
                          fast_standard_fallback=fast_standard_fallback, prices=prices)
    daily, models, daily_models = report.daily, report.models, report.daily_models
    hourly, hourly_models = report.hourly, report.hourly_models
    daily_rows = []
    for key in sorted(daily):
        row = _serialize_bucket(daily[key])
        model_items = [
            _serialize_bucket(daily_models[key][model_key])
            for model_key in daily_models[key]
        ]
        model_items.sort(key=lambda item: item["total_tokens"], reverse=True)
        row["models"] = model_items
        daily_rows.append(row)
    model_rows = [_serialize_bucket(models[key]) for key in models]
    model_rows.sort(key=lambda item: item["total_tokens"], reverse=True)
    unknown_models = [row["key"] for row in model_rows if row["unknown_price_calls"]]

    return {
        "range": {"start": start, "end": end},
        "total": _serialize_bucket(report.total),
        "daily": daily_rows,
        "hourly": [
            {**_serialize_bucket(hourly[key]), "models": [
                _serialize_bucket(bucket) for bucket in hourly_models[key].values()
            ]} for key in sorted(hourly, key=lambda value: datetime.fromisoformat(value).timestamp())
        ],
        "models": model_rows,
        "unknown_models": unknown_models,
        "pricing": catalog.public_metadata(),
        "notes": [
            "cached input 已包含在 input tokens 中。",
            "Fast 请求由 logs_2.sqlite 中 response.create/Submission 的 priority 证据按 turn_id 关联。",
            "等价金额是基础美元单价与订阅 Fast 倍率的估算，按调用汇总。",
            "无法确认服务档位的请求按 Standard 基础价估算，并单独显示档位覆盖率。",
            "工具调用、套餐抵扣、合同折扣和区域处理倍率不在金额中。",
        ],
    }


def _project_fields(event: dict[str, Any]) -> tuple[str, str, str | None]:
    path = str(event.get("project_path") or "").strip() or None
    key = str(event.get("project_key") or "").strip() or "unknown"
    display_name = path.replace("\\", "/").rstrip("/").rsplit("/", 1)[-1] if path else "未知项目"
    return key, display_name, path


def build_projects_report(
    events: list[dict[str, Any]],
    catalog: PriceCatalog,
    *,
    start: str | None,
    end: str | None,
) -> dict[str, Any]:
    projects: dict[str, dict[str, Any]] = {}
    project_models: dict[str, dict[str, dict[str, Any]]] = defaultdict(dict)
    for event in events:
        project_key, display_name, path = _project_fields(event)
        if project_key not in projects:
            projects[project_key] = _empty_bucket(project_key)
            projects[project_key].update({"display_name": display_name, "path": path})
        model = _report_model(event)
        model_key = model or "unknown"
        if model_key not in project_models[project_key]:
            project_models[project_key][model_key] = _empty_bucket(model_key)
            project_models[project_key][model_key].update(
                {
                    "model": model_key,
                    "display_name": catalog.display_name(model),
                }
            )
        _add_event(projects[project_key], event, catalog,
                   additional_buckets=(project_models[project_key][model_key],))

    rows: list[dict[str, Any]] = []
    for project_key, bucket in projects.items():
        row = _serialize_bucket(bucket)
        row["models"] = sorted(
            (
                _serialize_bucket(model_bucket)
                for model_bucket in project_models[project_key].values()
            ),
            key=lambda item: item["total_tokens"],
            reverse=True,
        )
        rows.append(row)
    rows.sort(key=lambda item: item["total_tokens"], reverse=True)
    return {"range": {"start": start, "end": end}, "projects": rows}


def build_project_daily_report(
    events: list[dict[str, Any]],
    catalog: PriceCatalog,
    *,
    project_key: str,
    project_path: str | None,
    start: str | None,
    end: str | None,
    timezone: str = "Asia/Taipei",
) -> dict[str, Any]:
    report = build_report(events, catalog, start=start, end=end, timezone=timezone)
    display_name = (
        project_path.replace("\\", "/").rstrip("/").rsplit("/", 1)[-1]
        if project_path
        else "未知项目"
    )
    return {
        "range": report["range"],
        "project": {
            "key": project_key,
            "display_name": display_name,
            "path": project_path,
        },
        "total": report["total"],
        "models": report["models"],
        "daily": report["daily"],
        "hourly": report["hourly"],
        "unknown_models": report["unknown_models"],
    }


def session_key(event: dict) -> str:
    return str(event.get("session_id") or "file:" + str(event.get("source_file") or event["event_id"]))


def _session_bucket(key: str, titles: dict, metadata: dict) -> dict:
    bucket = _empty_bucket(key)
    info = metadata.get(key) or {}
    parent = str(info.get("parent_session_id") or "").strip() or None
    bucket.update({
        "title": titles.get(key) or f"会话 {key[:12]}",
        "title_generated": not bool(titles.get(key)),
        "projects": set(), "models": set(), "project_entries": {}, "model_entries": {},
        "last_activity": "",
        "is_subagent": bool(info.get("is_subagent")), "parent_session_id": parent,
        "is_sidechat": bool(info.get("is_sidechat")),
    })
    return bucket


def _add_session_event(
    member: dict, group: dict, event: dict, catalog: PriceCatalog,
    prices: dict[str, PriceResult] | None,
) -> None:
    _add_event(member, event, catalog, additional_buckets=(group,), prices=prices)
    project_key, project_name, project_path = _project_fields(event)
    model = _report_model(event)
    model_key = model or "unknown"
    model_name = catalog.display_name(model)
    for bucket in (member, group):
        bucket["projects"].add(project_name)
        bucket["models"].add(model_name)
        bucket["project_entries"][project_key] = {
            "key": project_key, "display_name": project_name, "path": project_path,
        }
        bucket["model_entries"][model_key] = {"key": model_key, "display_name": model_name}
        bucket["last_activity"] = max(bucket["last_activity"], event["timestamp_utc"])


def _serialize_session(bucket: dict) -> dict:
    return {
        **_serialize_bucket(bucket), "projects": sorted(bucket["projects"]),
        "models": sorted(bucket["models"]),
        "project_entries": sorted(bucket["project_entries"].values(),
                                  key=lambda entry: (entry["display_name"], entry["key"])),
        "model_entries": sorted(bucket["model_entries"].values(),
                                key=lambda entry: (entry["display_name"], entry["key"])),
    }


def _session_lineage(key: str, metadata: dict) -> tuple[str, list[str], bool]:
    """Return an explicit ancestor chain; cyclic chains have no trustworthy root."""
    path = []
    visited = set()
    current = key
    while current not in visited:
        visited.add(current)
        path.append(current)
        info = metadata.get(current) or {}
        parent = str(info.get("parent_session_id") or "").strip()
        if not parent:
            return current, path, False
        current = parent
    return key, [key], True


def build_sessions_report(
    events: list[dict], catalog: PriceCatalog, titles: dict, metadata: dict | None = None,
    *, prices: dict[str, PriceResult] | None = None,
) -> list[dict]:
    metadata = metadata or {}
    own = {}
    sessions = {}
    lineages = {}
    seen = set()
    for event in events:
        event_id = event["event_id"]
        if event_id in seen:
            continue
        seen.add(event_id)
        key = session_key(event)
        if key not in own:
            own[key] = _session_bucket(key, titles, metadata)
            root, path, cycle = _session_lineage(key, metadata)
            if root not in sessions:
                sessions[root] = _session_bucket(root, titles, metadata)
                sessions[root].update({"member_depths": {}, "lineage_cycle": False})
            group = lineages[key] = sessions[root]
            group["lineage_cycle"] |= cycle
            for depth, member in enumerate(reversed(path)):
                group["member_depths"][member] = depth
        _add_session_event(own[key], lineages[key], event, catalog, prices)
        own[key]["is_sidechat"] |= bool(event.get("is_sidechat"))
        own[key]["is_subagent"] = not own[key]["is_sidechat"] and (
            own[key]["is_subagent"] or bool(event.get("is_subagent"))
        )

    rows = []
    for root, group in sessions.items():
        members = []
        children = defaultdict(list)
        for key in group["member_depths"]:
            if key != root:
                parent = str((metadata.get(key) or {}).get("parent_session_id") or "").strip()
                children[parent].append(key)
        ordered = []
        stack = [root]
        while stack:
            key = stack.pop()
            ordered.append(key)
            stack.extend(sorted(children[key], reverse=True))
        for key in ordered:
            member = _serialize_session(own.get(key) or _session_bucket(key, titles, metadata))
            member.update({
                "depth": group["member_depths"][key], "scope": "self",
                "lineage_cycle": group["lineage_cycle"],
                "parent_unknown": group["lineage_cycle"] or bool(
                    (member["is_subagent"] or member["is_sidechat"])
                    and not member["parent_session_id"]
                ),
            })
            members.append(member)
        row = _serialize_session(group)
        row.pop("member_depths")
        root_member = next(member for member in members if member["key"] == root)
        row.update({
            "is_subagent": root_member["is_subagent"],
            "is_sidechat": root_member["is_sidechat"],
            "parent_unknown": root_member["parent_unknown"], "scope": "tree",
            "session_ids": ordered, "has_children": len(members) > 1, "members": members,
        })
        rows.append(row)
    # Completely unpriced sessions follow all sessions with known costs, including zero.
    rows.sort(key=lambda row: (row["priced_calls"] > 0, row["api_usd_known"],
                              row["total_tokens"], row["last_activity"], row["key"]), reverse=True)
    return rows


def request_rows(
    events: list[dict], catalog: PriceCatalog, *, reverse: bool = True,
    prices: dict[str, PriceResult] | None = None,
) -> list[dict]:
    rows = []
    for event in reversed(events) if reverse else events:
        bucket = _empty_bucket(event["event_id"])
        _add_event(bucket, event, catalog, prices=prices)
        serialized = _serialize_bucket(bucket)
        model = _report_model(event)
        rows.append({**serialized, "timestamp": event["timestamp_utc"],
                     "api_standard_fallback": bool(bucket["fast_standard_fallback_calls"]),
                     "api_cost_unknown": bool(serialized["unknown_price_calls"]),
                     "model": catalog.display_name(model),
                     "model_id": model or "unknown",
                     "service_tier": event.get("service_tier") or "unknown",
                     "price_snapshot": event.get("price_snapshot")})
    return rows
