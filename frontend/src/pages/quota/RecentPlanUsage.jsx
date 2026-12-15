import { useLayoutEffect, useRef, useState } from "react";
import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { apiGet } from "../../lib/api";
import { formatDateTime, quotaWindowLabel } from "../../lib/format";
import { t } from "../../lib/i18n";
import { EmptyState, ErrorNotice } from "../../components/Shared";
import { UsageSkeleton } from "../../components/UsageSkeleton";
import { percent, valueTime } from "./QuotaShared";

const windowKey = row => JSON.stringify([row.limit_id, row.window_minutes]);

export function RecentPlanUsage({ quota, busy, selected, onSelect }) {
  const scope = quota.reset_history_scope;
  const [choice, setChoice] = useState(null);
  const [pages, setPages] = useState([]);
  const through = pages.at(-1);
  const history = useQuery({
    queryKey: ["quota-value-usage", scope, through || quota.fetched_at || quota.history_fetched_at],
    queryFn: ({ signal }) => apiGet(through ? `/api/quota/usage?${new URLSearchParams({ through })}` : "/api/quota/usage", { signal }),
    enabled: !busy,
    placeholderData: keepPreviousData,
  });
  const report = history.data?.reset_history_scope === scope ? history.data : null;
  const windows = (report?.windows || []).filter(row => row.intervals?.some(Boolean));
  const series = windows.find(row => windowKey(row) === choice)
    || windows.find(row => row.limit_id === "codex" && row.window_minutes === 10080)
    || windows.find(row => row.limit_id === "codex") || windows[0];
  const label = series && quotaWindowLabel(series);
  const previous = series ? series.previous_at : report?.previous_at;
  const pending = busy || history.isFetching;

  return <section className="panel reset-panel plan-usage" aria-labelledby="planUsageTitle">
    <div className="panel-heading">
      <div>
        <h2 id="planUsageTitle">{t(through ? "quota:planUsageHistory" : "quota:recentPlanUsage")}</h2>
        {series && <p>{t("quota:remainingTrend", { window: label })}</p>}
      </div>
      <div className="plan-usage-controls">
        {windows.length > 1 && <select aria-label={t("quota:quotaWindow")} value={windowKey(series)} onChange={event => setChoice(event.target.value)}>
          {windows.map(row => <option key={windowKey(row)} value={windowKey(row)}>{quotaWindowLabel(row)}</option>)}
        </select>}
        <button type="button" className="button" disabled={pending || !previous} onClick={() => setPages([...pages, previous])}>{t("quota:olderUsage")}</button>
        <button type="button" className="button" disabled={pending || !through} onClick={() => setPages(pages.slice(0, -1))}>{t("quota:newerUsage")}</button>
        <button type="button" className="button ghost" disabled={!through} onClick={() => setPages([])}>{t("quota:latestUsage")}</button>
      </div>
    </div>
    {history.isPending ? <UsageSkeleton className="quota-usage-chart-skeleton" />
      : history.error ? <ErrorNotice error={history.error} />
      : series ? <UsagePlot key={windowKey(series) + (through || "")} series={series} live={!through && quota.status === "ready"}
        resets={(quota.reset_records || []).filter(row => windowKey(row) === windowKey(series))}
        busy={pending} selected={selected} onSelect={onSelect} />
      : <EmptyState>{t("quota:noPercentageReadingsAreAvailable")}</EmptyState>}
  </section>;
}

