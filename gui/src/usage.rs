use crate::{Board, grid::*, locale::Labels, model::*, view::*};
use codex_report::range::Range;
use gpui_kit::{
    component::{
        ActiveTheme,
        input::Input,
        scroll::{Scrollbar, ScrollbarMode},
        tooltip::Tooltip,
    },
    prelude::FluentBuilder,
    *,
};
use serde_json::Value;
const COST: Spec = ("api_usd_known", "apiEquivalent", 150.);
const INPUT: Spec = ("input_tokens", "input", 125.);
const CACHED: Spec = ("cached_input_tokens", "cached", 118.);
const OUTPUT: Spec = ("output_tokens", "output", 103.);
const CALLS: Spec = ("calls", "calls", 82.);
const TOTAL: Spec = ("total_tokens", "totalToken", 125.);
const FAST_CALLS: Spec = ("fast_calls", "fastCalls", 98.);
const TIER: Spec = ("tier_coverage_percent", "tierCoverage", 112.);
const MODELS: &[Spec] = &[
    ("model", "model", 188.),
    CALLS,
    INPUT,
    CACHED,
    OUTPUT,
    ("output_tokens_per_second", "outputSpeedEstimate", 144.),
    COST,
    TIER,
];
const DAYS: &[Spec] = &[
    ("key", "date", 145.),
    CALLS,
    FAST_CALLS,
    INPUT,
    ("uncached_input_tokens", "uncachedInput", 124.),
    CACHED,
    OUTPUT,
    TOTAL,
    COST,
    TIER,
    ("price_coverage_percent", "priceCoverage", 120.),
];
const SESSIONS: &[Spec] = &[
    ("title", "sessionProject", 235.),
    COST,
    TOTAL,
    CALLS,
    ("models", "model", 160.),
    ("last_activity", "lastCall", 180.),
    FAST_CALLS,
];
const PROJECTS: &[Spec] = &[
    ("project", "project", 210.),
    COST,
    TOTAL,
    CALLS,
    FAST_CALLS,
    INPUT,
    CACHED,
    OUTPUT,
    ("price_coverage_percent", "priceCoverage", 120.),
];
const REQUESTS: &[Spec] = &[
    ("timestamp", "callTime", 206.),
    ("model", "model", 150.),
    ("service_tier", "tier", 102.),
    INPUT,
    CACHED,
    OUTPUT,
    COST,
    ("price_snapshot", "savedPriceSnapshot", 153.),
];

fn cost_cell(row: &Value, labels: &Labels) -> Cell {
    // The API equivalent already includes the Fast surcharge.
    let known = row[COST.0].as_f64().filter(|_| !missing(row, COST.0));
    let unknown = &row["unknown_price_calls"];
    let partial = known.is_some() && num(unknown) > 0.;
    let surcharge = &row["fast_surcharge_usd"];
    let fee = (known.is_some() && num(surcharge) > 0.)
        .then(|| labels.fill("includedFastFee", &[("amount", money(surcharge))]));
    let mut notes = vec![];
    if num(unknown) > 0. {
        // Fast calls with incomplete pricing are already part of this count.
        let label = if num(unknown) == num(&row["unknown_fast_price_calls"]) {
            "unknownFastSurcharge"
        } else {
            "unknownApiCost"
        };
        notes.push(labels.fill(label, &[("count", count(unknown))]));
    }
    let fallback = row["fast_standard_fallback_calls"]
        .as_u64()
        .unwrap_or_default()
        .max(u64::from(row["api_standard_fallback"] == true));
    if fallback > 0 {
        notes.push(labels.fill(
            "standardRateFallback",
            &[("count", count(&fallback.into()))],
        ));
    }
    let unpriced = rows(row, "models")
        .iter()
        .filter(|m| num(&m["unknown_price_calls"]) > 0.)
        .map(display)
        .collect::<Vec<_>>();
    if !unpriced.is_empty() {
        notes.push(labels.fill(
            "modelsWithUnpricedCalls",
            &[("models", unpriced.join(" · "))],
        ));
    }
    if fee.is_some() {
        notes.push(labels.get("fastSurchargeDescription"));
    }
    Cell::from(price_label(row, COST.0, &labels.get("unknown")))
        .number(known)
        .cost_detail(fee, partial.then(|| labels.get("partialCost")))
        .note(notes.join("\n"))
}

// Wide rows have a label, two 16px gaps and two equal metric columns.
// Keep at least 64px for *both* tracks, after the value and its gap.
const TRACK_MIN: f32 = 64.;
const AMOUNT_WIDTH: f32 = 128.;
const SPLITTER: f32 = 12.;

#[derive(Clone, Copy)]
struct TrendLayout {
    label: f32,
    stacked: bool,
}
impl TrendLayout {
    fn new(width: f32, projects: bool, hourly: bool) -> Self {
        let label = if projects {
            140.
        } else if hourly {
            116.
        } else {
            95.
        };
        let inner = width - 2. * (f32::from(PANEL_INSET) + 1.);
        let track = (inner - label - 2. * f32::from(PANEL_INSET)) * 0.5 - AMOUNT_WIDTH - 4.;
        Self {
            label,
            stacked: track < TRACK_MIN,
        }
    }
}

#[derive(Debug, PartialEq)]
enum TrendWheel {
    Page,
    Chart(Pixels),
    Release,
}

