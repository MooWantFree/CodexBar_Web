import {createContext, useCallback, useContext, useEffect, useMemo, useRef, useState} from 'react';
import {useSearchParams} from 'react-router-dom';
import {useMutation, useQuery, useQueryClient} from '@tanstack/react-query';
import {PricingRevisionContext, UsageRevisionContext} from '../components/ServiceConnectionGuard';
import {apiGet, apiPost, apiPut} from '../lib/api';
import {readRange, rangeQuery} from '../lib/range';

const DashboardContext = createContext(null);
export const QUOTA_POLL_INTERVAL_MS = 65_000;

const usageQueries = new Set(['summary', 'projects', 'project-daily', 'sessions', 'session-detail']);
const isUsageQuery = query => usageQueries.has(query.queryKey[0]);
const isQuotaValueQuery = query => String(query.queryKey[0]).startsWith('quota-value');
const isQuotaQuery = query => query.queryKey[0] === 'quota' || isQuotaValueQuery(query);

export function offlineQuota(snapshot, error) {
  if (!error) return snapshot;
  return {
    ...snapshot, status: 'error', message: error.message, windows: [], plan_type: null,
    history_mode: snapshot?.reset_history_scope ? 'offline' : 'unavailable',
    history_label: snapshot?.history_mode === 'offline' || snapshot?.history_directory_verified === false
      ? snapshot.history_label || "system:lastSavedAccount" : "system:lastSavedAccount",
    history_fetched_at: snapshot?.history_fetched_at || snapshot?.fetched_at,
  };
}

