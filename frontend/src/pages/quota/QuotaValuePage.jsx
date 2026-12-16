import { systemMessage } from "../../lib/systemMessages";
import { useEffect, useId, useRef, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useDashboard } from "../../context/DashboardContext";
import { apiGet } from "../../lib/api";
import { t } from "../../lib/i18n";

import { formatNumber, quotaWindowLabel } from "../../lib/format";
import { EmptyState, ErrorNotice, Pager, ViewTabs } from "../../components/Shared";
import { LoadingStatus, UsageSkeleton, UsageTableSkeleton } from "../../components/UsageSkeleton";
import { HistoryNotice, historyContext, planLabel, valueTime, percent, valueMoney } from "./QuotaShared";
import { QuotaUsageChart } from "./QuotaUsageChart";

const weeklyWindowMinutes = 7 * 24 * 60;
const quotaUnits = [["usd", "quota:unitUsd"], ["credit", "quota:unitCredit"]];
const estimateColumns = {
  usd: [
    { metric: "used", label: "quota:usedEstimate" },
    { metric: "per_percent", label: "quota:estimatePer1" },
    { metric: "full", label: "quota:fullQuotaEstimate", cardLabel: "quota:fullWindow100Estimate" },
    { metric: "remaining", label: "quota:remainingQuotaEstimate" },
  ],
  credit: [
    { metric: "used", label: "quota:weightedUsedEstimate" },
    { metric: "per_percent", label: "quota:weightedEstimatePer1" },
    { metric: "public_full", label: "quota:publicRateFullEstimate" },
    { metric: "full", label: "quota:weightedFullEstimate" },
  ],
};
const conversionNotes = {
  usd: ["quota:conversionFormula", "quota:conversionLimitations", "quota:knownAmountWarning", "quota:historyRetentionHint"],
  credit: ["quota:creditConversionFormula", "quota:creditHistoryHint"],
};

function QuotaValueTooltip({ paragraphs, label }) {
  const id = useId();
  const triggerRef = useRef(null);
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState({});
  function show() {
    const bounds = triggerRef.current.getBoundingClientRect();
    const below = window.innerHeight - bounds.bottom - 16, above = bounds.top - 16;
    const showAbove = below < 320 && above > below;
    setPosition({ top: showAbove ? "auto" : "100%", bottom: showAbove ? "100%" : "auto", maxHeight: Math.max(0, Math.min(600, showAbove ? above : below)) });
    setOpen(true);
  }
  return <div className="quota-value-tooltip quota-value-window-help"
    onMouseEnter={show} onMouseLeave={event => { if (!event.currentTarget.contains(document.activeElement)) setOpen(false); }}
    onFocus={show} onBlur={event => { if (!event.currentTarget.contains(event.relatedTarget)) setOpen(false); }}
    onKeyDown={event => { if (event.key === "Escape") setOpen(false); }}>
    <button ref={triggerRef} type="button" className="quota-value-tooltip-trigger quota-value-help-trigger" aria-label={label} aria-describedby={id}>?</button>
    <div id={id} role="tooltip" className="quota-value-tooltip-content" style={position} hidden={!open}>{paragraphs.map((paragraph, index) => <p key={index}>{paragraph}</p>)}</div>
  </div>;
}

function observationNotes(row) {
  return [systemMessage(row.message), row.total?.unknown_price_calls && t("quota:unpricedCallsWarning", { count: row.total.unknown_price_calls }), row.total?.unknown_tier_calls && t("quota:unknownTierCalls", { count: row.total.unknown_tier_calls }), row.price_mode === "snapshot" && row.total?.inferred_price_calls && t("quota:backfilledCalls", { count: row.total.inferred_price_calls })].filter(Boolean).join(" ");
}

