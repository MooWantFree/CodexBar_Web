//! A separate window also reaches users who run only the tray.
use super::{Phase, release, ui};
use crate::{
    desktop::{Command, Desktop},
    locale::Labels,
    view::*,
};
use gpui_kit::{
    component::{
        Disableable, Theme, ThemeMode,
        button::{Button, ButtonVariants},
    },
    *,
};

pub struct Notice {
    host: Desktop,
    labels: Labels,
    focus: FocusHandle,
}

pub fn open_notice(
    host: Desktop,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<Notice>)>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(480.), px(316.)), cx)),
        window_min_size: Some(size(px(426.), px(260.))),
        focus: false,
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |w, cx| {
        let labels = Labels::new(&host.prefs.borrow().lang);
        labels.activate();
        match host.prefs.borrow().theme.as_str() {
            "dark" => Theme::change(ThemeMode::Dark, Some(w), cx),
            "light" => Theme::change(ThemeMode::Light, Some(w), cx),
            _ => Theme::sync_system_appearance(Some(w), cx),
        }
        apply_report_theme(cx);
        w.set_window_title(&format!("Codex Report · {}", labels.get("appUpdates")));
        let view = cx.new(|cx| {
            cx.observe_in(&host.updates, w, |_, state, w, cx| {
                if state.read(cx).available() {
                    cx.notify();
                } else {
                    w.remove_window();
                }
            })
            .detach();
            let focus = cx.focus_handle();
            w.focus(&focus, cx);
            Notice {
                host,
                labels,
                focus,
            }
        });
        w.activate_window();
        view
    })
}

impl Render for Notice {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.host.updates.read(cx);
        let Some(offer) = &state.offer else {
            return col();
        };
        let ready = matches!(state.phase, Phase::Ready(_));
        let busy = state.busy();
        let label = if ready {
            self.labels.get("downloadedUpdate")
        } else {
            self.labels.get("updateAvailable")
        };
        let target = if offer.tag == format!("v{}", release::VERSION) {
            offer.label(&self.labels)
        } else {
            offer.tag.clone()
        };
        let notes = offer.notes.clone();
        let url = release::page(&offer.tag);
        let manual = offer.file.is_none();
        let action = if manual {
            "releasePage"
        } else if ready {
            "installUpdate"
        } else {
            "downloadUpdate"
        };
        let mut details = scroller("release-notes").child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(accent(cx))
                .child(target),
        );
        if !notes.is_empty() {
            details = details.child(div().child(notes));
        }
        let mut body = col()
            .size_full()
            .p(PAGE_INSET)
            .gap_3()
            .font(ui_font(cx, &self.labels))
            .bg(surface(cx))
            .text_color(ink(cx))
            .text_size(px(14.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, w, _| {
                if e.keystroke.key == "escape" {
                    w.remove_window();
                }
            }))
            .child(
                row().gap_3().child(app_mark()).child(
                    col()
                        .gap_1()
                        .child(title(label).text_size(px(18.)))
                        .child(note(ui::current(&self.labels), cx)),
                ),
            )
            .child(div().h(px(1.)).bg(edge(cx)))
            .child(details);
        if let Phase::Downloading(percent) = state.phase {
            body = body.child(
                div()
                    .h(px(4.))
                    .w_full()
                    .bg(subtle(cx))
                    .rounded_full()
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(accent(cx))
                            .w(relative(percent as f32 / 100.)),
                    ),
            );
        }
        if matches!(state.phase, Phase::Failed(_)) {
            body = body.child(
                note(state.phase.status(&self.labels), cx)
                    .text_color(warning(cx))
                    .max_h(px(48.))
                    .id("update-error")
                    .overflow_y_scroll(),
            );
        }
        let button = if busy {
            state.phase.status(&self.labels)
        } else {
            self.labels.get(action)
        };
        body.child(
            row()
                .gap_2()
                .justify_end()
                .child(
                    Button::new("later")
                        .ghost()
                        .label(
                            self.labels
                                .get(if busy { "hideUpdate" } else { "updateLater" }),
                        )
                        .on_click(cx.listener(|v, _, w, cx| {
                            if v.host.updates.read(cx).busy() {
                                w.remove_window();
                            } else {
                                v.host.updates.update(cx, |u, cx| {
                                    u.dismissed = true;
                                    cx.notify();
                                });
                            }
                        })),
                )
                .child(
                    Button::new("update")
                        .primary()
                        .label(button)
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if manual {
                                cx.open_url(&url);
                                w.remove_window();
                            } else if ready {
                                v.host.send(Command::Install);
                            } else {
                                v.host.updates.update(cx, |u, cx| u.download(cx));
                            }
                        })),
                ),
        )
    }
}
