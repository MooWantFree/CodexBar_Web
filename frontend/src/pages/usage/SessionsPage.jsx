import {Fragment, useEffect, useMemo, useRef, useState} from 'react';
import {useSearchParams} from 'react-router-dom';
import {useQuery} from '@tanstack/react-query';
import {useDashboard} from '../../context/DashboardContext';
import {apiGet} from '../../lib/api';
import {locale, t} from '../../lib/i18n';
import {formatNumber, formatDateTime, modelName} from '../../lib/format';
import {EmptyState, ErrorNotice, Pager} from '../../components/Shared';
import {CostValue} from '../../components/CostValue';
import {LoadingStatus, UsageSkeleton, UsageTableSkeleton} from '../../components/UsageSkeleton';
import {PAGE_SIZE, EMPTY_ROWS, numeric, fixed, sessionTitle, projectName, sortUsageRows, SortableHead, TrendPair, scrollToDetail, FAST_TITLE} from './UsageShared';

const sessionModels = row => Array.isArray(row.model_entries) ? row.model_entries.map(modelName) : row.models || [];
const sessionProjects = row => Array.isArray(row.project_entries) ? row.project_entries.map(projectName) : row.projects || [];

export function sessionMatches(row, search) {
  const query = search.trim().toLocaleLowerCase(locale);
  return [row, ...(row.members || [])].some(member =>
    [member.title, sessionTitle(member), member.key, member.is_sidechat ? `sidechat ${t("usage:sidechat")}` : '', ...(member.projects || []), ...(member.models || []), ...sessionProjects(member), ...sessionModels(member)].join(' ').toLocaleLowerCase(locale).includes(query));
}

function SessionRow({row, group, selection, expanded, onExpand, onSelect}) {
  const member = Boolean(group), ownParent = member && row.key === group.key;
  const scope = member ? 'self' : 'tree';
  const selected = selection?.key === row.key && selection.scope === scope;
  const title = ownParent ? t("usage:self", {title: sessionTitle(row)}) : sessionTitle(row);
  const description = [sessionProjects(row).join(' · ')];
  if (member) description.push(t(ownParent ? "usage:parentSessionOwnUsage" : "usage:childSessionOwnUsage"));
  else if (row.has_children) description.push(t("usage:includesSelfAndChildSessions", {count: row.members.length - 1}));
  if (row.is_sidechat) description.push(t(row.parent_unknown ? "usage:sidechatParentUnknown" : "usage:sidechat"));
  else if (row.parent_unknown) description.push(t("usage:subagentParentUnknown"));
  const depth = member ? Math.max(1, Math.min(8, numeric(row.depth))) : 0;
  return <tr className={`${member ? 'session-member' : 'session-parent'}${selected ? ' selected' : ''}`}>
    <td><div className="session-name" style={{'--session-depth': depth}}>
      {!member && row.has_children ? <button type="button" className="session-expand" aria-expanded={expanded} data-session-expand={row.key}
        aria-label={t(expanded ? "usage:collapseUsageFor" : "usage:expandUsageFor", {title: sessionTitle(row)})} onClick={() => onExpand(row.key)}><span aria-hidden="true">{expanded ? '⌄' : '>'}</span></button> : <span className="session-expand-spacer" aria-hidden="true"/>}
      <div><button type="button" className="session-pick" aria-pressed={selected} data-session={row.key} data-session-scope={scope} onClick={() => onSelect({key: row.key, scope})}>{title}</button><small>{description.filter(Boolean).join(' · ')}</small></div>
    </div></td><td>{sessionModels(row).join(' · ') || '—'}</td><td>{row.last_activity ? formatDateTime(row.last_activity, {hour12: false}) : '—'}</td>
    <td>{formatNumber(row.calls)}</td><td>{formatNumber(row.total_tokens)}</td><td>{formatNumber(row.fast_calls)}</td><td><CostValue row={row}/></td><td><CostValue row={row} kind="fast"/></td>
  </tr>;
}

