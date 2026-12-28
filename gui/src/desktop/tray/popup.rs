//! Windows notification-area menu. A top-level PopUp has no taskbar entry
//! and can be opened even when neither report window exists.
use super::{ACTIONS, Command, Desktop};
use crate::{
    locale::Labels,
    view::{app_mark, col, row},
};
use gpui_kit::{prelude::FluentBuilder, *};
use tray_icon::{Rect, dpi::PhysicalPosition};
use windows::Win32::{
    Foundation::POINT,
    Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint},
    UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
};

const WIDTH: f32 = 254.;
const ITEM: f32 = 38.;
const HEIGHT: f32 = 2. + 16. + 42. + 2. * 11. + ITEM * ACTIONS.len() as f32;
const GAP: f32 = 8.;

fn menu_size() -> Size<Pixels> {
    size(px(WIDTH), px(HEIGHT))
}

fn today_position(
    icon: Rect,
    scale: f32,
    work: Bounds<Pixels>,
    requested: Size<Pixels>,
) -> Bounds<Pixels> {
    let x = icon.position.x as f32 / scale;
    let y = icon.position.y as f32 / scale;
    let width = icon.size.width as f32 / scale;
    let height = icon.size.height as f32 / scale;
    let work = work.inset(px(GAP));
    let size = requested.min(&work.size);
    let mut left = px(x + width / 2.) - size.width / 2.;
    let mut top = px(y - GAP) - size.height;
    if px(x + width) <= work.left() {
        left = work.left();
        top = px(y + height / 2.) - size.height / 2.;
    } else if px(x) >= work.right() {
        left = work.right() - size.width;
        top = px(y + height / 2.) - size.height / 2.;
    } else if top < work.top() {
        top = px(y + height + GAP);
    }
    let origin = point(
        left.clamp(work.left(), (work.right() - size.width).max(work.left())),
        top.clamp(work.top(), (work.bottom() - size.height).max(work.top())),
    );
    Bounds::new(origin, size)
}

fn menu_position(
    click: PhysicalPosition<f64>,
    scale: f32,
    screen: Bounds<Pixels>,
) -> Bounds<Pixels> {
    // Match the native tray menu's bottom-left alignment. A context menu
    // can overlap the taskbar, so constrain it to the entire monitor.
    let size = menu_size().min(&screen.size);
    let x = px(click.x as f32 / scale);
    let y = px(click.y as f32 / scale);
    let left = if x + size.width <= screen.right() {
        x
    } else {
        x - size.width
    };
    let top = if y - size.height >= screen.top() {
        y - size.height
    } else {
        y
    };
    Bounds::new(
        point(
            left.clamp(screen.left(), screen.right() - size.width),
            top.clamp(screen.top(), screen.bottom() - size.height),
        ),
        size,
    )
}

pub(super) fn today_options(rect: Rect, size: Size<Pixels>, cx: &App) -> WindowOptions {
    let center = PhysicalPosition::new(
        rect.position.x + rect.size.width as f64 / 2.,
        rect.position.y + rect.size.height as f64 / 2.,
    );
    options(center, size, cx, |scale, display| {
        today_position(rect, scale, display.visible_bounds(), size)
    })
}

fn options(
    anchor: PhysicalPosition<f64>,
    requested: Size<Pixels>,
    cx: &App,
    place: impl FnOnce(f32, &dyn PlatformDisplay) -> Bounds<Pixels>,
) -> WindowOptions {
    let center = POINT {
        x: anchor.x.round() as i32,
        y: anchor.y.round() as i32,
    };
    // tray-icon reports physical desktop coordinates. GPUI's Windows
    // DisplayId is the HMONITOR, and its work area uses that display's DPI.
    let mut dpi = 96;
    let mut other = 96;
    // SAFETY: the point and both DPI outputs are valid for these calls.
    let monitor = unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST) };
    let scale = if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut other) }
        .is_ok()
        && dpi > 0
    {
        dpi as f32 / 96.
    } else {
        1.
    };
    let display = cx
        .displays()
        .into_iter()
        .find(|d| d.id() == DisplayId::new(monitor.0 as u64))
        .or_else(|| cx.primary_display());
    let bounds = display
        .as_ref()
        .map(|d| WindowBounds::Windowed(place(scale, d.as_ref())))
        .unwrap_or_else(|| WindowBounds::centered(None, requested, cx));
    WindowOptions {
        window_bounds: Some(bounds),
        display_id: display.map(|d| d.id()),
        titlebar: None,
        kind: WindowKind::PopUp,
        // Have GPUI show the placed window without inheriting SW_HIDE from
        // a hidden launcher. We activate it after installing the focus handler.
        focus: false,
        window_background: WindowBackgroundAppearance::Transparent,
        is_resizable: false,
        is_minimizable: false,
        is_movable: false,
        ..Default::default()
    }
}