export function DashboardProvider({config, children}) {
  const [activeConfig, setActiveConfig] = useState(config);
  const [params, setParams] = useSearchParams();
  const client = useQueryClient();
  const usageRevision = useContext(UsageRevisionContext);
  const pricingRevision = useContext(PricingRevisionContext);
  const lastPricingRevision = useRef(pricingRevision);
  const lastUsageRevision = useRef(usageRevision);
  const manualScanRevision = useRef(null);
  const range = useMemo(() => readRange(params, activeConfig), [params, activeConfig]);
  const applyConfig = useCallback(next => {
    setActiveConfig(current => ({...current, ...next}));
    Object.assign(document.body.dataset, next);
  }, []);
  const queryString = useCallback(extra => rangeQuery(range, extra), [range]);
  const setRange = useCallback(patch => {
    const next = {...range, ...patch};
    const nextParams = new URLSearchParams(rangeQuery(next));
    // Keep the selected session on reload and browser back/forward navigation.
    for (const key of ['session', 'session_scope']) if (params.has(key)) nextParams.set(key, params.get(key));
    setParams(nextParams, {replace: true});
  }, [range, params, setParams]);
  const quotaMutation = useMutation({
    onMutate: () => client.cancelQueries({predicate: isQuotaQuery}),
    mutationFn: () => apiPost('/api/quota/refresh'),
    onError: () => { void client.invalidateQueries({predicate: query => query.state.data === undefined && isQuotaQuery(query)}); },
    onSuccess: async snapshot => {
      client.setQueryData(['quota'], snapshot);
      await client.invalidateQueries({predicate: isQuotaValueQuery});
    },
  });
  const scanMutation = useMutation({
    onMutate: () => client.cancelQueries({predicate: query => query.queryKey[0] !== 'quota'}),
    mutationFn: () => apiPost('/api/scan', {background_prices: true}),
    onError: () => { void client.invalidateQueries({predicate: query => query.state.data === undefined && query.queryKey[0] !== 'quota'}); },
    onSuccess: result => {
      manualScanRevision.current = result?.finished_at ?? null;
      return client.invalidateQueries({predicate: query => query.queryKey[0] !== 'quota'});
    },
  });
  const settingsMutation = useMutation({
    mutationFn: values => apiPut('/api/settings', values),
    onMutate: () => client.cancelQueries(),
    onError: () => { void client.invalidateQueries(); },
    onSuccess: async result => {
      await client.cancelQueries();
      quotaMutation.reset();
      scanMutation.reset();
      // A new log root may belong to another account. Discard its former live
      // snapshot and saved-value cache before requesting the new source.
      client.removeQueries({predicate: isQuotaValueQuery});
      client.setQueryData(['quota'], null);
      client.setQueryData(['settings'], result);
      applyConfig({...result.ui_config, codexHome: result.codex_home});
      void client.invalidateQueries({queryKey: ['quota']});
      try {
        await scanMutation.mutateAsync();
        applyConfig(await apiGet('/api/ui-config'));
      } catch {
        // Saving the directory succeeded. A scan failure remains visible via
        // scanError without reverting the saved path.
      }
    },
  });
  const quotaQuery = useQuery({
    queryKey: ['quota'],
    queryFn: ({signal}) => apiGet('/api/quota', {signal}),
    enabled: !quotaMutation.isPending && !settingsMutation.isPending,
    staleTime: QUOTA_POLL_INTERVAL_MS,
    refetchInterval: QUOTA_POLL_INTERVAL_MS,
    refetchIntervalInBackground: true,
    refetchOnWindowFocus: true,
  });
  useEffect(() => {
    // A manual scan invalidates its reports after receiving the response.
    // Hold push notifications until then to avoid fetching those reports twice.
    if (scanMutation.isPending) return;
    if (!usageRevision || lastUsageRevision.current === usageRevision) return;
    lastUsageRevision.current = usageRevision;
    if (manualScanRevision.current === usageRevision) return;
    const filters = {predicate: isUsageQuery};
    const reading = new Set(client.getQueryCache().findAll({
      ...filters, type: 'active', fetchStatus: 'fetching',
    }));
    const options = {cancelRefetch: false};
    let current = true;
    void client.invalidateQueries(filters, options).then(() => {
      // Finish existing reads before fetching data from the latest scan.
      if (current && reading.size) {
        return client.invalidateQueries({predicate: query => reading.has(query)}, options);
      }
    });
    return () => { current = false; };
  }, [client, usageRevision, scanMutation.isPending]);
  useEffect(() => {
    if (scanMutation.isPending || !pricingRevision || pricingRevision === lastPricingRevision.current) return;
    lastPricingRevision.current = pricingRevision;
    // Only an actual background catalog update needs another read.
    void client.invalidateQueries({predicate: query => query.queryKey[0] !== 'quota'});
  }, [client, pricingRevision, scanMutation.isPending]);
  // A later automatic read can recover from a failed manual refresh.
  const quotaError = quotaQuery.error || (quotaMutation.error && quotaMutation.submittedAt >= quotaQuery.dataUpdatedAt ? quotaMutation.error : null);
  const quota = useMemo(() => offlineQuota(quotaQuery.data, quotaError), [quotaQuery.data, quotaError]);
  const refreshUsage = useCallback(() => client.invalidateQueries({predicate: query => query.queryKey[0] !== 'quota'}), [client]);
  // Usage responses contain both daily and hourly rows. Keep grain in the URL
  // and CSV export, but switching the display can reuse the same query.
  const rangeKey = JSON.stringify({...range, grain: undefined});
  const value = {
    ...activeConfig, range, setRange, queryString, rangeKey,
    quota, quotaLoading: quotaQuery.isPending || (quotaQuery.isFetching && !quotaQuery.data),
    quotaError,
    quotaRefreshing: quotaMutation.isPending,
    refreshQuota: quotaMutation.mutateAsync,
    scan: scanMutation.mutateAsync, scanning: scanMutation.isPending || settingsMutation.isPending, scanError: scanMutation.error,
    saveSettings: settingsMutation.mutateAsync, settingsSaving: settingsMutation.isPending,
    refreshUsage,
  };
  return <DashboardContext.Provider value={value}>{children}</DashboardContext.Provider>;
}

export function useDashboard() {
  const value = useContext(DashboardContext);
  if (!value) throw new Error('DashboardProvider is required');
  return value;
}
