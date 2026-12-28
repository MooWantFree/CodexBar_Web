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
        date_picker::DatePickerState,
        input::{InputEvent, InputState},
        time_field::TimePrecision,
    },
    *,
};
use serde_json::Value;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

pub struct Board {
    pub host: Desktop,
    pub quick: bool,
    pub quick_focus: Option<FocusHandle>,
    pub prefs: Preferences,
    pub labels: Labels,
    pub tz: Tz,
    pub results: Results,
    pub tables: Tables,
    pub notice: String,
    pub error: String,
    pub dates: [Entity<DatePickerState>; 2],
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
    pub through: Vec<String>,
    pub series: usize,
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
        let today = Utc::now().with_timezone(&tz).date_naive();
        if quick {
            prefs.range = Period::default();
            prefs.page = Page::Overview;
        }
        if let Some(days) = prefs.range.days {
            prefs.range.shortcut(days, today, None)
        } else if prefs.range.validate(tz).is_err() {
            prefs.range.shortcut(1, today, None)
        }
        let labels = Labels::new(&prefs.lang);
        labels.activate();
        let dates = std::array::from_fn(|_| {
            cx.new(|cx| {
                DatePickerState::new(w, cx)
                    .time_precision(TimePrecision::Minute)
                    .date_format("%Y-%m-%d %H:%M")
            })
        });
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
            notice: String::new(),
            error: String::new(),
            search_text: String::new(),
            expanded: HashSet::new(),
            session: None,
            project: None,
            detail_only: false,
            request_page: 0,
            request_sort: ("api_usd_known".into(), true),
            selected_reset: None,
            through: vec![],
            series: usize::MAX,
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
        view.setup_dates(w, cx);
        view.start(Slot::Config, Job::Config, w, cx);
        view.account(false, w, cx);
        if view.prefs.range.days != Some(0) || !view.prefs.page.usage() {
            view.load(w, cx);
        }
        let mut changes = view.host.service.revision.subscribe();
        view.revision_watch = Some(cx.spawn_in(w, async move |weak, cx| {
            while changes.changed().await.is_ok() {
                if weak
                    .update_in(cx, |v, w, cx| {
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
            let mut last_scan = Value::Null;
            loop {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                if weak
                    .update_in(cx, |v, w, cx| {
                        let state = v.host.service.status.read().unwrap().clone();
                        if last_scan != state["scan"] {
                            last_scan = state["scan"].clone();
                            cx.notify();
                        }
                        let revision = txt(&state["pricing_revision"]);
                        let change = revision != v.last_price;
                        v.last_price = revision.to_owned();
                        if change {
                            v.load(w, cx);
                        }
                        if last.elapsed() >= Duration::from_secs(60) {
                            last = Instant::now();
                            if v.prefs.range.days.is_some()
                                && !v.prefs.range.end.starts_with(&v.today().to_string())
                            {
                                v.shortcut(v.prefs.range.days.unwrap(), w, cx);
                            }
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
        Utc::now().with_timezone(&self.tz).date_naive()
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
        crate::grid::apply_table_theme(cx);
    }
    pub fn sync_external(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let prefs = self.host.prefs.borrow().clone();
        self.labels = Labels::new(&prefs.lang);
        self.prefs.theme = prefs.theme;
        if self.get(Slot::Config)["codexHome"].as_str() != self.host.service.home().to_str() {
            self.results.invalidate(Slot::Account);
            self.clear_account();
            self.start(Slot::Config, Job::Config, w, cx);
        }
        self.theme(w, cx);
        self.account(false, w, cx);
        self.load(w, cx);
    }
    pub fn setup_dates(&self, w: &mut Window, cx: &mut App) {
        for (s, field) in [&self.prefs.range.start, &self.prefs.range.end]
            .into_iter()
            .zip(&self.dates)
        {
            if let Ok(date) = jiff::civil::DateTime::strptime("%F %H:%M", s) {
                field.update(cx, |input, cx| input.set_date_time(date, w, cx));
            }
        }
    }
    pub fn apply(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let [Some(start), Some(end)] = self.dates.each_ref().map(|x| {
            x.read(cx)
                .date_time()
                .start()
                .map(|d| d.strftime("%F %H:%M").to_string())
        }) else {
            self.error = self.t("invalidRange");
            return;
        };
        let period = Period {
            days: None,
            start,
            end,
            exact: None,
            ..self.prefs.range.clone()
        };
        if let Err(e) = period.validate(self.tz) {
            self.error = self.labels.backend(&e.to_string());
            return;
        }
        self.prefs.range = period;
        self.change_range(w, cx);
    }
    pub fn shortcut(&mut self, days: u64, w: &mut Window, cx: &mut Context<Self>) {
        let min = txt(&self.get(Slot::Config)["minimumDate"]).parse().ok();
        self.prefs.range.shortcut(days, self.today(), min);
        self.change_range(w, cx)
    }
    pub fn change_range(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.request_page = 0;
        self.history_page = 0;
        self.cycle = None;
        self.custom = false;
        self.error.clear();
        self.setup_dates(w, cx);
        for id in [
            Slot::Projects,
            Slot::Sessions,
            Slot::Session,
            Slot::Summary,
            Slot::Project,
            Slot::Value,
            Slot::History,
            Slot::Readings,
        ] {
            self.results.invalidate(id);
        }
        self.tables.reset();
        self.save();
        self.load(w, cx)
    }
    pub fn go(&mut self, page: Page, w: &mut Window, cx: &mut Context<Self>) {
        self.prefs.page = page;
        self.error.clear();
        self.notice.clear();
        self.detail_only = false;
        self.columns = None;
        self.save();
        self.load(w, cx);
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
        let q = self.prefs.range.params();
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
            if let Some(t) = self.through.last() {
                q.insert("through".into(), t.clone());
            }
            self.start(Slot::Usage, Job::Quota(QuotaRequest::Usage, q), w, cx);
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
    pub fn load_detail(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let mut q = self.prefs.range.params();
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
                match result {
                    Ok(value) => view.arrived(slot, value, w, cx),
                    Err(e) => view.error = view.labels.backend(&e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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
                    let min = txt(&self.get(slot)["minimumDate"]).parse().ok();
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
                self.notice = self.t("logDirectorySaved");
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
                self.notice = self.t("proxySaved");
                assign(&self.proxy, txt(&data["proxy_url"]).to_string(), w, cx);
                return;
            }
            Slot::Override | Slot::Refresh => {
                self.notice = self.t("saved");
                if slot == Slot::Override {
                    self.editing = None;
                }
                if let Some(failures) = data["failed_models"].as_object().filter(|v| !v.is_empty())
                {
                    self.error = failures
                        .iter()
                        .map(|(k, v)| format!("{k} · {}", txt(v)))
                        .collect::<Vec<_>>()
                        .join("   ");
                }
                self.host.send(Command::LocalChange);
                self.load(w, cx);
                return;
            }
            Slot::Export => {
                self.notice = format!("{} · {}", self.t("saved"), txt(&data));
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
                self.replace_account(data);
                self.load_quota(w, cx);
                return;
            }
            Slot::Summary => {
                for key in ["models", "ledger"] {
                    self.tables.clear(key);
                }
            }
            Slot::Prices => {
                self.tables.clear("prices");
                self.tables.clear("rates");
            }
            Slot::Projects => {
                self.tables.clear("projects");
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
                self.tables.clear("sessions");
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
            Slot::Session => self.tables.clear("requests"),
            Slot::Project => self.tables.clear("projectDays"),
            Slot::History => self.tables.clear("history"),
            Slot::Readings => self.tables.clear("readings"),
            Slot::Value | Slot::Usage => {}
        }
        self.results.store(slot, data);
    }
    fn replace_account(&mut self, data: Value) {
        if self.get(Slot::Account)["reset_history_scope"] != data["reset_history_scope"] {
            self.clear_account();
        }
        self.tables.clear("resetList");
        self.results.invalidate(Slot::Account);
        self.results.store(Slot::Account, data);
    }
    fn clear_account(&mut self) {
        for id in [Slot::Usage, Slot::History, Slot::Readings, Slot::Value] {
            self.results.invalidate(id);
        }
        self.selected_reset = None;
        self.through.clear();
        self.hover = None;
        self.cycle = None;
        self.history_page = 0;
        self.series = usize::MAX;
        self.show_cards = false;
        self.tables.clear("history");
        self.tables.clear("readings");
    }
}
