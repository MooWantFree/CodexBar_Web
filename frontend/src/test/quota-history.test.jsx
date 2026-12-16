import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { MemoryRouter, useLocation } from "react-router-dom";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { DashboardProvider } from "../context/DashboardContext";
import { QuotaSidebar, QuotaValuePage, ResetsPage, PricingPage, validatePriceValues } from "../pages/QuotaPages";

const savedAt = "2026-10-01T02:00:00+00:00";
const resetAt = "2026-09-30T02:00:00+00:00";
const cycle = {
  id: 1, slot: "primary", limit_id: "codex", window_minutes: 300, plan_type: "plus",
  used_percent: 25, remaining_percent: 75, fetched_at: savedAt, cycle_start_at: resetAt,
  resets_at: "2026-10-01T07:00:00+00:00", total: { api_usd_known: 8, calls: 3, total_tokens: 100 },
  usd_per_percent: 0.32, full_quota_usd: 32, remaining_quota_usd: 24,
  observation_count: 2, is_current: false, price_mode: "snapshot",
};
const currentCycle = { ...cycle, id: 2, is_current: true };
const offlineQuota = {
  status: "error", message: "读取额度失败，请检查 Codex CLI 后重试。", windows: [{ remaining_percent: 75 }],
  history_mode: "offline", history_label: "上次保存的账号", history_fetched_at: savedAt,
  reset_history_scope: "account-a", reset_history_status: "available", value_history_status: "available",
  checked_at: savedAt, reset_records: [{ reset_at: resetAt, slot: "primary", limit_id: "codex", window_minutes: 300, method: "regular" }],
};
const liveQuota = { ...offlineQuota, status: "ready", message: null, fetched_at: savedAt, history_mode: "verified", history_label: "当前账号", plan_type: "plus", windows: [{ ...cycle, resets_at: Date.parse(cycle.resets_at) / 1000 }] };
const config = { timezone: "Asia/Taipei", defaultStart: "2026-10-02", defaultEnd: "2026-10-02", minimumDate: "2026-08-01", maximumDate: "2026-10-02" };
const response = payload => ({ ok: true, json: async () => payload });
const historyResponse = cycles => ({ status: "ready", cycles, total: cycles.length, offset: 0, has_more: false });
function LocationProbe() { const location = useLocation(); return <output data-testid="location">{location.pathname}{location.search}</output>; }
function mount(children, quota = offlineQuota, pathname = "/quota-value") {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity }, mutations: { retry: false } } });
  if (quota !== null) client.setQueryData(["quota"], quota);
  const result = render(<QueryClientProvider client={client}><MemoryRouter initialEntries={[pathname]}><DashboardProvider config={config}>{children}<LocationProbe /></DashboardProvider></MemoryRouter></QueryClientProvider>);
  return { ...result, client };
}
function mockQuotaApis({ history = historyResponse([cycle]), detailCycle = cycle, value = { status: "ready", saved: true, fetched_at: savedAt, price_mode: "snapshot", windows: [cycle] } } = {}) {
  vi.stubGlobal("fetch", vi.fn(async path => {
    if (path.startsWith("/api/quota/value/history/")) return response({ status: "ready", cycle: detailCycle, observations: [detailCycle] });
    if (path.startsWith("/api/quota/value/history?")) return response(history);
    if (path.startsWith("/api/quota/value?")) return response(value);
    throw new Error(`Unexpected API request: ${path}`);
  }));
}
beforeEach(() => {
  document.body.dataset.timezone = "Asia/Taipei";
  vi.stubGlobal("fetch", vi.fn());
  Object.defineProperty(HTMLDialogElement.prototype, "showModal", { configurable: true, value: vi.fn(function () { this.setAttribute("open", ""); }) });
  Object.defineProperty(HTMLDialogElement.prototype, "close", { configurable: true, value: vi.fn(function () { this.removeAttribute("open"); this.dispatchEvent(new Event("close")); }) });
});

