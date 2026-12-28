//! Native status icon and shared commands. Keep a system-rendered menu on
//! platforms that own the menu surface, and as a Windows fallback.
use super::{Command, Desktop};
use crate::locale::Labels;
use anyhow::Result;
#[cfg(windows)]
use gpui_kit::{AnyWindowHandle, AppContext, AsyncApp};
use gpui_kit::{App, AssetSource, DevicePixels, SvgRenderer, SvgSize, size};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{IconMenuItem, Menu, MenuEvent, PredefinedMenuItem},
};
#[cfg(windows)]
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent, dpi::PhysicalPosition};

#[cfg(windows)]
mod popup;

const ACTIONS: [(&str, &str, Command); 4] = [
    ("quick", "icons/chart-column.svg", Command::Quick),
    ("open", "icons/app-window.svg", Command::Open),
    ("restart", "icons/rotate-cw.svg", Command::Restart),
    ("quit", "icons/power.svg", Command::Quit),
];

fn icon() -> Result<Icon> {
    let mut rgba = Vec::new();
    for y in 0i32..64 {
        for x in 0i32..64 {
            let outside = (x - x.clamp(15, 48)).pow(2) + (y - y.clamp(15, 48)).pow(2) > 225;
            let bar = [(12, 34), (27, 17), (42, 25)]
                .iter()
                .any(|&(left, top)| (left..left + 10).contains(&x) && (top..48).contains(&y));
            rgba.extend(if outside {
                [0, 0, 0, 0]
            } else if bar {
                [255, 255, 255, 255]
            } else {
                [39, 102, 218, 255]
            });
        }
    }
    Ok(Icon::from_rgba(rgba, 64, 64)?)
}

fn menu_icon(
    source: &dyn AssetSource,
    renderer: &SvgRenderer,
    path: &str,
) -> Option<tray_icon::menu::Icon> {
    let bytes = source.load(path).ok()??;
    let svg = renderer.parse_svg(&bytes).ok()?;
    let side = if cfg!(windows) { 16 } else { 32 };
    let edge = DevicePixels(side);
    let image = renderer
        .render_parsed(&svg, SvgSize::ExactSize(size(edge, edge)))
        .ok()?;
    // The bundled line icons are monochrome. Tint their alpha masks so the
    // glyphs stay legible against both light and dark native menu surfaces.
    let (pixels, _) = image.as_bytes(0)?.as_chunks::<4>();
    let rgba = pixels.iter().flat_map(|px| [70, 124, 204, px[3]]).collect();
    tray_icon::menu::Icon::from_rgba(rgba, side as u32, side as u32).ok()
}

fn native_menu(host: &Desktop, cx: &App) -> Result<(Menu, Vec<IconMenuItem>)> {
    let menu = Menu::new();
    let labels = Labels::new(&host.prefs.borrow().lang);
    let mut items = vec![];
    let mut ids = vec![];
    for (key, path, action) in ACTIONS {
        if matches!(action, Command::Restart) {
            menu.append(&PredefinedMenuItem::separator())?;
        }
        let icon = menu_icon(cx.asset_source().as_ref(), &cx.svg_renderer(), path);
        let item = IconMenuItem::new(labels.get(key), true, icon, None);
        menu.append(&item)?;
        ids.push((item.id().clone(), action));
        items.push(item);
    }
    let tx = host.sender.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if let Some((_, cmd)) = ids.iter().find(|(id, _)| *id == event.id) {
            let _ = tx.try_send(*cmd);
        }
    }));
    Ok((menu, items))
}

