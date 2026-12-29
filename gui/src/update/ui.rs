use super::{Phase, release};
use crate::{Board, desktop::Command, locale::Labels, model::Slot, view::*};
use gpui_kit::{
    component::{Disableable, Sizable, Size, checkbox::Checkbox},
    prelude::FluentBuilder,
    *,
};

impl Phase {
    pub(super) fn status(&self, labels: &Labels) -> String {
        match self {
            Phase::Checking => labels.get("checkingUpdates"),
            Phase::Current => labels.get("upToDate"),
            Phase::Failed(err) => format!("{} · {}", labels.get("updateFailed"), labels.get(err)),
            Phase::Downloading(n) => format!("{} {n}%", labels.get("downloadingUpdate")),
            Phase::Ready(_) => labels.get("downloadedUpdate"),
            Phase::Idle => String::new(),
        }
    }
}

impl release::Offer {
    pub(super) fn label(&self, labels: &Labels) -> String {
        if let Some(file) = &self.file
            && self.tag == format!("v{}", release::VERSION)
        {
            format!("{}  ·  {} {}", self.tag, labels.get("newBuild"), file.build)
        } else {
            format!("{}  {}", labels.get("updateAvailable"), self.tag)
        }
    }
}

pub(super) fn current(labels: &Labels) -> String {
    let mut current = format!("Codex Token Report  v{}", release::VERSION);
    if let Some(build) = release::BUILD {
        current += &format!("  ·  {} {build}", labels.get("buildNo"));
    }
    current
}

impl Board {
    pub(crate) fn update_settings(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let updates = self.host.updates.read(cx);
        let offline = self.host.service.config.offline;
        let busy = updates.busy() || self.results.pending(Slot::Proxy);
        let ready = matches!(updates.phase, Phase::Ready(_));
        let status = if offline {
            self.t("offlineUpdates")
        } else {
            updates.phase.status(&self.labels)
        };
        let failed = matches!(updates.phase, Phase::Failed(_));
        let offer = updates.offer.as_ref().map(|o| {
            (
                o.label(&self.labels),
                release::page(&o.tag),
                o.notes.clone(),
                o.file.is_some(),
                updates.dismissed,
            )
        });
        let current = current(&self.labels);
        let mut content = panel(cx).child(
            row().gap_3().justify_between().child(title(current)).child(
                btn(
                    "checkUpdates",
                    self.t("checkUpdates"),
                    offer.is_none(),
                    cx,
                    |v, _, cx| {
                        v.host.updates.update(cx, |u, cx| u.check(true, cx));
                    },
                )
                .with_size(Size::Medium)
                .disabled(offline || busy || ready),
            ),
        );
        if !status.is_empty() {
            content = content.child(note(status, cx).when(failed, |d| d.text_color(warning(cx))));
        }
        let options = self.prefs.updates;
        content = content
            .child(
                Checkbox::new("autoUpdates")
                    .label(self.t("autoUpdates"))
                    .checked(options.auto)
                    .on_change(cx.listener(|v, value: &bool, _, cx| {
                        v.prefs.updates.auto = *value;
                        v.save();
                        v.host.updates.update(cx, |u, cx| {
                            u.options.auto = *value;
                            if *value {
                                u.check(false, cx);
                            }
                        });
                        cx.notify();
                    })),
            )
            .child(
                Checkbox::new("previewUpdates")
                    .label(self.t("previewUpdates"))
                    .checked(options.previews)
                    .disabled(busy || ready)
                    .on_change(cx.listener(|v, value: &bool, _, cx| {
                        v.prefs.updates.previews = *value;
                        v.save();
                        v.host.updates.update(cx, |u, cx| {
                            u.options.previews = *value;
                            u.next_check = 0;
                            u.offer = None;
                            u.phase = Phase::Idle;
                            u.check(false, cx);
                            cx.notify();
                        });
                        cx.notify();
                    })),
            );
        let mut out = scroller("updateSettings").child(content);
        if let Some((label, url, notes, installable, dismissed)) = offer {
            let mut actions = row().gap_2();
            actions = actions
                .child(
                    btn(
                        "releasePage",
                        self.t("releasePage"),
                        !installable,
                        cx,
                        move |_, _, cx| cx.open_url(&url),
                    )
                    .disabled(offline),
                )
                .child(div().flex_1());
            if ready {
                actions = actions.child(btn(
                    "discardUpdate",
                    self.t("cancel"),
                    false,
                    cx,
                    |v, _, cx| {
                        v.host.updates.update(cx, |u, cx| {
                            u.phase = Phase::Idle;
                            cx.notify();
                        });
                    },
                ));
            } else if !dismissed && !busy {
                actions = actions.child(btn(
                    "updateLater",
                    self.t("updateLater"),
                    false,
                    cx,
                    |v, _, cx| {
                        v.host.updates.update(cx, |u, cx| {
                            u.dismissed = true;
                            cx.notify();
                        });
                    },
                ));
            }
            if installable {
                let action = if ready {
                    "installUpdate"
                } else {
                    "downloadUpdate"
                };
                actions = actions.child(
                    btn("applyUpdate", self.t(action), true, cx, move |v, _, cx| {
                        if ready {
                            v.save();
                            v.host.send(Command::Install);
                        } else {
                            v.host.updates.update(cx, |u, cx| u.download(cx));
                        }
                    })
                    .with_size(Size::Medium)
                    .disabled(offline || busy),
                );
            }
            out = out.child(
                panel(cx)
                    .child(title(label).text_color(accent(cx)))
                    .child(actions)
                    .when(!notes.is_empty(), |d| {
                        d.child(div().text_size(px(14.)).child(notes))
                    }),
            );
        }
        out
    }
}
