//! Toolbar actions and column picker shared by report pages.
use super::*;
use gpui_kit::component::{
    Disableable, Icon, Sizable,
    button::{Button, ButtonVariants},
};

impl Board {
    pub(super) fn grid_toolbar(
        &self,
        entity: &Entity<TableState<Grid>>,
        title: &str,
        embedded: bool,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let grid = entity.read(cx).delegate();
        let name = grid.name;
        let n = grid.count;
        let selected = self.columns.as_deref() == Some(name);
        let width = if grid.viewport > px(0.) {
            f32::from(grid.viewport)
        } else {
            content_width(w)
        };
        let compact = width < if name == "requests" { 650. } else { 540. };
        let heading = match name {
            "sessions" if width < 400. => self.t("sessionsShort"),
            "projects" if width < 400. => self.t("projectsShort"),
            _ => title.to_owned(),
        };
        let copied =
            matches!(&self.feedback,Some(crate::board::Feedback::Copied(source)) if *source==name);
        let requests = name == "requests";
        let count_text = if requests {
            // Use the data on screen until the new page has actually arrived.
            let data = self.get(Slot::Session);
            request_range(
                num(&data["offset"]) as usize,
                n,
                num(&data["request_count"]) as usize,
            )
        } else {
            count(&(n as u64).into())
        };
        let tools = row()
            .flex_shrink_0()
            .gap_1()
            .child(
                tool_button(format!("cols-{name}"), "column", self.t("columns"), compact)
                    .when(selected, |b| open_button(b, cx))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.columns = if selected { None } else { Some(name.into()) };
                        cx.notify();
                    })),
            )
            .child(
                tool_button(
                    format!("copy-{name}"),
                    if copied { "checkmark" } else { "copy" },
                    self.t(if copied { "copied" } else { "copy" }),
                    compact,
                )
                .disabled(n == 0)
                .on_click(cx.listener(move |v, _, _, cx| {
                    let Some(table) = v.tables.inner.borrow().get(name).cloned() else {
                        return;
                    };
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        table.read(cx).delegate().copy(),
                    ));
                    v.feedback(crate::board::Feedback::Copied(name), cx);
                })),
            )
            .when(name == "ledger", |tools| {
                tools
                    .child(div().mx_1().h(px(16.)).w(px(1.)).bg(edge(cx)))
                    .child(
                        tool_button("export", "arrow_download", self.t("exportCsv"), compact)
                            .disabled(
                                self.get(Slot::Summary).is_null()
                                    || self.results.pending(Slot::Export),
                            )
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.export_csv(w, cx);
                                cx.notify();
                            })),
                    )
            });
        let toolbar = row()
            .w_full()
            .h(px(if embedded { 36. } else { TOOLBAR_HEIGHT }))
            .flex_shrink_0()
            .gap_2()
            .when(!embedded, |d| d.px(PANEL_INSET))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(15.))
                    .text_color(ink(cx))
                    .child(heading),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(7.))
                    .py(px(1.))
                    .rounded_full()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(muted(cx))
                    .bg(color(cx, 0xedf1f7, 0x283242))
                    .child(count_text),
            )
            .when(grid.partial_prices, |d| {
                let warning_label = self.t("partialCost");
                d.child(hint(
                    SharedString::from(format!("warning-{name}")),
                    row()
                        .flex_shrink_0()
                        .gap_1()
                        .child(glyph("error_circle", 16., warning(cx)))
                        .child(
                            note(
                                if width < 900. {
                                    self.t("shortPartial")
                                } else {
                                    warning_label.clone()
                                },
                                cx,
                            )
                            .text_color(warning(cx)),
                        ),
                    warning_label,
                ))
            })
            .child(div().flex_1())
            .when(grid.overflows(), |d| {
                let label = self.t("panColumns");
                d.child(
                    hint(
                        SharedString::from(format!("more-cols-{name}")),
                        row()
                            .flex_shrink_0()
                            .gap_1()
                            .child(glyph("arrow_swap", 16., muted(cx)))
                            .when(width >= 940. && !requests, |d| {
                                d.child(note(label.clone(), cx))
                            }),
                        label,
                    )
                    .aria_label(self.t("panColumns")),
                )
            })
            .child(tools);
        if !requests {
            return toolbar;
        }
        let data = self.get(Slot::Session);
        let total = num(&data["request_count"]) as usize;
        let offset = num(&data["offset"]) as usize;
        if total <= 50 && offset == 0 {
            return toolbar;
        }
        let page = offset / 50;
        let busy = self.results.pending(Slot::Session);
        let pager = row()
            .gap_2()
            .child(
                btn(
                    "requests-prev",
                    self.t("previous"),
                    false,
                    cx,
                    move |v, w, cx| {
                        v.request_page = page.saturating_sub(1);
                        v.load_detail(w, cx);
                    },
                )
                .disabled(busy || page == 0),
            )
            .child(
                btn(
                    "requests-next",
                    self.t("next"),
                    false,
                    cx,
                    move |v, w, cx| {
                        v.request_page = page + 1;
                        v.load_detail(w, cx);
                    },
                )
                .disabled(busy || offset + n >= total),
            );
        if width < 480. {
            col()
                .w_full()
                .flex_shrink_0()
                .child(toolbar)
                .child(pager.px(PANEL_INSET).pb_2().justify_end())
        } else {
            toolbar.child(pager)
        }
    }

    pub(super) fn column_picker(
        &self,
        name: &'static str,
        spec: &[Spec],
        embedded: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut strip = row()
            .gap_1()
            .flex_wrap()
            .pb_2()
            .flex_shrink_0()
            .when(!embedded, |d| d.px(PANEL_INSET));
        for index in display_order(name, spec).into_iter().skip(1) {
            let (key, label, _) = spec[index];
            let on = !self
                .prefs
                .hidden
                .get(name)
                .is_some_and(|set| set.contains(key));
            strip = strip.child(
                option_btn(
                    format!("show-{name}-{key}"),
                    self.t(label),
                    on,
                    cx,
                    move |v, _, _| {
                        let hidden = v.prefs.hidden.entry(name.into()).or_default();
                        if !hidden.remove(key) {
                            hidden.insert(key.into());
                        }
                        v.tables.clear(name);
                        v.save();
                    },
                )
                .when(on, |button| {
                    button.icon(Icon::default().path("report/checkmark.svg"))
                }),
            );
        }
        if self.prefs.widths.contains_key(name) {
            strip = strip.child(
                btn(
                    format!("reset-{name}"),
                    self.t("autoWidth"),
                    false,
                    cx,
                    move |v, _, _| {
                        v.prefs.widths.remove(name);
                        v.tables.clear(name);
                        v.save();
                    },
                )
                .icon(Icon::default().path("report/arrow_sync.svg")),
            );
        }

        strip
    }
}
fn tool_button(
    id: impl Into<SharedString>,
    icon: &'static str,
    text: String,
    compact: bool,
) -> Button {
    Button::new(id.into())
        .small()
        .rounded(CONTROL_RADIUS)
        .icon(Icon::default().path(format!("report/{icon}.svg")))
        .accessibility_label(text.clone())
        .when(compact, |b| b.tooltip(text.clone()))
        .when(!compact, |b| b.label(text))
        .ghost()
}

fn request_range(offset: usize, n: usize, total: usize) -> String {
    if n == 0 {
        return format!("0 / {total}");
    }
    format!("{}–{} / {total}", offset + 1, offset + n)
}

#[cfg(test)]
mod tests {
    use super::request_range;
    #[test]
    fn page_count_describes_the_visible_requests() {
        assert_eq!(request_range(0, 50, 64), "1–50 / 64");
        assert_eq!(request_range(50, 14, 64), "51–64 / 64");
        assert_eq!(request_range(0, 0, 0), "0 / 0");
    }
}
