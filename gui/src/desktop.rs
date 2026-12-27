use crate::{Board, locale::Labels, model::Preferences};
use anyhow::Result;
use async_channel::Sender;
use codex_report::service::State;
use gpui_kit::*;
use std::{cell::Cell, path::Path, rc::Rc, time::Duration};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem},
};

#[derive(Clone, Copy)]
pub enum Command {
    Open,
    Quick,
    Restart,
    Quit,
    LocalChange,
    Language,
}

#[derive(Clone)]
pub struct Desktop {
    pub service: State,
    pub runtime: tokio::runtime::Handle,
    pub sender: Sender<Command>,
    pub prefs: Rc<std::cell::RefCell<Preferences>>,
}
impl Desktop {
    pub fn send(&self, msg: Command) {
        let _ = self.sender.try_send(msg);
    }
}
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
struct Tray {
    _icon: TrayIcon,
    items: Vec<MenuItem>,
}
const ACTIONS: [(&str, Command); 4] = [
    ("quick", Command::Quick),
    ("open", Command::Open),
    ("restart", Command::Restart),
    ("quit", Command::Quit),
];
impl Tray {
    fn new(host: &Desktop) -> Result<Self> {
        let menu = Menu::new();
        let labels = Labels::new(&host.prefs.borrow().lang);
        let mut items = vec![];
        let mut ids = vec![];
        for (key, action) in ACTIONS {
            let item = MenuItem::new(labels.get(key), true, None);
            menu.append(&item)?;
            ids.push((item.id().clone(), action));
            items.push(item);
        }
        let icon = TrayIconBuilder::new()
            .with_icon(icon()?)
            .with_tooltip("Codex Report")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(!cfg!(windows))
            .build()?;
        let tx = host.sender.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if let Some((_, cmd)) = ids.iter().find(|(id, _)| *id == event.id) {
                let _ = tx.try_send(*cmd);
            }
        }));
        let tx = host.sender.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if cfg!(windows)
                && matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                )
            {
                let _ = tx.try_send(Command::Quick);
            }
        }));
        Ok(Self { _icon: icon, items })
    }
    fn relabel(&self, lang: &str) {
        let labels = Labels::new(lang);
        for (item, (name, _)) in self.items.iter().zip(ACTIONS) {
            item.set_text(labels.get(name));
        }
    }
}

fn bounds(p: &Preferences, quick: bool, cx: &App) -> WindowBounds {
    if quick {
        return WindowBounds::centered(None, size(px(396.), px(538.)), cx);
    }
    if let Some([x, y, w, h]) = p.bounds {
        let b = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        if w >= 960.
            && h >= 620.
            && cx
                .displays()
                .iter()
                .any(|d| d.bounds().contains(&point(px(x + 100.), px(y + 20.))))
        {
            return WindowBounds::Windowed(b);
        }
    }
    let mut initial = size(px(1340.), px(860.));
    if let Some(d) = cx.primary_display() {
        initial.width = initial.width.min(d.bounds().size.width * 0.94);
        initial.height = initial.height.min(d.bounds().size.height * 0.90);
    }
    WindowBounds::centered(None, initial, cx)
}
fn open(
    host: Desktop,
    quick: bool,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<Board>)>> {
    let options = WindowOptions {
        window_bounds: Some(bounds(&host.prefs.borrow(), quick, cx)),
        window_min_size: Some(if quick {
            size(px(366.), px(396.))
        } else {
            size(px(960.), px(620.))
        }),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(if quick {
            "Codex Report · Today"
        } else {
            "Codex Report"
        });
        cx.new(|cx| Board::new(host, quick, window, cx))
    })
}
pub fn load_prefs(dir: &Path) -> Preferences {
    std::fs::read(dir.join("desktop.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
pub fn run(service: State, rt: tokio::runtime::Handle, tray: bool, hidden: bool) -> Result<bool> {
    let (tx, rx) = async_channel::unbounded();
    let prefs = load_prefs(&service.config.data);
    let restart = Rc::new(Cell::new(false));
    let should_restart = restart.clone();
    let sender = tx.clone();
    let signal = service.config.data.join(".gui-activate");
    let watcher = rt.spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(700)).await;
            if tokio::fs::remove_file(&signal).await.is_ok()
                && sender.send(Command::Open).await.is_err()
            {
                break;
            }
        }
    });
    let app = gpui_kit::application()
        .with_assets(assets::AllAssets)
        .with_quit_mode(QuitMode::Explicit);
    let wake = tx.clone();
    app.on_reopen(move |_| {
        let _ = wake.try_send(Command::Open);
    });
    let failure = Rc::new(std::cell::RefCell::new(None));
    let errors = failure.clone();
    app.run(move |cx| {
        gpui_kit::init(cx);
        let host = Desktop {
            service,
            runtime: rt,
            prefs: Rc::new(std::cell::RefCell::new(prefs)),
            sender: tx,
        };
        let tray = if tray {
            Tray::new(&host)
                .map_err(|err| eprintln!("Tray: {err}"))
                .ok()
        } else {
            None
        };
        if !hidden || tray.is_none() {
            host.send(Command::Open);
        }
        if tray.is_none() {
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
        }
        cx.spawn(async move |cx| {
            let mut handles: [Option<(AnyWindowHandle, WeakEntity<Board>)>; 2] = [None, None];
            while let Ok(cmd) = rx.recv().await {
                match cmd {
                    Command::Quit | Command::Restart => {
                        should_restart.set(matches!(cmd, Command::Restart));
                        cx.update(|cx| cx.quit());
                        break;
                    }
                    Command::Language | Command::LocalChange => {
                        if let Some(tray) = &tray {
                            tray.relabel(&host.prefs.borrow().lang);
                        }
                        cx.update(|cx| {
                            for (_, board) in handles.iter().flatten() {
                                let _ = board.update_in(cx, |view, w, cx| {
                                    if view.quick {
                                        view.sync_external(w, cx);
                                    }
                                });
                            }
                        });
                    }
                    Command::Quick | Command::Open => {
                        let quick = matches!(cmd, Command::Quick);
                        let handle = &mut handles[quick as usize];
                        if let Some((h, _)) = handle
                            && cx
                                .update(|cx| {
                                    h.update(cx, |_, w, cx| {
                                        w.activate_window();
                                        cx.activate(true);
                                    })
                                })
                                .is_ok()
                        {
                            continue;
                        }
                        let task = cx.update(|cx| open(host.clone(), quick, cx));
                        match task.await {
                            Ok((h, view)) => {
                                *handle = Some((h, view.downgrade()));
                                cx.update(|cx| cx.activate(true));
                            }
                            Err(error) => {
                                *errors.borrow_mut() = Some(error);
                                cx.update(|cx| cx.quit());
                                break;
                            }
                        }
                    }
                }
            }
        })
        .detach();
    });
    watcher.abort();
    if let Some(e) = failure.borrow_mut().take() {
        return Err(e);
    }
    Ok(restart.get())
}