pub(super) struct Tray {
    #[cfg_attr(not(windows), allow(dead_code))]
    icon: TrayIcon,
    items: Vec<IconMenuItem>,
    #[cfg(windows)]
    popup: Option<AnyWindowHandle>,
}
impl Tray {
    pub(super) fn new(host: &Desktop, _cx: &App) -> Result<Self> {
        let builder = TrayIconBuilder::new()
            .with_icon(icon()?)
            .with_tooltip("Codex Report");
        #[cfg(not(windows))]
        let (builder, items) = {
            let (menu, items) = native_menu(host, _cx)?;
            (
                builder
                    .with_menu(Box::new(menu))
                    .with_menu_on_left_click(true),
                items,
            )
        };
        #[cfg(windows)]
        let (builder, items) = (builder.with_menu_on_left_click(false), vec![]);
        let icon = builder.build()?;
        #[cfg(windows)]
        {
            let tx = host.sender.clone();
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                let TrayIconEvent::Click {
                    button,
                    button_state: MouseButtonState::Up,
                    rect,
                    position,
                    ..
                } = event
                else {
                    return;
                };
                let cmd = match button {
                    MouseButton::Left => Command::TrayQuick(rect),
                    MouseButton::Right => Command::TrayMenu {
                        icon: rect,
                        click: position,
                    },
                    _ => return,
                };
                let _ = tx.try_send(cmd);
            }));
        }
        Ok(Self {
            icon,
            items,
            #[cfg(windows)]
            popup: None,
        })
    }
    pub(super) fn relabel(&self, lang: &str) {
        if self.items.is_empty() {
            return;
        }
        let labels = Labels::new(lang);
        for (item, (name, _, _)) in self.items.iter().zip(ACTIONS) {
            item.set_text(labels.get(name));
        }
    }

    #[cfg(windows)]
    pub(super) fn dismiss(&mut self, cx: &mut App) {
        if let Some(window) = self.popup.take() {
            let _ = window.update(cx, |_, w, _| w.remove_window());
        }
    }

    #[cfg(windows)]
    pub(super) async fn show_today(
        &mut self,
        rect: tray_icon::Rect,
        host: &Desktop,
        cx: &mut AsyncApp,
    ) {
        let task = cx.update(|cx| {
            self.dismiss(cx);
            let options = popup::today_options(
                rect,
                crate::quick::panel_size(host.service.config.offline),
                cx,
            );
            let host = host.clone();
            gpui_kit::open_window(options, cx, move |w, cx| {
                w.set_window_title("Codex Report · Today");
                let board = cx.new(|cx| {
                    let board = crate::Board::new(host, true, w, cx);
                    cx.observe_window_activation(w, |_, w, _| {
                        if !w.is_window_active() {
                            w.remove_window();
                        }
                    })
                    .detach();
                    board
                });
                w.activate_window();
                board
            })
        });
        match task.await {
            Ok((window, _)) => self.popup = Some(window),
            Err(error) => {
                eprintln!("Today popup: {error}");
                host.send(Command::Quick);
            }
        }
    }

    #[cfg(windows)]
    pub(super) async fn show_menu(
        &mut self,
        rect: tray_icon::Rect,
        click: PhysicalPosition<f64>,
        host: &Desktop,
        cx: &mut AsyncApp,
    ) {
        if !self.items.is_empty() {
            return;
        }
        let task = cx.update(|cx| {
            self.dismiss(cx);
            popup::open(rect, click, host, cx)
        });
        match task.await {
            Ok(window) => self.popup = Some(window.into()),
            Err(err) => {
                eprintln!("Tray popup: {err}");
                // If a renderer cannot open a popup the user still needs a way
                // to restart or quit from the tray.
                match cx.update(|cx| native_menu(host, cx)) {
                    Ok((menu, items)) => {
                        self.icon.set_menu(Some(Box::new(menu)));
                        self.items = items;
                    }
                    Err(error) => eprintln!("Tray menu: {error}"),
                }
                host.send(Command::Open);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ACTIONS, Labels, SvgRenderer, menu_icon};
    use gpui_kit::assets::AllAssets;

    #[test]
    fn all_actions_have_native_icons_and_localized_names() {
        let renderer = SvgRenderer::new(std::sync::Arc::new(AllAssets));
        for (label, icon, _) in ACTIONS {
            assert!(menu_icon(&AllAssets, &renderer, icon).is_some(), "{icon}");
            for lang in ["zh", "en", "ja"] {
                assert_ne!(Labels::new(lang).get(label), label);
            }
        }
    }
}
