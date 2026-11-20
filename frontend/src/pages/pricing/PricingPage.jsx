import { systemMessage } from "../../lib/systemMessages";
import { Fragment, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { apiDelete, apiGet, apiPost, apiPut } from "../../lib/api";
import { t } from "../../lib/i18n";

import { formatDateTime, formatNumber } from "../../lib/format";
import { ErrorNotice } from "../../components/Shared";
import { LoadingStatus, UsageSkeleton, UsageTableSkeleton } from "../../components/UsageSkeleton";
import { valueTime } from "../quota/QuotaShared";

const priceFields = ["input", "cached_input", "cache_write", "output", "api_fast_multiplier"];
const fieldLabels = { input: "common:input", cached_input: "common:cached", cache_write: "common:cacheWrite", output: "common:output", api_fast_multiplier: "pricing:fastMultiplier" };
const priceHeaders = ["pricing:model", ...priceFields.map(field => fieldLabels[field]), "pricing:status", "pricing:actions"];
const priceViews = [["prices", "pricing:modelPrices"], ["multipliers", "pricing:speedMultipliers"]];

export function validatePriceValues(model, fields) {
  const values = Object.fromEntries(priceFields.map(field => [field, fields[field] === "" || fields[field] == null ? null : Number(fields[field])]));
  for (const field of ["input", "cached_input", "output"]) if (values[field] == null || !Number.isFinite(values[field]) || values[field] < 0) throw new Error(t("pricing:invalidRequiredPrice", { model, field }));
  for (const field of ["cache_write", "api_fast_multiplier"]) if (values[field] != null && (!Number.isFinite(values[field]) || values[field] < 0)) throw new Error(t("pricing:invalidOptionalPrice", { model, field: field === "api_fast_multiplier" ? t("pricing:fastMultiplier") : field }));
  return values;
}

function PriceRow({ item, onNotice }) {
  const client = useQueryClient();
  const [fields, setFields] = useState(() => Object.fromEntries(priceFields.map(field => [field, item.effective?.[field] == null ? "" : String(item.effective[field])])));
  const [validationError, setValidationError] = useState(null);
  const mutation = useMutation({ mutationFn: async action => {
    const url = `/api/pricing/models/${encodeURIComponent(item.model)}/override`;
    return action === "restore" ? apiDelete(url) : apiPut(url, validatePriceValues(item.model, fields));
  }, onSuccess: async (_, action) => {
    onNotice(t(action === "restore" ? "pricing:cachedPricesRestoredFor" : "pricing:pricesSavedFor", { model: item.model }));
    await client.invalidateQueries({ predicate: query => query.queryKey[0] !== "quota" });
  } });
  function save(action) {
    setValidationError(null);
    onNotice(null);
    if (action === "save") {
      try { validatePriceValues(item.model, fields); } catch (error) { setValidationError(error); return; }
    }
    mutation.mutate(action);
  }
  return <tr data-model={item.model}>
    <td>
      <strong>{item.display_name || item.model}</strong>
      {item.display_name && item.display_name !== item.model && <small>{item.model}</small>}
    </td>
    {priceFields.map(field => <td key={field}>
      <input aria-label={`${item.model} ${t(fieldLabels[field])}`} type="number" min="0" step="any"
        value={fields[field]} disabled={mutation.isPending}
        placeholder={field === "cache_write" || field === "api_fast_multiplier" ? t("common:unknown") : undefined}
        onChange={event => setFields(values => ({ ...values, [field]: event.target.value }))}/>
    </td>)}
    <td><span className={`coverage${item.override ? " partial" : ""}`}>
      {item.override ? t("pricing:manualOverride") :
        item.official ? item.source === "models_dev" ? "models.dev" : t("pricing:cachedBuiltIn") :
        t("pricing:unpriced")}
    </span></td>
    <td>
      <div className="price-actions">
        <button type="button" className="button" disabled={mutation.isPending} onClick={() => save("save")}>
          {t(mutation.isPending && mutation.variables === "save" ? "pricing:saving" : "pricing:save")}
        </button>
        <button type="button" className="button ghost" disabled={mutation.isPending || !item.override} onClick={() => save("restore")}>
          {t("pricing:restore")}
        </button>
      </div>
      <LoadingStatus loading={mutation.isPending}/>
      {(validationError || mutation.error) && <p className="price-row-error error-text" role="alert">
        {(validationError || mutation.error).message}
      </p>}
    </td>
  </tr>;
}

const speedModes = [["fast", "Fast"], ["ultrafast", "Ultrafast"]];

function SpeedMultiplierTable({ catalog, loading }) {
  const models = Object.entries(catalog?.models ?? {});
  if (!models.length) return loading ? null : <p className="empty-state">{t("pricing:noSpeedMultipliers")}</p>;
  const now = Date.now();

  return <>
    <div className="pricing-meta">
      {catalog.fetched_at && <dl className="pricing-dates"><div>
        <dt>{t("pricing:lastFetched")}</dt><dd>{valueTime(catalog.fetched_at)}</dd>
      </div></dl>}
      <a className="source-link" href={catalog.source_url} target="_blank" rel="noreferrer">
        {t("pricing:openaiOfficialPricing")}
      </a>
    </div>
    <div className="table-wrap pricing-table-wrap" role="region" tabIndex={0} aria-labelledby="pricing-tab-multipliers">
      <table className="pricing-table" aria-labelledby="pricing-tab-multipliers">
        <thead><tr>
          <th scope="col">{t("pricing:model")}</th>
          {speedModes.map(([mode, label]) => <Fragment key={mode}>
            <th scope="col">{label} · {t("pricing:includedUsage")}</th>
            <th scope="col">{label} · Credits</th>
          </Fragment>)}
        </tr></thead>
        <tbody>
          {models.map(([model, entry]) => <tr key={model}>
            <th scope="row">{entry.display_name}</th>
            {speedModes.map(([mode]) => {
              const rates = entry[mode];
              if (!rates) return <td key={mode} colSpan={2}>{t("pricing:speedUnavailable")}</td>;
              const change = rates.credits_change;
              const upcoming = change && Date.parse(change.effective_at) > now;
              const credits = change && !upcoming ? change.multiplier : rates.credits;
              return <Fragment key={mode}>
                <td>{formatNumber(rates.included_usage)}×</td>
                <td>{formatNumber(credits)}×{upcoming && <small className="fine-print speed-credit-change">
                  {t("pricing:creditsMultiplierChange", {
                    multiplier: formatNumber(change.multiplier),
                    date: formatDateTime(change.effective_at, {
                      year: "numeric", month: "short", day: "numeric",
                      hour: "2-digit", minute: "2-digit", hour12: false,
                    }),
                  })}
                </small>}</td>
              </Fragment>;
            })}
          </tr>)}
        </tbody>
      </table>
    </div>
  </>;
}

export function PricingPage() {
  const client = useQueryClient();
  const [view, setView] = useState("prices");
  const [notice, setNotice] = useState(null);
  const pricing = useQuery({ queryKey: ["pricing"], queryFn: ({ signal }) => apiGet("/api/pricing", { signal }) });
  const refresh = useMutation({ mutationFn: () => apiPost("/api/pricing/refresh"), onSuccess: async result => {
    const failed = Object.keys(result.failed_models || {}).length;
    setNotice({ message: t(failed ? "pricing:partiallyUpdatedModels" : "pricing:updatedModels", { count: (result.updated_models || []).length, failed: formatNumber(failed) }), error: failed > 0 });
    await client.invalidateQueries({ predicate: query => query.queryKey[0] !== "quota" });
  }, onError: error => setNotice({ message: error.message, error: true }) });
  const data = pricing.data;
  const initialLoading = pricing.isPending && !data;
  const loading = pricing.isFetching || refresh.isPending;
  const status = refresh.isPending ? t("pricing:fetchingPrices") : notice?.message || (data?.refresh_error ? t("pricing:somePricesCouldNotBeRefreshed", { error: systemMessage(data.refresh_error) }) : initialLoading ? t("pricing:readingLocalPrices") : "");
  function switchView(event) {
    let next;
    if (event.key === "Home") next = "prices";
    else if (event.key === "End") next = "multipliers";
    else if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      next = view === "prices" ? "multipliers" : "prices";
    } else return;
    event.preventDefault();
    setView(next);
    event.currentTarget.querySelector(`#pricing-tab-${next}`).focus();
  }

  return <section className="panel price-panel pricing-panel" aria-labelledby="pricingHeading" data-page="pricing">
    <div className="pricing-heading">
      <div className="pricing-heading-tabs">
        <h2 id="pricingHeading">{t("pricing:pricing")}</h2>
        <div className="pricing-tabs" role="tablist" aria-labelledby="pricingHeading" onKeyDown={switchView}>
          {priceViews.map(([key, label]) => <button key={key} type="button" role="tab"
            id={`pricing-tab-${key}`} aria-controls={`pricing-view-${key}`}
            aria-selected={view === key} tabIndex={view === key ? 0 : -1} onClick={() => setView(key)}>
            {t(label)}
          </button>)}
        </div>
      </div>
      <button type="button" id="refreshPricingButton" className="button" disabled={initialLoading || refresh.isPending}
        onClick={() => { setNotice(null); refresh.mutate(); }}>
        {t(refresh.isPending ? "quota:refreshing" : "pricing:refreshPrices")}
      </button>
    </div>
    <p id="pricingStatus" className={`${status || loading ? "fine-print pricing-message" : "sr-only"}${notice?.error || data?.refresh_error ? " error-text" : ""}`} role="status">
      {status}{loading && <UsageSkeleton className="usage-inline-skeleton"/>}
    </p>
    <ErrorNotice error={pricing.error}/>
    <div id="pricing-view-prices" role="tabpanel" aria-labelledby="pricing-tab-prices" hidden={view !== "prices"}>
      <div className="pricing-meta" aria-busy={initialLoading}>
        <dl className="pricing-dates">
          <div>
            <dt>{t("pricing:priceDate")}</dt>
            <dd>{initialLoading ? <UsageSkeleton className="usage-line-skeleton" style={{width: 72}}/> : data?.as_of || "—"}</dd>
          </div>
          <div>
            <dt>{t("pricing:lastFetched")}</dt>
            <dd>{initialLoading ? <UsageSkeleton className="usage-line-skeleton" style={{width: 124}}/> :
              data?.fetched_at ? valueTime(data.fetched_at) : t("pricing:builtInPrices")}</dd>
          </div>
        </dl>
        <p className="fine-print">{t("pricing:priceUnitsAndOverrides")}</p>
        <a className="source-link" href="https://developers.openai.com/api/docs/pricing" target="_blank" rel="noreferrer">
          {t("pricing:openaiOfficialPricing")}
        </a>
      </div>
      <div className="table-wrap pricing-table-wrap" role="region" tabIndex={0} aria-busy={initialLoading}
        aria-labelledby="pricing-tab-prices">
        <table className="pricing-table" aria-labelledby="pricing-tab-prices">
          <thead><tr>{priceHeaders.map(header => <th key={header} scope="col">{t(header)}</th>)}</tr></thead>
          <tbody id="pricingTable">
            {initialLoading ? <UsageTableSkeleton columns={priceHeaders.length}/> : (data?.models || []).map(item =>
              <PriceRow key={`${item.model}:${JSON.stringify(item.effective)}:${Boolean(item.override)}`}
                item={item} onNotice={message => setNotice(message ? { message } : null)}/>)}
            {!initialLoading && !data?.models?.length && <tr>
              <td colSpan={priceHeaders.length} className="empty-state">{t("pricing:noModelsAvailable")}</td>
            </tr>}
          </tbody>
        </table>
      </div>
    </div>
    <div id="pricing-view-multipliers" role="tabpanel" aria-labelledby="pricing-tab-multipliers" hidden={view !== "multipliers"}>
      <SpeedMultiplierTable catalog={data?.speed_multipliers} loading={initialLoading}/>
    </div>
  </section>;
}

