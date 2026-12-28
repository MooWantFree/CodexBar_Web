//! A single-day snapshot shared by the tray flyout and the standalone Today window.
use crate::{Board, desktop::Command, model::*, view::*};
use chrono::{NaiveDate, NaiveTime, Timelike, Utc};
use gpui_kit::{
    component::{
        ActiveTheme, Icon, Sizable,
        button::{Button, ButtonVariants},
    },
    prelude::FluentBuilder,
    *,
};
use serde_json::Value;

pub(crate) fn panel_size(offline: bool) -> Size<Pixels> {
    // Offline mode only shows the account message and last saved reading.
    size(px(388.), px(if offline { 442. } else { 540. }))
}

fn tint(cx: &App, light: u32, dark: u32) -> Hsla {
    rgb(if cx.theme().is_dark() { dark } else { light }).into()
}
fn caption(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(17.))
        .text_color(tint(cx, 0x5c6e87, 0xa6b4c9))
        .child(text.into())
}
fn glyph(path: &'static str, color: Hsla) -> Svg {
    svg()
        .path(path)
        .size(px(16.))
        .flex_shrink_0()
        .text_color(color)
}

impl Board {
    fn today_header(&self, cx: &mut Context<Self>) -> Div {
        let offline = self.host.service.config.offline;
        let close = self.t("closeToday");
        row()
            .h(px(60.))
            .px(px(16.))
            .gap(PANEL_GAP)
            .flex_shrink_0()
            .child(app_mark())
            .child(
                col()
                    .gap(px(1.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(15.))
                            .line_height(px(20.))
                            .child(self.t("quick")),
                    )
                    .child(caption(self.today().format("%Y-%m-%d").to_string(), cx)),
            )
            .child(div().flex_1())
            .child(
                row()
                    .gap(px(6.))
                    .child(div().size(px(7.)).rounded_full().bg(if offline {
                        tint(cx, 0x8899b1, 0x9eaec4)
                    } else {
                        tint(cx, 0x0c9e84, 0x4fc9ae)
                    }))
                    .child(caption(
                        self.t(if offline { "offline" } else { "liveLocal" }),
                        cx,
                    )),
            )
            .child(
                Button::new("close-today")
                    .ghost()
                    .small()
                    .icon(Icon::default().path("report/dismiss.svg"))
                    .accessibility_label(close.clone())
                    .tooltip(close)
                    .on_click(|_, w, _| w.remove_window()),
            )
    }

    fn today_actions(&self, cx: &mut Context<Self>) -> Div {
        let open = self.t("open");
        let blue = accent(cx);
        row()
            .w_full()
            .flex_shrink_0()
            .h(px(55.))
            .px(PANEL_INSET)
            .gap_2()
            .border_t_1()
            .border_color(tint(cx, 0xe4eaf2, 0x303945))
            .child(
                self.scan_button(cx)
                    .ghost()
                    .icon(Icon::default().path("report/scan.svg")),
            )
            .child(div().flex_1())
            .child(
                row()
                    .id("open-report")
                    .h(px(32.))
                    .px(px(11.))
                    .gap(px(7.))
                    .rounded(CONTROL_RADIUS)
                    .cursor_pointer()
                    .role(Role::Button)
                    .aria_label(open.clone())
                    .focusable()
                    .tab_index(0)
                    .bg(subtle(cx))
                    .text_color(blue)
                    .font_weight(FontWeight::SEMIBOLD)
                    .focus_visible(move |s| s.border_1().border_color(blue))
                    .hover(move |s| s.bg(blue.opacity(0.19)))
                    .child(open)
                    .child(glyph("report/arrow_up_right.svg", blue))
                    .on_click(cx.listener(|v, _, w, _| v.open_main(w)))
                    .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                        if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            v.open_main(w);
                        }
                    })),
            )
    }
}
fn usage_by_hour(summary: &Value, day: NaiveDate, cutoff: NaiveTime) -> Vec<u64> {
    // Summary keys carry the configured report timezone. DST may yield
    // two entries for the same local hour; keep both in the day's total.
    // A 04:30 start has separate bars for 04:30–04:59 today and
    // 04:00–04:29 tomorrow. The query already clips these two hours.
    let split = cutoff.minute() != 0;
    let mut hours = vec![0_u64; 24 + usize::from(split)];
    for item in rows(summary, "hourly") {
        if let Ok(t) = chrono::DateTime::parse_from_rfc3339(txt(&item["key"])) {
            let mut index = ((t.hour() + 24 - cutoff.hour()) % 24) as usize;
            if split && index == 0 && t.date_naive() > day {
                index = 24;
            }
            let bucket = &mut hours[index];
            *bucket = bucket.saturating_add(item["total_tokens"].as_u64().unwrap_or_default());
        }
    }
    hours
}