const SESSION_COLUMNS = [["usage:sessionProject"], ["usage:model"], ["usage:lastCall", 'last_activity'], ["usage:calls", 'calls'], ["common:token", 'total_tokens'], ["common:fast", 'fast_calls'],
  ["usage:apiEquivalent", 'api_usd_known'], ["usage:fastApiSurcharge", 'fast_surcharge_usd', FAST_TITLE]];
const REQUEST_COLUMNS = [["usage:callTime", 'timestamp'], ["usage:model"], ["usage:tier", 'service_tier'], ["common:input", 'input_tokens'], ["usage:cached", 'cached_input_tokens'], ["common:output", 'output_tokens'],
  ["usage:apiEquivalent", 'api_usd_known'], ["usage:fastApiSurcharge", 'fast_surcharge_usd', FAST_TITLE], ["usage:savedPriceSnapshot", 'price_snapshot']];

function SnapshotBadge({snapshot}) {
  const provenance = t(snapshot ? snapshot.inferred ? "usage:backfilledAtFirstCollection" : "usage:priceSavedAtTheTime" : "usage:noSnapshot");
  const source = {override: "usage:manualOverride", bundled: "usage:bundledPrices", openai_docs: "usage:officialDocumentationCache", models_dev: "usage:modelsDevCache"}[snapshot?.source] || "usage:savedPrices";
  const detail = snapshot ? t("usage:priceDateObserved", {source: t(source), date: snapshot.price_date || '—', observed: formatDateTime(snapshot.observed_at, {hour12: false})}) : '';
  return <span title={detail} className={`coverage ${snapshot?.inferred ? 'partial' : ''}`}>{provenance}</span>;
}