fn trend_wheel(
    focused: bool,
    current: Pixels,
    max: Pixels,
    row_height: Pixels,
    delta: ScrollDelta,
) -> TrendWheel {
    // Line wheels step through whole chart rows. Trackpads keep their pixel deltas.
    let delta = delta.pixel_delta(row_height);
    if !focused || max <= px(0.) || delta.y.abs() <= delta.x.abs() {
        return TrendWheel::Page;
    }
    let next = (current + delta.y).clamp(-max, px(0.));
    if next == current {
        // Stay with the page even if the user reverses direction over the chart.
        TrendWheel::Release
    } else {
        TrendWheel::Chart(next)
    }
}

fn overview_trend_list(
    chart: UniformList,
    scroll: &UniformListScrollHandle,
    focus: &FocusHandle,
    row_height: Pixels,
    viewport: Pixels,
    cx: &mut Context<Board>,
) -> Stateful<Div> {
    let hover_focus = focus.clone();
    let wheel_focus = focus.clone();
    let handle = scroll.0.borrow().base_handle.clone();
    let keys = handle.clone();
    div()
        .id("overview-trend-list")
        .relative()
        .h(viewport)
        .role(Role::ScrollView)
        .track_focus(focus)
        .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
        .on_hover(move |inside, w, cx| {
            if !inside && hover_focus.is_focused(w) {
                w.blur(cx);
            }
        })
        .on_scroll(cx.listener(move |_, event: &ScrollEvent, w, cx| {
            let pos = handle.offset();
            match trend_wheel(
                wheel_focus.is_focused(w),
                pos.y,
                handle.max_offset().y,
                row_height,
                event.delta,
            ) {
                TrendWheel::Page => {}
                TrendWheel::Release => w.blur(cx),
                TrendWheel::Chart(y) => {
                    handle.set_offset(point(pos.x, y));
                    cx.stop_propagation();
                    cx.notify();
                }
            }
        }))
        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, w, cx| {
            let pos = keys.offset();
            let bottom = -keys.max_offset().y;
            let y = match event.keystroke.key.as_str() {
                "up" => pos.y + row_height,
                "down" => pos.y - row_height,
                "pageup" => pos.y + viewport,
                "pagedown" => pos.y - viewport,
                "home" => px(0.),
                "end" => bottom,
                "escape" => {
                    w.blur(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => return,
            };
            keys.set_offset(point(pos.x, y.clamp(bottom, px(0.))));
            cx.stop_propagation();
            cx.notify();
        }))
        // Disable UniformList's automatic wheel listener. The tracked offset
        // still drives virtualized rows and the independently draggable thumb.
        .child(chart.track_scroll(scroll).overflow_hidden())
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right(-PANEL_INSET)
                .w(Scrollbar::width())
                .child(
                    Scrollbar::vertical(scroll)
                        .viewport_from_layout()
                        .mode(ScrollbarMode::Always),
                ),
        )
}

fn master_width(available: f32, split: f32) -> f32 {
    let preferred = if split > 0. {
        split
    } else {
        ((available - 20.) * 0.39).max(320.)
    };
    preferred.clamp(294., (available - SPLITTER - 373.).max(294.))
}