impl Board {
    fn open_main(&self, w: &mut Window) {
        self.host.send(Command::Open);
        w.remove_window();
    }

    fn today_chart(&self, summary: &Value, cx: &App) -> Div {
        let now = Utc::now().with_timezone(&self.tz);
        let cutoff = self.prefs.cutoff();
        let bars = usage_by_hour(summary, self.today(), cutoff);
        let peak = bars.iter().max().copied().unwrap_or(0).max(1);
        let plot =
            row()
                .gap(px(4.))
                .h(px(55.))
                .items_end()
                .children(bars.into_iter().enumerate().map(|(i, value)| {
                    let hour = (cutoff.hour() + i as u32) % 24;
                    let start = if i == 0 { cutoff.minute() } else { 0 };
                    let end = if i == 24 { cutoff.minute() - 1 } else { 59 };
                    let fill = if value == 0 {
                        tint(cx, 0xdfe6f1, 0x344255)
                    } else if hour == now.hour() && (start..=end).contains(&now.minute()) {
                        accent(cx)
                    } else {
                        tint(cx, 0x76a5f3, 0x5184cc)
                    };
                    let h = if value == 0 {
                        2.
                    } else {
                        (value as f32 / peak as f32 * 54.).max(4.)
                    };
                    let hover = tint(cx, 0xe4edff, 0x253959);
                    let bar = div().w_full().h(px(h)).rounded(px(3.)).bg(fill);
                    let column = col()
                        .flex_1()
                        .h_full()
                        .justify_end()
                        .rounded_sm()
                        .hover(move |d| d.bg(hover))
                        .child(bar);
                    hint(
                        ("today-hour", i),
                        column,
                        format!(
                            "{hour:02}:{start:02} – {hour:02}:{end:02}   ·   {} Token",
                            count(&value.into())
                        ),
                    )
                }));
        col()
            .gap_1()
            .child(plot)
            .child(
                row()
                    .justify_between()
                    .children([0, 6, 12, 18, 24].map(|offset| {
                        let label = if cutoff.minute() != 0 && matches!(offset, 0 | 24) {
                            cutoff.format("%H:%M").to_string()
                        } else if offset == 24 && cutoff == NaiveTime::MIN {
                            "24".to_owned()
                        } else {
                            format!("{:02}", (cutoff.hour() + offset) % 24)
                        };
                        caption(label, cx).text_size(px(12.))
                    })),
            )
    }

