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
        let n = grid.rows.len();
        let selected = self.columns.as_deref() == Some(name);
        let show_warning = grid.partial_prices && f32::from(w.bounds().size.width) >= 1160.;
        let compact = matches!(name, "sessions" | "projects" | "requests" | "projectDays");

        let tools = row()
            .flex_shrink_0()
            .gap_1()
            .child(
                tool_button(
                    format!("cols-{name}"),
                    "columns-3",
                    self.t("columns"),
                    compact,
                    selected,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.columns = if selected { None } else { Some(name.into()) };
                    cx.notify();
                })),
            )
            .child(
                tool_button(
                    format!("copy-{name}"),
                    "copy",
                    self.t("copy"),
                    compact,
                    false,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    let Some(table) = v.tables.inner.borrow().get(name).cloned() else {
                        return;
                    };
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        table.read(cx).delegate().copy(),
                    ));
                    v.notice = v.t("copied");
                    cx.notify();
                })),
            )
            .when(name == "ledger", |tools| {
                tools
                    .child(div().mx_1().h(px(16.)).w(px(1.)).bg(edge(cx)))
                    .child(
                        tool_button("export", "download", self.t("exportCsv"), false, false)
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
        row()
            .w_full()
            .h(px(if embedded { 36. } else { TOOLBAR_HEIGHT }))
            .flex_shrink_0()
            .gap_2()
            .when(!embedded, |d| d.pl_4().pr_3())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(14.))
                    .text_color(ink(cx))
                    .child(title.to_owned()),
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
                    .child(count(&(n as u64).into())),
            )
            .when(show_warning, |d| {
                d.child(
                    row()
                        .ml_2()
                        .gap_1()
                        .child(glyph("circle-alert", 14., color(cx, 0x995009, 0xffc579)))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(muted(cx))
                                .child(self.t("partialCost")),
                        ),
                )
            })
            .child(div().flex_1())
            .child(tools)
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
            .when(!embedded, |d| d.px_3());
        for index in display_order(name, spec).into_iter().skip(1) {
            let (key, label, _) = spec[index];
            let on = !self
                .prefs
                .hidden
                .get(name)
                .is_some_and(|set| set.contains(key));
            strip = strip.child(
                btn(
                    format!("show-{name}-{key}"),
                    self.t(label),
                    false,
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
                    button
                        .icon(Icon::default().path("icons/check.svg"))
                        .secondary()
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
                .icon(Icon::default().path("icons/refresh-cw.svg")),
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
    active: bool,
) -> Button {
    Button::new(id.into())
        .small()
        .icon(Icon::default().path(format!("icons/{icon}.svg")))
        .accessibility_label(text.clone())
        .when(compact, |b| b.tooltip(text.clone()))
        .when(!compact, |b| b.label(text))
        .when(active, |b| b.secondary())
        .when(!active, |b| b.ghost())
}
