use crate::{Board, board::Feedback, model::*};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Sizable, Theme,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        tooltip::Tooltip,
    },
    prelude::FluentBuilder,
    *,
};

pub(crate) const SIDEBAR_WIDTH: Pixels = px(185.);

pub fn color(cx: &App, light: u32, dark: u32) -> Hsla {
    rgb(if cx.theme().is_dark() { dark } else { light }).into()
}
pub fn ink(cx: &App) -> Hsla {
    color(cx, 0x23334d, 0xe0e7f2)
}
pub fn muted(cx: &App) -> Hsla {
    color(cx, 0x5e6e85, 0xa0aec2)
}
pub fn rule(cx: &App) -> Hsla {
    color(cx, 0xe9eef5, 0x252b35)
}
pub fn edge(cx: &App) -> Hsla {
    color(cx, 0xdfe6ef, 0x303844)
}
pub fn surface(cx: &App) -> Hsla {
    color(cx, 0xffffff, 0x12161e)
}

pub const PAGE_INSET: Pixels = px(20.);
pub const PANEL_INSET: Pixels = px(16.);
pub const PANEL_GAP: Pixels = px(12.);
pub const CARD_RADIUS: Pixels = px(8.);
pub const CONTROL_RADIUS: Pixels = px(6.);
pub const FORM_LABEL: Pixels = px(170.);
pub const FORM_GAP: Pixels = px(8.);

pub fn content_width(w: &Window) -> f32 {
    f32::from(w.bounds().size.width - SIDEBAR_WIDTH - PAGE_INSET * 2.)
}

pub fn warning(cx: &App) -> Hsla {
    color(cx, 0x995009, 0xffc579)
}

// Keep the platform UI font on other desktops. All Windows faces come from
// the local system, including the locale-specific CJK fallback.
#[cfg(windows)]
fn windows_face(cx: &App) -> &'static str {
    static FAMILY: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    FAMILY.get_or_init(|| {
        let names = cx.text_system().all_font_names();
        ["Segoe UI Variable", "Segoe UI Variable Text", "Segoe UI"]
            .into_iter()
            .find(|name| names.iter().any(|installed| installed == name))
            .unwrap_or(".SystemUIFont")
    })
}

pub fn apply_report_theme(cx: &mut App) {
    let head = color(cx, 0xf6f8fc, 0x1b212c);
    let canvas = surface(cx);
    let hover = color(cx, 0xf2f7ff, 0x1d293b);
    let active = subtle(cx);
    #[cfg(windows)]
    let family = windows_face(cx);
    Theme::update(cx, |theme| {
        theme.radius = CONTROL_RADIUS;
        theme.radius_lg = CARD_RADIUS;
        #[cfg(windows)]
        {
            theme.font_family = family.into();
        }
        theme.colors.table = canvas;
        theme.colors.table_head = head;
        theme.colors.table_active = active;
        theme.colors.table_hover = hover;
        // GPUI also uses this color for the header resize handles. Keep
        // the full hit areas and draw the horizontal rules on actual rows.
        theme.colors.table_row_border = transparent_black();
    });
}

pub fn ui_font(cx: &App, labels: &crate::locale::Labels) -> Font {
    #[cfg(windows)]
    let mut face = font(windows_face(cx));
    #[cfg(not(windows))]
    let mut face = font(cx.theme().font_family.clone());
    #[cfg(windows)]
    {
        let names = if labels.japanese() {
            vec![
                "Yu Gothic UI".into(),
                "Meiryo UI".into(),
                "Microsoft YaHei UI".into(),
            ]
        } else {
            vec!["Microsoft YaHei UI".into(), "Yu Gothic UI".into()]
        };
        face.fallbacks = Some(FontFallbacks(names.into()));
    }
    #[cfg(not(windows))]
    let _ = labels;
    static FIGURES: std::sync::LazyLock<FontFeatures> =
        std::sync::LazyLock::new(|| FontFeatures(vec![("tnum".into(), 1)].into()));
    face.features = FIGURES.clone();
    face
}