function SessionDetail({selection, detailRef, awaitingSelection = false}) {
  const {rangeKey, queryString} = useDashboard();
  const pageIdentity = JSON.stringify([rangeKey, selection?.key, selection?.scope]);
  const [pagination, setPagination] = useState(() => ({identity: pageIdentity, page: 0}));
  const page = pagination.identity === pageIdentity ? pagination.page : 0;
  const setPage = next => setPagination({identity: pageIdentity, page: next});
  const [sort, setSort] = useState({field: 'api_usd_known', direction: 'descending'});
  useEffect(() => { setPagination(previous => previous.identity === pageIdentity ? previous : {identity: pageIdentity, page: 0}); }, [pageIdentity]);
  const query = useQuery({queryKey: ['session-detail', rangeKey, selection?.key, selection?.scope, page, sort.field, sort.direction], enabled: Boolean(selection?.key),
    queryFn: ({signal}) => apiGet(`/api/sessions/detail?${queryString({session: selection.key, scope: selection.scope, offset: page * PAGE_SIZE, limit: PAGE_SIZE, sort_by: sort.field, sort_direction: sort.direction})}`, {signal})});
  const loading = awaitingSelection || (Boolean(selection?.key) && query.isPending);
  const report = query.data, total = report?.total;
  const pages = Math.max(1, Math.ceil(numeric(report?.request_count) / PAGE_SIZE));
  const summary = loading ? <span className="usage-summary-skeleton">{[0, 1, 2, 3, 4].map(index => <UsageSkeleton key={index} className="usage-inline-skeleton"/>)}</span> : total ? <>{t("usage:callsToken", { count: numeric(total.calls), tokens: formatNumber(total.total_tokens)})}
    {' · '}{t("usage:apiEquivalent")} <CostValue row={total} models={report.models}/>
    {' · '}{t("usage:fastApiSurcharge")} <CostValue row={total} kind="fast" models={report.models}/>
    {' · '}{t("usage:priceCoverageValue", {percent: fixed(total.price_coverage_percent)})}
    {' · '}{t("usage:tierCoverageValue", {percent: fixed(total.tier_coverage_percent)})}</> : t("usage:selectSessionHint");
  return <><LoadingStatus loading={loading && !awaitingSelection}/><section id="sessionDetail" className="panel table-panel" ref={detailRef} tabIndex={-1} aria-busy={awaitingSelection || query.isFetching}>
    <div className="panel-heading"><div><h2 id="sessionDetailTitle">{loading ? <UsageSkeleton className="usage-heading-skeleton"/> : report ? t("usage:sessionDetailTitle", {title: sessionTitle(report.session), scope: t(selection.scope === 'tree' && report.session.has_children ? "usage:sessionTotal" : "usage:ownUsage")}) : t("usage:sessionDetail")}</h2><p id="sessionDetailSummary" className="fine-print">{summary}</p></div></div>
    <ErrorNotice error={query.error}/><TrendPair report={report} nested prefix="session" loading={loading}/>
    <div className="table-wrap request-table-wrap"><table><SortableHead columns={REQUEST_COLUMNS} sort={sort} onSort={next => { setSort(next); setPage(0); }}/><tbody id="requestTable">
      {loading ? <UsageTableSkeleton columns={REQUEST_COLUMNS.length} rows={5}/> : <>{total && <tr className="request-total"><td>{t("usage:total")}</td><td>—</td><td>—</td><td>{formatNumber(total.input_tokens)}</td><td>{formatNumber(total.cached_input_tokens)}</td><td>{formatNumber(total.output_tokens)}</td><td><CostValue row={total} models={report.models}/></td><td><CostValue row={total} kind="fast" models={report.models}/></td><td>—</td></tr>}
      {(report?.requests || []).map(row => <tr key={row.key}><td>{formatDateTime(row.timestamp, {hour12: false})}</td><td>{Object.hasOwn(row, 'model_id') ? modelName({key: row.model_id, display_name: row.model}) : row.model}</td><td>{row.service_tier === 'priority' ? 'Fast' : row.service_tier === 'standard' ? 'Standard' : t("common:unknown")}</td>
        <td>{formatNumber(row.input_tokens)}</td><td>{formatNumber(row.cached_input_tokens)}</td><td>{formatNumber(row.output_tokens)}</td><td><CostValue row={row} unknownOnly/></td><td><CostValue row={row} kind="fast"/></td><td><SnapshotBadge snapshot={row.price_snapshot}/></td>
      </tr>)}{!report?.requests?.length && <tr><td colSpan={9}><EmptyState>{t("usage:noCalls")}</EmptyState></td></tr>}</>}
    </tbody></table></div><Pager page={page} pages={pages} onPage={setPage} disabled={query.isFetching || !report} loading={loading}/>
  </section></>;
}

