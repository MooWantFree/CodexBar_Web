//! The main window uses its report header as the platform title bar.
use crate::{
    Board,
    model::{Page, stamp},
    view::{PAGE_INSET, SIDEBAR_WIDTH, accent, app_mark, bg, hint, note, row, title},
};
#[cfg(windows)]
use gpui_kit::component::Sizable;
use gpui_kit::{
    component::{
        ActiveTheme, Icon, TitleBar,
        button::{ButtonCustomVariant, ButtonVariants},
    },
    prelude::FluentBuilder,
    *,
};

const TITLE_HEIGHT: Pixels = px(54.);

pub(crate) fn frame_options(quick: bool) -> WindowOptions {
    // Only the report renders a TitleBar. The standalone Today window still
    // needs its system frame, and tray flyouts have their own popup options.
    if quick {
        return WindowOptions::default();
    }
    WindowOptions {
        #[cfg(target_os = "macos")]
        titlebar: Some(TitlebarOptions {
            traffic_light_position: Some(point(px(12.), TITLE_HEIGHT / 2. - px(7.))),
            ..TitleBar::title_bar_options()
        }),
        #[cfg(target_os = "linux")]
        window_decorations: Some(WindowDecorations::Client),
        ..TitleBar::window_options()
    }
}

impl Board {
    fn brand(&self, w: &Window, cx: &App) -> Div {
        let traffic_lights = cfg!(target_os = "macos") && !w.is_fullscreen();
        let left_controls = cfg!(target_os = "linux")
            && matches!(w.window_decorations(), Decorations::Client { .. })
            && cx
                .button_layout()
                .is_some_and(|layout| layout.left.iter().any(Option::is_some));
        row()
            .h_full()
            .flex_shrink_0()
            .gap_2()
            .pl(PAGE_INSET)
            .when(!left_controls, |bar| {
                bar.w(SIDEBAR_WIDTH)
                    .bg(cx.theme().background)
                    .border_r_1()
                    .border_color(cx.theme().border)
            })
            .when(traffic_lights, |bar| bar.pl(px(82.)))
            .when(!traffic_lights, |bar| bar.child(app_mark()))
            .child(title("Codex Report").when(traffic_lights, |d| d.text_size(px(14.))))
    }

    fn title_actions(&self, cx: &mut Context<Self>) -> Div {
        let dir = self.host.service.home().to_string_lossy().to_string();
        let state = self.host.service.status.read().unwrap().clone();
        let (mut status, mut dot) = if self.host.service.config.offline {
            (self.t("offline"), cx.theme().muted_foreground)
        } else {
            (self.t("liveLocal"), rgb(0x1ba987).into())
        };
        if state["scan"]["state"] == "running" {
            status = self.t("scanning");
            dot = accent(cx);
        } else if let Some(t) = stamp(&state["scan"]["finished_at"]) {
            status += &t.with_timezone(&self.tz).format("  ·  %T").to_string();
        }
        let mut actions = row().flex_shrink_0().gap_3().child(hint(
            "log-path",
            row()
                .gap_2()
                .child(div().size(px(7.)).rounded_full().bg(dot))
                .child(note(status, cx)),
            dir,
        ));
        if self.prefs.page != Page::Resets {
            let blue = accent(cx);
            let scan = self
                .scan_button(cx)
                .icon(Icon::default().path("report/scan.svg"))
                .custom(
                    ButtonCustomVariant::new(cx)
                        .color(blue.opacity(0.5))
                        .foreground(blue)
                        .hover(blue.opacity(0.17))
                        .active(blue.opacity(0.24)),
                );
            // Keep this button out of the native caption hit-test region.
            actions = actions.child(div().occlude().child(scan));
        }
        actions
    }

    #[cfg(windows)]
    fn caption_buttons(&self, w: &Window, cx: &App) -> Div {
        use WindowControlArea::{Close, Max, Min};
        use gpui_kit::component::IconName;

        let zoom = if w.is_maximized() {
            (Max, IconName::WindowRestore, "windowRestore")
        } else {
            (Max, IconName::WindowMaximize, "windowMaximize")
        };
        let buttons = [
            (Min, IconName::WindowMinimize, "windowMinimize"),
            zoom,
            (Close, IconName::WindowClose, "windowClose"),
        ];
        let ink = cx.theme().foreground;
        // Windows owns the non-client actions (including the maximize flyout).
        // Occlude the enclosing drag area without adding a second click handler.
        row()
            .h_full()
            .flex_shrink_0()
            .child(div().h(px(18.)).w(px(1.)).mr_2().bg(cx.theme().border))
            .children(buttons.into_iter().map(|(area, icon, label)| {
                let (hover, active, fg) = if area == Close {
                    (rgb(0xc42b1c).into(), rgb(0xa9271b).into(), white())
                } else {
                    (ink.opacity(0.08), ink.opacity(0.14), ink)
                };
                row()
                    .id(label)
                    .role(Role::Button)
                    .aria_label(self.t(label))
                    .occlude()
                    .window_control_area(area)
                    .w(px(46.))
                    .h_full()
                    .justify_center()
                    .hover(move |s| s.bg(hover).text_color(fg))
                    .active(move |s| s.bg(active).text_color(fg))
                    .child(Icon::new(icon).small())
            }))
    }

    pub(crate) fn title_bar(&self, w: &Window, cx: &mut Context<Self>) -> TitleBar {
        let heading = div()
            .flex_1()
            .min_w_0()
            .px(PAGE_INSET)
            .truncate()
            .font_weight(FontWeight::BOLD)
            .text_size(px(21.))
            .child(self.t(self.prefs.page.label()));
        let bar = TitleBar::new()
            .h(TITLE_HEIGHT)
            .pl_0()
            .border_b_0()
            .bg(bg(cx))
            .child(self.brand(w, cx))
            .child(heading)
            .child(self.title_actions(cx).mr_4());
        #[cfg(windows)]
        let bar = bar.window_controls(false).when(!w.is_fullscreen(), |bar| {
            bar.child(self.caption_buttons(w, cx))
        });
        bar
    }
}

#[cfg(test)]
mod tests {
    use super::frame_options;
    #[cfg(target_os = "linux")]
    use gpui_kit::WindowDecorations;

    #[test]
    fn only_the_report_replaces_the_native_title_bar() {
        let main = frame_options(false);
        assert!(main.titlebar.unwrap().appears_transparent);
        assert!(main.app_owns_titlebar_drag);
        assert!(main.is_movable && main.is_resizable && main.is_minimizable);
        #[cfg(target_os = "linux")]
        assert_eq!(main.window_decorations, Some(WindowDecorations::Client));

        let today = frame_options(true);
        assert!(!today.titlebar.unwrap().appears_transparent);
        assert!(!today.app_owns_titlebar_drag);
        assert!(today.window_decorations.is_none());
    }
}
