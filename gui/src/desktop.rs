use crate::{Board, model::Preferences};
use anyhow::Result;
use async_channel::Sender;
use codex_report::service::State;
use gpui_kit::*;
use std::{cell::Cell, path::Path, rc::Rc, time::Duration};

mod tray;
use tray::Tray;

#[derive(Clone, Copy)]
pub enum Command {
    Open,
    Quick,
    Restart,
    Quit,
    #[cfg(windows)]
    TrayMenu {
        icon: tray_icon::Rect,
        click: tray_icon::dpi::PhysicalPosition<f64>,
    },
    #[cfg(windows)]
    TrayQuick(tray_icon::Rect),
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

fn bounds(p: &Preferences, cx: &App) -> WindowBounds {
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
        window_bounds: Some(if quick {
            WindowBounds::centered(
                None,
                crate::quick::panel_size(host.service.config.offline),
                cx,
            )
        } else {
            bounds(&host.prefs.borrow(), cx)
        }),
        window_min_size: Some(if quick {
            size(px(366.), px(396.))
        } else {
            size(px(960.), px(620.))
        }),
        ..crate::chrome::frame_options(quick)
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
        .with_assets(crate::icons::ReportAssets)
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
            Tray::new(&host, cx)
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
            #[cfg(windows)]
            let mut tray = tray;
            while let Ok(cmd) = rx.recv().await {
                #[cfg(windows)]
                if matches!(cmd, Command::Open | Command::Quick)
                    && let Some(tray) = &mut tray
                {
                    cx.update(|cx| tray.dismiss(cx));
                }
                match cmd {
                    #[cfg(windows)]
                    Command::TrayQuick(rect) => {
                        if let Some(tray) = &mut tray {
                            tray.show_today(rect, &host, cx).await;
                        }
                    }
                    #[cfg(windows)]
                    Command::TrayMenu { icon, click } => {
                        if let Some(tray) = &mut tray {
                            tray.show_menu(icon, click, &host, cx).await;
                        }
                    }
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