pub(super) fn open(
    rect: Rect,
    click: PhysicalPosition<f64>,
    host: &Desktop,
    cx: &mut App,
) -> Task<anyhow::Result<WindowHandle<Popup>>> {
    let prefs = host.prefs.borrow();
    let labels = Labels::new(&prefs.lang);
    let names = ACTIONS.map(|(label, _, _)| SharedString::from(labels.get(label)));
    let theme = prefs.theme.clone();
    let sender = host.sender.clone();
    let options = options(click, menu_size(), cx, |scale, display| {
        menu_position(click, scale, display.bounds())
    });
    cx.open_window(options, move |w, cx| {
        w.set_window_title("Codex Report · Menu");
        let popup = cx.new(|cx| {
            let focus = cx.focus_handle();
            w.focus(&focus, cx);
            cx.observe_window_activation(w, |_, w, _| {
                if !w.is_window_active() {
                    w.remove_window();
                }
            })
            .detach();
            Popup {
                rect,
                names,
                labels,
                theme,
                sender,
                focus,
                selected: None,
            }
        });
        w.activate_window();
        popup
    })
}

pub(super) struct Popup {
    rect: Rect,
    names: [SharedString; ACTIONS.len()],
    theme: String,
    labels: Labels,
    sender: async_channel::Sender<Command>,
    focus: FocusHandle,
    selected: Option<usize>,
}

fn step(current: Option<usize>, backwards: bool) -> usize {
    let n = ACTIONS.len();
    match (current, backwards) {
        (None, false) => 0,
        (None, true) => n - 1,
        (Some(i), false) => (i + 1) % n,
        (Some(i), true) => (i + n - 1) % n,
    }
}