function creditNote(row) {
  const credit = row.credit_estimate;
  if (!credit) return t("quota:creditUnavailable");
  return [
    credit.from_percent > 0 && credit.observed_points > 0 && t("quota:creditInterval", { from: percent(credit.from_percent), to: percent(row.used_percent) }),
    credit.limited_coverage && t("quota:creditSmallSample", { points: formatNumber(credit.observed_points) }),
    credit.unpriced_calls > 0 && t("quota:creditUnpriced", { count: credit.unpriced_calls }),
    credit.parity_models?.length > 0 && t("quota:creditParity", { models: credit.parity_models.join(", ") }),
    credit.full == null && t("quota:creditInsufficient"),
  ].filter(Boolean).join(" · ");
}

const usdFields = { per_percent: "usd_per_percent", full: "full_quota_usd", remaining: "remaining_quota_usd" };
function publicWindowCredits(credit) {
  if (!(credit?.observed_points > 0 && credit.public_credits > 0)) return null;
  return credit.public_credits / credit.observed_points * 100;
}

function quotaAmount(row, metric, unit) {
  if (unit === "usd") return valueMoney(metric === "used" ? row.total?.api_usd_known : row[usdFields[metric]]);
  const credit = row.credit_estimate;
  const amount = metric === "public_full" ? publicWindowCredits(credit) : credit?.[metric];
  return amount == null ? "—" : formatNumber(Number(amount.toFixed(2)));
}

function CreditUnit({ unit }) {
  return unit === "credit" ? <small className="quota-estimate-unit"> · {t("quota:unitCredit")}</small> : null;
}

function CreditWeights({ row, report }) {
  const fit = report.credit_fits?.find(f => f.window_minutes === row.window_minutes && f.slot === row.slot && f.plan_type === (row.plan_type || report.plan_type || ""));
  if (!fit) return null;
  const models = { ...fit.models };
  for (const model of row.credit_estimate?.parity_models || []) {
    models[model] ??= { weight: null, sample_points: 0 };
  }
  return <details className="quota-credit-weights">
    <summary>{t("quota:creditWeights")}</summary>
    <p>{t("quota:creditBasis", { model: fit.reference })}</p>
    <div className="table-wrap"><table><thead><tr><th>{t("quota:creditModel")}</th><th>{t("quota:creditWeight")}</th><th>{t("quota:creditSamplePoints")}</th></tr></thead>
      <tbody>{Object.entries(models).map(([model, info]) => <tr key={model}>
        <td>{model}</td><td>{info.weight == null ? t("quota:creditNotFitted") : `${formatNumber(Number(info.weight.toFixed(3)))}×`}</td>
        <td>{formatNumber(info.sample_points)}</td>
      </tr>)}</tbody></table></div>
  </details>;
}

function QuotaValueCard({ window, report, saved, unit }) {
  const headingId = useId();
  const total = window.total;
  const showCredits = unit === "credit";
  const note = showCredits && creditNote(window);
  const partial = total?.unknown_price_calls > 0;
  const coverage = total ? t("quota:callsTokens", { count: Number(total.calls) || 0, tokens: formatNumber(total.total_tokens), coverage: partial ? t("quota:unpricedCalls", { count: Number(total.unknown_price_calls) }) : t("quota:completePricing") }) : t("quota:noCallSamplesForConversion");
  return <article className="panel quota-value-card" aria-labelledby={headingId}>
    <div className="panel-heading">
      <div className="quota-value-window-title">
        <h2 id={headingId}>{quotaWindowLabel(window)}<CreditUnit unit={unit} /></h2>
        {window.window_minutes === weeklyWindowMinutes && <QuotaValueTooltip label={t("quota:conversionBasis")} paragraphs={conversionNotes[unit].map(key => t(key))} />}
      </div>
      <span className={`reset-badge${window.cycle_start_estimated ? " estimated" : ""}`}>{t(window.cycle_start_at ? window.cycle_start_estimated ? "quota:estimatedStart" : "quota:confirmedStart" : "quota:unknownStart")}</span>
    </div>
    <div className="quota-value-range"><span>{t("quota:cycleStart")} <strong>{valueTime(window.cycle_start_at)}</strong></span><span>{t("quota:reportingCutoffTime")} <strong>{valueTime(report.fetched_at)}</strong></span><span>{t(saved ? "quota:scheduledResetAtThatReading" : "quota:nextReset")} <strong>{valueTime(window.resets_at)}</strong></span></div>
    <dl className="quota-value-metrics">
      <div><dt>{t("quota:quotaUsedDuringThePeriod")}</dt><dd>{percent(window.used_percent)}</dd>{saved && <small>{t("quota:savedQuotaReading")}</small>}</div>
      {estimateColumns[unit].map(({ metric, label, cardLabel }) => <div key={metric}>
        <dt>{t(cardLabel || label)}</dt><dd>{quotaAmount(window, metric, unit)}</dd>
        {!showCredits && metric === "used" && <small>{coverage}</small>}
        {!showCredits && metric === "full" && partial && <small>{t("quota:extrapolatedFromKnownAmounts")}</small>}
      </div>)}
    </dl>
    {note && <p className="fine-print">{note}</p>}
    {showCredits && <CreditWeights row={window} report={report} />}
  </article>;
}

