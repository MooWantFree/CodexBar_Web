use crate::{Board, grid::*, locale::Labels, model::*, view::*};
use codex_report::range::Range;
use gpui_kit::{
    component::{ActiveTheme, Disableable, input::Input},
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
    fn kpis(&self, total: &Value, cx: &App) -> Div {
        let n = num(&total["input_tokens"]);
        let rate = if n > 0. {
            num(&total["cached_input_tokens"]) / n * 100.
        } else {
            0.
        };
        let mut strip = row()
            .gap_4()
            .flex_shrink_0()
            .w_full()
            .p_4()
            .bg(cx.theme().background)
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border);
        for (i, (label, key, color, sub)) in [
            (
                "totalInput",
                "input_tokens",
                accent(cx),
                self.labels.fill(
                    "usage:uncachedInput",
                    &[("count", short(&total["uncached_input_tokens"]))],
                ),
            ),
            (
                "usage:cachedInput",
                "cached_input_tokens",
                rgb(0x19a090).into(),
                self.labels
                    .fill("ofInput", &[("percent", format!("{rate:.1}"))]),
            ),
            (
                "totalOutput",
                "output_tokens",
                rgb(0x9877dd).into(),
                self.labels.fill(
                    "includingReasoning",
                    &[("count", short(&total["reasoning_output_tokens"]))],
                ),
            ),
            (
                "apiEquivalentCost",
                "api_usd_known",
                rgb(0xd48a28).into(),
                format!(
                    "{}  {}",
                    self.t("priceCoverage"),
                    percent(&total["price_coverage_percent"])
                ),
            ),
            (
                "fastCalls",
                "fast_calls",
                cx.theme().foreground,
                format!(
                    "{}  {}",
                    self.t("tierCoverage"),
                    percent(&total["tier_coverage_percent"])
                ),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let value = if key == "api_usd_known" {
                price_label(total, key, &self.t("unknown"))
            } else {
                short(&total[key])
            };
            let extra = if key == "fast_calls" {
                format!("{} Token", count(&total["fast_tokens"]))
            } else if key == "api_usd_known" {
                value.clone()
            } else {
                count(&total[key])
            };
            strip = strip.child(hint(
                ("kpi", i),
                metric(note(self.t(label), cx), value, color, sub.clone(), cx),
                format!("{extra}\n{sub}"),
            ));
        }
        strip
    }
    fn trends(&self, slot: Slot, cx: &mut Context<Self>) -> Div {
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
        let mut top = row()
            .gap_4()
            .child(div().w(px(if projects { 140. } else { 95. })));
        for k in ["totalToken", "apiEquivalentCost"] {
            top = top.child(div().flex_1().child(title(self.t(k))));
        }
        let chart = uniform_list(
            format!("trend-{slot:?}-{key}"),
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
                        let mut line = row()
                            .id(("trend", i))
                            .w_full()
                            .h(px(28.))
                            .gap_4()
                            .text_size(px(12.))
                            .rounded_md()
                            .hover({
                                let color = subtle(cx);
                                move |s| s.bg(color)
                            })
                            .child(
                                div()
                                    .w(px(if projects { 140. } else { 95. }))
                                    .truncate()
                                    .child(date),
                            );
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
                                .bg(bg(cx));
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
                            line = line.child(
                                row().gap_1().flex_1().min_w_0().child(bar).child(hint(
                                    ("total", metric),
                                    div()
                                        .w(px(if metric == 0 { 66. } else { 128. }))
                                        .text_right()
                                        .truncate()
                                        .child(amount),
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
        chart_box = chart_box.child(div().h(px((items.len().min(9) * 28) as f32)).child(chart));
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
    pub fn overview(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let data = self.get(Slot::Summary);
        if data.is_null() {
            return self.loading(Slot::Summary, cx);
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
                .child(self.kpis(&data["total"], cx))
                .child(self.trends(Slot::Summary, cx))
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
                self.error = e.to_string();
                return;
            }
        };
        let prompt = cx.prompt_for_new_path(&self.host.service.config.data, Some(&name));
        cx.spawn_in(w, async move |weak, cx| {
            let output = prompt.await.map_err(anyhow::Error::from).and_then(|x| x);
            let _ = weak.update_in(cx, |v, w, cx| match output {
                Ok(Some(path)) => v.start(Slot::Export, Job::Export(path, data), w, cx),
                Err(e) => {
                    v.error = e.to_string();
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
        let max_width = f32::from(w.bounds().size.width) - 245.;
        let width = if self.prefs.split > 0. {
            self.prefs.split.clamp(294., (max_width - 385.).max(294.))
        } else {
            (max_width * 0.39).max(320.)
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
            let items = rows(self.get(master), "projects");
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
            body=body.child(note(format!("{caption}   ·   {} {}   ·   {} Token   ·   {}   ·   Fast {}   ·   {} {}   ·   {} {}",count(&t["calls"]),self.t("calls"),count(&t["total_tokens"]),price_label(t,"api_usd_known",&self.t("unknown")),price_label(t,"fast_surcharge_usd",&self.t("unknown")),self.t("priceCoverage"),percent(&t["price_coverage_percent"]),self.t("tierCoverage"),percent(&t["tier_coverage_percent"])),cx))
                .child(self.trends(slot,cx));
            if sessions {
                let pages = (num(&data["request_count"]) as usize).div_ceil(50);
                let page = self.request_page;
                let changing_page = self.results.pending(slot) && self.changing_request_page();
                let pager = row()
                    .gap_2()
                    .justify_end()
                    .child(
                        btn("back", self.t("previous"), false, cx, |v, w, cx| {
                            v.request_page = v.request_page.saturating_sub(1);
                            v.load_detail(w, cx)
                        })
                        .disabled(page == 0 || changing_page),
                    )
                    .child(note(format!("{} / {}", page + 1, pages.max(1)), cx))
                    .child(
                        btn("next", self.t("next"), false, cx, |v, w, cx| {
                            v.request_page += 1;
                            v.load_detail(w, cx)
                        })
                        .disabled(page + 1 >= pages || changing_page),
                    );
                body = body.child(pager).child(self.grid(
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
                    .child(self.trends(Slot::Projects, cx));
            }
        }
        right = right.child(body);
        let split = div()
            .id("splitter")
            .cursor_col_resize()
            .w(px(12.))
            .h_full()
            .hover({
                let color = subtle(cx);
                move |s| s.bg(color)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, _, _| v.split_drag = true),
            );
        row()
            .flex_1()
            .min_h_0()
            .w_full()
            .when(!self.detail_only, |d| d.child(left).child(split))
            .child(right)
            .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, _, cx| {
                if v.split_drag && e.pressed_button == Some(MouseButton::Left) {
                    v.prefs.split = f32::from(e.position.x) - 210.;
                    cx.notify();
                } else {
                    v.split_drag = false;
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, _| {
                    if v.split_drag {
                        v.split_drag = false;
                        v.save();
                    }
                }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{COST, DAYS, Labels, MODELS, PROJECTS, REQUESTS, SESSIONS, cost_cell, model_label};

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
