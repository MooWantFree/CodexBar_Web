//! One update session for the whole desktop, including tray-only startup.
mod install;
mod notice;
mod release;
mod ui;

use codex_report::service::State;
use gpui_kit::*;
pub use install::Staged;
pub use notice::open_notice;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::runtime::Handle;
pub const UPDATES_TAB: usize = 3;

pub struct ShowNotice;
impl EventEmitter<ShowNotice> for Updater {}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub auto: bool,
    pub previews: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            auto: true,
            previews: false,
        }
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Checking,
    Current,
    Downloading(u8),
    Ready(Staged),
    Failed(String),
}

impl Phase {
    fn failed(error: anyhow::Error) -> Self {
        if error.is::<reqwest::Error>() {
            Self::Failed("updateNetwork".into())
        } else {
            Self::Failed(format!("{error:#}"))
        }
    }
}

pub struct Updater {
    service: State,
    runtime: Handle,
    options: Options,
    phase: Phase,
    offer: Option<release::Offer>,
    dismissed: bool,
    next_check: i64,
}

impl Updater {
    pub fn new(service: State, runtime: Handle, options: Options, cx: &mut Context<Self>) -> Self {
        if !service.config.offline {
            cx.spawn(async move |weak, cx| {
                loop {
                    if weak.update(cx, |u, cx| u.check(false, cx)).is_err() {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_secs(60))
                        .await;
                }
            })
            .detach();
        }
        Self {
            service,
            runtime,
            options,
            phase: Phase::Idle,
            offer: None,
            dismissed: false,
            next_check: 0,
        }
    }
    pub fn available(&self) -> bool {
        self.offer.is_some() && !self.dismissed
    }
    pub fn busy(&self) -> bool {
        matches!(self.phase, Phase::Checking | Phase::Downloading(_))
    }
    pub fn take_ready(&mut self) -> Option<Staged> {
        if matches!(self.phase, Phase::Ready(_))
            && let Phase::Ready(staged) = std::mem::take(&mut self.phase)
        {
            return Some(staged);
        }
        None
    }

    fn check(&mut self, manual: bool, cx: &mut Context<Self>) {
        let now = chrono::Utc::now().timestamp();
        if self.service.config.offline
            || self.busy()
            || (!manual && (!self.options.auto || now < self.next_check))
        {
            return;
        }
        // A verified download stays in the tray when the user postpones
        // restarting. Remind them without downloading the file again.
        if matches!(self.phase, Phase::Ready(_)) {
            self.next_check = now + release::DAY;
            self.dismissed = false;
            cx.emit(ShowNotice);
            cx.notify();
            return;
        }
        self.phase = Phase::Checking;
        self.next_check = now + release::DAY;
        cx.notify();
        let service = self.service.clone();
        let options = self.options;
        let work = self
            .runtime
            .spawn(async move { release::check(&service, options, manual).await });
        cx.spawn(async move |weak, cx| {
            let result = work.await.map_err(anyhow::Error::from).and_then(|v| v);
            let _ = weak.update(cx, |u, cx| {
                match result {
                    Ok((offer, next_check, fresh)) => {
                        u.next_check = next_check;
                        u.dismissed = false;
                        u.phase = if offer.is_some() {
                            Phase::Idle
                        } else {
                            Phase::Current
                        };
                        u.offer = offer;
                        // A cached check repopulates Settings on relaunch without
                        // repeatedly opening the reminder for the same release.
                        if fresh && !manual && u.options.auto && u.available() {
                            cx.emit(ShowNotice);
                        }
                    }
                    Err(e) => u.phase = Phase::failed(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        if self.service.config.offline || self.busy() || matches!(self.phase, Phase::Ready(_)) {
            return;
        }
        let Some(file) = self.offer.as_ref().and_then(|o| o.file.clone()) else {
            return;
        };
        self.phase = Phase::Downloading(0);
        self.dismissed = false;
        cx.notify();
        let service = self.service.clone();
        let (tx, rx) = async_channel::unbounded();
        let work = self.runtime.spawn(async move {
            release::download(&service, file, move |progress| {
                let _ = tx.try_send(progress);
            })
            .await
        });
        cx.spawn(async move |weak, cx| {
            while let Ok(n) = rx.recv().await {
                let _ = weak.update(cx, |u, cx| {
                    u.phase = Phase::Downloading(n);
                    cx.notify();
                });
            }
            let result = work.await.map_err(anyhow::Error::from).and_then(|v| v);
            let _ = weak.update(cx, |u, cx| {
                u.phase = match result {
                    Ok(staged) => {
                        u.next_check = chrono::Utc::now().timestamp() + release::DAY;
                        cx.emit(ShowNotice);
                        Phase::Ready(staged)
                    }
                    Err(e) => Phase::failed(e),
                };
                cx.notify();
            });
        })
        .detach();
    }
}