function QuotaValueCardSkeleton({ window, unit }) {
  const metrics = ["quota:quotaUsedDuringThePeriod", ...estimateColumns[unit].map(({ label, cardLabel }) => cardLabel || label)];
  return <article className="panel quota-value-card" aria-hidden="true">
    <div className="panel-heading"><div className="quota-value-window-title"><h2>{window ? quotaWindowLabel(window) : <UsageSkeleton className="usage-heading-skeleton" />}</h2></div><UsageSkeleton className="usage-inline-skeleton" style={{ width: 80 }} /></div>
    <div className="quota-value-range">{["quota:cycleStart", "quota:reportingCutoffTime", "quota:nextReset"].map(label => <span key={label}>{t(label)}<strong><UsageSkeleton className="usage-line-skeleton" style={{ width: 170 }} /></strong></span>)}</div>
    <dl className="quota-value-metrics">{metrics.map(label => <div key={label}><dt>{t(label)}</dt><dd><UsageSkeleton className="usage-kpi-value" /></dd><small><UsageSkeleton className="usage-line-skeleton" /></small></div>)}</dl>
  </article>;
}

const compatibilityError = () => new Error(t("quota:incompatibleResponse"));

function useValueQuery({ key, enabled, unit, path, params, rows, cycleId }) {
  const client = useQueryClient();
  const credits = unit === "credit";
  // A full response includes dollars too. Older servers also return credits
  // on a dollar request, so either tab can reuse an already complete report.
  const other = client.getQueryState([...key, credits ? "usd" : "credit"]);
  return useQuery({
    queryKey: [...key, unit], enabled,
    initialData: () => {
      if (!other?.data || other.isInvalidated) return undefined;
      if (!credits || other.data.credit_fits || other.data[rows].some(row => row.credit_estimate)) return other.data;
    },
    initialDataUpdatedAt: other?.dataUpdatedAt,
    queryFn: async ({ signal }) => {
      const search = new URLSearchParams({ ...params, include_credits: credits });
      const report = await apiGet(`${path}?${search}`, { signal });
      if (!Array.isArray(report?.[rows]) || (cycleId != null && report.cycle?.id !== cycleId)) throw compatibilityError();
      return report;
    },
  });
}

function EstimateTableHead({ headers, unit }) {
  const fullLabel = estimateColumns[unit].find(column => column.metric === "full").label;
  return <thead><tr>{headers.map(label => <th scope="col" key={label} className={label === fullLabel ? "quota-value-primary" : undefined}>{t(label)}</th>)}</tr></thead>;
}

function ProjectionCells({ row, unit }) {
  return estimateColumns[unit].slice(1).map(({ metric }) => <td key={metric}
    className={metric === "full" ? "quota-value-primary" : undefined}
    title={unit === "credit" && metric === "full" ? creditNote(row) || undefined : undefined}>
    {quotaAmount(row, metric, unit)}
  </td>);
}

