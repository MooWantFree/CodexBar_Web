use crate::{Board, grid::*, model::*, view::*};
use chrono::{DateTime, Duration, Utc};
use gpui_kit::{
    component::{ActiveTheme, Disableable, Icon},
    *,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const FULL_ESTIMATE: Spec = ("full", "fullQuotaEstimate", 154.);

fn full_estimate(row: &Value, credit: bool) -> Cell {
    let n = if credit {
        row["credit_estimate"]["full"].as_f64()
    } else {
        row["full_quota_usd"].as_f64()
    };
    let text = n
        .map(|x| {
            if credit {
                format!("{x:.2}")
            } else {
                format!("${x:.4}")
            }
        })
        .unwrap_or_else(|| "—".into());
    Cell::from(text).number(n)
}

impl Board {
    pub fn account_view(&self, cx: &mut Context<Self>) -> Div {
        let q = self.get(Slot::Account);
        let busy = self.results.pending(Slot::Account) || self.results.pending(Slot::Scan);
        let refresh = |cx: &mut Context<Self>| {
            btn(
                "account-refresh",
                self.t(if busy { "reading" } else { "refreshQuota" }),
                false,
                cx,
                |v, w, cx| v.account(true, w, cx),
            )
            .disabled(busy)
        };
        let account = if q["status"] == "ready" {
            q["plan_type"].as_str().unwrap_or("Codex").to_uppercase()
        } else {
            self.t("currentAccount")
        };
        let mut body = if self.quick {
            let mut heading = row().gap_2().child(title(if q["status"] == "ready" {
                self.t("quotaLeft")
            } else {
                account.clone()
            }));
            if q["status"] == "ready" {
                heading = heading.child(
                    div()
                        .rounded_md()
                        .bg(subtle(cx))
                        .px_2()
                        .py(px(2.))
                        .text_color(accent(cx))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(account),
                );
            }
            col().gap_2().child(
                heading
                    .child(div().flex_1())
                    .child(refresh(cx).icon(Icon::default().path("icons/refresh-cw.svg"))),
            )
        } else {
            col().gap_2().p_2().child(title(account))
        };
        if q.is_null() {
            body = body.child(note(
                self.t(if busy {
                    "readingAccountQuota"
                } else {
                    "quotaUnavailable"
                }),
                cx,
            ));
        } else if q["status"] != "ready" {
            let message = self.labels.backend(txt(&q["message"]));
            body = body.child(note(
                if message.is_empty() {
                    self.t("liveQuotaUnavailable")
                } else {
                    message
                },
                cx,
            ));
            if !q["history_fetched_at"].is_null() {
                body = body.child(note(
                    format!(
                        "{} · {}",
                        self.t("localHistory"),
                        self.date(&q["history_fetched_at"])
                    ),
                    cx,
                ));
            }
        } else {
            for (i, item) in rows(q, "windows").iter().enumerate() {
                let left = &item["remaining_percent"];
                let color = if num(left) <= 20. {
                    rgb(0xdf8042).into()
                } else {
                    accent(cx)
                };
                let reset = self.date(&item["resets_at"]);
                let detail = self.labels.fill("resetsAt", &[("time", reset.clone())]);
                body = body
                    .child(
                        row()
                            .justify_between()
                            .gap_1()
                            .child(note(self.labels.window_name(item), cx))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(color)
                                    .child(percent(left)),
                            ),
                    )
                    .child(
                        div().h(px(6.)).rounded_full().bg(cx.theme().border).child(
                            div()
                                .rounded_full()
                                .h_full()
                                .bg(color)
                                .w(relative((num(left) / 100.).clamp(0., 1.) as f32)),
                        ),
                    )
                    .child(hint(
                        ("reset", i),
                        note(
                            format!("{}  {}", self.t("reset"), reset.get(5..16).unwrap_or("—")),
                            cx,
                        ),
                        detail,
                    ));
            }
            if rows(q, "windows").is_empty() && rows(q, "rate_limit_reached_types").is_empty() {
                body = body.child(note(self.t("noPercentageQuotaWasReturned"), cx));
            }
            if q["ordinary_usage_allowed"] == false {
                body = body.child(note(self.t("ordinaryUsageRestricted"), cx));
            }
            for reason in rows(q, "rate_limit_reached_types") {
                let s = match txt(reason) {
                    "workspace_owner_credits_depleted" | "workspace_member_credits_depleted" => {
                        "workspaceCreditsDepleted"
                    }
                    "workspace_owner_usage_limit_reached"
                    | "workspace_member_usage_limit_reached" => "workspaceUsageLimitReached",
                    _ => "rateLimitReached",
                };
                body = body.child(note(self.t(s), cx));
            }
            let cards = rows(q, "reset_credits");
            let n = q["reset_credits_available"].as_f64().map(|n| n as u64);
            if n.unwrap_or(cards.len() as u64) > 0 {
                let now = Utc::now();
                let soon = cards.iter().any(|r| {
                    stamp(&r["expires_at"])
                        .is_some_and(|at| at > now && at <= now + Duration::hours(72))
                });
                body = body.child(btn(
                    "cards",
                    format!(
                        "{}  {} ▾",
                        self.t("resetCards"),
                        n.map_or("?".into(), |n| n.to_string())
                    ),
                    self.show_cards,
                    cx,
                    |v, _, _| v.show_cards = !v.show_cards,
                ));
                if soon {
                    body =
                        body.child(note(self.t("resetExpiringSoon"), cx).text_color(rgb(0xd87932)))
                }
                if self.show_cards {
                    for c in cards {
                        let end = if c["expires_at"].is_null() {
                            self.t(if c["expiry_known"] == true {
                                "noExpirationDate"
                            } else {
                                "expirationDateUnavailable"
                            })
                        } else {
                            self.date(&c["expires_at"])
                        };
                        body = body.child(note(format!("{}   {end}", txt(&c["title"])), cx));
                    }
                    if let Some(n) = n.filter(|n| *n as usize > cards.len()) {
                        body = body.child(note(
                            self.labels.fill(
                                "expirationDatesForResetsAreUnavailable",
                                &[("count", (n as usize - cards.len()).to_string())],
                            ),
                            cx,
                        ))
                    } else if q["reset_credits_details_available"] != true {
                        body = body.child(note(self.t("resetExpirationDatesAreUnavailable"), cx));
                    }
                }
            } else {
                body = body.child(note(
                    if n.is_some() {
                        format!("{}  0", self.t("resetCards"))
                    } else {
                        self.t("resetCountUnknown")
                    },
                    cx,
                ));
            }
        }
        for (field, label) in [
            ("archive_status", "rawQuotaReadingsCouldNotBeSaved"),
            ("reset_history_status", "resetRecordsCouldNotBeSaved"),
            ("value_history_status", "readingHistorySaveError"),
        ] {
            if q[field] == "error" {
                body = body.child(note(self.t(label), cx));
            }
        }
        if self.quick {
            body
        } else {
            body.child(refresh(cx))
        }
    }
    pub fn select_reset(&mut self, time: DateTime<Utc>, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(start) = self.selected_reset.take() {
            if start != time {
                self.prefs.range.between(start, time, self.tz);
                self.prefs.page = Page::Overview;
                self.change_range(w, cx)
            }
        } else {
            self.selected_reset = Some(time)
        }
        cx.notify();
    }
    fn context_label(&self) -> String {
        let q = self.get(Slot::Account);
        let at = if q["status"] == "ready" {
            &q["fetched_at"]
        } else {
            &q["history_fetched_at"]
        };
        let mode = if q["status"] == "ready" {
            self.t("currentAccount")
        } else {
            self.t("localHistory")
        };
        if at.is_null() {
            return self.t("liveQuotaUnavailable");
        }
        [
            mode,
            self.labels.backend(txt(&q["history_label"])),
            self.date(at),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("  ·  ")
    }
    pub fn resets(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let q = self.get(Slot::Account);
        let history = self.get(Slot::Usage);
        let windows = rows(history, "windows");
        let visible: Vec<_> = windows
            .iter()
            .enumerate()
            .filter(|(_, s)| rows(s, "intervals").iter().any(|v| !v.is_null()))
            .collect();
        let series = visible
            .iter()
            .find(|(i, _)| *i == self.series)
            .or_else(|| {
                visible
                    .iter()
                    .find(|(_, s)| s["limit_id"] == "codex" && num(&s["window_minutes"]) == 10080.)
            })
            .or_else(|| visible.first());
        let busy = self.results.pending(Slot::Usage);
        let prev = series
            .map(|(_, s)| &s["previous_at"])
            .unwrap_or(&history["previous_at"])
            .as_str()
            .map(str::to_owned);
        let mut head = row().gap_2().flex_wrap();
        for &(index, item) in &visible {
            head = head.child(btn(
                format!("window-{index}"),
                self.labels.window_name(item),
                series.is_some_and(|(i, _)| *i == index),
                cx,
                move |v, _, _| {
                    v.series = index;
                    v.hover = None;
                },
            ))
        }
        let no_prev = prev.is_none();
        head = head
            .child(div().flex_1())
            .child(
                btn("older", self.t("olderUsage"), false, cx, move |v, w, cx| {
                    if let Some(t) = &prev {
                        v.through.push(t.clone());
                        v.hover = None;
                        v.load_quota(w, cx)
                    }
                })
                .disabled(no_prev || busy),
            )
            .child(
                btn("newer", self.t("newerUsage"), false, cx, |v, w, cx| {
                    v.through.pop();
                    v.hover = None;
                    v.load_quota(w, cx)
                })
                .disabled(self.through.is_empty() || busy),
            )
            .child(
                btn("latest", self.t("latestUsage"), false, cx, |v, w, cx| {
                    v.through.clear();
                    v.hover = None;
                    v.load_quota(w, cx)
                })
                .disabled(self.through.is_empty() || busy),
            );
        let mut usage = panel(cx).child(head);
        if let Some((_, s)) = series {
            usage = usage.child(self.plot(s, false, cx));
            for change in rows(s, "increases") {
                usage = usage.child(note(
                    self.labels.fill(
                        "sameCycleIncrease",
                        &[
                            ("time", self.date(&change["fetched_at"])),
                            ("before", percent(&change["before"])),
                            ("after", percent(&change["after"])),
                        ],
                    ),
                    cx,
                ));
            }
        } else {
            usage = usage.child(note(
                self.t(if busy {
                    "loading"
                } else {
                    "noPercentageReadingsAreAvailable"
                }),
                cx,
            ));
        }
        let mut resets = BTreeMap::<DateTime<Utc>, (BTreeSet<String>, bool, bool)>::new();
        for r in rows(q, "reset_records") {
            if let Some(time) = stamp(&r["reset_at"]) {
                let item = resets.entry(time).or_default();
                item.0.insert(self.labels.window_name(r));
                item.1 |= r["time_estimated"] == true || r["confidence"] == "estimated";
                item.2 |= r["method"] == "early";
            }
        }
        let message = if let Some(t) = self.selected_reset {
            self.labels.fill(
                "selectedChooseAnotherTime",
                &[(
                    "time",
                    t.with_timezone(&self.tz).format("%F %T").to_string(),
                )],
            )
        } else {
            self.labels
                .fill("resetSelectionHint", &[("timezone", self.tz.to_string())])
        };
        let mut list = panel(cx)
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(title(self.t("quotaResetRecords")))
                    .child(note(self.context_label(), cx))
                    .child(div().flex_1())
                    .child(
                        btn(
                            "refreshResets",
                            self.t("refreshRecords"),
                            false,
                            cx,
                            |v, w, cx| v.account(true, w, cx),
                        )
                        .disabled(self.results.pending(Slot::Account)),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(note(message, cx).text_color(accent(cx)))
                    .child(btn(
                        "today",
                        format!(
                            "{}  ·  {}",
                            self.t("reportingCutoff"),
                            self.t("twoMinutesBeforeTheCurrentTime")
                        ),
                        false,
                        cx,
                        |v, w, cx| v.select_reset(Utc::now() - Duration::minutes(2), w, cx),
                    ))
                    .child(
                        btn("cancel", self.t("cancelSelection"), false, cx, |v, _, _| {
                            v.selected_reset = None
                        })
                        .disabled(self.selected_reset.is_none()),
                    ),
            );
        if resets.is_empty() {
            list = list.child(note(self.t("noResetRecords"), cx));
        } else {
            let spec = [
                ("at", "resetHistory", 204.),
                ("window", "quotaWindow", 225.),
                ("status", "status", 115.),
                ("notes", "notes", 390.),
            ];
            list = list.child(self.grid(
                "resetList",
                self.t("resetHistory"),
                &spec,
                || {
                    resets
                        .into_iter()
                        .rev()
                        .map(|(time, (labels, estimated, early))| {
                            let status = self.t(if estimated {
                                "estimatedTime"
                            } else {
                                "confirmed"
                            });
                            let desc = if early {
                                self.t("earlyResetDescription")
                            } else if estimated {
                                self.t("estimatedResetDescription")
                            } else {
                                String::new()
                            };
                            Row::new(vec![
                                time.with_timezone(&self.tz)
                                    .format("%F %T")
                                    .to_string()
                                    .into(),
                                labels.into_iter().collect::<Vec<_>>().join(" · ").into(),
                                Cell::from(status).badge(if estimated {
                                    Tone::Amber
                                } else {
                                    Tone::Green
                                }),
                                desc.into(),
                            ])
                            .action(Pick::Reset(time))
                        })
                        .collect()
                },
                w,
                cx,
            ));
        }
        col().flex_1().min_h_0().child(
            scroller("resets")
                .child(usage)
                .child(list.child(note(self.t("resetRangeWarning"), cx))),
        )
    }
    fn estimation_note(&self, r: &Value) -> String {
        let mut messages = vec![];
        if self.prefs.credit {
            let c = &r["credit_estimate"];
            if c.is_null() {
                return self.t("creditUnavailable");
            }
            if num(&c["from_percent"]) > 0. {
                messages.push(self.labels.fill(
                    "creditInterval",
                    &[
                        ("from", percent(&c["from_percent"])),
                        ("to", percent(&r["used_percent"])),
                    ],
                ))
            }
            if c["limited_coverage"] == true {
                messages.push(self.labels.fill(
                    "creditSmallSample",
                    &[("points", count(&c["observed_points"]))],
                ))
            }
            if num(&c["unpriced_calls"]) > 0. {
                messages.push(
                    self.labels
                        .fill("creditUnpriced", &[("count", count(&c["unpriced_calls"]))]),
                )
            }
            if !rows(c, "parity_models").is_empty() {
                messages.push(
                    self.labels.fill(
                        "creditParity",
                        &[(
                            "models",
                            rows(c, "parity_models")
                                .iter()
                                .map(txt)
                                .collect::<Vec<_>>()
                                .join(", "),
                        )],
                    ),
                )
            }
            if c["full"].is_null() {
                messages.push(self.t("creditInsufficient"))
            }
        } else {
            if let Some(msg) = r["message"].as_str() {
                messages.push(self.labels.backend(msg))
            }
            for (key, label) in [
                ("unknown_price_calls", "unpricedCallsWarning"),
                ("unknown_tier_calls", "unknownTierCalls"),
                ("inferred_price_calls", "quota:backfilledCalls"),
            ] {
                let n = &r["total"][key];
                if num(n) > 0. && (key != "inferred_price_calls" || r["price_mode"] == "snapshot") {
                    messages.push(self.labels.fill(label, &[("count", count(n))]))
                }
            }
        }
        messages.join("   ·   ")
    }
    fn weights(&self, r: &Value, report: &Value, cx: &App) -> Div {
        let mut body = col().gap_1();
        let plan = r["plan_type"]
            .as_str()
            .or_else(|| report["plan_type"].as_str())
            .unwrap_or("");
        if let Some(fit) = rows(report, "credit_fits").iter().find(|f| {
            f["slot"] == r["slot"]
                && num(&f["window_minutes"]) == num(&r["window_minutes"])
                && f["plan_type"] == plan
        }) {
            body = body.child(note(
                self.labels
                    .fill("creditBasis", &[("model", txt(&fit["reference"]).into())]),
                cx,
            ));
            let mut keys: BTreeSet<_> = rows(&r["credit_estimate"], "parity_models")
                .iter()
                .map(txt)
                .collect();
            if let Some(m) = fit["models"].as_object() {
                keys.extend(m.keys().map(String::as_str));
            }
            for k in keys {
                let info = &fit["models"][k];
                body = body.child(
                    row()
                        .gap_3()
                        .child(div().w(px(220.)).child(k.to_string()))
                        .child(
                            div().w(px(175.)).child(
                                info["weight"]
                                    .as_f64()
                                    .map_or(self.t("creditNotFitted"), |x| format!("{x:.3}×")),
                            ),
                        )
                        .child(note(
                            format!(
                                "{}   {:.2}",
                                self.t("creditSamplePoints"),
                                num(&info["sample_points"])
                            ),
                            cx,
                        )),
                );
            }
        }
        body
    }
    fn history_grid(&self, detail: bool, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let (name, source, items, label) = if detail {
            ("readings", Slot::Readings, "observations", "readingList")
        } else {
            ("history", Slot::History, "cycles", "quotaValueHistory")
        };
        let data = self.get(source);
        if data.is_null() {
            return self.loading(source, cx);
        }
        let credit = self.prefs.credit;
        let mut spec = vec![];
        if !detail {
            spec.extend([
                ("plan", "windowPlan", 187.),
                ("cycle_start_at", "cycleStart", 176.),
            ]);
        }
        spec.extend([
            ("fetched_at", "readTime", if detail { 206. } else { 176. }),
            ("used_percent", "usedQuota", 132.),
            FULL_ESTIMATE,
        ]);
        if !detail {
            spec.push(("n", "snapshots", 100.));
        }
        spec.push(("notes", "notes", 290.));
        let mut table = self.grid(
            name,
            self.t(label),
            &spec,
            || {
                rows(data, items)
                    .iter()
                    .map(|r| {
                        let mut values = vec![];
                        if !detail {
                            let plan = format!(
                                "{}  {}  {}",
                                self.labels.window_name(r),
                                txt(&r["plan_type"]),
                                if r["is_current"] == true {
                                    self.t("currentCycle")
                                } else {
                                    String::new()
                                }
                            );
                            values.extend([plan.into(), self.date(&r["cycle_start_at"]).into()]);
                        }
                        values.push(self.date(&r["fetched_at"]).into());
                        values.push(
                            Cell::from(percent(&r["used_percent"]))
                                .number(r["used_percent"].as_f64()),
                        );
                        values.push(full_estimate(r, credit));
                        if !detail {
                            values.push(
                                Cell::from(count(&r["observation_count"]))
                                    .number(r["observation_count"].as_f64()),
                            );
                        }
                        values.push(self.estimation_note(r).into());
                        let mut row = Row::new(values);
                        if !detail && let Some(id) = r["id"].as_i64() {
                            row.pick = Some(Pick::Cycle(id))
                        }
                        row
                    })
                    .collect()
            },
            w,
            cx,
        );
        if !detail {
            let page = self.history_page;
            let pages = (num(&data["total"]) as usize).div_ceil(20);
            table = table.child(
                row()
                    .gap_2()
                    .justify_end()
                    .child(
                        btn("back", self.t("previous"), false, cx, |v, w, cx| {
                            v.history_page = v.history_page.saturating_sub(1);
                            v.load_quota(w, cx)
                        })
                        .disabled(page == 0 || self.results.pending(source)),
                    )
                    .child(note(format!("{} / {}", (page + 1).min(pages), pages), cx))
                    .child(
                        btn("next", self.t("next"), false, cx, |v, w, cx| {
                            v.history_page += 1;
                            v.load_quota(w, cx)
                        })
                        .disabled(page + 1 >= pages || self.results.pending(source)),
                    ),
            );
        }
        table
    }
    pub fn valuation(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let credit = self.prefs.credit;
        let report = self.get(Slot::Value);
        let saved = report["saved"] == true || self.get(Slot::Account)["status"] != "ready";
        let mut controls = row().gap_2().flex_wrap();
        for (key, show) in [("unitUsd", false), ("unitCredit", true)] {
            controls = controls.child(btn(
                key,
                self.t(key),
                credit == show,
                cx,
                move |v, w, cx| {
                    v.prefs.credit = show;
                    for s in [Slot::Value, Slot::History, Slot::Readings] {
                        v.results.invalidate(s);
                    }
                    v.tables.clear("history");
                    v.tables.clear("readings");
                    v.save();
                    v.load_quota(w, cx);
                },
            ))
        }
        if !credit {
            controls = controls.child(self.price_toggle(cx));
        } else {
            controls = controls.child(btn(
                "weights",
                self.t("creditWeights"),
                self.show_weights,
                cx,
                |v, _, _| v.show_weights = !v.show_weights,
            ));
        }
        controls = controls.child(div().flex_1()).child(
            btn(
                "convert",
                self.t("refreshAndConvert"),
                true,
                cx,
                |v, w, cx| {
                    v.cycle = None;
                    v.history_page = 0;
                    v.start(Slot::Scan, Job::Scan { quota: true }, w, cx)
                },
            )
            .disabled(self.results.pending(Slot::Scan) || self.results.pending(Slot::Account)),
        );
        let mut body = scroller("value");
        if self.cycle.is_some() {
            let data = self.get(Slot::Readings);
            let mut detail = panel(cx).child(
                row()
                    .justify_between()
                    .child(title(self.t("cycleReadingDetails")))
                    .child(btn(
                        "closeDetail",
                        self.t("hideDetails"),
                        false,
                        cx,
                        |v, _, _| {
                            v.cycle = None;
                            v.hover = None
                        },
                    )),
            );
            if !data.is_null() {
                let cycle = &data["cycle"];
                detail = detail.child(note(
                    format!(
                        "{}  ·  {}  →  {}  ·  {}",
                        self.labels.window_name(cycle),
                        self.date(&cycle["cycle_start_at"]),
                        self.date(&cycle["resets_at"]),
                        self.t("historicalReadingWarning")
                    ),
                    cx,
                ));
                if credit && self.show_weights {
                    detail = detail.child(self.weights(cycle, data, cx));
                }
                detail = detail.child(self.plot(data, true, cx));
            }
            body = body.child(detail.child(self.history_grid(true, w, cx)));
        } else {
            body = body.child(
                row()
                    .flex_wrap()
                    .gap_3()
                    .child(title(self.t(if saved {
                        "lastSavedConversion"
                    } else {
                        "currentCycleConversion"
                    })))
                    .child(note(self.context_label(), cx)),
            );
            body = body.child(note(
                self.t(if credit {
                    "weightedCreditNote"
                } else {
                    "usdUnitNote"
                }),
                cx,
            ));
            for r in rows(report, "windows") {
                let status = if r["cycle_start_at"].is_null() {
                    "unknownStart"
                } else if r["cycle_start_estimated"] == true {
                    "estimatedStart"
                } else {
                    "confirmedStart"
                };
                let mut item = panel(cx).child(
                    row()
                        .gap_3()
                        .flex_wrap()
                        .child(title(self.labels.window_name(r)))
                        .child(note(self.t(status), cx))
                        .child(note(
                            format!(
                                "{}   →   {}   ·   {}  {}",
                                self.date(&r["cycle_start_at"]),
                                self.date(&report["fetched_at"]),
                                self.t(if saved {
                                    "scheduledResetAtThatReading"
                                } else {
                                    "nextReset"
                                }),
                                self.date(&r["resets_at"])
                            ),
                            cx,
                        )),
                );
                let estimate = full_estimate(r, credit);
                let metrics = row()
                    .gap_3()
                    .child(metric(
                        note(self.t("usedQuota"), cx),
                        percent(&r["used_percent"]),
                        cx.theme().foreground,
                        String::new(),
                        cx,
                    ))
                    .child(metric(
                        note(self.t(FULL_ESTIMATE.1), cx).text_color(accent(cx)),
                        estimate.text,
                        if estimate.value.is_some() {
                            accent(cx)
                        } else {
                            cx.theme().muted_foreground
                        },
                        String::new(),
                        cx,
                    ));
                let total = &r["total"];
                let summary = [
                    format!("{} {}", count(&total["calls"]), self.t("calls")),
                    format!("{} Token", count(&total["total_tokens"])),
                    self.estimation_note(r),
                ];
                item = item.child(metrics).child(note(
                    summary
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("  ·  "),
                    cx,
                ));
                if credit && self.show_weights {
                    item = item.child(self.weights(r, report, cx));
                }
                body = body.child(item);
            }
            if rows(report, "windows").is_empty() {
                let msg =
                    report["message"]
                        .as_str()
                        .unwrap_or(if self.results.pending(Slot::Value) {
                            "loading"
                        } else {
                            "noConvertiblePercentageQuotaWindowsWereReturned"
                        });
                body = body.child(note(self.labels.backend(msg), cx));
            }
            body = body.child(panel(cx).child(self.history_grid(false, w, cx)));
            for k in if credit {
                &["fullCreditFormula", "creditHistoryHint"][..]
            } else {
                &[
                    "fullUsdFormula",
                    "conversionLimitations",
                    "knownAmountWarning",
                    "historyRetentionHint",
                ][..]
            } {
                body = body.child(note(self.t(k), cx));
            }
        }
        col().flex_1().min_h_0().gap_3().child(controls).child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::full_estimate;

    #[test]
    fn estimates_use_full_usd_and_weighted_credits() {
        let row = serde_json::json!({
            "full_quota_usd": 12.34567, "remaining_quota_usd": 7.,
            "credit_estimate": {"full": 42.1256, "observed_points": 10., "public_credits": 9.}
        });
        let usd = full_estimate(&row, false);
        assert_eq!(usd.text, "$12.3457");
        assert_eq!(usd.value, Some(12.34567));
        let credits = full_estimate(&row, true);
        assert_eq!(credits.text, "42.13");
        assert_eq!(credits.value, Some(42.1256));
    }

    #[test]
    fn missing_estimates_are_not_zero_or_public_rate_fallbacks() {
        let row =
            serde_json::json!({"credit_estimate":{"observed_points":10., "public_credits":9.}});
        for credit in [false, true] {
            let estimate = full_estimate(&row, credit);
            assert_eq!(estimate.text, "—");
            assert_eq!(estimate.value, None);
        }
    }
}