describe("quota saved history", () => {
  it("loads dollars without fitting credits and fills the open reading list on demand", async () => {
    let release;
    const pending = new Promise(resolve => { release = resolve; });
    const units = [];
    vi.stubGlobal("fetch", vi.fn(async path => {
      const url = new URL(path, "http://localhost");
      const include = url.searchParams.get("include_credits");
      units.push(include);
      if (include === "true") await pending;
      const row = include === "true"
        ? { ...cycle, credit_estimate: { used: 125, per_percent: 5, full: 500 } } : cycle;
      if (url.pathname.endsWith("/history/1")) return response({ status: "ready", cycle: row, observations: [row] });
      if (url.pathname.endsWith("/history")) return response(historyResponse([row]));
      return response({ status: "ready", fetched_at: savedAt, windows: [row] });
    }));
    mount(<QuotaValuePage />, liveQuota);
    fireEvent.click(await screen.findByText("View readings"));
    fireEvent.click(await screen.findByText("Reading list"));
    const list = document.querySelector(".quota-value-reading-list");
    expect(list.textContent).toContain("$8.00");
    expect(units).toEqual(["false", "false", "false"]);

    fireEvent.click(screen.getByRole("tab", { name: "Credits" }));
    expect(document.querySelector("#quotaValueWindows").getAttribute("aria-busy")).toBe("true");
    expect(screen.getByRole("tabpanel").textContent).not.toContain("$8.00");
    await act(async () => { release(); });
    await waitFor(() => expect(screen.getAllByText("125")).toHaveLength(3));
    expect(list.open).toBe(true);
    expect(list.textContent).toContain("125");

    fireEvent.click(screen.getByRole("tab", { name: "USD" }));
    expect(list.textContent).toContain("$8.00");
    fireEvent.click(screen.getByRole("tab", { name: "Credits" }));
    expect(list.textContent).toContain("125");
    expect(units).toEqual(["false", "false", "false", "true", "true", "true"]);
    fireEvent.click(document.querySelector("#quotaValueHistoryDetail button"));
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "View readings" }));
  });

  it("switches current, historical, and open reading estimates together without reloading them", async () => {
    const row = { ...cycle, credit_estimate: {
      used: 2000.2525, per_percent: 80.0101, full: 8001.01, remaining: 6000.7575,
      from_percent: 5, observed_points: 20, public_credits: 1400.1, unpriced_calls: 1, parity_models: [],
    } };
    const fit = { plan_type: "plus", slot: "primary", window_minutes: 300, reference: "gpt-6.2-sol",
      models: { "gpt-6.2-astra": { weight: 1.25, sample_points: 40 } } };
    mockQuotaApis({ history: historyResponse([row]), detailCycle: row, value: {
      status: "ready", fetched_at: savedAt, windows: [row], credit_fits: [fit],
    } });
    mount(<QuotaValuePage />, liveQuota, "/quota-value?price_mode=snapshot");
    const dollars = screen.getByRole("tab", { name: "USD", selected: true });
    const credits = screen.getByRole("tab", { name: "Credits", selected: false });
    const panel = screen.getByRole("tabpanel", { name: "USD" });
    expect(screen.getByRole("combobox", { name: "USD pricing basis" })).toBeTruthy();
    fireEvent.click(await screen.findByRole("button", { name: "View readings" }));
    fireEvent.click(await screen.findByText("Reading list"));
    const list = document.querySelector(".quota-value-reading-list");
    const sections = ["#quotaValueWindows", "#quotaValueHistoryTable", "#quotaValueObservationTable"]
      .map(selector => within(panel.querySelector(selector)));
    for (const section of sections) {
      for (const value of ["$8.00", "$0.32", "$32.00", "$24.00"]) expect(section.getByText(value)).toBeTruthy();
    }
    expect(panel.textContent).not.toMatch(/credits/i);
    const requestCount = fetch.mock.calls.length;

    fireEvent.click(credits);
    expect(screen.getByRole("tabpanel", { name: "Credits" })).toBe(panel);
    expect(screen.getByRole("tab", { name: "Credits", selected: true })).toBe(credits);
    expect(screen.getByTestId("location").textContent).toContain("price_mode=snapshot&unit=credit");
    expect(screen.queryByRole("combobox", { name: "USD pricing basis" })).toBeNull();
    expect(screen.getByText(/Your receipt shows the amount paid for purchased credits/)).toBeTruthy();
    expect(panel.textContent).not.toContain("$");
    const card = sections[0].getByRole("article", { name: "5-hour quota · Credits" });
    const projections = [["Full window (public rates)", "7,000.5"], ["Full window (weighted)", "8,001.01"]];
    expect([...card.querySelectorAll("dl > div")].slice(-2).map(metric => [
      metric.querySelector("dt").textContent, metric.querySelector("dd").textContent,
    ])).toEqual(projections);
    for (const name of ["Quota value history · Credits", "Reading list · Credits"]) {
      const table = within(panel).getByRole("table", { name });
      const publicColumn = within(table).getByRole("columnheader", { name: projections[0][0] }).cellIndex;
      expect(projections.map((_, i) => [
        table.tHead.rows[0].cells[publicColumn + i].textContent,
        table.tBodies[0].rows[0].cells[publicColumn + i].textContent,
      ])).toEqual(projections);
    }
    for (const section of sections) {
      for (const value of ["2,000.25", "80.01"]) expect(section.getByText(value)).toBeTruthy();
    }
    expect(panel.textContent).not.toContain("Remaining quota estimate");
    fireEvent.click(sections[0].getByText("Equivalent credits and model weights"));
    expect(sections[0].getByText("1.25×")).toBeTruthy();
    expect(list.open).toBe(true);

    fireEvent.keyDown(credits, { key: "ArrowLeft" });
    expect(document.activeElement).toBe(dollars);
    expect(screen.getByRole("tab", { name: "USD", selected: true })).toBe(dollars);
    expect(screen.getByTestId("location").textContent).toBe("/quota-value?price_mode=snapshot");
    expect(sections[2].getByText("$32.00")).toBeTruthy();
    expect(panel.textContent).not.toMatch(/credits/i);
    expect(list.open).toBe(true);
    expect(fetch.mock.calls).toHaveLength(requestCount);
  });

  it("opens a credit link with saved and missing estimates, including a genuine zero", async () => {
    const row = { ...cycle, used_percent: 0, credit_estimate: { used: 0, full: null, observed_points: 0 } };
    const detailCycle = { ...cycle, credit_estimate: { public_credits: 8, observed_points: 0 } };
    mockQuotaApis({ detailCycle, value: { status: "ready", saved: true, fetched_at: savedAt, windows: [row] } });
    mount(<QuotaValuePage />, offlineQuota, "/quota-value?unit=credit");
    const panel = screen.getByRole("tabpanel", { name: "Credits" });
    await within(panel).findByText("0", { selector: "dd" });
    expect(document.querySelector("#quotaValueWindows .quota-value-metrics").textContent).toContain("—");
    const historyRow = (await screen.findByRole("button", { name: "View readings" })).closest("tr");
    expect(within(historyRow).getAllByText("—")).toHaveLength(4);
    fireEvent.click(within(historyRow).getByRole("button", { name: "View readings" }));
    fireEvent.click(await screen.findByText("Reading list"));
    const readings = screen.getByRole("table", { name: "Reading list · Credits" });
    const publicColumn = within(readings).getByRole("columnheader", { name: "Full window (public rates)" }).cellIndex;
    expect(readings.tBodies[0].rows[0].cells[publicColumn].textContent).toBe("—");
    expect(panel.textContent).not.toContain("$");
    expect(screen.getByText(/Last successful read at/).textContent).toContain("latest model weights");
    expect(fetch.mock.calls.map(([path]) => new URLSearchParams(path.split("?")[1]).get("include_credits")))
      .toEqual(["true", "true", "true"]);
    fireEvent.click(screen.getByRole("tab", { name: "USD" }));
    expect(document.querySelector("#quotaValueObservationTable").textContent).toContain("$8.00");
    expect(fetch.mock.calls).toHaveLength(3);
  });
  it.each([
    [true, "Included usage available"],
    [false, "Included usage restricted"],
    [null, "Included usage status unknown"],
  ])("shows the ordinary usage state (%s) on the percentage and progress", (allowed, label) => {
    mount(<QuotaSidebar />, {
      ...liveQuota, ordinary_usage_allowed: allowed,
      windows: [{ ...liveQuota.windows[0], window_minutes: 10080 }],
    });
    expect(screen.getByText("Weekly quota")).toBeTruthy();
    expect(screen.getByText("75%").title).toBe(label);
    const progress = screen.getByRole("progressbar", { name: "Weekly quota remaining 75%" });
    expect(progress.title).toBe(label);
    expect(screen.queryByText(label)).toBeNull();
  });

  it("explains a workspace block even if the server does not include a percentage", () => {
    mount(<QuotaSidebar />, { ...liveQuota, windows: [], rate_limit_reached_types: [
      "workspace_owner_credits_depleted", "workspace_member_credits_depleted",
    ] });
    expect(screen.getAllByText("Workspace credits are depleted.")).toHaveLength(1);
    expect(screen.getByText("Workspace credits are depleted.").closest("[role=status]")).toBeTruthy();
  });

  it("highlights the current weekly cycle and opens its readings alongside past cycles", async () => {
    const currentWeek = { ...currentCycle, id: 3, slot: "secondary", window_minutes: 10080 };
    const historical = { ...cycle, total: { ...cycle.total, api_usd_known: 4 } };
    mockQuotaApis({
      history: historyResponse([currentCycle, currentWeek, historical]),
      detailCycle: currentWeek,
      value: { status: "ready", fetched_at: savedAt, price_mode: "snapshot", windows: [currentCycle, currentWeek] },
    });
    mount(<QuotaValuePage />, liveQuota);
    const historyTable = within(document.querySelector("#quotaValueHistoryTable"));
    const weeklyRow = (await historyTable.findByText("Current cycle")).closest("tr");
    const historyRequest = globalThis.fetch.mock.calls.find(([path]) => path.startsWith("/api/quota/value/history?"))[0];
    const params = new URLSearchParams(historyRequest.split("?")[1]);
    expect(params.get("current_window_minutes")).toBe("10080");
    expect(params.get("price_mode")).toBe("snapshot");
    expect(params.get("offset")).toBe("0");
    expect(params.get("limit")).toBe("20");
    const rows = historyTable.getAllByRole("row");
    expect(rows).toHaveLength(2);
    expect(rows[0]).toBe(weeklyRow);
    expect(weeklyRow.getAttribute("aria-current")).toBe("time");
    expect(weeklyRow.textContent).toContain("Weekly quota");
    expect(rows[1].hasAttribute("aria-current")).toBe(false);
    expect(rows[1].textContent).toContain("$4");
    expect(document.querySelector("#quotaValueTitle").textContent).toBe("Current cycle conversion");
    expect(document.querySelector("#quotaValueWindows").textContent).toContain("$8");
    fireEvent.click(within(weeklyRow).getByRole("button", { name: "View readings" }));
    await waitFor(() => expect(document.querySelector("#quotaValueHistoryDetailStatus")?.textContent).toContain("Current cycle"));
    expect(weeklyRow.getAttribute("aria-current")).toBe("time");
    fireEvent.click(screen.getByText("Reading list"));
    expect(document.querySelector("#quotaValueObservationTable").textContent).toContain("$8");
  });

  it("hides stale live percentages while showing immutable offline amounts and cycle details", async () => {
    mockQuotaApis();
    mount(<><QuotaSidebar /><QuotaValuePage /></>);
    await screen.findByText("View readings");
    expect(document.querySelector("#quotaWindows progress")).toBeNull();
    expect(document.querySelector("#quotaValueTitle").textContent).toBe("Last saved conversion");
    expect(document.querySelector("#quotaValueWindows").textContent).toContain("Saved quota reading");
    expect(document.querySelector("#quotaValueWindows").textContent).toContain("$8");
    expect(document.querySelector("#quotaValueHistoryTable").textContent).toContain("Plus");
    expect(document.querySelector("#quotaValueHistoryTable").textContent).not.toContain("Current cycle");
    expect(document.querySelector(".reset-selection").textContent).toContain("Last successful read");
    fireEvent.click(screen.getByText("View readings"));
    await waitFor(() => expect(document.querySelector("#quotaValueObservationTable").textContent).toContain("$8"));
    expect(screen.getByRole("img", { name: "Quota usage over time" })).toBeTruthy();
    const readingList = document.querySelector(".quota-value-reading-list");
    expect(readingList.open).toBe(false);
    expect(document.querySelector("#quotaValueObservationTable").closest("details")).toBe(readingList);
    fireEvent.click(screen.getByText("Reading list"));
    expect(readingList.open).toBe(true);
    expect(screen.getByRole("columnheader", { name: "Read time" })).toBeTruthy();
    fireEvent.click(document.querySelector("#quotaValueHistoryDetail button"));
    fireEvent.click(screen.getByText("View readings"));
    await screen.findByRole("img", { name: "Quota usage over time" });
    expect(document.querySelector(".quota-value-reading-list").open).toBe(false);
    expect(document.querySelector("#quotaValueHistoryDetailStatus").textContent).toContain("last reading is not final usage at reset");
  });

  it("retains prior records and values after temporary history and conversion failures", async () => {
    mockQuotaApis();
    const { client } = mount(<QuotaValuePage />);
    await screen.findByText("View readings");
    vi.stubGlobal("fetch", vi.fn(async () => { throw new Error("Network unavailable"); }));
    await act(async () => { await client.invalidateQueries({ predicate: query => query.queryKey[0] !== "quota" }); });
    expect(document.querySelector("#quotaValueHistoryTable").textContent).toContain("$8");
    expect(document.querySelector("#quotaValueWindows").textContent).toContain("$8");
    await waitFor(() => expect(document.querySelector("#quotaValueHistoryPanel [role=alert]").textContent).toContain("Network unavailable"));
    expect(document.querySelector("#quotaValueHistoryPanel").getAttribute("aria-busy")).toBe("false");
  });

  it("preserves legacy archive provenance when a live refresh fails", async () => {
    const legacy = { ...offlineQuota, history_label: "旧版本本地账号档案（日志目录归属未确认）", history_directory_verified: false };
    mockQuotaApis();
    mount(<><QuotaSidebar /><QuotaValuePage /></>, legacy);
    await screen.findByText("View readings");
    vi.stubGlobal("fetch", vi.fn(async path => {
      if (path === "/api/quota/refresh") throw new Error("Network unavailable");
      throw new Error(`Unexpected API request: ${path}`);
    }));
    fireEvent.click(screen.getByRole("button", { name: "Refresh quota" }));
    await waitFor(() => expect(document.querySelector("#quotaStatus").textContent).toContain("Network unavailable"));
    expect(document.querySelector(".reset-selection").textContent).toContain("Legacy local account archive (log directory ownership unverified)");
    expect(document.querySelector("#quotaValueHistoryTable").textContent).toContain("$8");
    expect(document.querySelector("#quotaWindows progress")).toBeNull();
  });

  it("does not restore an earlier account's in-flight history after an account switch", async () => {
    let releaseHistory;
    let historyRequests = 0;
    vi.stubGlobal("fetch", vi.fn(async path => {
      if (path.startsWith("/api/quota/value/history?")) {
        historyRequests += 1;
        if (historyRequests === 1) return new Promise(resolve => { releaseHistory = resolve; });
        return response(historyResponse([]));
      }
      if (path.startsWith("/api/quota/value?")) return response({ status: "ready", saved: true, fetched_at: savedAt, windows: [], price_mode: "snapshot" });
      throw new Error(`Unexpected API request: ${path}`);
    }));
    const { client } = mount(<QuotaValuePage />);
    await waitFor(() => expect(releaseHistory).toBeTypeOf("function"));
    act(() => client.setQueryData(["quota"], { ...offlineQuota, reset_history_scope: "account-b", checked_at: "2026-10-01T03:00:00Z", reset_records: [] }));
    await waitFor(() => expect(historyRequests).toBe(2));
    await act(async () => { releaseHistory(response(historyResponse([cycle]))); });
    expect(document.querySelector("#quotaValueHistoryTable").textContent).not.toContain("$8");
    expect(document.querySelector("#quotaValueHistoryTable").textContent).not.toContain("View readings");
  });

  it("clears the selected cycle and amounts immediately when the account scope changes", async () => {
    mockQuotaApis();
    const { client } = mount(<QuotaValuePage />);
    await screen.findByText("View readings");
    fireEvent.click(screen.getByText("View readings"));
    await waitFor(() => expect(document.querySelector("#quotaValueObservationTable").textContent).toContain("$8"));
    vi.stubGlobal("fetch", vi.fn(() => new Promise(() => {})));
    act(() => client.setQueryData(["quota"], { ...offlineQuota, reset_history_scope: "account-c", checked_at: "2026-10-01T04:00:00Z" }));
    await waitFor(() => expect(document.querySelector("#quotaValueHistoryDetail")).toBeNull());
    expect(document.querySelector("#quotaValueHistoryTable").textContent).not.toContain("$8");
    expect(document.querySelector("#quotaValueWindows").textContent).not.toContain("$8");
  });

  it("keeps cycle details open without moving focus when an automatic reading updates", async () => {
    mockQuotaApis();
    const { client } = mount(<QuotaValuePage />);
    fireEvent.click(await screen.findByText("View readings"));
    await waitFor(() => expect(document.querySelector("#quotaValueObservationTable").textContent).toContain("$8"));
    const refresh = document.querySelector("#refreshQuotaValueButton");
    refresh.focus();
    const fetch = globalThis.fetch;
    vi.stubGlobal("fetch", vi.fn(path => path.startsWith("/api/quota/value/history/")
      ? Promise.resolve(response({ status: "ready", cycle, observations: [{ ...cycle, total: { ...cycle.total, api_usd_known: 16 } }] }))
      : fetch(path)));
    act(() => client.setQueryData(["quota"], { ...offlineQuota, checked_at: "2026-10-01T03:00:00Z" }));
    expect(document.querySelector("#quotaValueHistoryDetail")).not.toBeNull();
    await waitFor(() => expect(document.querySelector("#quotaValueObservationTable").textContent).toContain("$16"));
    expect(document.activeElement).toBe(refresh);
  });

  it("keeps reset expiration dates open for the same account and closes them on an account switch", async () => {
    const quota = { ...liveQuota, reset_credits_available: 1, reset_credits: [{ title: "Full reset", expires_at: 1793300934 }] };
    const { client } = mount(<QuotaSidebar />, quota);
    fireEvent.click(screen.getByRole("button", { name: "Available quota reset: 1" }));
    expect(document.querySelector("#quotaResetPopover").open).toBe(true);
    act(() => client.setQueryData(["quota"], { ...quota, checked_at: "2026-10-01T03:00:00Z", reset_credits: [{ title: "Updated reset" }] }));
    await screen.findByText("Updated reset");
    expect(document.querySelector("#quotaResetPopover").open).toBe(true);
    act(() => client.setQueryData(["quota"], { ...quota, reset_history_scope: "account-b" }));
    await waitFor(() => expect(document.querySelector("#quotaResetPopover").open).toBe(false));
  });

  it("shows raw archive failures without hiding usable values", async () => {
    mockQuotaApis({ value: { status: "ready", fetched_at: savedAt, price_mode: "snapshot", windows: [cycle] } });
    mount(<><QuotaSidebar /><QuotaValuePage /></>, { ...liveQuota, archive_status: "error", reset_history_status: "error", value_history_status: "error" });
    await screen.findByText("View readings");
    expect(document.querySelector("#quotaStatus").textContent).toContain("Raw quota readings could not be saved");
    expect(document.querySelector("#quotaStatus").textContent).toContain("Reset records could not be saved");
    expect(document.querySelector("#quotaValueStatus").textContent).toContain("amounts remain available");
    expect(document.querySelector("#quotaValueWindows").textContent).toContain("$8");
  });
});