function ReadingList({ observations, loading, unit }) {
  const [open, setOpen] = useState(false);
  const rows = open ? observations : observations.slice(0, 1);
  const observationHeaders = ["quota:readTime", "quota:usedQuota", ...estimateColumns[unit].map(column => column.label), "quota:notes"];
  return <details className="quota-value-reading-list" onToggle={event => setOpen(event.currentTarget.open)}>
    <summary id="quotaValueReadingListTitle">{t("quota:readingList")}<CreditUnit unit={unit} /></summary>
    <div className="table-wrap quota-value-observations-wrap"><table aria-labelledby="quotaValueReadingListTitle">
      <EstimateTableHead headers={observationHeaders} unit={unit} />
      <tbody id="quotaValueObservationTable">{loading ? <UsageTableSkeleton columns={observationHeaders.length} /> : rows.map(row => <tr key={row.fetched_at}>
        <td>{valueTime(row.fetched_at)}</td><td>{percent(row.used_percent)}</td>
        <td className="quota-value-primary">{quotaAmount(row, "used", unit)}</td>
        <ProjectionCells row={row} unit={unit} />
        <td className="quota-value-observation-note">{(unit === "credit" ? creditNote(row) : observationNotes(row)) || "—"}</td>
      </tr>)}{!loading && !rows.length && <tr><td colSpan={observationHeaders.length} className="empty-state">{t("quota:noSnapshotsAreAvailableForThisCycle")}</td></tr>}</tbody>
    </table></div>
  </details>;
}

