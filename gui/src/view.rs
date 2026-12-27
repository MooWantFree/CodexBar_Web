use crate::{Board, desktop::Command, model::*};
use chrono::Utc;
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        date_picker::DatePicker,
        tooltip::Tooltip,
    },
    prelude::FluentBuilder,
    *,
};

pub fn row() -> Div {
    div().flex().flex_row().items_center()
}
pub fn col() -> Div {
    div().flex().flex_col()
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
pub fn panel(cx: &App) -> Div {
    col()
        .w_full()
        .min_w_0()
        .gap_3()
        .flex_shrink_0()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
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
        .text_color(cx.theme().muted_foreground)
        .child(s.into())
}
pub fn hint(id: impl Into<ElementId>, d: Div, text: String) -> Stateful<Div> {
    d.id(id)
        .tooltip(move |w, cx| Tooltip::new(text.clone()).build(w, cx))
}
pub fn btn(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    cx: &mut Context<Board>,
    action: impl Fn(&mut Board, &mut Window, &mut Context<Board>) + 'static,
) -> Button {
    Button::new(id.into())
        .label(label)
        .small()
        .when(active, |b| b.primary())
        .when(!active, |b| b.ghost())
        .on_click(cx.listener(move |v, _, w, cx| {
            v.notice.clear();
            v.error.clear();
            action(v, w, cx);
            cx.notify();
        }))
}
pub fn scroller(key: impl Into<SharedString>) -> Stateful<Div> {
    col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap_3()
        .pr_1()
        .pb_2()
        .id(key.into())
        .overflow_y_scroll()
}
pub fn metric(
    label: impl Into<SharedString>,
    value: String,
    color: Hsla,
    sub: String,
    cx: &App,
) -> Div {
    let size = if value.chars().count() > 14 { 17. } else { 22. };
    col()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(note(label, cx).truncate())
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(size))
                .text_color(color)
                .child(value),
        )
        .when(!sub.is_empty(), |d| d.child(note(sub, cx).truncate()))
}
impl Board {
    fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        let mut side = col()
            .w(px(185.))
            .h_full()
            .flex_shrink_0()
            .bg(cx.theme().background)
            .border_r_1()
            .border_color(cx.theme().border)
            .p_3()
            .gap_1()
            .child(
                row()
                    .px_2()
                    .gap_2()
                    .h(px(54.))
                    .mb_2()
                    .child(
                        row()
                            .size(px(30.))
                            .justify_center()
                            .rounded_md()
                            .bg(rgb(0x2869d4))
                            .gap(px(3.))
                            .children([8., 16., 11.].map(|h| {
                                div().w(px(3.)).h(px(h)).bg(gpui_kit::white()).rounded_sm()
                            })),
                    )
                    .child(title("Codex Report")),
            );
        for (i, page) in Page::ALL.into_iter().enumerate() {
            if i == 4 || i == 6 {
                side = side.child(div().my_2().h(px(1.)).bg(cx.theme().border));
            }
            let active = self.prefs.page == page;
            let icon = [
                "layout-dashboard",
                "calendar-days",
                "folder-open",
                "messages-square",
                "rotate-ccw-clock",
                "calculator",
                "settings-2",
            ][i];
            side = side.child(
                row()
                    .id(("nav", i))
                    .h(px(39.))
                    .px_3()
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
                            .path(format!("icons/{icon}.svg"))
                            .size(px(16.))
                            .text_color(if active {
                                accent(cx)
                            } else {
                                cx.theme().muted_foreground
                            }),
                    )
                    .child(self.t(page.label()))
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
    fn top(&self, cx: &mut Context<Self>) -> Div {
        let dir = self.host.service.home().to_string_lossy().to_string();
        let mut header = row()
            .w_full()
            .gap_3()
            .justify_between()
            .flex_shrink_0()
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(23.))
                    .child(self.t(self.prefs.page.label())),
            );
        let state = self.host.service.status.read().unwrap().clone();
        let mut status = if self.host.service.config.offline {
            self.t("offline")
        } else {
            self.t("liveLocal")
        };
        if state["scan"]["state"] == "running" {
            status = self.t("scanning")
        } else if let Some(t) = stamp(&state["scan"]["finished_at"]) {
            status += &t.with_timezone(&self.tz).format("  ·  %T").to_string();
        }
        let mut actions = row().gap_3().child(hint(
            "log-path",
            row()
                .gap_2()
                .child(div().size(px(7.)).rounded_full().bg(rgb(0x1ba987)))
                .child(note(status, cx)),
            dir,
        ));
        if self.prefs.page != Page::Resets {
            actions = actions.child(self.scan_button(cx));
        }
        header = header.child(actions);
        header
    }
    pub fn price_toggle(&self, cx: &mut Context<Self>) -> Button {
        let current = self.prefs.range.current;
        btn(
            "priceMode",
            format!(
                "{}  ⇄",
                self.t(if current {
                    "recalculateAtCurrentPrices"
                } else {
                    "savedPriceEstimate"
                })
            ),
            false,
            cx,
            |v, w, cx| {
                v.prefs.range.current = !v.prefs.range.current;
                v.change_range(w, cx)
            },
        )
        .tooltip(self.t(if current {
            "currentPriceDescription"
        } else {
            "snapshotPriceDescription"
        }))
    }
    fn filters(&self, cx: &mut Context<Self>) -> Div {
        let mut quick = row().gap_1().flex_wrap();
        let range = &self.prefs.range;
        for (days, k) in [
            (1, "today"),
            (7, "last7Days"),
            (30, "last30Days"),
            (90, "last90Days"),
            (0, "allTime"),
        ] {
            quick = quick.child(btn(
                k,
                self.t(k),
                range.days == Some(days),
                cx,
                move |v, w, cx| v.shortcut(days, w, cx),
            ));
        }
        let text = if range.days.is_none() {
            self.t(if range.exact.is_some() {
                "exact"
            } else {
                "custom"
            })
        } else {
            self.t("custom")
        };
        quick = quick.child(btn(
            "date",
            format!("{text} ▾"),
            self.custom || range.days.is_none(),
            cx,
            |v, w, cx| {
                v.custom = !v.custom;
                v.setup_dates(w, cx);
            },
        ));
        let modes = row()
            .gap_1()
            .child(self.price_toggle(cx))
            .children([false, true].map(|hour| {
                let k = if hour { "hourly" } else { "daily" };
                btn(k, self.t(k), range.hourly == hour, cx, move |v, _, _| {
                    v.prefs.range.hourly = hour;
                    v.tables.clear("ledger");
                    v.tables.clear("projectDays");
                    v.save();
                })
            }));
        let mut bar = col().gap_2().flex_shrink_0().child(
            row()
                .w_full()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .child(quick)
                .child(modes),
        );
        if self.custom {
            let mut fields = row().gap_2().flex_wrap();
            for (i, date) in self.dates.iter().enumerate() {
                fields = fields
                    .child(note(
                        self.t(if i == 0 { "startTime" } else { "endTime" }),
                        cx,
                    ))
                    .child(div().w(px(206.)).child(DatePicker::new(date).small()));
            }
            bar = bar.child(
                fields.child(btn("apply", self.t("apply"), true, cx, |v, w, cx| {
                    v.apply(w, cx)
                })),
            );
        }
        let desc = if let Some([a, b]) = &range.exact {
            format!(
                "{}  →  {}   ·   {}",
                self.date(&a.clone().into()),
                self.date(&b.clone().into()),
                self.t("exactRangeHint")
            )
        } else {
            format!("{}  →  {}", range.start, range.end)
        };
        let mut meta = row()
            .gap_3()
            .flex_wrap()
            .child(note(format!("{desc}   ·   {}", self.tz), cx));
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
    fn banner(&self, cx: &mut Context<Self>) -> Div {
        let scan = self.host.service.status.read().unwrap()["scan"].clone();
        let mut msg = self.error.clone();
        if msg.is_empty() && scan["state"] == "error" {
            msg = self.labels.backend(txt(&scan["error"]));
        }
        if !msg.is_empty() {
            return row()
                .gap_2()
                .child(div().flex_1().text_color(rgb(0xd77939)).child(msg))
                .child(btn("retry", self.t("retry"), false, cx, |v, w, cx| {
                    v.account(false, w, cx);
                    v.load(w, cx)
                }));
        }
        if !self.notice.is_empty() {
            return note(self.notice.clone(), cx).text_color(accent(cx));
        }
        div()
    }
    fn render_main(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut body = col()
            .h_full()
            .min_w_0()
            .flex_1()
            .p_5()
            .gap_3()
            .child(self.top(cx));
        if self.prefs.page.usage() {
            body = body.child(self.filters(cx));
        }
        let banner = self.banner(cx);
        if !self.error.is_empty()
            || !self.notice.is_empty()
            || self.host.service.status.read().unwrap()["scan"]["state"] == "error"
        {
            body = body.child(banner);
        }
        let content = match self.prefs.page {
            Page::Overview => self.overview(w, cx),
            Page::Ledger => self.ledger(w, cx),
            Page::Projects | Page::Sessions => self.explorer(w, cx),
            Page::Resets => self.resets(w, cx),
            Page::Value => self.valuation(w, cx),
            Page::Settings => self.settings(w, cx),
        };
        row()
            .size_full()
            .child(self.sidebar(cx))
            .child(body.child(content))
    }
    fn quick_panel(&self, cx: &mut Context<Self>) -> Div {
        let total = &self.get(Slot::Summary)["total"];
        let mut summary = panel(cx).child(title(format!(
            "{}  ·  {}",
            self.t("quick"),
            Utc::now().with_timezone(&self.tz).format("%m/%d")
        )));
        for (label, value) in [
            ("input", count(&total["input_tokens"])),
            ("output", count(&total["output_tokens"])),
            (
                "apiEquivalent",
                price_label(total, "api_usd_known", &self.t("unknown")),
            ),
        ] {
            summary = summary.child(
                row()
                    .justify_between()
                    .child(note(self.t(label), cx))
                    .child(title(value)),
            );
        }
        let hours = rows(self.get(Slot::Summary), "hourly");
        let peak = hours
            .iter()
            .map(|v| num(&v["total_tokens"]))
            .fold(1., f64::max);
        let bars = row()
            .h(px(44.))
            .items_end()
            .gap_1()
            .children(hours.iter().enumerate().map(|(i, r)| {
                hint(
                    ("hour", i),
                    div()
                        .flex_1()
                        .rounded_sm()
                        .bg(accent(cx))
                        .h(px((num(&r["total_tokens"]) / peak * 44.).max(2.) as f32)),
                    format!("{} · {} Token", txt(&r["key"]), count(&r["total_tokens"])),
                )
            }));
        col()
            .size_full()
            .p_3()
            .gap_2()
            .child(
                scroller("quick")
                    .child(self.account_view(cx))
                    .child(summary.child(bars))
                    .child(self.banner(cx)),
            )
            .child(
                row()
                    .justify_between()
                    .child(self.scan_button(cx))
                    .child(btn("open", self.t("open"), false, cx, |v, w, _| {
                        v.host.send(Command::Open);
                        w.remove_window();
                    })),
            )
    }
}
impl Render for Board {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.quick {
            self.quick_panel(cx)
        } else {
            self.render_main(w, cx)
        };
        div()
            .size_full()
            .text_size(px(14.))
            .bg(bg(cx))
            .text_color(cx.theme().foreground)
            .child(content)
    }
}
