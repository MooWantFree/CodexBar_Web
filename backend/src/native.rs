use anyhow::Result;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

pub fn choose(dir: &Path) -> Result<Option<PathBuf>> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        Ok(rfd::FileDialog::new()
            .set_title("Choose Codex log folder")
            .set_directory(dir)
            .pick_folder())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let out = std::process::Command::new("zenity")
            .args([
                "--file-selection",
                "--directory",
                "--title=Choose Codex log folder",
            ])
            .current_dir(dir)
            .output()
            .or_else(|_| {
                std::process::Command::new("kdialog")
                    .arg("--getexistingdirectory")
                    .arg(dir)
                    .output()
            })?;
        match out.status.code() {
            Some(0) => Ok(Some(PathBuf::from(
                String::from_utf8(out.stdout)?.trim_end(),
            ))),
            Some(1) => Ok(None),
            _ => anyhow::bail!("Folder picker failed"),
        }
    }
}

#[cfg(any(windows, target_os = "macos", feature = "linux-tray"))]
mod menu {
    use super::*;
    use tray_icon::{
        menu::{Menu, MenuEvent, MenuItem},
        Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };
    pub struct Actions {
        _icon: TrayIcon,
        open: MenuItem,
        restart: MenuItem,
        quit: MenuItem,
    }
    impl Actions {
        pub fn new() -> Result<Self> {
            let open = MenuItem::new("打开网页", true, None);
            let restart = MenuItem::new("重启", true, None);
            let quit = MenuItem::new("退出", true, None);
            let menu = Menu::with_items(&[&open, &restart, &quit])?;
            let mut pixels = Vec::with_capacity(64 * 64 * 4);
            for y in 0_i32..64 {
                for x in 0_i32..64 {
                    let outside = (x - x.clamp(16, 47)).pow(2) + (y - y.clamp(16, 47)).pow(2) > 256;
                    let arrow = (13..=23).contains(&x) && ((y - 32).abs() + x - 22).abs() <= 2;
                    let bars = [(29, 36), (38, 28), (47, 20)].iter().any(|&(left, top)| {
                        (left..left + 5).contains(&x) && (top..46).contains(&y)
                    });
                    pixels.extend(if outside {
                        [0, 0, 0, 0]
                    } else if arrow || bars {
                        [255; 4]
                    } else {
                        [39, 122, 217, 255]
                    });
                }
            }
            let icon = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("Codex Token Report")
                .with_menu_on_left_click(!cfg!(windows))
                .with_icon(Icon::from_rgba(pixels, 64, 64)?)
                .build()?;
            Ok(Self {
                _icon: icon,
                open,
                restart,
                quit,
            })
        }
        pub fn poll(&self, url: &str) -> Option<bool> {
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id() == self.restart.id() {
                    return Some(true);
                }
                if event.id() == self.quit.id() {
                    return Some(false);
                }
                if event.id() == self.open.id() {
                    let _ = open::that_detached(url);
                }
            }
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                if matches!(
                    event,
                    TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    }
                ) {
                    let _ = open::that_detached(url);
                }
            }
            None
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub fn run(tray: bool, url: &str, stop: &Receiver<()>) -> Result<bool> {
    use tao::{
        event::{Event, WindowEvent},
        event_loop::{ControlFlow, EventLoop},
        platform::run_return::EventLoopExtRunReturn,
    };
    let mut events = EventLoop::new();
    let menu = tray.then(menu::Actions::new).transpose()?;
    #[cfg(feature = "desktop")]
    let _desktop = if !tray {
        use tao::{dpi::LogicalSize, window::WindowBuilder};
        let window = WindowBuilder::new()
            .with_title("Codex Token Report")
            .with_inner_size(LogicalSize::new(1320, 880))
            .with_min_inner_size(LogicalSize::new(980, 680))
            .build(&events)?;
        let browser = wry::WebViewBuilder::new().with_url(url).build(&window)?;
        Some((browser, window))
    } else {
        None
    };
    #[cfg(not(feature = "desktop"))]
    anyhow::ensure!(tray, "请启用 Cargo 的 desktop 功能构建桌面窗口");
    let mut restart = false;
    events.run_return(|event, _, flow| {
        *flow = ControlFlow::WaitUntil(
            std::time::Instant::now() + std::time::Duration::from_millis(80),
        );
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *flow = ControlFlow::Exit;
        } else if let Event::MainEventsCleared = event {
            if stop.try_recv().is_ok() {
                *flow = ControlFlow::Exit;
            }
            if let Some(action) = menu.as_ref().and_then(|m| m.poll(url)) {
                restart = action;
                *flow = ControlFlow::Exit;
            }
        }
    });
    Ok(restart)
}

#[cfg(all(target_os = "linux", feature = "linux-tray"))]
pub fn run(tray: bool, url: &str, stop: &Receiver<()>) -> Result<bool> {
    use gtk::prelude::*;
    gtk::init()?;
    let menu = tray.then(menu::Actions::new).transpose()?;
    #[cfg(feature = "desktop")]
    let desktop = if !tray {
        use wry::WebViewBuilderExtUnix;
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_default_size(1320, 880);
        window.set_title("Codex Token Report");
        let view = wry::WebViewBuilder::new()
            .with_url(url)
            .build_gtk(&window)?;
        window.show_all();
        Some((view, window))
    } else {
        None
    };
    #[cfg(not(feature = "desktop"))]
    anyhow::ensure!(tray, "请启用 Cargo 的 desktop 功能构建桌面窗口");
    loop {
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }
        if stop.try_recv().is_ok() {
            return Ok(false);
        }
        if let Some(action) = menu.as_ref().and_then(|m| m.poll(url)) {
            return Ok(action);
        }
        #[cfg(feature = "desktop")]
        if desktop.as_ref().is_some_and(|(_, w)| !w.is_visible()) {
            return Ok(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
}
#[cfg(not(any(
    windows,
    target_os = "macos",
    all(target_os = "linux", feature = "linux-tray")
)))]
pub fn run(_: bool, _: &str, _: &Receiver<()>) -> Result<bool> {
    anyhow::bail!("当前构建没有图形界面。Linux 请安装 GTK 和 AppIndicator 并启用 linux-tray 功能。")
}