export function QuotaValuePage() {
  const { quota, quotaLoading, quotaRefreshing, quotaError, refreshQuota, scan, scanning, range, setRange } = useDashboard();
  const [params, setParams] = useSearchParams();
  const unit = params.get("unit") === "credit" ? "credit" : "usd";
  const showCredits = unit === "credit";
  const [usedLabel, ...projectionLabels] = estimateColumns[unit].map(column => column.label);
  const historyHeaders = ["quota:windowPlan", "quota:cycleStart", "quota:lastUsedQuota", usedLabel,
    "quota:lastRead", ...projectionLabels, "quota:snapshots", "quota:readingDetails"];
  const client = useQueryClient();
  const [page, setPage] = useState(0);
  const [selection, setSelection] = useState(null);
  const [refreshing, setRefreshing] = useState(false);
  const [actionError, setActionError] = useState(null);
  const scope = quota?.reset_history_scope || "unavailable";
  const mode = range.priceMode;
  const identity = `${scope}:${mode}`;
  const version = quota?.checked_at || quota?.fetched_at || quota?.history_fetched_at || "initial";
  const historyIdentity = `${identity}:${page}`;
  const selectedID = selection?.identity === historyIdentity ? selection.id : null;
  const lastCurrent = useRef(null), lastHistory = useRef(null), lastDetail = useRef(null);
  const detailPanel = useRef(null), detailTrigger = useRef(null);
  const focusedDetail = useRef(null);
  const enabled = Boolean(quota) && !quotaLoading && !quotaRefreshing && !scanning && !refreshing;
  const current = useValueQuery({
    key: ["quota-value", scope, mode, version], unit, enabled,
    path: "/api/quota/value", params: { price_mode: mode }, rows: "windows",
  });
  const history = useValueQuery({
    key: ["quota-value-history", scope, mode, version, page], unit, enabled,
    path: "/api/quota/value/history", rows: "cycles",
    params: { price_mode: mode, offset: page * 20, limit: 20, current_window_minutes: weeklyWindowMinutes },
  });
  const detail = useValueQuery({
    key: ["quota-value-detail", scope, mode, version, selectedID], unit, enabled: enabled && selectedID != null,
    path: `/api/quota/value/history/${selectedID}`, params: { price_mode: mode }, rows: "observations", cycleId: selectedID,
  });
  useEffect(() => { setPage(0); setSelection(null); setActionError(null); }, [identity]);
  useEffect(() => {
    if (selectedID == null) { focusedDetail.current = null; return; }
    const key = `${identity}:${selectedID}`;
    if (detail.data && focusedDetail.current !== key) {
      focusedDetail.current = key;
      detailPanel.current?.focus();
      detailPanel.current?.scrollIntoView?.({ behavior: "smooth", block: "start" });
    }
  }, [detail.data, selectedID, identity]);
  const currentKey = `${identity}:${unit}`, historyKey = `${historyIdentity}:${unit}`;
  if (current.data?.status === "ready") lastCurrent.current = { identity: currentKey, report: current.data };
  if (history.data?.status === "ready") lastHistory.current = { identity: historyKey, report: history.data };
  const detailIdentity = `${identity}:${selectedID}`;
  if (detail.data) lastDetail.current = { identity: detailIdentity, unit, report: detail.data };
  const report = current.data || (lastCurrent.current?.identity === currentKey ? lastCurrent.current.report : null);
  const historyReport = history.data || (lastHistory.current?.identity === historyKey ? lastHistory.current.report : null);
  const previousDetail = lastDetail.current?.identity === detailIdentity ? lastDetail.current : null;
  const detailReport = detail.data || (previousDetail?.unit === unit ? previousDetail.report : null);
  const saved = Boolean(report?.saved || quota?.status !== "ready" || current.isError || actionError);
  const busy = quotaLoading || quotaRefreshing || scanning || refreshing;
  const accountLoading = !quota && busy && !quotaError;
  const currentLoading = !report && !current.isError && (accountLoading || busy || enabled && current.isPending);
  const historyLoading = !historyReport && !history.isError && (accountLoading || busy || enabled && history.isPending);
  const detailLoading = !detailReport && !detail.isError && (accountLoading || busy || enabled && detail.isPending);
  const basis = showCredits ? t("quota:quotaEquivalentCredits") : t(mode === "current" ? saved ? "quota:currentPriceConversionAtThatReading" : "quota:recalculateAtCurrentPrices" : "quota:savedPriceEstimate");
  let status = busy ? t(scanning || refreshing ? "quota:scanningNewLogsAndRefreshingQuota" : "quota:readingAccountQuota") : currentLoading ? t(quota?.status === "ready" ? "quota:calculatingCurrentCycleQuota" : "quota:readingTheLastSavedConversion")
    : report?.status === "ready" ? [saved && historyContext({ ...quota, ...report, status: quota?.status }), saved && t("quota:lastSavedConversion"), t("quota:quotaReadAt", { plan: planLabel(report), time: valueTime(report.fetched_at), basis }), saved && t(showCredits ? "quota:creditHistoryHint" : "quota:amountsAndPercentagesRemainAsRead")].filter(Boolean).join(" · ")
      : systemMessage(report?.message || quota?.message) || current.error?.message || quotaError?.message || t("quota:quotaUnavailable");
  if (quota?.archive_status === "error" || report?.archive_status === "error") status += ` · ${t("quota:readingArchiveError")}`;
  if (quota?.value_history_status === "error" || report?.value_history_status === "error") status += ` · ${t("quota:quotaValueHistoryCouldNotBeSaved")}`;
  const displayedPage = historyReport?.status === "ready" ? Math.floor(historyReport.offset / 20) : page;
  const cycles = historyReport?.status === "ready" ? historyReport.cycles.filter(cycle => !cycle.is_current || cycle.window_minutes === weeklyWindowMinutes) : [];
  function selectUnit(next) {
    if (next === unit) return;
    const search = new URLSearchParams(params);
    if (next === "credit") search.set("unit", next);
    else search.delete("unit");
    setParams(search, { replace: true, preventScrollReset: true });
  }
  async function refresh() {
    if (busy) return;
    setRefreshing(true); setActionError(null); setSelection(null); setPage(0);
    try {
      await scan();
      await refreshQuota();
    } catch (error) { setActionError(error); }
    finally {
      setRefreshing(false);
      void client.invalidateQueries({ predicate: query => String(query.queryKey[0]).startsWith("quota-value") });
    }
  }
  function closeDetail() { setSelection(null); detailTrigger.current?.focus(); }
  return <section className="page" data-page="quota-value">
    <section className="panel quota-value-intro">
      <div className="panel-heading quota-value-heading">
        <div className="quota-value-heading-units">
          <div className="quota-value-window-title">
            <h2 id="quotaValueTitle">{t(saved ? "quota:lastSavedConversion" : "quota:currentCycleConversion")}</h2>
            <QuotaValueTooltip label={t(saved ? "quota:lastSavedConversion" : "quota:currentCycleConversion")} paragraphs={[t(showCredits ? "quota:creditConversionFormula" : "quota:conversionRangeDescription"), status]} />
          </div>
          <ViewTabs id="quota-unit" label={t("quota:estimateUnit")} options={quotaUnits} value={unit} onChange={selectUnit} panelId="quotaValueResults" />
        </div>
        <div className="quota-value-actions">
          {!showCredits && <label className="price-mode-control">
            <span>{t("quota:pricingBasis")}</span>
            <select id="quotaValuePriceMode" value={mode} disabled={busy} onChange={event => { setSelection(null); setPage(0); setRange({ priceMode: event.target.value }); }}>
              <option value="snapshot">{t("quota:savedPriceEstimate")}</option>
              <option value="current">{t("quota:recalculateAtCurrentPrices")}</option>
            </select>
          </label>}
          <button type="button" id="refreshQuotaValueButton" className="button" disabled={busy} onClick={refresh}>
            {t(refreshing ? "quota:refreshing" : quotaLoading || quotaRefreshing ? "quota:reading" : "quota:refreshAndConvert")}
            {busy && <UsageSkeleton className="usage-inline-skeleton" style={{ display: "inline-block", width: 24, height: 8, marginLeft: 8, verticalAlign: "middle" }} />}
          </button>
        </div>
      </div>
      <p className="quota-value-unit-note" id="quotaValueUnitNote">{t(showCredits ? "quota:creditUnitNote" : "quota:usdUnitNote")}</p>
      <HistoryNotice quota={quota} summaryKey={showCredits ? "quota:offlineCreditReadSummary" : "quota:offlineReadSummary"} />
      <p id="quotaValueStatus" className="sr-only" role="status">{status}</p>
      {actionError && <ErrorNotice error={actionError} />}{current.error && report && <ErrorNotice error={current.error} />}
    </section>
    <div role="tabpanel" id="quotaValueResults" aria-labelledby={`quota-unit-tab-${unit}`} aria-describedby="quotaValueUnitNote" tabIndex={0}>
    <div id="quotaValueWindows" className="quota-value-windows" aria-busy={busy || current.isFetching}>{currentLoading ? (quota?.windows?.length ? quota.windows : [null, null]).map((window, index) => <QuotaValueCardSkeleton key={index} window={window} unit={unit} />) : report?.windows?.length ? report.windows.map((window, index) => <QuotaValueCard key={`${window.limit_id}-${window.slot}-${index}`} window={window} report={report} saved={saved} unit={unit} />) : <div className="panel"><EmptyState>{systemMessage(report?.message || quota?.message) || current.error?.message || quotaError?.message || t("quota:noConvertiblePercentageQuotaWindowsWereReturned")}</EmptyState></div>}</div>
    <LoadingStatus loading={historyLoading}>{t("quota:readingSavedAccountHistory")}</LoadingStatus>
    <section id="quotaValueHistoryPanel" className="panel quota-value-history" aria-labelledby="quotaValueHistoryTitle" aria-busy={busy || history.isFetching}>
      <div className="panel-heading"><h2 id="quotaValueHistoryTitle">{t("quota:quotaValueHistory")}<CreditUnit unit={unit} /></h2></div>
      <ErrorNotice error={history.error} />
      <div className="table-wrap quota-value-history-table-wrap"><table className="quota-value-history-table" aria-labelledby="quotaValueHistoryTitle"><EstimateTableHead headers={historyHeaders} unit={unit} /><tbody id="quotaValueHistoryTable">{historyLoading ? <UsageTableSkeleton columns={historyHeaders.length} /> : cycles.map(cycle => {
        const selected = cycle.id === selectedID;
        const currentWeek = cycle.is_current && quota?.status === "ready";
        return <tr key={cycle.id} className={selected ? "selected" : undefined} aria-current={currentWeek ? "time" : undefined}>
          <td>
            <strong>{quotaWindowLabel(cycle)} {currentWeek && <span className="quota-value-current-label">{t("quota:currentCycle")}</span>}</strong>
            <small>{planLabel(cycle)}</small>
          </td>
          <td>{valueTime(cycle.cycle_start_at)}</td>
          <td className="quota-value-primary">{percent(cycle.used_percent)}</td>
          <td className="quota-value-primary">{quotaAmount(cycle, "used", unit)}</td>
          <td>{valueTime(cycle.fetched_at)}</td>
          <ProjectionCells row={cycle} unit={unit} />
          <td>{formatNumber(cycle.observation_count)}</td>
          <td><button type="button" className="button ghost" ref={selected ? detailTrigger : undefined}
            disabled={busy || history.isFetching} aria-controls="quotaValueHistoryDetail" aria-expanded={selected}
            onClick={() => setSelection(selected ? null : { identity: historyIdentity, id: cycle.id })}>
            {t(selected ? "quota:hideDetails" : "quota:viewReadings")}
          </button></td>
        </tr>;
      })}{!historyLoading && !cycles.length && <tr><td colSpan={historyHeaders.length} className="empty-state">{systemMessage(historyReport?.message || quota?.message) || history.error?.message || quotaError?.message || t("quota:noSavedCycles")}</td></tr>}</tbody></table></div>
      <Pager page={displayedPage} pages={Math.ceil((historyReport?.total || 0) / 20)} loading={historyLoading} disabled={busy || history.isFetching} onPage={next => { setSelection(null); setPage(next); }} />
    </section>
    {selectedID != null && <><LoadingStatus loading={detailLoading}>{t("quota:readingSavedCycleSnapshots")}</LoadingStatus><section ref={detailPanel} id="quotaValueHistoryDetail" className="panel quota-value-history-detail" aria-labelledby="quotaValueHistoryDetailTitle" aria-busy={busy || detail.isFetching} tabIndex={-1}>
      <div className="panel-heading"><h2 id="quotaValueHistoryDetailTitle">{detailReport ? t("quota:windowReadingDetails", { window: quotaWindowLabel(detailReport.cycle) }) : t("quota:cycleReadingDetails")}</h2><button type="button" className="button ghost" onClick={closeDetail}>{t("quota:hideDetails")}</button></div>
      <p id="quotaValueHistoryDetailStatus" className="fine-print" role="status">{detailLoading ? <UsageSkeleton className="usage-line-skeleton" /> : detailReport ? t("quota:cycleReadingSummary", { context: historyContext({ ...quota, ...detailReport, status: quota?.status }), start: valueTime(detailReport.cycle.cycle_start_at), reset: valueTime(detailReport.cycle.resets_at), count: detailReport.observations.length, cycle: t(quota?.status === "ready" && detailReport.cycle.is_current ? "quota:currentCycle" : "quota:historicalReadingWarning") }) : ""}</p>
      <ErrorNotice error={detail.error} />
      {showCredits && detailReport && <CreditWeights row={detailReport.cycle} report={detailReport} />}
      {detailLoading ? <UsageSkeleton className="quota-usage-chart-skeleton" /> : detailReport && <QuotaUsageChart key={`chart:${detailIdentity}`} observations={detailReport.observations} />}
      {(detailReport || (detailLoading && previousDetail)) && <ReadingList key={`list:${detailIdentity}`} observations={detailReport?.observations ?? []} loading={detailLoading} unit={unit} />}
    </section></>}
    </div>
  </section>;
}