impl Popup {
    fn invoke(&self, index: usize, w: &mut Window) {
        w.remove_window();
        let command = match ACTIONS[index].2 {
            Command::Quick => Command::TrayQuick(self.rect),
            other => other,
        };
        let _ = self.sender.try_send(command);
    }
    fn key_down(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => w.remove_window(),
            "down" | "up" | "tab" => {
                let back = event.keystroke.key == "up"
                    || (event.keystroke.key == "tab" && event.keystroke.modifiers.shift);
                self.selected = Some(step(self.selected, back));
            }
            "home" => self.selected = Some(0),
            "end" => self.selected = Some(ACTIONS.len() - 1),
            "enter" | "space" => {
                if let Some(i) = self.selected
                    && !event.is_held
                {
                    self.invoke(i, w);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for Popup {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = match self.theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => matches!(
                w.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        };
        let color = |light, dark_color| Hsla::from(rgb(if dark { dark_color } else { light }));
        let ink = color(0x23334d, 0xe0e7f2);
        let muted = color(0x5e6e85, 0xa0aec2);
        let accent = color(0x225fc9, 0x8cbaff);
        let rule = color(0xe6ebf2, 0x303946);
        let divider = || {
            div()
                .mx(px(9.))
                .my(px(5.))
                .h(px(1.))
                .flex_shrink_0()
                .bg(rule)
        };
        let header = row()
            .h(px(42.))
            .px(px(9.))
            .gap(px(10.))
            .flex_shrink_0()
            .child(app_mark())
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Codex Report"),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child(concat!("v", env!("CARGO_PKG_VERSION"))),
            );
        let mut card = col()
            .id("tray-menu")
            .size_full()
            .track_focus(&self.focus)
            .role(Role::Menu)
            .aria_label("Codex Report")
            .font(crate::view::ui_font(cx, &self.labels))
            .text_color(ink)
            .text_size(px(14.))
            .line_height(px(20.))
            .p(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(color(0xdbe3ee, 0x394251))
            .bg(color(0xffffff, 0x171d27))
            .on_key_down(cx.listener(Self::key_down))
            .child(header)
            .child(divider());
        for (i, (_, path, command)) in ACTIONS.into_iter().enumerate() {
            if matches!(command, Command::Restart) {
                card = card.child(divider());
            }
            let selected = self.selected == Some(i);
            let exit = matches!(command, Command::Quit);
            let hover = if exit {
                color(0xffeded, 0x40262c)
            } else {
                color(0xeaf2ff, 0x253552)
            };
            let active = if exit {
                color(0xc5323e, 0xff9397)
            } else {
                accent
            };
            let icon_color = if selected { active } else { muted };
            let label = self.names[i].clone();
            card = card.child(
                row()
                    .id(("tray-action", i))
                    .h(px(ITEM))
                    .px(px(12.))
                    .gap(px(12.))
                    .flex_shrink_0()
                    .rounded(crate::view::CONTROL_RADIUS)
                    .cursor_pointer()
                    .role(Role::MenuItem)
                    .aria_label(label.clone())
                    .when(selected, |d| {
                        d.bg(hover).text_color(active).aria_active_descendant()
                    })
                    .child(
                        svg()
                            .path(path)
                            .size(px(16.))
                            .flex_shrink_0()
                            .text_color(icon_color),
                    )
                    .child(label)
                    .on_hover(cx.listener(move |v, inside, _, cx| {
                        if *inside {
                            v.selected = Some(i);
                        } else if v.selected == Some(i) {
                            v.selected = None;
                        }
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        cx.stop_propagation();
                        v.invoke(i, w);
                    })),
            );
        }
        card
    }
}

#[cfg(test)]
mod tests {
    use super::{ACTIONS, GAP, menu_position, menu_size, step, today_position};
    use gpui_kit::{Bounds, point, px, size};
    use tray_icon::{
        Rect,
        dpi::{PhysicalPosition, PhysicalSize},
    };

    fn icon(x: f64, y: f64) -> Rect {
        Rect {
            position: PhysicalPosition::new(x, y),
            size: PhysicalSize::new(32, 32),
        }
    }

    #[test]
    fn anchors_above_taskbar_at_double_scale() {
        let work = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1032.)));
        let p = today_position(
            icon(3000., 2090.),
            2.,
            work,
            crate::quick::panel_size(false),
        );
        assert_eq!(p.bottom(), work.bottom() - px(GAP));
        assert_eq!(p.center().x, px(1508.));
    }
    #[test]
    fn stays_inside_side_and_top_taskbars_on_negative_displays() {
        let work = Bounds::new(point(px(-1240.), px(48.)), size(px(1240.), px(900.)));
        let left = today_position(
            icon(-1912., 630.),
            1.5,
            work,
            crate::quick::panel_size(true),
        );
        assert_eq!(left.left(), work.left() + px(GAP));
        let top = today_position(icon(-40., 22.), 1.5, work, crate::quick::panel_size(true));
        assert_eq!(top.top(), work.top() + px(GAP));
        assert_eq!(top.right(), work.right() - px(GAP));
        let corner = today_position(icon(1., 1410.), 1.5, work, crate::quick::panel_size(true));
        assert_eq!(corner.right(), work.right() - px(GAP));
        assert_eq!(corner.bottom(), work.bottom() - px(GAP));
    }
    #[test]
    fn today_is_anchored_and_fits_a_short_work_area() {
        let work = Bounds::new(point(px(0.), px(0.)), size(px(1024.), px(480.)));
        let p = today_position(icon(1910., 988.), 2., work, crate::quick::panel_size(false));
        assert_eq!(p.top(), px(GAP));
        assert_eq!(p.bottom(), work.bottom() - px(GAP));
        assert_eq!(p.right(), work.right() - px(GAP));
        assert_eq!(p.size.width, crate::quick::panel_size(false).width);
    }
    #[test]
    fn menu_starts_at_the_actual_click_even_inside_the_taskbar() {
        let screen = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.)));
        let menu = menu_position(PhysicalPosition::new(3006., 2102.), 2., screen);
        assert_eq!((menu.left(), menu.bottom()), (px(1503.), px(1051.)));
        assert_eq!(menu.size, menu_size());
        let right = menu_position(PhysicalPosition::new(3800., 2102.), 2., screen);
        assert_eq!((right.right(), right.bottom()), (px(1900.), px(1051.)));
    }
    #[test]
    fn menu_flips_below_the_click_on_a_scaled_negative_monitor() {
        let screen = Bounds::new(point(px(-1280.), px(-100.)), size(px(1280.), px(720.)));
        let menu = menu_position(PhysicalPosition::new(-60., -120.), 1.5, screen);
        assert_eq!((menu.right(), menu.top()), (px(-40.), px(-80.)));
        let tiny = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(180.)));
        assert_eq!(
            menu_position(PhysicalPosition::new(80., 75.), 1., tiny),
            tiny
        );
    }
    #[test]
    fn keyboard_wraps_between_report_and_app_controls() {
        let last = ACTIONS.len() - 1;
        assert_eq!(step(None, false), 0);
        assert_eq!(step(None, true), last);
        assert_eq!(step(Some(last), false), 0);
        assert_eq!(step(Some(0), true), last);
    }
}