export default function SessionsPage() {
  const {rangeKey, queryString} = useDashboard();
  const [searchParams, setSearchParams] = useSearchParams();
  const [selection, setSelection] = useState(() => searchParams.get('session') ? {key: searchParams.get('session'), scope: searchParams.get('session_scope') === 'self' ? 'self' : 'tree'} : null);
  const [expanded, setExpanded] = useState(new Set());
  const [search, setSearch] = useState('');
  const [sort, setSort] = useState({field: 'api_usd_known', direction: 'descending'});
  const [page, setPage] = useState(0);
  const detailRef = useRef(null);
  const query = useQuery({queryKey: ['sessions', rangeKey], queryFn: ({signal}) => apiGet(`/api/sessions?${queryString()}`, {signal})});
  const loading = query.isPending;
  const sessions = query.data?.sessions || EMPTY_ROWS;
  const rows = useMemo(() => sortUsageRows(sessions.filter(row => sessionMatches(row, search)), sort), [sessions, search, sort, locale]);
  const pages = Math.max(1, Math.ceil(rows.length / PAGE_SIZE));
  const currentPage = Math.min(page, pages - 1);
  const saveSelection = next => {
    setSelection(next);
    setSearchParams(previous => {
      const values = new URLSearchParams(previous);
      if (next) { values.set('session', next.key); values.set('session_scope', next.scope); }
      else { values.delete('session'); values.delete('session_scope'); }
      return values;
    }, {replace: true});
  };
  useEffect(() => { setPage(0); }, [rangeKey, search, sort]);
  useEffect(() => {
    if (!query.data) return;
    const selectedGroup = sessions.find(row => selection?.scope === 'tree' ? row.key === selection.key : row.members?.some(member => member.key === selection?.key));
    const containingGroup = !selectedGroup && selection?.scope === 'tree' ? sessions.find(row => row.members?.some(member => member.key === selection.key)) : selectedGroup;
    if (!containingGroup && (selection || sessions.length)) saveSelection(sessions[0] ? {key: sessions[0].key, scope: 'tree'} : null);
    else if (!selectedGroup && containingGroup) saveSelection({key: selection.key, scope: 'self'});
    if (containingGroup && (selection?.scope === 'self' || !selectedGroup) && containingGroup.has_children) {
      setExpanded(previous => previous.has(containingGroup.key) ? previous : new Set([...previous, containingGroup.key]));
    }
  }, [query.data, sessions, selection]);
  useEffect(() => {
    const key = searchParams.get('session'), scope = searchParams.get('session_scope') === 'self' ? 'self' : 'tree';
    if (key && (key !== selection?.key || scope !== selection?.scope)) setSelection({key, scope});
  }, [searchParams]);
  const select = next => {
    saveSelection(next);
    scrollToDetail(detailRef);
  };
  const toggle = key => setExpanded(previous => { const next = new Set(previous); if (next.has(key)) next.delete(key); else next.add(key); return next; });
  const ranking = {api_usd_known: 'cost', total_tokens: 'tokens', fast_surcharge_usd: 'fast'}[sort.field] || '';
  return <><LoadingStatus loading={loading}/><section className="page" data-page="sessions">
    <ErrorNotice error={query.error}/>
    <section className="panel table-panel" aria-busy={query.isFetching}><div className="panel-heading session-heading"><div><h2>{t("usage:sessionUsageRanking")}</h2>
      <small id="sessionCount" className="fine-print">{loading ? <UsageSkeleton className="usage-line-skeleton"/> : t("usage:sessionCount", {count: rows.length})}</small></div>
      <div className="session-tools"><label>{t("usage:searchSessions")}<input id="sessionSearch" type="search" value={search} onChange={event => setSearch(event.target.value)} placeholder={t("usage:titleProjectOrSessionId")}/></label>
        <label>{t("usage:sort")}<select id="sessionSort" value={ranking} onChange={event => setSort({field: {cost: 'api_usd_known', tokens: 'total_tokens', fast: 'fast_surcharge_usd'}[event.target.value], direction: 'descending'})}>
          <option value="cost">{t("usage:apiEquivalentCost")}</option><option value="tokens">{t("usage:totalToken")}</option><option value="fast">{t("usage:fastApiSurcharge")}</option><option value="" disabled>{t("usage:sortByTableHeader")}</option>
        </select></label></div>
    </div><p className="fine-print">{t("usage:scanBeforeClearingWarning")}</p>
      <div className="table-wrap"><table><SortableHead columns={SESSION_COLUMNS} sort={sort} onSort={setSort}/><tbody id="sessionTable">
        {loading ? <UsageTableSkeleton columns={SESSION_COLUMNS.length}/> : rows.slice(currentPage * PAGE_SIZE, (currentPage + 1) * PAGE_SIZE).map(row => <Fragment key={row.key}>
          <SessionRow row={row} selection={selection} expanded={expanded.has(row.key)} onExpand={toggle} onSelect={select}/>
          {row.has_children && expanded.has(row.key) && row.members.map(member => <SessionRow key={`${member.key}:self`} row={member} group={row} selection={selection} onSelect={select}/>)}</Fragment>)}
        {!loading && !rows.length && <tr><td colSpan={8}><EmptyState>{t("usage:noMatchingSessionsInThisRange")}</EmptyState></td></tr>}
      </tbody></table></div><Pager page={currentPage} pages={pages} onPage={setPage} loading={loading}/>
    </section><SessionDetail selection={selection} detailRef={detailRef} awaitingSelection={(loading || sessions.length > 0) && !selection}/>
  </section></>;
}