function UsagePlot({ series, live, resets, busy, selected, onSelect }) {
  const canvas = useRef(null);
  const [width, setWidth] = useState(800);
  const [cursor, setCursor] = useState(null);
  const { intervals } = series;
  const latest = intervals.findLastIndex(Boolean);
  const index = intervals[cursor] ? cursor : latest;
  const active = intervals[index];
  const start = Date.parse(series.start_at), end = Date.parse(series.end_at);
  const tickFormat = end - start <= 86400000 ? { hour: "2-digit", minute: "2-digit" } : { month: "short", day: "numeric" };
  const height = Math.round(Math.min(245, Math.max(148, width * 0.19)));
  const inset = 12;
  const plotWidth = width - inset;
  const step = plotWidth / intervals.length;
  // Each column represents its last sample. Put a reset in the gap before
  // the first post-reset column, retaining the exact timestamp for selection.
  const markers = resets.flatMap(record => {
    const stamp = Date.parse(record.reset_at);
    if (!(stamp > start && stamp <= end)) return [];
    const position = (stamp - start) / (end - start) * intervals.length;
    const bin = Math.max(0, Math.ceil(position) - 1);
    const sample = intervals[bin];
    const edge = sample ? bin + Number(Date.parse(sample.fetched_at) < stamp) : Math.round(position);
    return [{ stamp, record, x: edge * step, key: new Date(stamp).toISOString() }];
  });
  const labels = [];
  const labelSpacing = 60, margin = 26;
  for (const marker of markers.sort((a, b) => a.stamp - b.stamp)) {
    const left = Math.max(margin, Math.min(width - margin, marker.x));
    const prior = labels.at(-1);
    if (prior && left - prior.left < labelSpacing) prior.items.push(marker);
    else labels.push({ left, items: [marker] });
  }
  labels.forEach((group, i) => {
    const center = (group.left + group.items.at(-1).x) / 2;
    const limit = labels[i + 1] ? labels[i + 1].left - labelSpacing : width - margin;
    group.left = Math.max(group.left, Math.min(center, limit));
  });

  useLayoutEffect(() => {
    const element = canvas.current;
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => setWidth(Math.max(120, entry.contentRect.width)));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useLayoutEffect(() => {
    const element = canvas.current;
    const ctx = element.getContext("2d");
    if (!ctx) return;
    const scale = window.devicePixelRatio || 1;
    const top = 14, bottom = height + top;
    element.width = Math.round(width * scale);
    element.height = Math.round(bottom * scale);
    ctx.scale(scale, scale);
    ctx.fillStyle = "#efefef";
    for (const y of [top, top + height / 2, bottom - 1]) ctx.fillRect(0, y, width, 1);
    const gap = Math.max(1, step * 0.17);
    const radius = Math.min(3, step / 4);
    intervals.forEach((row, i) => {
      if (!row) return;
      const barHeight = Math.max(1, row.remaining_percent * height / 100);
      ctx.fillStyle = i === cursor ? "#1575cf" : "#339cff";
      ctx.beginPath();
      ctx.roundRect(i * step + gap / 2, bottom - barHeight, step - gap, barHeight, [radius, radius, 0, 0]);
      ctx.fill();
    });
    ctx.strokeStyle = "#dedede";
    ctx.beginPath();
    for (let y = top; y < bottom; y += 10) {
      const length = Math.min(7, bottom - y);
      ctx.moveTo(width, y);
      ctx.lineTo(width - length, y + length);
    }
    ctx.stroke();
    for (const marker of markers) {
      ctx.fillStyle = "white";
      ctx.fillRect(marker.x - 1.5, top, 3, height);
      ctx.fillStyle = marker.key === selected?.key ? "#175fae" : "#888";
      for (let y = 0; y < bottom; y += 7) ctx.fillRect(marker.x - 0.65, y, 1.3, 4);
    }
  }, [width, height, step, intervals, cursor, markers, selected]);

  function inspect(event) {
    const x = event.clientX - event.currentTarget.getBoundingClientRect().left;
    const i = Math.floor(x / step);
    setCursor(intervals[i] ? i : null);
  }
  function navigate(event) {
    if (event.key === "Home") setCursor(intervals.findIndex(Boolean));
    else if (event.key === "End" || event.key === "Escape") setCursor(null);
    else if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      const direction = event.key === "ArrowLeft" ? -1 : 1;
      let next = index + direction;
      while (next >= 0 && next < intervals.length && !intervals[next]) next += direction;
      if (intervals[next]) setCursor(next);
    } else return;
    event.preventDefault();
  }

  return <figure className="plan-usage-figure">
    <figcaption><output aria-live="polite" aria-atomic="true">
      <strong>{percent(active.remaining_percent)}</strong>
      <time dateTime={active.fetched_at}>{t("quota:historyThrough", { time: formatDateTime(active.fetched_at, { year: live ? undefined : "numeric", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" }) })}</time>
    </output></figcaption>
    <div className="plan-usage-plot">
      <div className="plan-usage-markers">
        {labels.map(({ items, left }) => <ResetLabel key={items[0].key} items={items} left={left}
          series={series} selected={selected} busy={busy} onSelect={onSelect} />)}
      </div>
      <div className="plan-usage-bars">
        <canvas ref={canvas} style={{ height: height + 14 }} tabIndex={0} role="img" aria-label={t("quota:quotaUsageOverTime")}
          onPointerMove={inspect} onPointerDown={inspect} onPointerLeave={() => setCursor(null)} onKeyDown={navigate} onBlur={() => setCursor(null)} />
        <div className="plan-usage-scale">{[100, 50, 0].map(value => <span key={value}>{percent(value)}</span>)}</div>
      </div>
      <div className="plan-usage-dates">
        <span title={valueTime(start)}>{formatDateTime(start, tickFormat)}</span>
        <span>{formatDateTime((start + end) / 2, tickFormat)}</span>
        <span title={valueTime(end)}>{live ? t("quota:now") : formatDateTime(end, tickFormat)}</span>
      </div>
    </div>
    {series.increases?.map(change => <p key={change.fetched_at} className="plan-usage-change">
      {t("quota:sameCycleIncrease", { time: valueTime(change.fetched_at), before: percent(change.before), after: percent(change.after) })}
    </p>)}
  </figure>;
}

function ResetLabel({ items, left, series, selected, busy, onSelect }) {
  const describe = ({ stamp, record }) => t("quota:selectTime", {
    time: valueTime(stamp), labels: quotaWindowLabel(series),
    badge: t(record.time_estimated || record.confidence === "estimated" ? "quota:estimatedTime" : "quota:confirmed"),
  });
  const active = items.some(item => item.key === selected?.key);
  if (items.length === 1) {
    const [item] = items;
    return <button type="button" style={{ left }} title={describe(item)} aria-label={describe(item)} disabled={busy}
      aria-pressed={active} onClick={() => onSelect(item)}>{t("dates:reset")}</button>;
  }
  const label = t("quota:resetCluster", { count: items.length });
  return <label className={active ? "selected" : ""} style={{ left }} title={items.map(describe).join("\n")}>
    {label}
    <select aria-label={label} disabled={busy} value="" onChange={event => onSelect(items.find(item => item.key === event.target.value))}>
      <option disabled value="">{label}</option>
      {items.map(item => <option key={item.key} value={item.key}>{describe(item)}</option>)}
    </select>
  </label>;
}
