use crate::{Board, board::assign, desktop::Command, grid::*, locale::Labels, model::*, view::*};
use chrono::Utc;
use gpui_kit::{
    component::{Disableable, input::Input},
    *,
};
use serde_json::Value;

const PRICES: &[Spec] = &[
    ("model", "model", 200.),
    ("input", "input", 100.),
    ("cached_input", "cachedInput", 115.),
    ("cache_write", "cacheWrite", 120.),
    ("output", "output", 102.),
    ("api_fast_multiplier", "fastMultiplier", 157.),
    ("status", "status", 150.),
];
impl Board {
    fn folder(&self, w: &mut Window, cx: &mut Context<Self>) {
        let selected = cx.prompt_for_paths(PathPromptOptions {
            directories: true,
            files: false,
            multiple: false,
            prompt: Some(self.t("chooseFolder").into()),
        });
        cx.spawn_in(w, async move |weak, cx| {
            let paths = selected.await.map_err(anyhow::Error::from).and_then(|x| x);
            let _ = weak.update_in(cx, |v, w, cx| {
                match paths {
                    Ok(Some(p)) => {
                        if let Some(path) = p.first() {
                            assign(&v.home, path.to_string_lossy().into_owned(), w, cx)
                        }
                    }
                    Ok(None) => {}
                    Err(e) => v.error = e.to_string(),
                }
                cx.notify()
            });
        })
        .detach();
    }
    pub fn edit_price(&mut self, model: String, w: &mut Window, cx: &mut Context<Self>) {
        if self.results.pending(Slot::Override) {
            return;
        }
        if let Some(item) = rows(self.get(Slot::Prices), "models")
            .iter()
            .find(|v| v["model"] == model)
        {
            for ((key, _, _), field) in PRICES[1..6].iter().zip(&self.price_fields) {
                let value = &item["effective"][*key];
                assign(
                    field,
                    if value.is_null() {
                        String::new()
                    } else if let Some(s) = value.as_str() {
                        s.into()
                    } else {
                        value.to_string()
                    },
                    w,
                    cx,
                );
            }
            self.editing = Some(model);
        }
    }
    fn price_form(&self, model: &str, cx: &mut Context<Self>) -> Div {
        let mut form = panel(cx).child(
            row()
                .gap_3()
                .child(title(model.to_owned()))
                .child(note(self.t("priceUnitsAndOverrides"), cx)),
        );
        let mut fields = row().gap_3();
        for ((_, label, _), field) in PRICES[1..6].iter().zip(&self.price_fields) {
            fields = fields.child(
                col()
                    .flex_1()
                    .gap_1()
                    .child(note(self.t(label), cx))
                    .child(Input::new(field)),
            );
        }
        let custom = rows(self.get(Slot::Prices), "models")
            .iter()
            .any(|v| v["model"] == model && !v["override"].is_null());
        let busy = self.results.pending(Slot::Override);
        form = form.child(fields).child(
            row()
                .gap_2()
                .child(
                    btn("savePrice", self.t("save"), true, cx, |v, w, cx| {
                        let Some(model) = v.editing.clone() else {
                            return;
                        };
                        let fields = v
                            .price_fields
                            .each_ref()
                            .map(|f| f.read(cx).value().to_string());
                        match price_input(fields) {
                            Ok(prices) => {
                                v.start(Slot::Override, Job::Override(model, Some(prices)), w, cx)
                            }
                            Err(e) => v.error = e.to_string(),
                        }
                    })
                    .disabled(busy),
                )
                .child(
                    btn("restore", self.t("restore"), false, cx, |v, w, cx| {
                        if let Some(m) = v.editing.clone() {
                            v.start(Slot::Override, Job::Override(m, None), w, cx)
                        }
                    })
                    .disabled(!custom || busy),
                )
                .child(
                    btn("cancel", self.t("cancel"), false, cx, |v, _, _| {
                        v.editing = None
                    })
                    .disabled(busy),
                ),
        );
        form
    }
    fn price_rows(&self) -> Vec<Row> {
        rows(self.get(Slot::Prices), "models")
            .iter()
            .map(|v| {
                let id = txt(&v["model"]);
                let mut cells = vec![Cell::from(display(v)).note(id.into())];
                for (key, _, _) in &PRICES[1..6] {
                    let field = &v["effective"][*key];
                    let number = field.as_f64().or_else(|| txt(field).parse().ok());
                    let label = field
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| count(field));
                    cells.push(Cell::from(label).number(number));
                }
                let (status, tone) = if !v["override"].is_null() {
                    (self.t("pricing:manualOverride"), Tone::Blue)
                } else if v["official"].is_null() {
                    (self.t("unpriced"), Tone::Amber)
                } else if v["source"] == "models_dev" {
                    ("models.dev".into(), Tone::Green)
                } else {
                    (self.t("cachedBuiltIn"), Tone::Green)
                };
                cells.push(Cell::from(status).badge(tone));
                Row::new(cells).action(Pick::Price(id.into()))
            })
            .collect()
    }
    fn speed_rates(&self, rates: &Value) -> Vec<Row> {
        let mut list = vec![];
        if let Some(models) = rates["models"].as_object() {
            for (k, v) in models {
                let mut cells = vec![
                    Cell::from(v["display_name"].as_str().unwrap_or(k).to_owned()).note(k.clone()),
                ];
                for mode in ["fast", "ultrafast"] {
                    let rate = &v[mode];
                    let change = &rate["credits_change"];
                    let future =
                        stamp(&change["effective_at"]).is_some_and(|date| date > Utc::now());
                    let credits = if !change.is_null() && !future {
                        &change["multiplier"]
                    } else {
                        &rate["credits"]
                    };
                    for val in [&rate["included_usage"], credits] {
                        let text = if val.is_null() {
                            self.t("speedUnavailable")
                        } else {
                            format!("{}×", count(val))
                        };
                        cells.push(Cell::from(text).number(val.as_f64()));
                    }
                    if future {
                        let msg = self.labels.fill(
                            "creditsMultiplierChange",
                            &[
                                ("date", self.date(&change["effective_at"])),
                                ("multiplier", count(&change["multiplier"])),
                            ],
                        );
                        let last = cells.last_mut().unwrap();
                        last.text += &format!(" · {msg}");
                        last.hint = msg;
                    }
                }
                list.push(Row::new(cells));
            }
        }
        list
    }
    pub fn settings(&self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut tabs = row().gap_2();
        for (i, k) in ["generalSettings", "modelPrices", "speedMultipliers"]
            .iter()
            .copied()
            .enumerate()
        {
            tabs = tabs.child(btn(
                k,
                self.t(k),
                self.settings_tab == i,
                cx,
                move |v, _, _| {
                    v.settings_tab = i;
                    v.save();
                },
            ));
        }
        let mut out = col().min_h_0().flex_1().gap_3().child(tabs);
        if self.settings_tab != 0 {
            let prices = self.get(Slot::Prices);
            let speed = self.settings_tab == 2;
            let data = if speed {
                &prices["speed_multipliers"]
            } else {
                prices
            };
            let url = txt(&data["source_url"]);
            let url = if speed && url.starts_with("https://") {
                url
            } else {
                "https://developers.openai.com/api/docs/pricing"
            }
            .to_owned();
            out = out.child(
                row()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(note(
                        format!(
                            "{} {}    {} {}",
                            self.t("priceDate"),
                            txt(&prices["as_of"]),
                            self.t("lastFetched"),
                            self.date(&data["fetched_at"])
                        ),
                        cx,
                    ))
                    .child(
                        row()
                            .gap_2()
                            .child(btn(
                                "source",
                                self.t("openaiOfficialPricing"),
                                false,
                                cx,
                                move |_, _, cx| cx.open_url(&url),
                            ))
                            .child(
                                btn("refresh", self.t("refreshPrices"), true, cx, |v, w, cx| {
                                    v.start(Slot::Refresh, Job::Refresh, w, cx)
                                })
                                .disabled(self.results.pending(Slot::Refresh)),
                            ),
                    ),
            );
            if let Some(msg) = prices["refresh_error"].as_str() {
                out = out.child(note(self.labels.backend(msg), cx));
            }
            if speed {
                let spec = [
                    ("model", "model", 192.),
                    ("fast", "fastQuota", 182.),
                    ("fast_credit", "Fast · credit", 182.),
                    ("ultra", "ultraQuota", 210.),
                    ("ultra_credit", "Ultrafast · credit", 204.),
                ];
                return out.child(self.grid(
                    "rates",
                    self.t("speedMultipliers"),
                    &spec,
                    || self.speed_rates(data),
                    0.,
                    w,
                    cx,
                ));
            }
            if let Some(model) = &self.editing {
                out = out.child(self.price_form(model, cx));
            } else {
                out = out.child(note(self.t("priceUnitsAndOverrides"), cx));
            }
            return out.child(self.grid(
                "prices",
                format!("{} · {}", self.t("modelPrices"), self.t("edit")),
                PRICES,
                || self.price_rows(),
                0.,
                w,
                cx,
            ));
        }
        let busy = self.results.pending(Slot::Home)
            || self.results.pending(Slot::Scan)
            || self.results.pending(Slot::Account);
        let mut local = panel(cx).child(title(self.t("codexLogDirectory"))).child(
            row()
                .gap_2()
                .child(div().flex_1().child(Input::new(&self.home).disabled(busy)))
                .child(
                    btn("folder", self.t("chooseFolder"), false, cx, |v, w, cx| {
                        v.folder(w, cx)
                    })
                    .disabled(busy),
                )
                .child(
                    btn("change", self.t("saveAndScan"), true, cx, |v, w, cx| {
                        v.start(
                            Slot::Home,
                            Job::Home(v.home.read(cx).value().to_string()),
                            w,
                            cx,
                        )
                    })
                    .disabled(busy),
                ),
        );
        if self.get(Slot::Config)["exists"] == false {
            local = local.child(note(self.t("directoryNotFound"), cx));
        }
        local = local
            .child(title(self.t("localProxy")))
            .child(
                row()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.proxy)))
                    .child(
                        btn("proxy", self.t("saveProxy"), true, cx, |v, w, cx| {
                            v.start(
                                Slot::Proxy,
                                Job::Proxy(v.proxy.read(cx).value().to_string()),
                                w,
                                cx,
                            )
                        })
                        .disabled(
                            self.results.pending(Slot::Proxy) || self.results.pending(Slot::Config),
                        ),
                    ),
            )
            .child(note(self.t("proxyAddressHint"), cx));
        let mut languages = row()
            .gap_2()
            .child(div().w(px(170.)).child(title(self.t("interfaceLanguage"))));
        for (lang, label) in [
            ("", self.t("auto")),
            ("zh", "中文".into()),
            ("en", "English".into()),
            ("ja", "日本語".into()),
        ] {
            languages = languages.child(btn(
                format!("language-{lang}"),
                label,
                self.prefs.lang == lang,
                cx,
                move |v, _, _| {
                    v.prefs.lang = lang.into();
                    v.labels = Labels::new(lang);
                    v.labels.activate();
                    v.tables.reset();
                    v.save();
                    v.host.send(Command::Language);
                },
            ));
        }
        let mut themes = row()
            .gap_2()
            .child(div().w(px(170.)).child(title(self.t("appearance"))));
        for k in ["", "light", "dark"] {
            themes = themes.child(btn(
                format!("theme-{k}"),
                self.t(if k.is_empty() { "auto" } else { k }),
                self.prefs.theme == k,
                cx,
                move |v, w, cx| {
                    v.prefs.theme = k.into();
                    v.theme(w, cx);
                    v.save();
                    v.host.send(Command::Language);
                },
            ));
        }
        let desktop = row()
            .gap_2()
            .child(btn("quick", self.t("quick"), false, cx, |v, _, _| {
                v.host.send(Command::Quick)
            }))
            .child(div().flex_1())
            .child(btn("restart", self.t("restart"), false, cx, |v, _, _| {
                v.host.send(Command::Restart)
            }))
            .child(btn("quit", self.t("quit"), false, cx, |v, _, _| {
                v.host.send(Command::Quit)
            }));
        out.child(
            scroller("settings")
                .child(local)
                .child(
                    panel(cx)
                        .child(languages)
                        .child(themes)
                        .child(self.day_settings(cx)),
                )
                .child(desktop),
        )
    }
}