// Measure only the visible labels, using the same font runs as GPUI's
// renderer. The window text system caches the resulting line layouts.
pub fn text_width(w: &Window, text: impl Into<SharedString>, size: f32, weight: FontWeight) -> f32 {
    let text = text.into();
    if text.contains(['\n', '\r']) {
        return f32::INFINITY;
    }
    let mut style = w.text_style();
    style.font_weight = weight;
    let run = style.to_run(text.len());
    f32::from(
        w.text_system()
            .layout_line(text, px(size), &[run], None)
            .width,
    )
}

pub fn row() -> Div {
    div().flex().flex_row().items_center()
}
pub fn col() -> Div {
    div().flex().flex_col()
}
pub fn app_mark() -> Div {
    row()
        .size(px(30.))
        .justify_center()
        .items_end()
        .pb(px(7.))
        .rounded(px(7.5))
        .bg(rgb(0x2766da))
        .gap(px(3.))
        .children([7., 15., 11.].map(|h| div().w(px(4.)).h(px(h)).bg(gpui_kit::white())))
}
pub fn accent(cx: &App) -> Hsla {
    if cx.theme().is_dark() {
        rgb(0x81b4ff).into()
    } else {
        rgb(0x225fc9).into()
    }
}
pub fn subtle(cx: &App) -> Hsla {
    if cx.theme().is_dark() {
        rgb(0x242f44).into()
    } else {
        rgb(0xe9f1ff).into()
    }
}
pub fn bg(cx: &App) -> Hsla {
    if cx.theme().is_dark() {
        rgb(0x15171b).into()
    } else {
        rgb(0xf4f6fa).into()
    }
}
pub fn panel_frame(d: Div, cx: &App) -> Div {
    d.rounded(CARD_RADIUS)
        .border_1()
        .border_color(edge(cx))
        .bg(surface(cx))
}
pub fn panel(cx: &App) -> Div {
    panel_frame(col(), cx)
        .w_full()
        .min_w_0()
        .gap(PANEL_GAP)
        .flex_shrink_0()
        .p(PANEL_INSET)
}
pub fn title(s: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(s.into())
}
pub fn note(s: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .text_color(muted(cx))
        .child(s.into())
}
pub fn hint(id: impl Into<ElementId>, d: Div, text: String) -> Stateful<Div> {
    d.id(id)
        .tooltip(move |w, cx| Tooltip::new(text.clone()).build(w, cx))
}
pub fn btn(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
    cx: &mut Context<Board>,
    action: impl Fn(&mut Board, &mut Window, &mut Context<Board>) + 'static,
) -> Button {
    Button::new(id.into())
        .label(label)
        .small()
        .rounded(CONTROL_RADIUS)
        .when(primary, |b| b.primary())
        .when(!primary, |b| b.ghost())
        .on_click(cx.listener(move |v, _, w, cx| {
            v.feedback = None;
            action(v, w, cx);
            cx.notify();
        }))
}
pub fn open_button(button: Button, cx: &App) -> Button {
    button
        .custom(
            ButtonCustomVariant::new(cx)
                .color(accent(cx))
                .foreground(accent(cx))
                .hover(subtle(cx))
                .active(subtle(cx)),
        )
        .outline()
}
pub fn selection(button: Button, selected: bool, cx: &App) -> Button {
    button.toggled(selected).when(selected, |b| {
        b.custom(
            ButtonCustomVariant::new(cx)
                .color(accent(cx).opacity(0.60))
                .foreground(accent(cx))
                .hover(color(cx, 0xdceaff, 0x303f59))
                .active(subtle(cx)),
        )
    })
}
pub fn option_btn(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    cx: &mut Context<Board>,
    action: impl Fn(&mut Board, &mut Window, &mut Context<Board>) + 'static,
) -> Button {
    selection(btn(id, label, false, cx, action), selected, cx)
}
pub fn scroller(key: impl Into<SharedString>) -> Stateful<Div> {
    col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap(PANEL_GAP)
        .id(key.into())
        .overflow_y_scroll()
}
pub fn metric(label: Div, value: String, color: Hsla, sub: String, size: f32, cx: &App) -> Div {
    col()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(label.truncate())
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(size))
                .text_color(color)
                .child(value),
        )
        .when(!sub.is_empty(), |d| d.child(note(sub, cx)))
}
impl Board {
    fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        let mut side = col()
            .w(SIDEBAR_WIDTH)
            .h_full()
            .flex_shrink_0()
            .bg(cx.theme().background)
            .border_r_1()
            .border_color(cx.theme().border)
            .p_3()
            .pt_2()
            .gap_1();
        for (i, page) in Page::ALL.into_iter().enumerate() {
            if i == 4 || i == 6 {
                side = side.child(div().my_2().h(px(1.)).bg(cx.theme().border));
            }
            let active = self.prefs.page == page;
            let icon = [
                "board",
                "calendar_ltr",
                "folder_open",
                "chat_multiple",
                "history",
                "calculator",
                "settings",
            ][i];
            let label = self.t(page.label());
            let short = match page {
                Page::Projects | Page::Sessions if self.labels.japanese() => {
                    self.t(if page == Page::Projects {
                        "navProjects"
                    } else {
                        "navSessions"
                    })
                }
                _ => label.clone(),
            };
            let focus = accent(cx);
            side = side.child(
                row()
                    .id(("nav", i))
                    .role(Role::Button)
                    .aria_label(label)
                    .aria_selected(active)
                    .focusable()
                    .tab_index(0)
                    .border_2()
                    .border_color(transparent_black())
                    .focus_visible(move |s| s.border_color(focus))
                    .h(px(39.))
                    .px(px(10.))
                    .gap_3()
                    .rounded_md()
                    .cursor_pointer()
                    .text_size(px(14.))
                    .text_color(cx.theme().muted_foreground)
                    .when(active, |d| {
                        d.bg(subtle(cx))
                            .text_color(accent(cx))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!active, |d| {
                        let color = bg(cx);
                        d.hover(move |s| s.bg(color))
                    })
                    .child(
                        svg()
                            .path(format!("report/{icon}.svg"))
                            .size(px(16.))
                            .flex_shrink_0()
                            .text_color(if active {
                                accent(cx)
                            } else {
                                cx.theme().muted_foreground
                            }),
                    )
                    .child(div().min_w_0().truncate().child(short))
                    .when(
                        page == Page::Settings && self.host.updates.read(cx).available(),
                        |d| {
                            d.child(div().flex_1()).child(
                                div()
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(accent(cx))
                                    .id("update-badge")
                                    .role(Role::Status)
                                    .aria_label(self.t("updateAvailable")),
                            )
                        },
                    )
                    .on_click(cx.listener(move |v, _, w, cx| v.go(page, w, cx))),
            );
        }
        side.child(div().flex_1()).child(
            col()
                .max_h(relative(0.43))
                .flex_shrink_0()
                .id("account")
                .overflow_y_scroll()
                .child(self.account_view(cx)),
        )
    }
    pub fn scan_button(&self, cx: &mut Context<Self>) -> Button {
        let busy = self.results.pending(Slot::Scan) || self.results.pending(Slot::Home);
        btn(
            "scan",
            self.t(if busy { "scanning" } else { "scanNewLogs" }),
            true,
            cx,
            |v, w, cx| v.start(Slot::Scan, Job::Scan { quota: false }, w, cx),
        )
        .disabled(busy)
    }
    pub fn price_toggle(&self, cx: &mut Context<Self>) -> Div {
        row().gap_1().children([false, true].map(|current| {
            let key = if current {
                "priceCurrent"
            } else {
                "priceSaved"
            };
            let label = self.t(if current {
                "recalculateAtCurrentPrices"
            } else {
                "savedPriceEstimate"
            });
            option_btn(
                key,
                self.t(key),
                self.prefs.range.current == current,
                cx,
                move |v, w, cx| {
                    if v.prefs.range.current != current {
                        v.prefs.range.current = current;
                        v.change_range(w, cx);
                    }
                },
            )
            .accessibility_label(label)
            .tooltip(self.t(if current {
                "currentPriceDescription"
            } else {
                "snapshotPriceDescription"
            }))
        }))
    }
    fn filters(&self, cycle_available: bool, cx: &mut Context<Self>) -> Div {
        let range = &self.prefs.range;
        let day_button = |days, key: &'static str, cx: &mut Context<Self>| {
            option_btn(
                key,
                self.t(key),
                range.days == Some(days),
                cx,
                move |v, w, cx| v.shortcut(days, w, cx),
            )
        };
        let cycle = option_btn(
            "thisCycle",
            self.t("thisCycle"),
            range.this_cycle,
            cx,
            Self::select_cycle,
        )
        .disabled(!cycle_available)
        .tooltip(self.t(if cycle_available {
            "cycleHint"
        } else {
            "cycleUnavailable"
        }));
        let quick = row()
            .gap_1()
            .flex_wrap()
            .child(day_button(1, "today", cx))
            .child(cycle)
            .child(day_button(7, "last7Days", cx))
            .child(day_button(30, "last30Days", cx))
            .child(day_button(0, "allTime", cx))
            .child(self.range_picker(cx));
        let modes = row()
            .gap_1()
            .child(self.price_toggle(cx))
            .child(div().mx_1().h(px(16.)).w(px(1.)).bg(edge(cx)))
            .children([false, true].map(|hour| {
                let k = if hour { "hourly" } else { "daily" };
                option_btn(k, self.t(k), range.hourly == hour, cx, move |v, _, _| {
                    v.prefs.range.hourly = hour;
                    v.tables.clear("ledger");
                    v.tables.clear("projectDays");
                    v.save();
                })
            }));
        let bar = col().gap_2().flex_shrink_0().child(
            row()
                .w_full()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(quick)
                .child(modes),
        );
        if range.this_cycle && !cycle_available {
            return bar;
        }
        let desc = self.range_description();
        let mut meta = row()
            .gap_3()
            .flex_wrap()
            .child(note(format!("{desc}   ·   {}", self.tz), cx));
        if range.exact.is_some() && !range.this_cycle {
            meta = meta.child(btn(
                "return-resets",
                self.t("backResets"),
                false,
                cx,
                |v, w, cx| v.go(Page::Resets, w, cx),
            ));
        }
        let report = self.get(match self.prefs.page {
            Page::Sessions => Slot::Sessions,
            Page::Projects => Slot::Projects,
            _ => Slot::Summary,
        });
        let inferred = match self.prefs.page {
            Page::Projects => rows(report, "projects")
                .iter()
                .map(|r| num(&r["inferred_price_calls"]))
                .sum(),
            Page::Sessions => num(&report["inferred_price_calls"]),
            _ => num(&report["total"]["inferred_price_calls"]),
        };
        if inferred > 0. && !range.current {
            meta = meta.child(hint(
                "coverage",
                note(
                    self.labels.fill(
                        "backfilledCalls",
                        &[("count", count(&(inferred as u64).into()))],
                    ),
                    cx,
                ),
                self.t("backfillWarning"),
            ))
        }
        bar.child(meta)
    }
    pub(crate) fn banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let scan = self.get(Slot::Scan);
        let scan_error = !self.results.pending(Slot::Scan)
            && scan["state"] == "error"
            && self.dismissed_scan.as_ref() != Some(scan);
        let (message, source, failure) = match &self.feedback {
            Some(Feedback::Error { message, source }) => (message.clone(), *source, true),
            _ if scan_error => (
                self.labels.backend(txt(&scan["error"])),
                Some(Slot::Scan),
                true,
            ),
            Some(Feedback::Saved(label)) => (label.clone(), None, false),
            _ => return None,
        };
        let fg = if failure {
            color(cx, 0xa43c1d, 0xffac91)
        } else {
            accent(cx)
        };
        let symbol = if failure {
            "report/error_circle.svg"
        } else {
            "report/checkmark.svg"
        };
        let mut bar = panel_frame(row(), cx)
            .gap_2()
            .px_3()
            .py_2()
            .flex_shrink_0()
            .occlude()
            .child(
                svg()
                    .path(symbol)
                    .size(px(16.))
                    .text_color(fg)
                    .flex_shrink_0(),
            )
            .child(
                col()
                    .min_w_0()
                    .flex_1()
                    .max_h(px(112.))
                    .id("status-message")
                    .overflow_y_scroll()
                    .child(note(message, cx).text_color(fg)),
            );
        // A retry must repeat the failed read, never silently resubmit a
        // changed form, write a file or start an unrelated account refresh.
        if let Some(slot) = source
            && !matches!(
                slot,
                Slot::Home | Slot::Proxy | Slot::Override | Slot::Export
            )
        {
            bar = bar.child(
                btn(
                    "retry",
                    self.t("retry"),
                    false,
                    cx,
                    move |v, w, cx| match slot {
                        Slot::Scan => v.start(slot, Job::Scan { quota: false }, w, cx),
                        Slot::Account => v.account(true, w, cx),
                        Slot::Config => v.start(slot, Job::Config, w, cx),
                        Slot::Refresh => v.start(slot, Job::Refresh, w, cx),
                        Slot::Session | Slot::Project => v.load_detail(w, cx),
                        _ => v.load(w, cx),
                    },
                )
                .disabled(self.results.pending(slot)),
            );
        }
        let dismiss = self.t("dismissMessage");
        let scan = scan.clone();
        Some(
            bar.child(
                Button::new("dismiss-message")
                    .ghost()
                    .small()
                    .icon(component::Icon::default().path("report/dismiss.svg"))
                    .accessibility_label(dismiss.clone())
                    .tooltip(dismiss)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if source == Some(Slot::Scan) {
                            v.dismissed_scan = Some(scan.clone());
                        }
                        v.feedback = None;
                        cx.notify();
                    })),
            ),
        )
    }
    fn render_main(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut body = col()
            .h_full()
            .min_w_0()
            .flex_1()
            .px(PAGE_INSET)
            .pt_2()
            .pb(PAGE_INSET)
            .gap(PANEL_GAP);
        let cycle_available = self.prefs.page.usage()
            && cycle_start(self.get(Slot::Account), chrono::Utc::now()).is_some();
        if self.prefs.page.usage() {
            body = body.child(self.filters(cycle_available, cx));
        }
        let content = match self.prefs.page {
            page if page.usage() && self.prefs.range.this_cycle && !cycle_available => {
                let busy = self.results.pending(Slot::Account);
                panel(cx).child(note(
                    self.t(if busy {
                        "readingAccountQuota"
                    } else {
                        "cycleUnavailable"
                    }),
                    cx,
                ))
            }
            Page::Overview => self.overview(w, cx),
            Page::Ledger => self.ledger(w, cx),
            Page::Projects | Page::Sessions => self.explorer(w, cx),
            Page::Resets => self.resets(w, cx),
            Page::Value => self.valuation(w, cx),
            Page::Settings => self.settings(w, cx),
        };
        col().size_full().child(self.title_bar(w, cx)).child(
            row().min_h_0().flex_1().child(self.sidebar(cx)).child(
                body.relative()
                    .child(content)
                    .when_some(self.banner(cx), |d, banner| {
                        d.child(
                            banner
                                .absolute()
                                .left(PAGE_INSET)
                                .right(PAGE_INSET)
                                .bottom(PAGE_INSET)
                                .shadow_md(),
                        )
                    }),
            ),
        )
    }
}
impl Render for Board {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.quick {
            return self.quick_panel(cx).font(ui_font(cx, &self.labels));
        }
        let content = self.render_main(w, cx);
        div()
            .size_full()
            .font(ui_font(cx, &self.labels))
            .text_size(px(14.))
            .bg(bg(cx))
            .text_color(cx.theme().foreground)
            .child(content)
    }
}
