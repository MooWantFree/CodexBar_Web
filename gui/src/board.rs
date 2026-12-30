use crate::{
    desktop::{Command, Desktop},
    grid::Tables,
    locale::Labels,
    model::*,
};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use codex_report::{quota::QuotaRequest, report::Report};
use gpui_kit::{
    component::{
        Theme, ThemeMode,
        input::{InputEvent, InputState},
    },
    *,
};
use serde_json::Value;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

pub enum Feedback {
    Copied(&'static str),
    Saved(String),
    Error {
        source: Option<Slot>,
        message: String,
    },
}

pub struct Board {
    pub host: Desktop,
    pub quick: bool,
    pub quick_focus: Option<FocusHandle>,
    pub prefs: Preferences,
    pub labels: Labels,
    pub tz: Tz,
    pub results: Results,
    pub tables: Tables,
    pub feedback: Option<Feedback>,
    clear_feedback: Option<Task<()>>,
    pub dismissed_scan: Option<Value>,
    pub dates: crate::dates::DateEditor,
    pub custom: bool,
    pub search: Entity<InputState>,
    pub search_text: String,
    pub expanded: HashSet<String>,
    pub session: Option<(String, bool)>,
    pub project: Option<String>,
    pub detail_only: bool,
    pub request_page: usize,
    pub request_sort: (String, bool),
    pub selected_reset: Option<DateTime<Utc>>,
    pub timeline: crate::plot::Timeline,
    pub history_page: usize,
    pub cycle: Option<i64>,
    pub show_weights: bool,
    pub show_cards: bool,
    pub hover: Option<usize>,
    pub plot_focus: FocusHandle,
    pub home: Entity<InputState>,
    pub proxy: Entity<InputState>,
    pub price_fields: [Entity<InputState>; 5],
    pub editing: Option<String>,
    pub settings_tab: usize,
    pub columns: Option<String>,
    pub split_drag: bool,
    configured: bool,
    last_price: String,
    revision_watch: Option<Task<()>>,
    save_bounds: Option<Task<()>>,
}
pub fn entry(value: String, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).default_value(value))
}
pub fn assign(field: &Entity<InputState>, value: String, w: &mut Window, cx: &mut App) {
    field.update(cx, |state, cx| state.set_value(value, w, cx));
}
impl Board {
    pub fn new(host: Desktop, quick: bool, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut prefs = host.prefs.borrow().clone();
        let tz: Tz = host.service.config.timezone.parse().unwrap();
        let today =
            codex_report::range::reporting_date(Utc::now().with_timezone(&tz), prefs.cutoff());
        if quick {
            prefs.range = Period::default();
            prefs.page = Page::Overview;
        }
        if let Some(days) = prefs.range.days {
            prefs.range.shortcut(days, today, None);
            // Keep a previously selected 90-day span as a custom range.
            if days == 90 {
                prefs.range.days = None;
                prefs.range.whole_days = true;
            }
        } else if !prefs.range.this_cycle && prefs.range.validate(tz, prefs.cutoff()).is_err() {
            prefs.range.shortcut(1, today, None)
        }
        let labels = Labels::new(&prefs.lang);
        labels.activate();
        let dates = crate::dates::DateEditor::new(prefs.cutoff(), tz, w, cx);
        let search = entry(String::new(), w, cx);
        cx.subscribe_in(&search, w, |view, s, e: &InputEvent, _, cx| {
            if matches!(e, InputEvent::Change) {
                view.search_text = s.read(cx).value().trim().to_lowercase();
                view.tables.clear("sessions");
                cx.notify();
            }
        })
        .detach();
        let home = entry(host.service.home().to_string_lossy().into_owned(), w, cx);
        let mut view = Self {
            quick,
            quick_focus: quick.then(|| {
                let focus = cx.focus_handle();
                w.focus(&focus, cx);
                focus
            }),
            host,
            prefs,
            labels,
            tz,
            dates,
            search,
            home,
            proxy: entry(String::new(), w, cx),
            price_fields: std::array::from_fn(|_| entry(String::new(), w, cx)),
            results: Results::default(),
            tables: Tables::default(),
            custom: false,
            feedback: None,
            clear_feedback: None,
            dismissed_scan: None,
            search_text: String::new(),
            expanded: HashSet::new(),
            session: None,
            project: None,
            detail_only: false,
            request_page: 0,
            request_sort: ("api_usd_known".into(), true),
            selected_reset: None,
            timeline: Default::default(),
            history_page: 0,
            cycle: None,
            show_weights: false,
            show_cards: false,
            hover: None,
            plot_focus: cx.focus_handle(),
            editing: None,
            settings_tab: 0,
            columns: None,
            split_drag: false,
            configured: false,
            last_price: String::new(),
            revision_watch: None,
            save_bounds: None,
        };
        view.theme(w, cx);
        cx.observe_window_appearance(w, |v, w, cx| {
            if v.prefs.theme.is_empty() {
                v.theme(w, cx)
            }
        })
        .detach();
        if !quick {
            cx.observe(&view.host.updates, |_, _, cx| cx.notify())
                .detach();
            cx.observe_window_activation(w, |v, w, cx| {
                if !w.is_window_active() && v.timeline.finish() {
                    cx.notify();
                }
            })
            .detach();
            cx.observe_window_bounds(w, |v, w, cx| {
                if let WindowBounds::Windowed(b) = w.window_bounds() {
                    let [x, y, width, height] =
                        [b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from);
                    let bounds = Some([x, y, width, height]);
                    if width >= 960. && height >= 620. && v.prefs.bounds != bounds {
                        v.prefs.bounds = bounds;
                        v.host.prefs.borrow_mut().bounds = bounds;
                        // A drag can deliver a bounds event on every frame.
                        v.save_bounds = Some(cx.spawn(async move |weak, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(250))
                                .await;
                            let _ = weak.update(cx, |v, _| v.save());
                        }));
                    }
                }
            })
            .detach();
        }
        view.start(Slot::Config, Job::Config, w, cx);
        view.account(false, w, cx);
        if view.prefs.range.days != Some(0) || !view.prefs.page.usage() {
            view.load(w, cx);
        }
        let mut changes = view.host.service.revision.subscribe();
        view.sync_scan(cx);
        view.revision_watch = Some(cx.spawn_in(w, async move |weak, cx| {
            while changes.changed().await.is_ok() {
                if weak
                    .update_in(cx, |v, w, cx| {
                        v.sync_scan(cx);
                        if !v.results.pending(Slot::Scan) {
                            v.on_scan(w, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.spawn_in(w, async move |weak, cx| {
            let mut last = Instant::now();
            loop {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                if weak
                    .update_in(cx, |v, w, cx| {
                        v.sync_scan(cx);
                        let revision =
                            txt(&v.host.service.status.read().unwrap()["pricing_revision"])
                                .to_owned();
                        if revision != v.last_price {
                            v.last_price = revision;
                            v.load(w, cx);
                        }
                        if let Some(days) = v.prefs.range.days
                            && !v.prefs.range.end.starts_with(&v.today().to_string())
                        {
                            v.shortcut(days, w, cx);
                        }
                        if last.elapsed() >= Duration::from_secs(60) {
                            last = Instant::now();
                            v.account(false, w, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        view
    }
    // Sample on service events and the periodic check, never on hover redraws.
    fn sync_scan(&mut self, cx: &mut Context<Self>) {
        let state = self.host.service.status.read().unwrap();
        if self.results.update_scan(&state["scan"], Utc::now()) {
            cx.notify();
        }
    }
    pub fn feedback(&mut self, message: Feedback, cx: &mut Context<Self>) {
        self.clear_feedback = if matches!(message, Feedback::Error { .. }) {
            None
        } else {
            let delay = if matches!(message, Feedback::Copied(_)) {
                1800
            } else {
                4000
            };
            Some(cx.spawn(async move |weak, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(delay))
                    .await;
                let _ = weak.update(cx, |v, cx| {
                    v.feedback = None;
                    cx.notify();
                });
            }))
        };
        self.feedback = Some(message);
        cx.notify();
    }

    pub fn error(&mut self, source: Option<Slot>, message: String, cx: &mut Context<Self>) {
        self.feedback(Feedback::Error { source, message }, cx)
    }

    pub fn save(&self) {
        if self.quick {
            return;
        }
        *self.host.prefs.borrow_mut() = self.prefs.clone();
        let data = &self.host.service.config.data;
        if let Ok(bytes) = serde_json::to_vec_pretty(&self.prefs) {
            let tmp = data.join("desktop.json.tmp");
            if let Err(e) = std::fs::write(&tmp, bytes)
                .and_then(|_| std::fs::rename(tmp, data.join("desktop.json")))
            {
                eprintln!("desktop.json: {e}");
            }
        }
    }
    pub fn t(&self, k: &str) -> String {
        self.labels.get(k)
    }
    pub fn get(&self, s: Slot) -> &Value {
        self.results.get(s)
    }
    pub fn today(&self) -> NaiveDate {
        codex_report::range::reporting_date(Utc::now().with_timezone(&self.tz), self.prefs.cutoff())
    }
    pub fn date(&self, v: &Value) -> String {
        stamp(v)
            .map(|d| {
                d.with_timezone(&self.tz)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or("—".into())
    }
    pub fn theme(&self, w: &mut Window, cx: &mut App) {
        match self.prefs.theme.as_str() {
            "dark" => Theme::change(ThemeMode::Dark, Some(w), cx),
            "light" => Theme::change(ThemeMode::Light, Some(w), cx),
            _ => Theme::sync_system_appearance(Some(w), cx),
        }
        crate::view::apply_report_theme(cx);
    }
    pub fn sync_external(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let prefs = self.host.prefs.borrow().clone();
        self.labels = Labels::new(&prefs.lang);
        self.prefs.theme = prefs.theme;
        if self.prefs.day_start != prefs.day_start {
            self.prefs.day_start = prefs.day_start;
            self.prefs.range.shortcut(1, self.today(), None);
            self.results.invalidate(Slot::Summary);
        }
        if self.get(Slot::Config)["codexHome"].as_str() != self.host.service.home().to_str() {
            self.results.invalidate(Slot::Account);
            self.clear_account();
            self.start(Slot::Config, Job::Config, w, cx);
        }
        self.theme(w, cx);
        self.account(false, w, cx);
        self.load(w, cx);
    }
    fn minimum_day(&self) -> Option<NaiveDate> {
        stamp(&self.get(Slot::Config)["firstUsage"]).map(|first| {
            codex_report::range::reporting_date(first.with_timezone(&self.tz), self.prefs.cutoff())
        })
    }
    pub fn shortcut(&mut self, days: u64, w: &mut Window, cx: &mut Context<Self>) {
        let min = self.minimum_day();
        self.prefs.range.shortcut(days, self.today(), min);
        self.change_range(w, cx)
    }
    pub fn select_cycle(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let now = Utc::now();
        if let Some(start) = cycle_start(self.get(Slot::Account), now) {
            self.prefs.range.cycle_to_now(start, now, self.tz);
            self.change_range(w, cx);
        } else {
            self.error(Some(Slot::Account), self.t("cycleUnavailable"), cx);
        }
    }
    fn invalidate_usage(&mut self) {
        self.request_page = 0;
        for id in [
            Slot::Projects,
            Slot::Sessions,
            Slot::Session,
            Slot::Summary,
            Slot::Project,
        ] {
            self.results.invalidate(id);
        }
    }
    pub fn change_range(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_usage();
        self.history_page = 0;
        self.cycle = None;
        self.custom = false;
        self.feedback = None;
        for id in [Slot::Value, Slot::History, Slot::Readings] {
            self.results.invalidate(id);
        }
        self.tables.reset();
        self.save();
        self.load(w, cx)
    }
    pub fn go(&mut self, page: Page, w: &mut Window, cx: &mut Context<Self>) {
        if page == Page::Settings && self.host.updates.read(cx).available() {
            self.settings_tab = crate::update::UPDATES_TAB;
        }
        self.timeline.finish();
        self.hover = None;
        self.prefs.page = page;
        self.feedback = None;
        self.detail_only = false;
        self.columns = None;
        self.save();
        self.load(w, cx);
        cx.notify();
    }
    pub fn on_scan(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.start(Slot::Config, Job::Config, w, cx);
        if self.prefs.range.days != Some(0) || !self.prefs.page.usage() {
            self.load(w, cx)
        }
    }
    pub fn account(&mut self, force: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.results.pending(Slot::Account) && !self.results.pending(Slot::Home) {
            self.start(
                Slot::Account,
                Job::Quota(QuotaRequest::Account { refresh: force }, Params::new()),
                w,
                cx,
            );
        }
    }
    pub fn load(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // Resolve the moving end once per report so details and exports use
        // the same cutoff. Never query a saved cycle before checking the account.
        if self.prefs.page.usage() && self.prefs.range.this_cycle {
            let now = Utc::now();
            let Some(start) = cycle_start(self.get(Slot::Account), now) else {
                return;
            };
            self.prefs.range.cycle_to_now(start, now, self.tz);
        }
        let q = self.prefs.report_params();
        match self.prefs.page {
            Page::Overview | Page::Ledger => {
                self.start(Slot::Summary, Job::Report(Report::Summary, q), w, cx)
            }
            Page::Projects => self.start(Slot::Projects, Job::Report(Report::Projects, q), w, cx),
            Page::Sessions => self.start(Slot::Sessions, Job::Report(Report::Sessions, q), w, cx),
            Page::Settings => self.start(Slot::Prices, Job::Report(Report::Prices, q), w, cx),
            Page::Resets | Page::Value => self.load_quota(w, cx),
        }
    }
    pub fn load_quota(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.get(Slot::Account).is_null() {
            return;
        }
        let mut q = Params::new();
        if self.prefs.page == Page::Resets {
            self.load_timeline(w, cx);
        } else if self.prefs.page == Page::Value {
            q.insert("price_mode".into(), self.prefs.range.price().into());
            q.insert("include_credits".into(), self.prefs.credit.to_string());
            self.start(
                Slot::Value,
                Job::Quota(QuotaRequest::Value, q.clone()),
                w,
                cx,
            );
            if let Some(id) = self.cycle {
                self.start(
                    Slot::Readings,
                    Job::Quota(QuotaRequest::Readings(id), q.clone()),
                    w,
                    cx,
                );
            }
            q.insert("offset".into(), (self.history_page * 20).to_string());
            q.insert("limit".into(), "20".into());
            q.insert("current_window_minutes".into(), "10080".into());
            self.start(Slot::History, Job::Quota(QuotaRequest::History, q), w, cx);
        }
    }
    fn load_timeline(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let account = self.get(Slot::Account);
        let Some(scope) = account["reset_history_scope"].as_str().map(str::to_owned) else {
            return;
        };
        let after = self.timeline.latest();
        let last = stamp(&account["fetched_at"]).or_else(|| stamp(&account["history_fetched_at"]));
        if let (Some(after), Some(last)) = (after, last)
            && after >= last.timestamp_micros() as f64 / 1_000_000.
        {
            return;
        }
        let ticket = self.results.start(Slot::Usage);
        let service = self.host.service.clone();
        let work = self.host.runtime.spawn_blocking(move || {
            codex_report::quota::usage_timeline(
                &service.quota,
                &service.connection()?,
                &scope,
                after,
            )
        });
        cx.spawn_in(w, async move |weak, cx| {
            let result = work.await.map_err(anyhow::Error::from).and_then(|res| res);
            let _ = weak.update(cx, |view, cx| {
                if !view.results.accept(Slot::Usage, ticket) {
                    return;
                }
                match result {
                    Ok(updates) => view.timeline.append(updates),
                    Err(e) => {
                        view.error(Some(Slot::Usage), view.labels.backend(&e.to_string()), cx)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_detail(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let mut q = self.prefs.report_params();
        match self.prefs.page {
            Page::Projects => {
                if let Some(k) = &self.project {
                    q.insert("project".into(), k.clone());
                    self.start(Slot::Project, Job::Report(Report::Project, q), w, cx);
                }
            }
            Page::Sessions => {
                if let Some((k, own)) = &self.session {
                    q.insert("session".into(), k.clone());
                    q.insert("scope".into(), if *own { "self" } else { "tree" }.into());
                    q.insert("limit".into(), "50".into());
                    q.insert("offset".into(), (self.request_page * 50).to_string());
                    q.insert("sort_by".into(), self.request_sort.0.clone());
                    q.insert(
                        "sort_direction".into(),
                        if self.request_sort.1 {
                            "descending"
                        } else {
                            "ascending"
                        }
                        .into(),
                    );
                    self.start(Slot::Session, Job::Report(Report::Session, q), w, cx);
                }
            }
            _ => {}
        }
    }
    pub fn start(&mut self, slot: Slot, job: Job, w: &mut Window, cx: &mut Context<Self>) {
        // An already visible report stays usable while a new snapshot is
        // being read. Only first loads and explicit operations need a busy UI.
        let silent = !self.get(slot).is_null()
            && match slot {
                Slot::Config => self.prefs.page != Page::Settings,
                Slot::Projects | Slot::Project | Slot::Sessions | Slot::Summary => true,
                Slot::Session => !self.changing_request_page(),
                _ => false,
            };
        if slot == Slot::Scan {
            self.dismissed_scan = None;
        }
        let ticket = self.results.start(slot);
        let service = self.host.service.clone();
        let when = Instant::now();
        let work = self
            .host
            .runtime
            .spawn_blocking(move || job.run(service, when));
        cx.spawn_in(w, async move |weak, cx| {
            let result = work.await.map_err(anyhow::Error::from).and_then(|res| res);
            let _ = weak.update_in(cx, |view, w, cx| {
                if !view.results.accept(slot, ticket) {
                    return;
                }
                if slot == Slot::Scan {
                    view.sync_scan(cx);
                }
                match result {
                    Ok(value) => {
                        // Even if totals match, a call may have moved to a
                        // different day. Still check the selected detail.
                        let changed = !silent || view.get(slot) != &value;
                        view.arrived(slot, value, w, cx);
                        if !changed {
                            return;
                        }
                    }
                    Err(e) => view.error(Some(slot), view.labels.backend(&e.to_string()), cx),
                }
                cx.notify();
            });
        })
        .detach();
        if !silent {
            cx.notify();
        }
    }
    pub(crate) fn changing_request_page(&self) -> bool {
        self.get(Slot::Session)["offset"].as_u64() != Some((self.request_page * 50) as u64)
    }
    fn arrived(&mut self, slot: Slot, data: Value, w: &mut Window, cx: &mut Context<Self>) {
        match slot {
            Slot::Config => {
                if !self.configured {
                    assign(&self.proxy, txt(&data["proxy_url"]).to_owned(), w, cx);
                    self.configured = true;
                }
                self.results.store(slot, data);
                if self.prefs.range.days == Some(0) {
                    let min = self.minimum_day();
                    let mut range = self.prefs.range.clone();
                    range.shortcut(0, self.today(), min);
                    if range != self.prefs.range {
                        self.prefs.range = range;
                        self.change_range(w, cx);
                    } else if self.prefs.page.usage() {
                        self.load(w, cx);
                    }
                }
                return;
            }
            Slot::Home => {
                self.feedback(Feedback::Saved(self.t("logDirectorySaved")), cx);
                assign(
                    &self.home,
                    self.host.service.home().to_string_lossy().into(),
                    w,
                    cx,
                );
                self.clear_account();
                self.results.invalidate(Slot::Account);
                self.account(false, w, cx);
                self.start(Slot::Scan, Job::Scan { quota: false }, w, cx);
                self.host.send(Command::LocalChange);
                return;
            }
            Slot::Proxy => {
                self.feedback(Feedback::Saved(self.t("proxySaved")), cx);
                assign(&self.proxy, txt(&data["proxy_url"]).to_string(), w, cx);
                return;
            }
            Slot::Override | Slot::Refresh => {
                self.feedback(Feedback::Saved(self.t("saved")), cx);
                if slot == Slot::Override {
                    self.editing = None;
                }
                if let Some(failures) = data["failed_models"].as_object().filter(|v| !v.is_empty())
                {
                    let message = failures
                        .iter()
                        .map(|(k, v)| format!("{k} · {}", txt(v)))
                        .collect::<Vec<_>>()
                        .join("   ");
                    self.error(Some(slot), message, cx);
                }
                self.host.send(Command::LocalChange);
                self.load(w, cx);
                return;
            }
            Slot::Export => {
                self.feedback(
                    Feedback::Saved(format!("{} · {}", self.t("saved"), txt(&data))),
                    cx,
                );
                return;
            }
            Slot::Scan => {
                if !data.is_null() {
                    self.replace_account(data);
                }
                self.on_scan(w, cx);
                return;
            }
            Slot::Account => {
                let cycle_changed = self.replace_account(data);
                if cycle_changed && self.prefs.page.usage() {
                    self.load(w, cx);
                } else {
                    self.load_quota(w, cx);
                }
                return;
            }
            Slot::Projects => {
                let list = rows(&data, "projects");
                if !list
                    .iter()
                    .any(|p| self.project.as_deref() == p["key"].as_str())
                {
                    let top =
                        list.iter()
                            .filter(|r| !missing(r, "api_usd_known"))
                            .max_by(|a, b| {
                                num(&a["api_usd_known"]).total_cmp(&num(&b["api_usd_known"]))
                            });
                    self.project = top
                        .or_else(|| list.first())
                        .map(|v| txt(&v["key"]).to_string());
                    self.results.invalidate(Slot::Project);
                }
                if self.prefs.page == Page::Projects {
                    self.load_detail(w, cx);
                }
            }
            Slot::Sessions => {
                let groups = rows(&data, "sessions");
                let valid = self.session.as_ref().is_some_and(|(k, own)| {
                    groups.iter().any(|g| {
                        if *own {
                            rows(g, "members").iter().any(|m| m["key"] == *k)
                        } else {
                            g["key"] == *k
                        }
                    })
                });
                if !valid {
                    self.session = groups.first().map(|v| (txt(&v["key"]).into(), false));
                    self.request_page = 0;
                    self.results.invalidate(Slot::Session);
                }
                if self.prefs.page == Page::Sessions {
                    self.load_detail(w, cx);
                }
            }
            Slot::Session
            | Slot::Project
            | Slot::History
            | Slot::Readings
            | Slot::Value
            | Slot::Usage
            | Slot::Summary
            | Slot::Prices => {}
        }
        self.tables
            .report_changed(slot, self.get(slot), &data, self.prefs.range.grain());
        self.results.store(slot, data);
    }
    fn replace_account(&mut self, data: Value) -> bool {
        // A reset or account switch can happen while settings or quota is open.
        // Discard the prior period's reports and pending detail requests then too.
        let cycle_changed = self.prefs.range.this_cycle
            && self.get(Slot::Account)["weekly_cycle"] != data["weekly_cycle"];
        if cycle_changed {
            self.invalidate_usage();
        }
        if self.get(Slot::Account)["reset_history_scope"] != data["reset_history_scope"] {
            self.clear_account();
        }
        if self.get(Slot::Account)["reset_records"] != data["reset_records"]
            || self.timeline.reset_times.is_empty()
        {
            self.timeline.index_resets(rows(&data, "reset_records"));
        }
        self.tables.report_changed(
            Slot::Account,
            self.get(Slot::Account),
            &data,
            self.prefs.range.grain(),
        );
        self.results.invalidate(Slot::Account);
        self.results.store(Slot::Account, data);
        cycle_changed
    }
    fn clear_account(&mut self) {
        for id in [Slot::Usage, Slot::History, Slot::Readings, Slot::Value] {
            self.results.invalidate(id);
        }
        self.selected_reset = None;
        self.timeline = Default::default();
        self.hover = None;
        self.cycle = None;
        self.history_page = 0;
        self.show_cards = false;
        self.tables.clear("history");
        self.tables.clear("readings");
    }
}
