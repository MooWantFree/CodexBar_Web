import {OutputSpeed} from '../../components/OutputSpeed';
import {useMemo, useState} from 'react';
import {t} from '../../lib/i18n';
import {formatNumber, formatCompact, money, modelColor, modelName} from '../../lib/format';
import {EmptyState, ErrorNotice} from '../../components/Shared';
import {CostValue} from '../../components/CostValue';
import {LoadingStatus, UsageSkeleton, UsageTableSkeleton} from '../../components/UsageSkeleton';
import {useSummary, sortUsageRows, fixed, cost, EMPTY_ROWS, TrendPair, SortableHead, Coverage, MODEL_COLUMNS} from './UsageShared';

export default function OverviewPage() {
  const query = useSummary();
  const [sort, setSort] = useState({field: 'api_usd_known', direction: 'descending'});
  const loading = query.isPending;
  const total = query.data?.total || {};
  const models = query.data?.models || EMPTY_ROWS;
  const sorted = useMemo(() => sortUsageRows(models, sort), [models, sort]);
  if (!query.data?.total && !loading) return <><ErrorNotice error={query.error}/><EmptyState>{t("common:noData")}</EmptyState></>;
  const cacheRate = total.input_tokens ? total.cached_input_tokens / total.input_tokens * 100 : 0;
  const kpis = [
    ['accent-blue kpi-card-token', "usage:totalInput", formatCompact(total.input_tokens), formatNumber(total.input_tokens), t("usage:uncachedInput", {count: formatCompact(total.uncached_input_tokens)}), 'inputKpi'],
    ['accent-cyan kpi-card-token', "usage:cachedInput", formatCompact(total.cached_input_tokens), formatNumber(total.cached_input_tokens), t("usage:ofInput", {percent: fixed(cacheRate)}), 'cachedKpi'],
    ['accent-violet kpi-card-token', "usage:totalOutput", formatCompact(total.output_tokens), formatNumber(total.output_tokens), t("usage:includingReasoning", {count: formatCompact(total.reasoning_output_tokens)}), 'outputKpi'],
    ['accent-amber', "usage:apiEquivalentCost", money(total.api_usd_known), cost(total), t("usage:priceCoverageOfCalls", {percent: fixed(total.price_coverage_percent)}), 'costKpi'],
    ['accent-pink', "usage:fastCalls", formatNumber(total.fast_calls), `Fast tokens ${formatNumber(total.fast_tokens)}`, t("usage:tierCoverageValue", {percent: fixed(total.tier_coverage_percent)}), 'fastKpi'],
  ];
  return <><LoadingStatus loading={loading}>{t("usage:summarizingUsage")}</LoadingStatus>
  <section className="page" data-page="overview" aria-busy={query.isFetching}>
    <ErrorNotice error={query.error}/>
    <section className="kpi-grid">{kpis.map(([accent, title, value, tooltip, detail, id]) => <article key={id} className={`kpi-card ${accent}`}>
      <p>{t(title)}</p>{loading ? <strong id={id}><UsageSkeleton className="usage-kpi-value"/></strong>
        : id === 'costKpi' ? <CostValue row={total} models={models} as="strong" id={id}/> : <strong id={id} title={tooltip || value}>{value}</strong>}
      <small>{loading ? <UsageSkeleton className="usage-kpi-detail"/> : detail}</small>
    </article>)}</section>
    <TrendPair report={query.data} loading={loading}/>
    <section className="panel table-panel"><div className="panel-heading model-heading"><h2>{t("usage:usageByModel")}</h2>
      <div id="modelLegend" className="legend model-legend" aria-label={t("usage:modelLegend")}>{loading
        ? [0, 1, 2].map(index => <UsageSkeleton key={index} className="usage-model-legend"/>)
        : models.map(row => <span key={row.key}><i style={{background: modelColor(row.key)}}/>{modelName(row)}</span>)}</div>
    </div><div className="table-wrap"><table><SortableHead columns={MODEL_COLUMNS} sort={sort} onSort={setSort}/><tbody id="modelTable">
      {loading ? <UsageTableSkeleton columns={MODEL_COLUMNS.length}/>
        : sorted.map(row => <tr key={row.key}><td><i className="model-dot" style={{background: modelColor(row.key)}}/>{modelName(row)}</td>
        <td>{formatNumber(row.calls)}</td><td>{formatNumber(row.fast_calls)}</td><td>{formatNumber(row.input_tokens)}</td><td>{formatNumber(row.cached_input_tokens)}</td><td>{formatNumber(row.output_tokens)}</td>
        <td><OutputSpeed row={row}/></td><td><CostValue row={row} models={[row]}/></td><td><CostValue row={row} kind="fast" models={[row]}/></td><td><Coverage value={row.tier_coverage_percent}/></td>
      </tr>)}{!loading && !models.length && <tr><td colSpan={MODEL_COLUMNS.length}><EmptyState>{t("common:noData")}</EmptyState></td></tr>}
    </tbody></table></div></section>
  </section></>;
}