    fn today_usage(&self, cx: &App) -> Div {
        let summary = self.get(Slot::Summary);
        let total = &summary["total"];
        let loading = summary.is_null();
        let value = |key: &str| {
            if loading {
                "—".to_owned()
            } else {
                count(&total[key])
            }
        };
        let tokens = value("total_tokens");
        let unpriced = num(&total["unknown_price_calls"]) > 0.;
        let partial = unpriced && !missing(total, "api_usd_known");
        let equivalent = if loading {
            "—".to_owned()
        } else {
            price_label(total, "api_usd_known", &self.t("unknown"))
        };
        let price_color = if unpriced { warning(cx) } else { accent(cx) };
        let calls = self.labels.fill("todayCalls", &[("count", value("calls"))]);
        let top = row()
            .items_end()
            .gap_2()
            .child(
                col()
                    .min_w_0()
                    .flex_1()
                    .gap(px(2.))
                    .child(row().gap_2().child(caption(self.t("totalToken"), cx)).when(
                        !loading,
                        |d| {
                            d.child(
                                caption(calls, cx)
                                    .text_size(px(12.))
                                    .bg(subtle(cx))
                                    .text_color(accent(cx))
                                    .px(px(6.))
                                    .rounded_full(),
                            )
                        },
                    ))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .line_height(px(31.))
                            .text_size(px(if tokens.len() > 11 { 21. } else { 26. }))
                            .child(tokens),
                    ),
            )
            .child(
                col()
                    .items_end()
                    .gap(px(2.))
                    .child(
                        caption(
                            self.t(if partial {
                                "shortPartial"
                            } else {
                                "tableAmount"
                            }),
                            cx,
                        )
                        .when(partial, |d| d.text_color(warning(cx))),
                    )
                    .child(hint(
                        "today-price",
                        row()
                            .gap_1()
                            .when(partial, |r| {
                                r.child(glyph("report/error_circle.svg", price_color))
                            })
                            .line_height(px(31.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(if equivalent.chars().count() > 13 {
                                14.
                            } else {
                                18.
                            }))
                            .text_color(price_color)
                            .child(equivalent),
                        if partial {
                            format!(
                                "{}\n{}",
                                price_label(total, "api_usd_known", &self.t("unknown")),
                                self.t("partialCost")
                            )
                        } else {
                            self.t("apiEquivalentCost")
                        },
                    )),
            );
        let metric = |key: &str, label: &str, icon: &'static str, color: Hsla| {
            col()
                .flex_1()
                .gap(px(1.))
                .child(
                    row()
                        .gap_1()
                        .child(glyph(icon, color))
                        .child(caption(self.t(label), cx)),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(16.))
                        .child(value(key)),
                )
        };
        let stats = row()
            .gap_4()
            .child(metric(
                "input_tokens",
                "input",
                "report/arrow_down_left.svg",
                accent(cx),
            ))
            .child(div().w(px(1.)).h(px(29.)).bg(tint(cx, 0xdfe6ef, 0x354050)))
            .child(metric(
                "output_tokens",
                "output",
                "report/arrow_up_right.svg",
                color(cx, 0x7754b2, 0xc4adff),
            ));
        col()
            .flex_shrink_0()
            .p(PANEL_INSET)
            .gap(PANEL_GAP)
            .rounded(CARD_RADIUS)
            .bg(tint(cx, 0xf5f8fe, 0x1c2533))
            .border_1()
            .border_color(tint(cx, 0xe2eaf8, 0x303d52))
            .child(top)
            .child(self.today_chart(summary, cx))
            .child(stats)
    }

    pub fn quick_panel(&self, cx: &mut Context<Self>) -> Div {
        let header = self.today_header(cx);
        let body = scroller("quick")
            .px(PANEL_INSET)
            .gap(PANEL_GAP)
            .pb(px(12.))
            .child(self.today_usage(cx))
            .child(div().flex_shrink_0().child(self.account_view(cx)))
            .children(self.banner(cx));
        col()
            .size_full()
            .overflow_hidden()
            .rounded(px(8.))
            .when_some(self.quick_focus.as_ref(), |d, focus| d.track_focus(focus))
            .on_key_down(|event, w, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    w.remove_window();
                }
            })
            .text_size(px(14.))
            .text_color(tint(cx, 0x23334d, 0xe0e7f2))
            .border_1()
            .border_color(tint(cx, 0xdbe3ee, 0x394251))
            .bg(tint(cx, 0xffffff, 0x171d27))
            .child(header)
            .child(body)
            .child(self.today_actions(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::usage_by_hour;
    use serde_json::json;
    #[test]
    fn keeps_quiet_hours_and_combines_repeated_local_hours() {
        let day = "2026-11-01".parse().unwrap();
        let hours = usage_by_hour(
            &json!({"hourly":[
                {"key":"2026-11-01T01:00:00-04:00","total_tokens":100},
                {"key":"2026-11-01T01:00:00-05:00","total_tokens":50},
                {"key":"2026-11-01T19:00:00-05:00","total_tokens":25}
            ]}),
            day,
            Default::default(),
        );
        assert_eq!(hours[1], 150);
        assert_eq!(hours[2], 0);
        assert_eq!(hours[19], 25);
        assert_eq!(hours.iter().sum::<u64>(), 175);
        assert_eq!(usage_by_hour(&json!({}), day, Default::default()), [0; 24]);
    }

    #[test]
    fn starts_at_the_selected_hour_and_keeps_partial_hours_separate() {
        let day = "2026-11-01".parse().unwrap();
        let hours = usage_by_hour(
            &json!({"hourly":[
                {"key":"2026-11-01T04:00:00+08:00","total_tokens":60},
                {"key":"2026-11-02T00:00:00+08:00","total_tokens":30},
                {"key":"2026-11-02T04:00:00+08:00","total_tokens":15}
            ]}),
            day,
            "04:30:00".parse().unwrap(),
        );
        assert_eq!(hours.len(), 25);
        assert_eq!((hours[0], hours[20], hours[24]), (60, 30, 15));
    }
}
