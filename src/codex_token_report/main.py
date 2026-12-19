from __future__ import annotations

import asyncio
import csv
import io
import ipaddress
import json
import logging
import re
import sqlite3
import threading
from collections import defaultdict
from contextlib import aclosing, asynccontextmanager, suppress
from dataclasses import dataclass, replace
from datetime import UTC, date, datetime, time, timedelta
from decimal import Decimal
from functools import partial
from pathlib import Path
from typing import Literal
from urllib.parse import urlsplit
from zoneinfo import ZoneInfo

from fastapi import Depends, FastAPI, HTTPException, Query, Request
from fastapi.exceptions import RequestValidationError
from fastapi.responses import HTMLResponse, JSONResponse, Response
from fastapi.staticfiles import StaticFiles
from fastapi.templating import Jinja2Templates
from pydantic import AwareDatetime, BaseModel, field_validator
from watchfiles import Change, awatch

from .codex_speed import fetch_pricing_document
from .config import CODEX_HOME_METADATA_KEY, Settings, load_saved_settings, validate_codex_home
from .db import Database
from .folder_picker import FolderPicker
from .pricing import PriceCatalog
from .pricing_store import PricingStore
from .proxy import PROXY_URL_METADATA_KEY, saved_proxy_url, validate_proxy_url
from .quota import QuotaService
from .quota_value_history import QuotaValueHistory
from .reports import (
    ReportBuckets,
    build_project_daily_report,
    build_projects_report,
    build_report,
    build_sessions_report,
    request_rows,
    session_key,
)
from .scanner import SESSION_LOG_DIRECTORIES, ScanResult, SessionScanner
from .session_quota import SessionQuotaHistory
from .summary_hours import SummaryHours

QUOTA_SAMPLE_INTERVAL_SECONDS = 65
PRICING_CHECK_INTERVAL_SECONDS = 15 * 60
LOG_WATCH_RETRY_SECONDS = 5


def _is_session_log_change(home: Path, change: Change, name: str) -> bool:
    path = Path(name)
    if not path.is_relative_to(home):
        return False
    relative = path.relative_to(home)
    if not relative.parts or relative.parts[0] not in SESSION_LOG_DIRECTORIES:
        return False
    return (
        change == Change.deleted or path.suffix.lower() == ".jsonl"
        or (change == Change.added and path.is_dir())
    )


def _validate_date(value: str | None, field: str) -> str | None:
    if value is None or value == "":
        return None
    try:
        date.fromisoformat(value)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=f"{field} 必须是 YYYY-MM-DD") from exc
    return value


@dataclass(frozen=True)
class ReportRange:
    start: str | None
    end: str | None
    start_time: str
    end_time: str
    start_at: str | None
    end_before: str | None
    start_exact: str | None = None
    end_exact: str | None = None
    price_mode: str = "snapshot"

    def public(self) -> dict:
        result = {
            "start": self.start, "end": self.end,
            "start_time": self.start_time, "end_time": self.end_time,
            "price_mode": self.price_mode,
        }
        if self.start_exact and self.end_exact:
            result.update({
                "start_at": self.start_exact, "end_at": self.end_exact, "end_exclusive": True,
            })
        return result


def _report_range(
    start: str | None, end: str | None, start_time: str, end_time: str, timezone: str,
    *, start_exact: str | None = None, end_exact: str | None = None,
) -> ReportRange:
    start = _validate_date(start, "start")
    end = _validate_date(end, "end")
    zone = ZoneInfo(timezone)
    bounds = []
    for day, clock, field in ((start, start_time, "start_time"), (end, end_time, "end_time")):
        if not re.fullmatch(r"(?:[01]\d|2[0-3]):[0-5]\d", clock):
            raise HTTPException(status_code=400, detail=f"{field} 必须是 HH:MM（00:00–23:59）")
        if not day:
            bounds.append(None)
            continue
        local = datetime.combine(date.fromisoformat(day), time.fromisoformat(clock))
        utc = local.replace(tzinfo=zone).astimezone(UTC)
        if utc.astimezone(zone).replace(tzinfo=None) != local:
            raise HTTPException(status_code=400, detail="所选时间在当前时区不存在")
        bounds.append(utc)
    start_at, end_at = bounds
    if start_exact or end_exact:
        if not start_exact or not end_exact or not start or not end:
            raise HTTPException(status_code=400, detail="精确范围需要两个重置时刻及对应日期")
        exact_bounds = []
        for value, day, clock in ((start_exact, start, start_time), (end_exact, end, end_time)):
            try:
                parsed = datetime.fromisoformat(value)
                if parsed.tzinfo is None:
                    raise ValueError("missing timezone")
                local = parsed.astimezone(zone)
                if local.date().isoformat() != day or local.strftime("%H:%M") != clock:
                    raise ValueError("inconsistent range")
                exact_bounds.append(parsed.astimezone(UTC))
            except (ValueError, OverflowError) as exc:
                raise HTTPException(status_code=400, detail="重置时刻必须含时区且与日期时分一致") from exc
        start_at, end_at = exact_bounds
        if start_at >= end_at:
            raise HTTPException(status_code=400, detail="两个重置时刻必须不同，开始时间须早于结束时间")
    if start_at and end_at and start_at > end_at:
        raise HTTPException(status_code=400, detail="开始时间不能晚于结束时间")
    # End is inclusive through the selected minute, including fractional seconds.
    try:
        end_before = (
            end_at.isoformat() if end_exact else (end_at + timedelta(minutes=1)).isoformat()
        ) if end_at else None
    except OverflowError as exc:
        raise HTTPException(status_code=400, detail="结束时间超出支持范围") from exc
    return ReportRange(
        start, end, start_time, end_time, start_at.isoformat() if start_at else None, end_before,
        start_at.isoformat() if start_exact else None, end_at.isoformat() if end_exact else None,
    )