describe("quota controls", () => {
  it("renders the reset page while the first quota request is pending, then shows saved records", async () => {
    let releaseQuota;
    vi.stubGlobal("fetch", vi.fn(path => {
      if (path === "/api/quota") return new Promise(resolve => { releaseQuota = resolve; });
      throw new Error(`Unexpected API request: ${path}`);
    }));
    mount(<ResetsPage />, null, "/resets");
    expect(document.querySelector("#resetHistoryStatus").textContent).toBe("Reading reset records…");
    expect(screen.getByText("Choose the first time")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reading…" }).disabled).toBe(true);
    await waitFor(() => expect(releaseQuota).toBeTypeOf("function"));
    await act(async () => { releaseQuota(response(offlineQuota)); });
    const savedReset = await screen.findByRole("button", { name: /Select time, 2026-09-30 10:00,/ });
    expect(savedReset.disabled).toBe(false);
    expect(document.querySelector("#resetHistoryStatus").textContent).toContain("Offline history · Last saved account");
    expect(document.querySelector("#resetRecords").getAttribute("aria-busy")).toBe("false");
  });

  it("renders an initially unavailable quota with no account history scope", async () => {
    vi.stubGlobal("fetch", vi.fn(async path => {
      if (path === "/api/quota") return response({ status: "unavailable", message: "请先读取账号额度。", history_mode: "unavailable", reset_history_scope: null, reset_records: [] });
      throw new Error(`Unexpected API request: ${path}`);
    }));
    mount(<ResetsPage />, null, "/resets");
    await waitFor(() => expect(document.querySelector("#resetHistoryStatus").textContent).toBe("Read the account quota first."));
    expect(screen.getByText("Choose the first time")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Cancel selection" }).disabled).toBe(true);
    expect(document.querySelectorAll("#resetRecords .reset-record")).toHaveLength(1);
    expect(document.querySelector("#resetRecords").textContent).toContain("Reporting cutoff");
    expect(document.querySelector("#resetRecords").textContent).toContain("No reset records yet.");
    expect(document.querySelector("#resetRecords").getAttribute("aria-busy")).toBe("false");
  });

  it("plots remaining quota, skips gaps, and selects exact resets for the displayed window", async () => {
    const weekly = { limit_id: "codex", window_minutes: 10080 };
    const start = "2026-09-03T02:00:00Z";
    const first = "2026-09-20T03:00:31Z", last = "2026-09-27T03:00:31Z";
    const quota = { ...liveQuota, reset_records: [
      { ...weekly, reset_at: first }, { ...weekly, reset_at: last }, ...liveQuota.reset_records,
    ] };
    const intervals = Array(64).fill(null);
    intervals[38] = { fetched_at: first, remaining_percent: 100 };
    intervals[63] = { fetched_at: savedAt, remaining_percent: 0 };
    const windows = [cycle, weekly].map(row => ({ ...row, start_at: start, end_at: savedAt, intervals }));
    vi.stubGlobal("fetch", vi.fn(async () => response({ windows, reset_history_scope: quota.reset_history_scope })));
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
    mount(<ResetsPage />, quota, "/resets");
    const plot = await screen.findByRole("img", { name: "Quota usage over time" });
    const chart = within(plot.closest("figure"));
    const summary = chart.getByRole("status");
    expect(summary.textContent).toContain("0%History through");
    fireEvent.keyDown(plot, { key: "ArrowLeft" });
    expect(summary.textContent).toContain("100%History through");
    fireEvent.keyDown(plot, { key: "End" });
    expect(summary.querySelector("time").dateTime).toBe(savedAt);
    expect(chart.getAllByText("Reset")).toHaveLength(2);
    const choice = screen.getByRole("combobox", { name: "Quota window" });
    fireEvent.change(choice, { target: { value: choice.options[0].value } });
    expect(screen.getAllByText("Reset")).toHaveLength(1);
    fireEvent.change(choice, { target: { value: choice.options[1].value } });
    const [a, b] = screen.getAllByText("Reset");
    fireEvent.click(a);
    expect(a.getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(b);
    const params = new URLSearchParams(screen.getByTestId("location").textContent.split("?")[1]);
    expect(params.get("start_at")).toBe(new Date(first).toISOString());
    expect(params.get("end_at")).toBe(new Date(last).toISOString());
  });

  it("browses older quota pages, flags same-cycle increases and exposes crowded resets", async () => {
    const weekly = { limit_id: "codex", window_minutes: 10080 };
    const first = "2026-09-01T00:15:00Z", second = "2026-09-01T01:15:00Z";
    const quota = { ...liveQuota, reset_records: [first, second].map(reset_at => ({ ...weekly, reset_at })) };
    const dates = [savedAt, "2026-09-03T02:00:00+00:00", "2026-08-06T02:00:00+00:00", "2026-07-09T02:00:00+00:00"];
    vi.stubGlobal("fetch", vi.fn(async url => {
      const through = new URL(url, "http://localhost").searchParams.get("through");
      const index = through ? dates.indexOf(through) : 0;
      return response({ reset_history_scope: quota.reset_history_scope, windows: [{
        ...weekly, end_at: dates[index], start_at: dates[index + 1], previous_at: index === 2 ? null : dates[index + 1],
        intervals: [{ fetched_at: dates[index], remaining_percent: 90 }],
        increases: index === 1 ? [{ fetched_at: first, before: 86, after: 90 }] : [],
      }] });
    }));
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
    mount(<ResetsPage />, quota, "/resets");
    const earlier = screen.getByRole("button", { name: "Earlier" });
    const later = screen.getByRole("button", { name: "Later" });
    await screen.findByText("Now");
    expect(later.disabled).toBe(true);
    fireEvent.click(earlier);
    await screen.findByText(/rose from 86% to 90%/);
    expect(screen.queryByText("Now")).toBeNull();
    fireEvent.change(screen.getByRole("combobox", { name: "Reset ×2" }), { target: { value: new Date(first).toISOString() } });
    expect(document.querySelector("#resetSelectionStatus").textContent).toContain("Selected");
    fireEvent.click(earlier);
    await screen.findByText("Jul 9");
    expect(earlier.disabled).toBe(true);
    fireEvent.click(later);
    await screen.findByText(/rose from 86% to 90%/);
    fireEvent.click(screen.getByRole("button", { name: "Back to latest" }));
    await screen.findByText("Now");
  });

  it("uses exact reset instants and configured-zone local fields for the overview range", () => {
    const quota = { ...liveQuota, reset_records: [
      { reset_at: "2026-09-30T02:00:31Z", slot: "primary", limit_id: "codex", window_minutes: 300, method: "regular" },
      { reset_at: "2026-10-01T03:02:22Z", slot: "primary", limit_id: "codex", window_minutes: 300, method: "regular" },
    ] };
    mount(<ResetsPage />, quota, "/resets");
    fireEvent.click(screen.getByRole("button", { name: /Select time, 2026-10-01 11:02,/ }));
    fireEvent.click(screen.getByRole("button", { name: /Select time, 2026-09-30 10:00,/ }));
    const location = screen.getByTestId("location").textContent;
    const params = new URLSearchParams(location.split("?")[1]);
    expect(location).toMatch(/^\/overview\?/);
    expect(params.get("start_at")).toBe("2026-09-30T02:00:31.000Z");
    expect(params.get("end_at")).toBe("2026-10-01T03:02:22.000Z");
    expect(params.get("start")).toBe("2026-09-30");
    expect(params.get("start_time")).toBe("10:00");
    expect(params.get("end_time")).toBe("11:02");
  });

  it("distinguishes unknown, zero, count-only and expiring reset credits on refresh", async () => {
    const { client } = mount(<QuotaSidebar />, liveQuota);
    const update = (count, credits = []) => act(() => client.setQueryData(["quota"], {
      ...liveQuota, reset_credits_available: count, reset_credits: credits,
    }));
    expect(screen.getByText("Available quota resets unknown")).toBeTruthy();
    update(0);
    await screen.findByText("Available quota resets: 0");
    expect(screen.queryByRole("button", { name: "Available quota resets: 0" })).toBeNull();
    update(1);
    fireEvent.click(await screen.findByRole("button", { name: "Available quota reset: 1" }));
    expect(screen.getByText("Expiration dates for 1 reset are unavailable.")).toBeTruthy();
    const now = Date.now() / 1000;
    update(1, [{ title: "Soon", expires_at: now + 3600 }]);
    await screen.findByText("Soon");
    expect(document.querySelector(".quota-reset-trigger.expiring")).toBeTruthy();
    const warning = screen.getByTitle("A quota reset expires within 72 hours");
    expect(warning.textContent).toBe("!");
    expect(document.querySelector("#quotaStatus").textContent).not.toContain("expires within 72 hours");
    update(1, [{ title: "Later", expires_at: now + 73 * 3600 }]);
    await screen.findByText("Later");
    expect(document.querySelector(".quota-reset-trigger.expiring")).toBeNull();
    expect(screen.queryByTitle("A quota reset expires within 72 hours")).toBeNull();
    update(null);
    await screen.findByText("Available quota resets unknown");
    expect(document.querySelector("#quotaResetPopover").open).toBe(false);
  });

  it("preserves external reset titles and exposes known and missing expiration dates", () => {
    mount(<QuotaSidebar />, { ...liveQuota, reset_credits_available: 3, reset_credits_details_available: true, reset_credits: [{ title: "用户的重置", expires_at: null, expiry_known: true }, { title: "External title", expires_at: null, expiry_known: false }] });
    fireEvent.click(screen.getByRole("button", { name: "Available quota resets: 3" }));
    expect(screen.getByRole("dialog").open).toBe(true);
    expect(screen.getByText("用户的重置")).toBeTruthy();
    expect(screen.getByText("No expiration date")).toBeTruthy();
    expect(screen.getByText("Expiration date unavailable")).toBeTruthy();
    expect(screen.getByText("Expiration dates for 1 reset are unavailable.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Close expiration dates" }));
    expect(document.querySelector("#quotaResetPopover").open).toBe(false);
  });

  it("scans before refreshing and converting quota", async () => {
    mockQuotaApis();
    mount(<QuotaValuePage />);
    await screen.findByText("View readings");
    const requests = [];
    vi.stubGlobal("fetch", vi.fn(async path => {
      requests.push(path);
      if (path === "/api/scan") return response({ events_added: 1 });
      if (path === "/api/quota/refresh") return response({ ...liveQuota, checked_at: "2026-10-02T02:00:00Z" });
      if (path.startsWith("/api/quota/value/history?")) return response(historyResponse([cycle]));
      if (path.startsWith("/api/quota/value?")) return response({ status: "ready", fetched_at: savedAt, price_mode: "snapshot", windows: [cycle] });
      throw new Error(`Unexpected API request: ${path}`);
    }));
    fireEvent.click(screen.getByRole("button", { name: "Refresh and convert" }));
    await waitFor(() => expect(requests).toContain("/api/quota/refresh"));
    expect(requests.indexOf("/api/scan")).toBeLessThan(requests.indexOf("/api/quota/refresh"));
    await waitFor(() => expect(document.querySelector("#quotaValueHistoryPanel").getAttribute("aria-busy")).toBe("false"));
  });

  it("validates pricing overrides and preserves optional unknown values", () => {
    const fields = { input: "1.25", cached_input: "0", cache_write: "", output: "4", api_fast_multiplier: "" };
    expect(validatePriceValues("model-a", fields)).toEqual({ input: 1.25, cached_input: 0, cache_write: null, output: 4, api_fast_multiplier: null });
    expect(() => validatePriceValues("model-a", { ...fields, input: "" })).toThrow(/nonnegative number/);
    expect(() => validatePriceValues("model-a", { ...fields, cache_write: "-1" })).toThrow(/empty or a nonnegative number/);
    expect(() => validatePriceValues("model-a", { ...fields, api_fast_multiplier: "Infinity" })).toThrow(/empty or a nonnegative number/);
  });

  it("shows the two usage multiplier types and a scheduled Ultrafast Credits rate", async () => {
    vi.spyOn(Date, "now").mockReturnValue(Date.parse("2026-11-21T00:00:00Z"));
    vi.stubGlobal("fetch", vi.fn(async () => response({
      models: [],
      speed_multipliers: {
        source_url: "https://learn.chatgpt.com/docs/pricing#speed-multipliers",
        models: {
          "gpt-6.1-terra": {
            display_name: "GPT-6.1 Terra",
            fast: { included_usage: 2.5, credits: 2 },
          },
          "gpt-6.2-sol": {
            display_name: "GPT-6.2 Sol",
            fast: { included_usage: 2, credits: 2 },
            ultrafast: {
              included_usage: 6, credits: 3,
              credits_change: { multiplier: 6, effective_at: "2027-03-01T08:00:00Z" },
            },
          },
        },
      },
    })));
    mount(<PricingPage />, liveQuota, "/pricing");
    fireEvent.click(screen.getByRole("tab", { name: "Usage multipliers" }));
    const table = within(await screen.findByRole("table", { name: "Usage multipliers" }));
    expect(table.getByRole("columnheader", { name: "Fast · Included usage" })).toBeTruthy();
    expect(table.getByRole("columnheader", { name: "Ultrafast · Credits" })).toBeTruthy();
    const terra = within(table.getByRole("row", { name: /GPT-6.1 Terra/ }));
    expect(terra.getAllByRole("cell").map(cell => cell.textContent)).toEqual(["2.5×", "2×", "Unavailable"]);
    const sol = within(table.getByRole("row", { name: /GPT-6.2 Sol/ }));
    expect(sol.getAllByRole("cell")[3].textContent).toMatch(/^3×6× from /);
  });

  it("writes pricing overrides with PUT and restores them with DELETE", async () => {
    const item = { model: "model-a", display_name: "用户模型名", official: true, override: { input: 1 }, effective: { input: 1, cached_input: 0.5, cache_write: null, output: 4, api_fast_multiplier: 2 } };
    const writes = [];
    vi.stubGlobal("fetch", vi.fn(async (path, options) => {
      if (path === "/api/pricing") return response({ models: [item], source: "bundled" });
      writes.push({ path, method: options.method, body: options.body && JSON.parse(options.body) });
      return response({ updated: true });
    }));
    mount(<PricingPage />, liveQuota, "/pricing");
    await screen.findByText("用户模型名");
    const input = screen.getByLabelText("model-a Input");
    fireEvent.change(input, { target: { value: "3.25" } });
    const priceTab = screen.getByRole("tab", { name: "Model prices" });
    const multiplierTab = screen.getByRole("tab", { name: "Usage multipliers" });
    fireEvent.keyDown(priceTab, { key: "ArrowRight" });
    expect(multiplierTab.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(multiplierTab);
    fireEvent.keyDown(multiplierTab, { key: "Home" });
    expect(document.activeElement).toBe(priceTab);
    expect(input.value).toBe("3.25");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(writes[0]?.method).toBe("PUT"));
    expect(writes[0].body.input).toBe(3.25);
    expect(writes[0].body.cache_write).toBeNull();
    await waitFor(() => expect(screen.getByRole("button", { name: "Restore" }).disabled).toBe(false));
    fireEvent.click(screen.getByRole("button", { name: "Restore" }));
    await waitFor(() => expect(writes[1]?.method).toBe("DELETE"));
    expect(writes[1].path).toBe("/api/pricing/models/model-a/override");
  });
});