fn palette(key: &str) -> Hsla {
    let i = key.bytes().fold(5381usize, |a, b| {
        a.wrapping_mul(33).wrapping_add(b as usize)
    });
    rgb([
        0x4178da, 0x0aafa0, 0x8662d8, 0xf0a232, 0x15a2d7, 0xe26c80, 0x57a253, 0x637094, 0xdf8651,
        0x6168da,
    ][i % 10])
    .into()
}
fn model_id(v: &Value) -> &str {
    v["model"].as_str().unwrap_or_else(|| txt(&v["key"]))
}
fn model_label(r: &Value) -> String {
    let mut label = display(r);
    if r["fast_calls"].as_u64().is_some_and(|n| n > 0) {
        label.push_str(" (fast)");
    }
    label
}
fn names(v: &Value, key: &str) -> String {
    rows(v, key)
        .iter()
        .map(display)
        .collect::<Vec<_>>()
        .join(" · ")
}
impl Board {
    fn session_matches(&self, item: &Value) -> bool {
        let query = self.search_text.as_str();
        if query.is_empty() {
            return true;
        }
        std::iter::once(item).chain(rows(item, "members")).any(|m| {
            let mut terms = vec![
                self.session_title(m),
                txt(&m["key"]).into(),
                txt(&m["title"]).into(),
            ];
            if m["is_sidechat"] == true {
                terms.extend(["sidechat".into(), self.t("sidechat")]);
            }
            for k in ["projects", "models", "project_entries", "model_entries"] {
                terms.extend(rows(m, k).iter().map(|e| {
                    if e.is_string() {
                        txt(e).into()
                    } else {
                        display(e)
                    }
                }));
            }
            terms.join(" ").to_lowercase().contains(query)
        })
    }
    fn session_title(&self, r: &Value) -> String {
        if r["title_generated"] == true {
            self.labels.fill(
                "session",
                &[("id", txt(&r["key"]).chars().take(12).collect())],
            )
        } else {
            display(r)
        }
    }
    fn usage_row(&self, r: &Value, spec: &[Spec]) -> Row {
        let cells = spec
            .iter()
            .map(|&(k, _, _)| {
                let v = &r[k];
                match k {
                    "key" => Cell::from(
                        r["label"]
                            .as_str()
                            .or_else(|| v.as_str())
                            .unwrap_or("—")
                            .to_owned(),
                    )
                    .number(stamp(v).map(|d| d.timestamp() as f64)),
                    "title" => {
                        let name = self.session_title(r);
                        let projects = names(r, "project_entries");
                        let mut extra =
                            vec![name.clone(), txt(&r["key"]).to_string(), projects.clone()];
                        if r["is_sidechat"] == true {
                            extra.push(self.t(if r["parent_unknown"] == true {
                                "sidechatParentUnknown"
                            } else {
                                "sidechat"
                            }))
                        } else if r["parent_unknown"] == true {
                            extra.push(self.t("subagentParentUnknown"))
                        }
                        Cell::from(name).secondary(projects).note(extra.join("\n"))
                    }
                    "project" => Cell::from(display(r))
                        .secondary(txt(&r["path"]).into())
                        .note(txt(&r["path"]).into()),
                    "model" => match r["model_id"].as_str() {
                        // Individual requests already have a separate tier column.
                        Some(id) => Cell::from(display(r)).swatch(palette(id)),
                        None => Cell::from(model_label(r)).swatch(palette(model_id(r))),
                    },
                    "models" => names(r, "model_entries").into(),
                    "timestamp" | "last_activity" => Cell::from(self.date(v))
                        .number(stamp(v).map(|d| d.timestamp_millis() as f64)),
                    "service_tier" => {
                        let (label, tone) = match txt(v) {
                            "priority" => ("fast", Tone::Blue),
                            "standard" => ("standard", Tone::Green),
                            _ => ("unknown", Tone::Muted),
                        };
                        Cell::from(self.t(label)).badge(tone)
                    }
                    "price_snapshot" => {
                        if v.is_null() {
                            return Cell::from(self.t("noSnapshot")).badge(Tone::Muted);
                        }
                        let source = match txt(&v["source"]) {
                            "override" => "usage:manualOverride",
                            "bundled" => "bundledPrices",
                            "openai_docs" => "officialDocumentationCache",
                            "models_dev" => "modelsDevCache",
                            _ => "savedPrices",
                        };
                        Cell::from(self.t(if v["inferred"] == true {
                            "backfilledAtFirstCollection"
                        } else {
                            "priceSavedAtTheTime"
                        }))
                        .badge(if v["inferred"] == true {
                            Tone::Muted
                        } else {
                            Tone::Green
                        })
                        .note(format!(
                            "{} · {}\n{}",
                            self.t(source),
                            txt(&v["price_date"]),
                            self.date(&v["observed_at"])
                        ))
                    }
                    "output_tokens_per_second" => {
                        let details = self.labels.fill(
                            "timedCallsDetail",
                            &[
                                ("timed", count(&r["timed_calls"])),
                                ("total", count(&r["calls"])),
                                (
                                    "percent",
                                    format!("{:.1}", num(&r["timing_coverage_percent"])),
                                ),
                            ],
                        );
                        let work = self.labels.fill(
                            "estimatedWorkDetail",
                            &[(
                                "value",
                                format!("{:.2}", num(&r["estimated_work_seconds"]) / 60.),
                            )],
                        );
                        Cell::from(
                            v.as_f64()
                                .map(|n| format!("{n:.1} token/s"))
                                .unwrap_or("—".into()),
                        )
                        .number(v.as_f64())
                        .note(
                            [
                                self.t("outputSpeedDescription"),
                                work,
                                details,
                                self.t("outputSpeedCaveat"),
                            ]
                            .join("\n"),
                        )
                    }
                    "api_usd_known" => cost_cell(r, &self.labels),
                    _ if k.ends_with("percent") => Cell::from(percent(v)).number(v.as_f64()),
                    _ => Cell::from(count(v)).number(v.as_f64()),
                }
            })
            .collect();
        Row::new(cells)
    }
    pub fn sessions(&self) -> Vec<Row> {
        let mut out = vec![];
        for group in rows(self.get(Slot::Sessions), "sessions")
            .iter()
            .filter(|r| self.session_matches(r))
        {
            let key = txt(&group["key"]).to_string();
            let expanded = self.expanded.contains(&key);
            let mut row = self
                .usage_row(group, SESSIONS)
                .action(Pick::Session(key.clone(), false));
            let children = group["has_children"] == true;
            if children {
                row.expand = Some((key.clone(), expanded));
            }
            out.push(row);
            if children && expanded {
                for member in rows(group, "members") {
                    let id = txt(&member["key"]);
                    let mut row = self
                        .usage_row(member, SESSIONS)
                        .action(Pick::Session(id.into(), true));
                    let depth = num(&member["depth"]).clamp(1., 8.) as usize;
                    row.depth = depth;
                    let title = if id == key {
                        self.labels
                            .fill("self", &[("title", self.session_title(member))])
                    } else {
                        self.session_title(member)
                    };
                    row.cells[0].text = title;
                    out.push(row);
                }
            }
        }
        out
    }
    fn kpis(&self, total: &Value, w: &Window, cx: &App) -> Div {
        let n = num(&total["input_tokens"]);
        let rate = if n > 0. {
            num(&total["cached_input_tokens"]) / n * 100.
        } else {
            0.
        };
        let mut strip = panel_frame(row(), cx)
            .items_start()
            .gap(PANEL_INSET)
            .flex_shrink_0()
            .w_full()
            .p(PANEL_INSET);
        let unpriced = num(&total["unknown_price_calls"]) > 0.;
        let partial = unpriced && !missing(total, COST.0);
        let metrics = [
            (
                "totalInput",
                "input_tokens",
                accent(cx),
                self.labels.fill(
                    "uncachedShort",
                    &[("n", short(&total["uncached_input_tokens"]))],
                ),
            ),
            (
                "usage:cachedInput",
                "cached_input_tokens",
                color(cx, 0x087457, 0x68dfbe),
                self.labels
                    .fill("ofInput", &[("percent", format!("{rate:.1}"))]),
            ),
            (
                "totalOutput",
                "output_tokens",
                color(cx, 0x7754b2, 0xc4adff),
                self.labels.fill(
                    "reasoningShort",
                    &[("n", short(&total["reasoning_output_tokens"]))],
                ),
            ),
            (
                "tableAmount",
                "api_usd_known",
                if unpriced { warning(cx) } else { accent(cx) },
                format!(
                    "{}  {}",
                    self.t(if partial {
                        "shortPartial"
                    } else {
                        "priceCoverage"
                    }),
                    percent(&total["price_coverage_percent"])
                ),
            ),
            (
                "fastCalls",
                "fast_calls",
                cx.theme().foreground,
                format!(
                    "{}  {}",
                    self.t("tierShort"),
                    percent(&total["tier_coverage_percent"])
                ),
            ),
        ]
        .map(|(label, key, color, sub)| {
            let value = if key == COST.0 {
                price_label(total, key, &self.t("unknown"))
            } else {
                short(&total[key])
            };
            (label, key, color, sub, value)
        });
        // Keep all five figures at the same size, including long USD values.
        let inner = content_width(w) - 2. - (metrics.len() + 1) as f32 * f32::from(PANEL_INSET);
        let slot = inner / metrics.len() as f32;
        let size = [22., 20., 18., 16.]
            .into_iter()
            .find(|&size| {
                metrics
                    .iter()
                    .all(|m| text_width(w, m.4.clone(), size, FontWeight::SEMIBOLD) <= slot)
            })
            .unwrap_or(14.);
        for (i, (label, key, color, sub, value)) in metrics.into_iter().enumerate() {
            let extra = if key == "fast_calls" {
                format!("{} Token", count(&total["fast_tokens"]))
            } else if key == "api_usd_known" {
                value.clone()
            } else {
                count(&total[key])
            };
            let pricing = key == COST.0;
            let name = if pricing && unpriced {
                row()
                    .gap_1()
                    .child(
                        svg()
                            .path("report/error_circle.svg")
                            .size(px(16.))
                            .text_color(warning(cx)),
                    )
                    .child(note(self.t(label), cx).text_color(warning(cx)))
            } else {
                note(self.t(label), cx)
            };
            let tip = if pricing {
                format!(
                    "{}\n{extra}\n{} {}",
                    self.t("apiEquivalentCost"),
                    self.t("priceCoverage"),
                    percent(&total["price_coverage_percent"])
                )
            } else {
                format!("{extra}\n{sub}")
            };
            strip = strip.child(hint(
                ("kpi", i),
                metric(name, value, color, sub, size, cx),
                tip,
            ));
        }
        strip
    }
    fn trends(&self, slot: Slot, width: f32, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let projects = slot == Slot::Projects;
        let report = self.get(slot);
        let key = if projects {
            "projects"
        } else {
            self.prefs.range.grain()
        };
        let items = rows(report, key);
        let keys = ["total_tokens", "api_usd_known"];
        let peaks = keys.map(|k| items.iter().map(|r| num(&r[k])).fold(0.000001, f64::max));
        let layout = TrendLayout::new(width, projects, self.prefs.range.hourly);
        let stacked = layout.stacked;
        let (height, visible) = if stacked { (76., 4) } else { (28., 9) };
        let top = if stacked {
            row()
                .gap_2()
                .child(title(self.t(if projects { "project" } else { "date" })))
                .child(note(
                    format!("{}  ·  {}", self.t("totalToken"), self.t("tableAmount")),
                    cx,
                ))
        } else {
            row()
                .gap(PANEL_INSET)
                .child(div().w(px(layout.label)))
                .children(
                    ["totalToken", "tableAmount"].map(|k| div().flex_1().child(title(self.t(k)))),
                )
        };
        let chart = uniform_list(
            format!("trend-{slot:?}-{key}-{stacked}"),
            items.len(),
            cx.processor(move |view, range: std::ops::Range<usize>, _, cx| {
                let items = rows(view.get(slot), key);
                range
                    .filter_map(|i| {
                        let idx = if projects {
                            i
                        } else {
                            items.len().checked_sub(i + 1)?
                        };
                        let v = items.get(idx)?;
                        let date = if projects {
                            display(v)
                        } else {
                            v["label"].as_str().unwrap_or_else(|| txt(&v["key"])).into()
                        };
                        let label = div().truncate().child(date.clone());
                        let mut line = if stacked {
                            col().gap_1().py_1()
                        } else {
                            row().gap(PANEL_INSET)
                        }
                        .id(("trend", i))
                        .w_full()
                        .h(px(height))
                        .text_size(px(12.))
                        .rounded(CONTROL_RADIUS)
                        .hover({
                            let color = subtle(cx);
                            move |s| s.bg(color)
                        })
                        .child(hint(
                            "trend-label",
                            label
                                .when(!stacked, |d| d.w(px(layout.label)).flex_shrink_0())
                                .when(stacked, |d| d.w_full().font_weight(FontWeight::SEMIBOLD)),
                            date,
                        ));
                        if projects {
                            let k = txt(&v["key"]).to_owned();
                            if view.project.as_ref() == Some(&k) {
                                line = line.bg(subtle(cx));
                            }
                            line =
                                line.cursor_pointer()
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.pick(Pick::Project(k.clone()), w, cx)
                                    }));
                        }
                        for (metric, key) in keys.iter().copied().enumerate() {
                            let mut bar = row()
                                .flex_1()
                                .h(px(10.))
                                .rounded_sm()
                                .overflow_hidden()
                                .bg(color(cx, 0xecf0f6, 0x2a3443));
                            for (j, m) in rows(v, "models").iter().enumerate() {
                                if num(&m[key]) <= 0. {
                                    continue;
                                }
                                let fraction = (num(&m[key]) / peaks[metric]).clamp(0., 1.) as f32;
                                let amount = if metric == 0 {
                                    count(&m[key])
                                } else {
                                    price_label(m, key, &view.t("unknown"))
                                };
                                bar = bar.child(hint(
                                    ("part", j * 2 + metric),
                                    div()
                                        .flex_shrink_0()
                                        .h_full()
                                        .w(relative(fraction))
                                        .bg(palette(model_id(m))),
                                    format!(
                                        "{}   {amount}  ·  {}",
                                        display(m),
                                        percent(&m["price_coverage_percent"])
                                    ),
                                ));
                            }
                            let amount = if metric == 0 {
                                short(&v[key])
                            } else {
                                price_label(v, key, &view.t("unknown"))
                            };
                            let tip = if metric != 0
                                && num(&v["unknown_price_calls"]) > 0.
                                && !missing(v, key)
                            {
                                format!(
                                    "{amount}\n{} · {}",
                                    view.t("partialCost"),
                                    percent(&v["price_coverage_percent"])
                                )
                            } else {
                                amount.clone()
                            };
                            let partial = metric == 1 && num(&v["unknown_price_calls"]) > 0.;
                            let value_width = if metric == 0 && !stacked {
                                66.
                            } else {
                                AMOUNT_WIDTH
                            };
                            line = line.child(
                                row()
                                    .gap_1()
                                    .flex_1()
                                    .min_w_0()
                                    .when(stacked, |d| {
                                        d.w_full().child(
                                            note(if metric == 0 { "Token" } else { "USD" }, cx)
                                                .w(px(42.)),
                                        )
                                    })
                                    .child(bar)
                                    .child(hint(
                                        ("total", metric),
                                        row()
                                            .w(px(value_width))
                                            .flex_shrink_0()
                                            .justify_end()
                                            .gap_1()
                                            .when(partial, |d| {
                                                d.text_color(warning(cx)).child(
                                                    svg()
                                                        .path("report/error_circle.svg")
                                                        .size(px(14.))
                                                        .text_color(warning(cx)),
                                                )
                                            })
                                            .child(div().truncate().child(amount)),
                                        tip,
                                    )),
                            );
                        }
                        Some(line)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .size_full();
        let mut chart_box = panel(cx).child(top);
        if items.is_empty() {
            return chart_box.child(note(self.t("noRecordsInThisDateRange"), cx));
        }
        let viewport = px(height) * items.len().min(visible);
        let mut tip = "moreTrends";
        let mut active = false;
        if slot == Slot::Summary && items.len() > visible {
            let (scroll, focus) = w
                .use_keyed_state(format!("overview-trends-{key}"), cx, |_, cx| {
                    (
                        UniformListScrollHandle::new(),
                        cx.focus_handle().tab_stop(true),
                    )
                })
                .read(cx)
                .clone();
            active = focus.is_focused(w);
            tip = if active {
                "trendScrolling"
            } else {
                "trendClick"
            };
            chart_box = chart_box
                .when(active, |panel| panel.border_color(accent(cx)))
                .child(
                    overview_trend_list(chart, &scroll, &focus, px(height), viewport, cx)
                        .aria_label(format!(
                            "{} · {}",
                            self.t("totalToken"),
                            self.t("tableAmount")
                        ))
                        .when(!active, |list| list.cursor_pointer()),
                );
        } else {
            chart_box = chart_box.child(div().h(viewport).child(chart));
        }
        if items.len() > visible {
            let message = self
                .labels
                .fill(tip, &[("count", count(&(items.len() as u64).into()))]);
            chart_box =
                chart_box.child(note(message, cx).when(active, |d| d.text_color(accent(cx))));
        }
        let mut legend = row().flex_wrap().gap_3();
        for m in rows(report, "models") {
            legend = legend.child(
                row()
                    .gap_1()
                    .child(div().size(px(8.)).rounded_full().bg(palette(model_id(m))))
                    .child(note(display(m), cx)),
            );
        }
        chart_box.child(legend)
    }
    fn no_usage(&self, cx: &mut Context<Self>) -> Div {
        let all = self.prefs.range.days == Some(0);
        panel(cx)
            .child(title(self.t("noRecordsInThisDateRange")))
            .child(
                row()
                    .gap_2()
                    .when(!all, |d| {
                        d.child(btn(
                            "empty-all",
                            self.t("showAllDates"),
                            false,
                            cx,
                            |v, w, cx| v.shortcut(0, w, cx),
                        ))
                    })
                    .child(div().id("empty-scan").child(self.scan_button(cx))),
            )
    }
    pub fn overview(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let data = self.get(Slot::Summary);
        if data.is_null() {
            return self.loading(Slot::Summary, cx);
        }
        if num(&data["total"]["calls"]) == 0. {
            return self.no_usage(cx);
        }
        let models = rows(data, "models_by_tier");
        let table = self.grid(
            "models",
            self.t("usageByModel"),
            MODELS,
            || models.iter().map(|m| self.usage_row(m, MODELS)).collect(),
            w,
            cx,
        );
        col().flex_1().min_h_0().child(
            scroller("overview")
                .child(self.kpis(&data["total"], w, cx))
                .child(self.trends(Slot::Summary, content_width(w), w, cx))
                .child(table),
        )
    }
    pub fn export_csv(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let period = &self.prefs.range;
        let csv = Range::parse(&self.prefs.report_params(), self.tz.name()).and_then(|range| {
            codex_report::csv::export(&range, period.grain(), self.get(Slot::Summary))
        });
        let (name, data) = match csv {
            Ok(v) => v,
            Err(e) => {
                self.error(None, e.to_string(), cx);
                return;
            }
        };
        let prompt = cx.prompt_for_new_path(&self.host.service.config.data, Some(&name));
        cx.spawn_in(w, async move |weak, cx| {
            let output = prompt.await.map_err(anyhow::Error::from).and_then(|x| x);
            let _ = weak.update_in(cx, |v, w, cx| match output {
                Ok(Some(path)) => v.start(Slot::Export, Job::Export(path, data), w, cx),
                Err(e) => {
                    v.error(None, e.to_string(), cx);
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }
    pub fn ledger(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let hourly = self.prefs.range.hourly;
        let items = rows(self.get(Slot::Summary), self.prefs.range.grain());
        if self.get(Slot::Summary).is_null() {
            return self.loading(Slot::Summary, cx);
        }
        if items.is_empty() {
            return self.no_usage(cx);
        }
        self.grid(
            "ledger",
            self.t(if hourly {
                "hourlyLedger"
            } else {
                "dailyLedger"
            }),
            DAYS,
            || items.iter().map(|r| self.usage_row(r, DAYS)).collect(),
            w,
            cx,
        )
    }
    pub fn loading(&self, slot: Slot, cx: &App) -> Div {
        panel(cx).child(note(
            self.t(if self.results.pending(slot) {
                "loading"
            } else {
                "noData"
            }),
            cx,
        ))
    }
    pub fn explorer(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let sessions = self.prefs.page == Page::Sessions;
        let slot = if sessions {
            Slot::Session
        } else {
            Slot::Project
        };
        let master = if sessions {
            Slot::Sessions
        } else {
            Slot::Projects
        };
        if self.get(master).is_null() {
            return self.loading(master, cx);
        }
        let items = rows(
            self.get(master),
            if sessions { "sessions" } else { "projects" },
        );
        if items.is_empty() {
            return self.no_usage(cx);
        }
        if sessions
            && !self.search_text.is_empty()
            && !items.iter().any(|r| self.session_matches(r))
        {
            return panel(cx)
                .child(
                    row()
                        .gap_2()
                        .child(note(self.t("search"), cx))
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.search).cleanable(true)),
                        )
                        .child(btn(
                            "clear-search",
                            self.t("clearSearch"),
                            false,
                            cx,
                            |v, w, cx| crate::board::assign(&v.search, String::new(), w, cx),
                        )),
                )
                .child(title(self.t("noMatches")));
        }
        let available = content_width(w);
        let width = master_width(available, self.prefs.split);
        let detail_width = if self.detail_only {
            available
        } else {
            available - width - SPLITTER
        };
        let mut left = col().w(px(width)).h_full().min_w_0().gap_3();
        if sessions {
            left = left
                .child(
                    row().gap_2().child(note(self.t("search"), cx)).child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.search).cleanable(true)),
                    ),
                )
                .child(self.grid(
                    "sessions",
                    self.t("sessionUsageRanking"),
                    SESSIONS,
                    || self.sessions(),
                    w,
                    cx,
                ));
        } else {
            left = left.child(self.grid(
                "projects",
                self.t("projectSummary"),
                PROJECTS,
                || {
                    items
                        .iter()
                        .map(|r| {
                            self.usage_row(r, PROJECTS)
                                .action(Pick::Project(txt(&r["key"]).into()))
                        })
                        .collect()
                },
                w,
                cx,
            ));
        }
        let data = self.get(slot);
        let item = &data[if sessions { "session" } else { "project" }];
        let name = if sessions {
            self.session_title(item)
        } else {
            display(item)
        };
        let caption = if sessions {
            self.t(if data["scope"] == "tree" && item["has_children"] == true {
                "sessionTotal"
            } else {
                "ownUsage"
            })
        } else {
            txt(&item["path"]).into()
        };
        let header = row()
            .flex_shrink_0()
            .gap_2()
            .justify_between()
            .child(hint(
                "detail-title",
                div()
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name.clone()),
                format!("{name}\n{caption}"),
            ))
            .child(btn(
                "expand",
                self.t(if self.detail_only { "split" } else { "expand" }),
                false,
                cx,
                |v, _, _| v.detail_only = !v.detail_only,
            ));
        let mut right = col().h_full().min_w_0().flex_1().gap_2().child(header);
        let mut body = scroller(if sessions {
            "session-detail"
        } else {
            "project-detail"
        });
        if data.is_null() {
            body = body.child(self.loading(slot, cx));
        } else {
            let t = &data["total"];
            let partial = num(&t["unknown_price_calls"]) > 0. && !missing(t, COST.0);
            let mut summary =
                row()
                    .flex_wrap()
                    .gap_x_3()
                    .gap_y_1()
                    .child(note(
                        format!("{} {}", count(&t["calls"]), self.t("calls")),
                        cx,
                    ))
                    .child(note(format!("{} Token", count(&t["total_tokens"])), cx))
                    .child(
                        note(price_label(t, COST.0, &self.t("unknown")), cx)
                            .text_color(if partial { warning(cx) } else { accent(cx) }),
                    )
                    .child(note(
                        format!(
                            "Fast {}",
                            price_label(t, "fast_surcharge_usd", &self.t("unknown"))
                        ),
                        cx,
                    ));
            if partial {
                summary = summary.child(note(self.t("shortPartial"), cx).text_color(warning(cx)));
            }
            for (label, key) in [
                ("priceCoverage", "price_coverage_percent"),
                ("tierCoverage", "tier_coverage_percent"),
            ] {
                summary =
                    summary.child(note(format!("{} {}", self.t(label), percent(&t[key])), cx));
            }
            let summary = col()
                .flex_shrink_0()
                .gap_1()
                .when(!caption.is_empty(), |d| {
                    d.child(hint(
                        "detail-caption",
                        note(caption.clone(), cx)
                            .truncate()
                            .w_full()
                            .flex_shrink_0(),
                        caption,
                    ))
                })
                .child(summary);
            body = body
                .child(summary)
                .child(self.trends(slot, detail_width, w, cx));
            if sessions {
                body = body.child(self.grid(
                    "requests",
                    self.t("sessionDetail"),
                    REQUESTS,
                    || {
                        rows(data, "requests")
                            .iter()
                            .map(|r| self.usage_row(r, REQUESTS))
                            .collect()
                    },
                    w,
                    cx,
                ));
            } else {
                body = body
                    .child(self.grid(
                        "projectDays",
                        self.t("projectUsageTrend"),
                        DAYS,
                        || {
                            rows(data, self.prefs.range.grain())
                                .iter()
                                .map(|r| self.usage_row(r, DAYS))
                                .collect()
                        },
                        w,
                        cx,
                    ))
                    .child(self.trends(Slot::Projects, detail_width, w, cx));
            }
        }
        right = right.child(body);
        let focus = accent(cx);
        let tip = self.t("resizePane");
        let split = row()
            .id("splitter")
            .cursor_col_resize()
            .w(px(SPLITTER))
            .h_full()
            .flex_shrink_0()
            .justify_center()
            .role(Role::Splitter)
            .aria_label(tip.clone())
            .aria_numeric_value(width.into())
            .focusable()
            .tab_index(0)
            .focus_visible(move |s| s.border_2().border_color(focus))
            .when(self.split_drag, |d| d.bg(subtle(cx)))
            .hover({
                let hover = subtle(cx);
                move |s| s.bg(hover)
            })
            .child(
                div()
                    .w(px(2.))
                    .h(px(32.))
                    .rounded_full()
                    .bg(if self.split_drag {
                        focus
                    } else {
                        muted(cx).opacity(0.6)
                    }),
            )
            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
            .on_key_down(cx.listener(move |v, e: &KeyDownEvent, _, cx| {
                v.prefs.split = match e.keystroke.key.as_str() {
                    "left" => master_width(available, width - 16.),
                    "right" => master_width(available, width + 16.),
                    "home" => 0.,
                    _ => return,
                };
                cx.stop_propagation();
                v.save();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    v.split_drag = true;
                    cx.notify();
                }),
            );
        row()
            .flex_1()
            .min_h_0()
            .w_full()
            .when(!self.detail_only, |d| d.child(left).child(split))
            .child(right)
            .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, w, cx| {
                if v.split_drag && e.pressed_button == Some(MouseButton::Left) {
                    v.prefs.split = master_width(
                        content_width(w),
                        (f32::from(e.position.x - SIDEBAR_WIDTH - PAGE_INSET) - SPLITTER * 0.5)
                            .max(1.),
                    );
                    cx.notify();
                } else if v.split_drag {
                    v.split_drag = false;
                    v.save();
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    if v.split_drag {
                        v.split_drag = false;
                        v.save();
                        cx.notify();
                    }
                }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{COST, DAYS, Labels, MODELS, PROJECTS, REQUESTS, SESSIONS, cost_cell, model_label};
    use super::{TrendWheel::*, trend_wheel};
    use gpui_kit::{ScrollDelta, point, px};

    #[test]
    fn overview_wheel_only_scrolls_an_activated_chart_until_its_edge() {
        let row = px(28.);
        let max = row * (87usize - 9);
        let down = ScrollDelta::Lines(point(0., -3.));
        let up = ScrollDelta::Lines(point(0., 3.));
        assert_eq!(trend_wheel(false, px(0.), max, row, down), Page);
        assert_eq!(trend_wheel(true, px(0.), px(0.), row, down), Page);
        assert_eq!(trend_wheel(true, px(0.), max, row, down), Chart(px(-84.)));
        assert_eq!(trend_wheel(true, -max + row, max, row, down), Chart(-max));
        assert_eq!(trend_wheel(true, -max, max, row, down), Release);
        assert_eq!(trend_wheel(false, -max, max, row, up), Page);
        assert_eq!(trend_wheel(true, -row, max, row, up), Chart(px(0.)));
        assert_eq!(trend_wheel(true, px(0.), max, row, up), Release);
    }

    #[test]
    fn overview_preserves_precise_wheel_steps_and_ignores_horizontal_input() {
        let scroll = |x, y| {
            trend_wheel(
                true,
                px(-28.),
                px(200.),
                px(28.),
                ScrollDelta::Pixels(point(px(x), px(y))),
            )
        };
        assert_eq!(scroll(0., -2.5), Chart(px(-30.5)));
        assert_eq!(scroll(0.5, 1.25), Chart(px(-26.75)));
        assert_eq!(scroll(8., 0.5), Page);
        assert_eq!(scroll(0., 0.), Page);
    }

    #[test]
    fn trend_tracks_remain_comparable_after_drag_or_resize() {
        use super::{SPLITTER, TrendLayout, master_width};
        for (window, split, stacked) in [(960., 0., true), (1340., 620., true), (1340., 0., false)]
        {
            let available = window - 185. - 40.;
            let card = available - master_width(available, split) - SPLITTER;
            assert_eq!(TrendLayout::new(card, false, false).stacked, stacked);
        }
        assert!(TrendLayout::new(552., false, false).stacked);
        assert!(!TrendLayout::new(553., false, false).stacked);
        assert!(TrendLayout::new(553., false, true).stacked);
        assert!(TrendLayout::new(597., true, false).stacked);
        assert!(!TrendLayout::new(598., true, false).stacked);
    }
    #[test]
    fn saved_split_cannot_starve_either_pane_at_minimum_width() {
        let available = 960. - f32::from(super::SIDEBAR_WIDTH + super::PAGE_INSET * 2.);
        for saved in [0., 1., 294., 320., 620., f32::MAX] {
            let left = super::master_width(available, saved);
            assert!(left >= 294.);
            let detail = available - left - super::SPLITTER;
            assert!(detail >= 373.);
            let track =
                detail - 2. * (1. + f32::from(super::PANEL_INSET)) - 42. - 8. - super::AMOUNT_WIDTH;
            assert!(track >= super::TRACK_MIN);
        }
    }
    #[test]
    fn only_fast_model_rows_get_the_suffix() {
        let mut row = serde_json::json!({"display_name":"GPT-5.4","fast_calls":0});
        assert_eq!(model_label(&row), "GPT-5.4");
        row["fast_calls"] = 3.into();
        assert_eq!(model_label(&row), "GPT-5.4 (fast)");
    }

    #[test]
    fn model_breakdown_has_one_call_count() {
        let keys: Vec<_> = MODELS.iter().map(|col| col.0).collect();
        assert!(keys.contains(&"calls"));
        assert!(!keys.contains(&"fast_calls"));
    }

    #[test]
    fn usage_tables_have_one_inclusive_amount_column() {
        for spec in [MODELS, DAYS, PROJECTS, SESSIONS, REQUESTS] {
            assert!(spec.contains(&COST));
            assert!(!spec.iter().any(|col| col.0 == "fast_surcharge_usd"));
        }
    }

    #[test]
    fn fast_fee_is_included_in_the_total_and_does_not_affect_sorting() {
        let labels = Labels::new("zh");
        let mut row = serde_json::json!({"api_usd_known":2.5,"fast_surcharge_usd":1.5});
        let fast = cost_cell(&row, &labels);
        assert_eq!(fast.text, "$2.5000");
        assert_eq!(fast.value, Some(2.5));
        assert!(fast.hint.contains(&labels.get("fastSurchargeDescription")));
        row["fast_surcharge_usd"] = 0.into();
        let regular = cost_cell(&row, &labels);
        assert!(regular.hint.is_empty());
        assert_eq!(regular.value, fast.value);
    }

    #[test]
    fn unconfirmed_fast_prices_explain_standard_rate_fallbacks() {
        let labels = Labels::new("zh");
        let row = serde_json::json!({
            "api_usd_known": 1.25, "priced_calls": 1, "unknown_price_calls": 1,
            "fast_standard_fallback_calls": 1, "unknown_fast_price_calls": 1,
            "fast_surcharge_usd": 0.
        });
        let price = cost_cell(&row, &labels);
        assert_eq!(price.value, Some(1.25));
        assert_eq!(price.hint.matches("缺少").count(), 1);
        assert!(price.hint.contains("1 次 Fast 调用缺少"));
        assert!(price.hint.contains("1 次 Fast 调用按 Standard 基价暂估"));
    }
}