class PriceOverrideRequest(BaseModel):
    input: Decimal
    cached_input: Decimal
    cache_write: Decimal | None
    output: Decimal
    api_fast_multiplier: Decimal | None = None

    @field_validator("input", "cached_input", "cache_write", "output", "api_fast_multiplier")
    @classmethod
    def validate_price(cls, value: Decimal | None) -> Decimal | None:
        if value is not None and (not value.is_finite() or value < 0):
            raise ValueError("价格和倍率必须是有限的非负数")
        return value


class DirectorySettingsRequest(BaseModel):
    codex_home: str


class ProxySettingsRequest(BaseModel):
    proxy_url: str | None


class FolderPickerRequest(BaseModel):
    initial_path: str = ""


def _is_loopback_host(host: str) -> bool:
    if host.lower() == "localhost":
        return True
    try:
        address = ipaddress.ip_address(host)
    except ValueError:
        return False
    return address.is_loopback or bool(
        isinstance(address, ipaddress.IPv6Address)
        and address.ipv4_mapped and address.ipv4_mapped.is_loopback
    )


def _check_picker_origin(request: Request) -> None:
    if (
        not request.client or not _is_loopback_host(request.client.host)
        or not request.url.hostname or not _is_loopback_host(request.url.hostname)
        or not _is_same_origin(request)
    ):
        raise HTTPException(status_code=403, detail="只能从本机页面打开文件夹选择器。")


def _is_same_origin(request: Request) -> bool:
    origin = request.headers.get("origin")
    if origin is None:
        return True
    try:
        source = urlsplit(origin)
        source_port = source.port or (443 if source.scheme == "https" else 80)
        target_port = request.url.port or (443 if request.url.scheme == "https" else 80)
        return (
            source.scheme == request.url.scheme
            and source.hostname == request.url.hostname and source_port == target_port
            and not source.username and not source.password
            and not source.path and not source.query and not source.fragment
        )
    except ValueError:
        return False


def _session_subtree(key: str, metadata: dict) -> set[str]:
    children = defaultdict(list)
    for child, info in metadata.items():
        parent = info.get("parent_session_id")
        if parent:
            children[parent].append(child)
    identities = {key}
    pending = [key]
    while pending:
        for child in children.get(pending.pop(), ()):
            if child not in identities:
                identities.add(child)
                pending.append(child)
    return identities


def create_app(settings: Settings | None = None) -> FastAPI:
    active_settings = settings or Settings.from_env()
    database = Database(active_settings.database_path)
    active_settings = load_saved_settings(active_settings, database)
    pricing = PricingStore(
        database=database,
        fetch_codex_pricing=lambda: fetch_pricing_document(
            proxy_url=saved_proxy_url(database),
        ),
    )
    value_history = QuotaValueHistory(database, pricing, active_settings.timezone)
    quota = QuotaService(
        active_settings.codex_home, database=database, timezone=active_settings.timezone,
        value_history=value_history, reuse_rpc=True,
    )
    scanner = SessionScanner(
        codex_home=active_settings.codex_home,
        database=database,
        timezone=active_settings.timezone,
    )
    session_quotas = SessionQuotaHistory(database)
    summary_hours = SummaryHours(database, pricing, active_settings.timezone)
    package_dir = Path(__file__).resolve().parent
    templates = Jinja2Templates(directory=package_dir / "templates")

    scan_lock = asyncio.Lock()
    log_directory_changed = asyncio.Event()
    pricing_refresh_lock = asyncio.Lock()
    summary_refresh = asyncio.Event()
    initial_task: asyncio.Task | None = None
    quota_condition = asyncio.Condition()
    quota_tasks: set[asyncio.Task] = set()
    quota_switching = False
    folder_picker_lock = threading.Lock()
    folder_picker = FolderPicker()

    async def release_quota_task(task):
        async with quota_condition:
            quota_tasks.discard(task)
            quota_condition.notify_all()
        # A disconnected caller may no longer await the task's exception.
        if not task.cancelled():
            task.exception()

    async def quota_operation(method, *, wait_on_cancel: bool = False, **kwargs):
        # Admit parallel reads so QuotaService still coalesces simultaneous
        # forced refreshes. A directory switch blocks admissions and waits for
        # these workers, including those whose HTTP caller has disconnected.
        async with quota_condition:
            await quota_condition.wait_for(lambda: not quota_switching)
            quota_tasks.difference_update(task for task in tuple(quota_tasks) if task.done())
            service = quota
            operation = getattr(service, method) if isinstance(method, str) else partial(method, service)
            task = asyncio.create_task(asyncio.to_thread(operation, **kwargs))
            quota_tasks.add(task)
            task.add_done_callback(lambda completed: asyncio.create_task(release_quota_task(completed)))
        try:
            return await asyncio.shield(task)
        except asyncio.CancelledError:
            if wait_on_cancel:
                # The sampler owns this worker; finish its bounded RPC before
                # shutdown rather than leave it writing after the lifespan.
                with suppress(Exception):
                    await asyncio.shield(task)
            raise

    @asynccontextmanager
    async def switch_quota_directory():
        nonlocal quota_switching
        async with quota_condition:
            quota_switching = True
            try:
                quota_tasks.difference_update(task for task in tuple(quota_tasks) if task.done())
                await quota_condition.wait_for(lambda: all(task.done() for task in quota_tasks))
                quota_tasks.clear()
            except BaseException:
                quota_switching = False
                quota_condition.notify_all()
                raise
        try:
            yield
        finally:
            async with quota_condition:
                quota_switching = False
                quota_condition.notify_all()

    async def run_scan(
        application: FastAPI, *, raise_errors: bool = False, incremental: bool = False,
        watched_scanner: SessionScanner | None = None,
        log_paths: list[Path] | None = None,
    ) -> ScanResult | None:
        async with scan_lock:
            if watched_scanner is not None and scanner is not watched_scanner:
                return None
            application.state.scan_status = {
                "state": "running",
                "started_at": datetime.now(UTC).isoformat(),
                "finished_at": None,
                "error": None,
            }
            try:
                operation = scanner.scan if not incremental and watched_scanner is None else partial(
                    scanner.scan, incremental_tiers=True, log_paths=log_paths,
                )
                result = await run_worker(operation)
            except Exception as exc:
                application.state.scan_status = {
                    **application.state.scan_status,
                    "state": "error",
                    "finished_at": datetime.now(UTC).isoformat(),
                    "error": str(exc),
                }
                if raise_errors:
                    raise
                return None
            application.state.scan_status = {
                **application.state.scan_status,
                "state": "complete",
                "finished_at": datetime.now(UTC).isoformat(),
                "error": None,
            }
            if watched_scanner is None or (
                result.scanned_files
                or result.metadata_changed
                or result.priority_trace.get("scanned_rows")
                or result.priority_trace.get("reset")
            ):
                application.state.usage_revision = result.finished_at
            if watched_scanner is None:
                summary_refresh.set()
            return result

    async def run_worker(operation, *args):
        task = asyncio.create_task(asyncio.to_thread(operation, *args))
        try:
            return await asyncio.shield(task)
        except asyncio.CancelledError:
            # Keep the operation's lock until the worker has stopped writing.
            with suppress(Exception):
                await asyncio.shield(task)
            raise

    async def refresh_automatic_pricing(application: FastAPI) -> None:
        if initial_task is not None:
            await asyncio.shield(initial_task)
        async with pricing_refresh_lock:
            application.state.pricing_refresh_status.update(
                state="running", started_at=datetime.now(UTC).isoformat(), error=None,
            )
            try:
                result = await run_worker(pricing.refresh_on_startup, active_settings.timezone)
                if result is None:
                    state, error = "skipped", None
                else:
                    error = "; ".join(
                        f"{model}: {message}" for model, message in result["failed_models"].items()
                    ) or None
                    updated = (result["updated_models"] or result["speed_multipliers_updated"]
                               or result["credit_rates_updated"])
                    if updated:
                        summary_refresh.set()
                    state = "partial" if error and updated else "error" if error else "complete"
                application.state.pricing_refresh_status.update(state=state, error=error)
            except asyncio.CancelledError:
                application.state.pricing_refresh_status.update(state="cancelled", error=None)
                raise
            except Exception as exc:
                application.state.pricing_refresh_status.update(state="error", error=str(exc))
                logging.getLogger(__name__).exception("Automatic pricing refresh failed")
            finally:
                application.state.pricing_refresh_status["finished_at"] = datetime.now(UTC).isoformat()

    async def warm_summaries() -> None:
        while True:
            await summary_refresh.wait()
            summary_refresh.clear()
            try:
                cutoff = datetime.now(UTC).isoformat()[:13]
                for mode in ("snapshot", "current"):
                    ranges = await run_worker(summary_hours.warm_ranges, mode, cutoff)
                    for lower, upper in ranges:
                        await run_worker(summary_hours.warm, mode, cutoff, lower, upper)
                        await asyncio.sleep(0.05)
            except Exception:
                logging.getLogger(__name__).exception("Could not prepare hourly summaries")

    async def watch_session_logs(application: FastAPI) -> None:
        catch_up = False
        while True:
            log_directory_changed.clear()
            watched_scanner = scanner
            home = watched_scanner.codex_home.absolute()
            try:
                async with aclosing(awatch(
                    home, watch_filter=partial(_is_session_log_change, home),
                    debounce=2000, step=750,
                    stop_event=log_directory_changed, rust_timeout=2000, yield_on_timeout=True,
                )) as batches:
                    async for changes in batches:
                        if not changes and not home.is_dir():
                            raise FileNotFoundError(home)
                        if changes or catch_up:
                            paths = [Path(name) for _, name in changes]
                            whole_tree = catch_up or any(
                                change == Change.deleted or Path(name).suffix.lower() != ".jsonl"
                                or (change == Change.added and Path(name).is_dir())
                                for change, name in changes
                            )
                            result = await run_scan(
                                application, watched_scanner=watched_scanner,
                                log_paths=None if whole_tree else paths,
                            )
                            # An interrupted batch gets one immediate full
                            # reconciliation. Scheduled scans cover longer outages.
                            catch_up = bool(changes) and (result is None or result.retry_required)
            except (OSError, RuntimeError):
                if home.is_dir() and not log_directory_changed.is_set():
                    logging.getLogger(__name__).warning(
                        "Session log watcher failed; retrying while periodic scanning remains active",
                        exc_info=True,
                    )
                with suppress(TimeoutError):
                    await asyncio.wait_for(log_directory_changed.wait(), LOG_WATCH_RETRY_SECONDS)
            # Scan once after restarting to pick up writes during the gap.
            catch_up = True

    @asynccontextmanager
    async def lifespan(application: FastAPI):
        nonlocal initial_task
        folder_picker.reopen()
        application.state.scan_status = {
            "state": "queued",
            "started_at": None,
            "finished_at": None,
            "error": None,
        }
        watch_task = (
            asyncio.create_task(watch_session_logs(application))
            if active_settings.scan_interval_minutes > 0 else None
        )
        initial_task = asyncio.create_task(run_scan(application))
        summary_task = asyncio.create_task(warm_summaries())
        application.state.pricing_refresh_status = {
            "state": "queued", "started_at": None, "finished_at": None, "error": None,
        }

        pricing_task = asyncio.create_task(refresh_automatic_pricing(application))
        periodic_task: asyncio.Task | None = None

        async def sample_quota() -> None:
            force = False
            while True:
                try:
                    reading = await quota_operation("read", force=force, wait_on_cancel=True)
                    if not force and reading.get("reset_history_scope"):
                        # Build the initial index once, off the navigation and
                        # live-read paths. Later requests apply changes lazily.
                        await quota_operation("prepare_credits", wait_on_cancel=True)
                except Exception:
                    logging.getLogger(__name__).exception("Automatic quota sampling failed")
                # Start with a baseline, then collect fresh evidence even when
                # no browser is open. Spacing reads also confirms early resets.
                force = True
                await asyncio.sleep(QUOTA_SAMPLE_INTERVAL_SECONDS)

        quota_sampling_task = asyncio.create_task(sample_quota())

        async def periodic_scan() -> None:
            while True:
                await asyncio.sleep(active_settings.scan_interval_minutes * 60)
                await run_scan(application)
                await refresh_automatic_pricing(application)

        async def periodic_pricing() -> None:
            while True:
                await asyncio.sleep(PRICING_CHECK_INTERVAL_SECONDS)
                await refresh_automatic_pricing(application)

        pricing_check_task = asyncio.create_task(periodic_pricing())

        if active_settings.scan_interval_minutes > 0:
            periodic_task = asyncio.create_task(periodic_scan())
        try:
            yield
        finally:
            # A native dialog can outlive its HTTP caller. Close its child
            # process so the executor cannot keep shutdown waiting for input.
            await asyncio.to_thread(folder_picker.close)
            tasks = [initial_task, pricing_task, pricing_check_task, quota_sampling_task, summary_task]
            if periodic_task:
                tasks.append(periodic_task)
            if watch_task:
                tasks.append(watch_task)
            for task in tasks:
                task.cancel()
            with suppress(asyncio.CancelledError):
                await asyncio.gather(*tasks, return_exceptions=True)
            async with switch_quota_directory():
                await run_worker(quota.close)

    app = FastAPI(title="Codex Token Report", version="0.5.0", lifespan=lifespan)
    app.mount("/static", StaticFiles(directory=package_dir / "static"), name="static")
    app.state.settings = active_settings
    app.state.usage_revision = None
    app.state.database = database
    app.state.pricing = pricing
    app.state.pricing_refresh_status = {
        "state": "queued", "started_at": None, "finished_at": None, "error": None,
    }
    app.state.scanner = scanner
    app.state.quota = quota
    app.state.session_quotas = session_quotas
    app.state.folder_picker = folder_picker

    def report_range(
        start: str | None = Query(default=None), end: str | None = Query(default=None),
        start_time: str = Query(default="00:00"), end_time: str = Query(default="23:59"),
        start_at: str | None = Query(default=None), end_at: str | None = Query(default=None),
        price_mode: Literal["current", "snapshot"] = Query(default="snapshot"),
    ) -> ReportRange:
        selected = _report_range(
            start, end, start_time, end_time, active_settings.timezone,
            start_exact=start_at, end_exact=end_at,
        )
        return replace(selected, price_mode=price_mode)

    def load_range_events(
        selected: ReportRange, project_key: str | None = None,
        *, session_ids: set[str] | None = None,
    ) -> tuple[list[dict], PriceCatalog]:
        events = database.fetch_events(
            selected.start, selected.end, project_key,
            start_at=selected.start_at, end_before=selected.end_before,
            session_ids=session_ids, report_only=True,
        )
        return pricing.prepare_report_events(events, selected.price_mode)

    range_dependency = Depends(report_range)

    @app.exception_handler(RequestValidationError)
    async def request_validation_error(_: Request, _exc: RequestValidationError) -> JSONResponse:
        return JSONResponse(status_code=400, content={"detail": "请求参数无效"})

    def ui_config() -> dict[str, str]:
        today = datetime.now(ZoneInfo(active_settings.timezone)).date().isoformat()
        bounds = database.date_bounds()
        return {
            "defaultStart": today, "defaultEnd": today,
            "minimumDate": bounds[0] or today, "maximumDate": bounds[1] or today,
            "timezone": active_settings.timezone, "codexHome": str(active_settings.codex_home),
        }

    @app.get("/api/ui-config")
    def frontend_config() -> dict[str, str]:
        return ui_config()

    @app.get("/api/settings")
    async def get_settings() -> dict:
        snapshot = active_settings
        try:
            exists = await asyncio.to_thread(snapshot.codex_home.is_dir)
        except OSError:
            exists = False
        return {
            "codex_home": str(snapshot.codex_home), "codex_home_exists": exists,
            "proxy_url": await asyncio.to_thread(saved_proxy_url, database),
        }

    @app.put("/api/settings/proxy")
    async def update_proxy(payload: ProxySettingsRequest, request: Request) -> dict:
        if not _is_same_origin(request):
            raise HTTPException(status_code=403, detail="只能从当前页面修改代理设置。")
        try:
            proxy_url = validate_proxy_url(payload.proxy_url)
            await asyncio.to_thread(database.set_metadata, PROXY_URL_METADATA_KEY, proxy_url or "")
        except ValueError as exc:
            raise HTTPException(status_code=400, detail=str(exc)) from exc
        except (sqlite3.Error, OSError) as exc:
            raise HTTPException(status_code=503, detail="保存代理设置失败，请稍后重试。") from exc
        return {"proxy_url": proxy_url}

    @app.post("/api/settings/select-folder")
    async def select_folder(payload: FolderPickerRequest, request: Request) -> dict:
        _check_picker_origin(request)
        if not folder_picker_lock.acquire(blocking=False):
            raise HTTPException(status_code=409, detail="文件夹选择器已打开，请先完成或取消选择。")
        fallback = active_settings.codex_home

        def run_picker():
            try:
                return folder_picker.choose(payload.initial_path, fallback)
            finally:
                # Cancellation of the HTTP request does not close the native
                # dialog; keep it reserved until its worker actually finishes.
                folder_picker_lock.release()

        picker_task = asyncio.create_task(asyncio.to_thread(run_picker))

        def release_picker_result(completed):
            if not completed.cancelled():
                completed.exception()

        picker_task.add_done_callback(release_picker_result)
        try:
            path = await asyncio.shield(picker_task)
        except Exception as exc:
            raise HTTPException(
                status_code=503, detail="无法打开系统文件夹选择器，请手工填写目录。",
            ) from exc
        return {"path": path}

    @app.put("/api/settings")
    async def update_settings(payload: DirectorySettingsRequest) -> dict:
        nonlocal active_settings, scanner, quota
        try:
            path = await asyncio.to_thread(validate_codex_home, payload.codex_home)
        except ValueError as exc:
            raise HTTPException(status_code=400, detail=str(exc)) from exc
        async with scan_lock, switch_quota_directory():
            # Validate again after any in-flight scan/read has finished, since a
            # removable source can disappear while this request waits.
            try:
                path = await asyncio.to_thread(validate_codex_home, str(path))
                updated = replace(active_settings, codex_home=path)
                new_scanner = await asyncio.to_thread(
                    SessionScanner, codex_home=path, database=database,
                    timezone=updated.timezone,
                )
                new_quota = await asyncio.to_thread(
                    QuotaService, path, database=database, timezone=updated.timezone,
                    value_history=value_history, reuse_rpc=True,
                )
                await asyncio.to_thread(database.set_metadata, CODEX_HOME_METADATA_KEY, str(path))
            except ValueError as exc:
                raise HTTPException(status_code=400, detail=str(exc)) from exc
            except (sqlite3.Error, OSError) as exc:
                raise HTTPException(status_code=503, detail="保存 Codex 目录失败，请稍后重试。") from exc
            old_quota = quota
            active_settings, scanner, quota = updated, new_scanner, new_quota
            log_directory_changed.set()
            app.state.settings = active_settings
            app.state.scanner = scanner
            app.state.quota = quota
            await run_worker(old_quota.close)
            return {"codex_home": str(path), "codex_home_exists": True, "ui_config": ui_config()}

    @app.get("/", response_class=HTMLResponse)
    @app.get("/overview", response_class=HTMLResponse)
    @app.get("/pricing", response_class=HTMLResponse)
    @app.get("/settings", response_class=HTMLResponse)
    @app.get("/daily", response_class=HTMLResponse)
    @app.get("/projects", response_class=HTMLResponse)
    @app.get("/resets", response_class=HTMLResponse)
    @app.get("/quota-value", response_class=HTMLResponse)
    @app.get("/sessions", response_class=HTMLResponse)
    def index(request: Request) -> HTMLResponse:
        config = ui_config()
        return templates.TemplateResponse(
            request=request,
            name="index.html",
            context={
                "default_start": config["defaultStart"],
                "default_end": config["defaultEnd"],
                "minimum_date": config["minimumDate"],
                "maximum_date": config["maximumDate"],
                "codex_home": config["codexHome"],
                "timezone": config["timezone"],
                "styles_version": (package_dir / "static" / "webui" / "styles.css").stat().st_mtime_ns,
                "app_version": (package_dir / "static" / "webui" / "app.js").stat().st_mtime_ns,
            },
        )

    # Keep one immutable prefix per app. Concurrent readers only update private
    # copies, and a different range or price mode never shares the same totals.
    summary_prefix: tuple[ReportRange, tuple, ReportBuckets] | None = None

    def range_summary(selected: ReportRange) -> dict:
        nonlocal summary_prefix
        cutoff = datetime.now(UTC).replace(minute=0, second=0, microsecond=0).isoformat()
        hour = cutoff[:13]
        version = database.report_versions(hour)[1]
        cached = summary_prefix
        prefix = cached[2] if cached and cached[:2] == (selected, version) else None
        if prefix:
            events, catalog = load_range_events(replace(selected, start_at=cutoff))
            if version != database.report_versions(hour)[1]:
                prefix = None
        if not prefix:
            result = summary_hours.load(
                selected.price_mode, version, selected.start, selected.end,
                selected.start_at, selected.end_before,
            ) if not selected.start_at or selected.start_at < cutoff else None
            if result is None:
                events, catalog = load_range_events(selected)
            else:
                prefix, events, catalog = result
                summary_prefix = selected, version, prefix
        return build_report(events, catalog, start=selected.start, end=selected.end,
                            timezone=active_settings.timezone, completed=prefix)

    def summary_response(selected: ReportRange) -> JSONResponse:
        report = range_summary(selected)
        report["range"].update(selected.public())
        report["storage"] = database.storage_stats()
        last_scan = database.get_metadata("last_scan")
        report["last_scan"] = json.loads(last_scan) if last_scan else None
        return JSONResponse(report)

    @app.get("/api/summary")
    async def summary(selected: ReportRange = range_dependency) -> JSONResponse:
        # Large ranges must not block navigation, health checks or quota reads.
        return await asyncio.to_thread(summary_response, selected)

    # Keep aggregation and large JSON responses in FastAPI's worker pool,
    # including when a user navigates away before a long report finishes.
    @app.get("/api/sessions")
    def sessions(selected: ReportRange = range_dependency) -> JSONResponse:
        events, catalog = load_range_events(selected)
        rows = build_sessions_report(events, catalog, database.session_titles(),
                                     database.session_metadata())
        return JSONResponse({"range": selected.public(), "sessions": rows,
                            "inferred_price_calls": sum(row["inferred_price_calls"] for row in rows)})

    @app.get("/api/sessions/detail")
    def session_detail(
        session: str = Query(min_length=1), offset: int = Query(default=0, ge=0),
        limit: int = Query(default=50, ge=1, le=200), selected: ReportRange = range_dependency,
        sort_by: Literal["timestamp", "service_tier", "input_tokens", "cached_input_tokens",
                         "output_tokens", "api_usd_known", "fast_surcharge_usd",
                         "price_snapshot"] = Query(default="timestamp"),
        sort_direction: Literal["ascending", "descending"] = Query(default="descending"),
        scope: Literal["tree", "self"] = Query(default="self"),
    ) -> JSONResponse:
        # Include descendants even for self: they can establish an otherwise
        # empty ancestor in this range. The report still resolves cycles.
        metadata = database.session_metadata()
        all_events, catalog = load_range_events(
            selected, session_ids=_session_subtree(session, metadata),
        )
        # Share prices only within this request, across tree totals, trend
        # buckets and request rows. A later request can have different rates.
        prices = {}
        groups = build_sessions_report(
            all_events, catalog, database.session_titles(), metadata, prices=prices,
        )
        if scope == "tree":
            session_row = next((row for row in groups if row["key"] == session), None)
            session_ids = set(session_row["session_ids"]) if session_row else set()
        else:
            session_row = next((member for row in groups for member in row["members"]
                                if member["key"] == session), None)
            session_ids = {session}
        if session_row is None:
            raise HTTPException(status_code=404, detail="所选范围内没有该会话的调用")
        events = list({event["event_id"]: event for event in all_events
                       if session_key(event) in session_ids}.values())
        report = build_report(events, catalog, start=selected.start, end=selected.end,
                              timezone=active_settings.timezone, prices=prices)
        report["range"].update(selected.public())
        report["scope"] = scope
        report["session"] = session_row
        report["request_count"] = len(events)
        report["offset"] = offset
        if sort_by == "timestamp":
            # Preserve reverse insertion order for ties, including timestamps
            # with different fractional precision. Only serialize this page.
            events.reverse()
            events.sort(key=lambda e: datetime.fromisoformat(e["timestamp_utc"]),
                        reverse=sort_direction == "descending")
            report["requests"] = request_rows(
                events[offset:offset + limit], catalog, reverse=False, prices=prices,
            )
            return JSONResponse(report)
        rows = request_rows(events, catalog, prices=prices)

        def sort_value(row: dict):
            if sort_by == "service_tier":
                return {"priority": "Fast", "standard": "Standard"}.get(row[sort_by], "未知")
            if sort_by == "price_snapshot":
                snapshot = row[sort_by]
                return ("首次采集回填" if snapshot["inferred"] else "当时已保存价格") if snapshot else "无快照"
            if sort_by == "api_usd_known" and row["unknown_price_calls"] and not row["priced_calls"]:
                return None
            if sort_by == "fast_surcharge_usd" and row["unknown_fast_price_calls"]:
                return None
            return row[sort_by]

        known, unknown = [], []
        for row in rows:
            value = sort_value(row)
            if value is None:
                unknown.append(row)
            else:
                known.append((value, row))
        known.sort(key=lambda item: item[0], reverse=sort_direction == "descending")
        ordered = [row for _, row in known] + unknown
        report["requests"] = ordered[offset:offset + limit]
        return JSONResponse(report)

    @app.get("/api/sessions/{key}/quota")
    async def session_quota_records(
        key: str, offset: int = Query(default=0, ge=0),
        limit: int = Query(default=50, ge=1, le=200), include_children: bool = False,
    ) -> dict:
        identities = {key}
        if include_children:
            metadata = await asyncio.to_thread(database.session_metadata)
            identities = _session_subtree(key, metadata)
        return await asyncio.to_thread(
            session_quotas.records, session_ids=identities, offset=offset, limit=limit,
        )

    @app.post("/api/scan")
    async def scan() -> dict:
        # Discover all files, but reconcile all historical tiers and prices
        # only on startup and scheduled scans.
        result = await run_scan(app, raise_errors=True, incremental=True)
        await refresh_automatic_pricing(app)
        return result.to_dict()

    @app.get("/api/projects")
    def projects(selected: ReportRange = range_dependency) -> JSONResponse:
        events, catalog = load_range_events(selected)
        report = build_projects_report(
            events, catalog, start=selected.start, end=selected.end,
        )
        report["range"].update(selected.public())
        return JSONResponse(report)

    @app.get("/api/projects/daily")
    def project_daily(
        project: str = Query(min_length=1),
        selected: ReportRange = range_dependency,
    ) -> JSONResponse:
        identity = database.project_identity(project)
        if identity is None:
            raise HTTPException(status_code=404, detail="项目不存在")
        events, catalog = load_range_events(selected, project)
        report = build_project_daily_report(
            events,
            catalog,
            project_key=project,
            project_path=identity.get("project_path"),
            start=selected.start,
            end=selected.end,
            timezone=active_settings.timezone,
        )
        report["range"].update(selected.public())
        return JSONResponse(report)

    @app.get("/api/pricing")
    async def get_pricing() -> dict:
        return await asyncio.to_thread(pricing.public_state)

    @app.get("/api/quota")
    async def get_quota() -> dict:
        return await quota_operation("read")

    @app.post("/api/quota/refresh")
    async def refresh_quota() -> dict:
        return await quota_operation("read", force=True)

    @app.get("/api/quota/usage")
    async def quota_usage(through: AwareDatetime | None = None) -> dict:
        if through and through.year < 1970:
            raise HTTPException(status_code=400, detail="Invalid history timestamp")
        try:
            return await quota_operation("usage_history", through=through)
        except (sqlite3.Error, OSError, ValueError, TypeError) as exc:
            raise HTTPException(status_code=503, detail="额度读数历史读取失败，请稍后重试。") from exc

    @app.get("/api/quota/value")
    async def quota_value(
        price_mode: Literal["current", "snapshot"] = Query(default="snapshot"),
        include_credits: bool = Query(default=True),
    ) -> dict:
        def value_report(service):
            # Reuse the latest snapshot; navigation does not need another live read.
            report = service.saved_value(price_mode=price_mode, include_credits=include_credits)
            if report is None:
                snapshot = service.cached or QuotaService._empty("unavailable", "请先读取账号额度。")
                report = value_history.live_report(snapshot, price_mode)
                report.update({name: snapshot.get(name) for name in (
                    "history_mode", "history_label", "history_fetched_at",
                )})
                if include_credits:
                    report = service.live_credit_values(snapshot, report)
            return report

        report = await quota_operation(value_report)
        last_scan = database.get_metadata("last_scan")
        report["last_scan"] = json.loads(last_scan) if last_scan else None
        return report

    @app.get("/api/quota/value/history")
    async def quota_value_history(
        price_mode: Literal["current", "snapshot"] = Query(default="snapshot"),
        include_credits: bool = Query(default=True),
        offset: int = Query(default=0, ge=0), limit: int = Query(default=20, ge=1, le=100),
        include_current: bool = Query(default=True),
        current_window_minutes: int | None = Query(
            default=None, gt=0, description="Show current cycles of this duration first, followed by history.",
        ),
    ) -> dict:
        try:
            return await quota_operation(
                "value_records", price_mode=price_mode, offset=offset, limit=limit,
                include_current=include_current, current_window_minutes=current_window_minutes,
                include_credits=include_credits,
            )
        except (sqlite3.Error, OSError, ValueError, TypeError) as exc:
            raise HTTPException(status_code=503, detail="额度历史读取失败，请稍后重试。") from exc

    @app.get("/api/quota/value/history/{cycle_id}")
    async def quota_value_observations(
        cycle_id: int, price_mode: Literal["current", "snapshot"] = Query(default="snapshot"),
        include_credits: bool = Query(default=True),
    ) -> dict:
        try:
            result = await quota_operation(
                "value_observations", cycle_id=cycle_id, price_mode=price_mode,
                include_credits=include_credits,
            )
        except (sqlite3.Error, OSError, ValueError, TypeError) as exc:
            raise HTTPException(status_code=503, detail="额度读数历史读取失败，请稍后重试。") from exc
        if result is None:
            raise HTTPException(status_code=404, detail="当前账号没有此周期的历史记录。")
        return result

    @app.post("/api/pricing/refresh")
    async def refresh_pricing() -> dict:
        async with pricing_refresh_lock:
            result = await run_worker(pricing.refresh)
            summary_refresh.set()
            return result

    @app.put("/api/pricing/models/{model}/override")
    async def set_price_override(model: str, payload: PriceOverrideRequest) -> dict:
        try:
            await asyncio.to_thread(
                pricing.set_override,
                model,
                {
                    "input": payload.input,
                    "cached_input": payload.cached_input,
                    "cache_write": payload.cache_write,
                    "output": payload.output,
                    "api_fast_multiplier": payload.api_fast_multiplier,
                },
            )
        except ValueError as exc:
            raise HTTPException(status_code=400, detail=str(exc)) from exc
        summary_refresh.set()
        return {"model": model.strip().lower(), "updated": True}

    @app.delete("/api/pricing/models/{model}/override")
    async def delete_price_override(model: str) -> dict:
        deleted = await asyncio.to_thread(pricing.delete_override, model)
        if deleted:
            summary_refresh.set()
        return {"model": model.strip().lower(), "deleted": deleted}

    @app.get("/api/export.csv")
    def export_csv(
        selected: ReportRange = range_dependency,
        grain: Literal["daily", "hourly"] = Query(default="daily"),
    ) -> Response:
        report = range_summary(selected)
        buffer = io.StringIO(newline="")
        writer = csv.DictWriter(
            buffer,
            fieldnames=[
                "date",
                "calls",
                "standard_calls",
                "fast_calls",
                "unknown_tier_calls",
                "input_tokens",
                "uncached_input_tokens",
                "cached_input_tokens",
                "cache_write_input_tokens",
                "output_tokens",
                "reasoning_output_tokens",
                "total_tokens",
                "api_usd_known",
                "standard_api_usd_known",
                "fast_surcharge_usd",
                "unknown_fast_price_calls",
                "credits_known",
                "tier_coverage_percent",
                "unknown_price_calls",
                "inferred_price_calls",
                "price_mode",
            ],
        )
        writer.writeheader()
        for row in report[grain]:
            writer.writerow(
                {
                    "date": row["key"],
                    **{field: row[field] for field in writer.fieldnames
                       if field not in {"date", "price_mode"}},
                    "price_mode": selected.price_mode,
                }
            )
        filename = (
            f"codex-token-report-{selected.start or 'all'}-{selected.start_time.replace(':', '')}"
            f"-{selected.end or 'all'}-{selected.end_time.replace(':', '')}"
            f"-{selected.price_mode}-{grain}.csv"
        )
        return Response(
            content="\ufeff" + buffer.getvalue(),
            media_type="text/csv; charset=utf-8",
            headers={"Content-Disposition": f'attachment; filename="{filename}"'},
        )

    @app.get("/api/health")
    async def health() -> dict:
        return {
            "status": "ok",
            "scan": app.state.scan_status,
            "usage_revision": app.state.usage_revision,
            "pricing_refresh": app.state.pricing_refresh_status,
            "codex_home_exists": active_settings.codex_home.exists(),
            "database": str(active_settings.database_path),
        }

    return app
