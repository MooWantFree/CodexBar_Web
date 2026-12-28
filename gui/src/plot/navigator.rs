use super::{
    datetime,
    timeline::{DAY, DragKind, Series, bins},
};
use crate::{Board, view::*};
use gpui_kit::{component::ActiveTheme, *};
use std::{cell::Cell, rc::Rc, time::Instant};

const SLIDER_HEIGHT: f32 = 48.;
const RAIL_HEIGHT: f32 = 18.;
const OVERVIEW_BINS: usize = 256;

impl Board {
    pub(super) fn navigator(&self, series: &Series, cx: &mut Context<Self>) -> Div {
        let domain = series.domain();
        let frame = series.frame();
        let selection = series.view();
        let global = domain.len() > frame.len();
        let bars = bins(&series.data.readings, frame, OVERVIEW_BINS);
        let blue = accent(cx);
        let muted = cx.theme().muted_foreground;
        let surface = bg(cx);
        let grip = cx.theme().background;
        let scrolling = self.timeline.scrolling();
        let owner = cx.weak_entity();
        let rect = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let measure = rect.clone();
        // Capture at window level so the drag continues past the thin track,
        // even when the pointer leaves the chart before mouse-up.
        let move_drag = cx.listener(|v, e: &MouseMoveEvent, _, cx| {
            if !v.timeline.dragging() {
                return;
            }
            if e.pressed_button == Some(MouseButton::Left) {
                v.timeline.drag_to(e.position.x.into());
                v.hover = None;
            } else {
                v.timeline.finish();
            }
            cx.notify();
        });
        let release = cx.listener(|v, e: &MouseUpEvent, _, cx| {
            if e.button == MouseButton::Left && v.timeline.dragging() {
                v.timeline.drag_to(e.position.x.into());
                v.timeline.finish();
                cx.notify();
            }
        });

        let track = canvas(
            move |b, _, _| measure.set(b),
            move |b, _, w, _| {
                if scrolling {
                    w.on_next_frame(move |_, cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if v.timeline.tick(Instant::now()) {
                                cx.notify();
                            }
                        });
                    });
                }
                w.on_mouse_event(move |e: &MouseMoveEvent, phase, w, cx| {
                    if phase.capture() {
                        move_drag(e, w, cx);
                    }
                });
                w.on_mouse_event(move |e: &MouseUpEvent, phase, w, cx| {
                    if phase.capture() {
                        release(e, w, cx);
                    }
                });
                let width = f32::from(b.size.width);
                let height = SLIDER_HEIGHT;
                if width < 1. {
                    return;
                }
                let quad = |x: f32, y: f32, w: f32, h: f32, c: Hsla| {
                    fill(
                        Bounds::new(
                            point(b.origin.x + px(x), b.origin.y + px(y)),
                            size(px(w), px(h)),
                        ),
                        c,
                    )
                };
                let left = frame.fraction(selection.start) * width;
                let right = frame.fraction(selection.end) * width;
                w.paint_quad(quad(0., 0., width, height, surface).corner_radii(px(6.)));
                w.paint_quad(
                    quad(left, 0., right - left, height, blue.opacity(0.1)).corner_radii(px(4.)),
                );
                let step = width / OVERVIEW_BINS as f32;
                for (index, value) in bars {
                    let x = (index as f32 + 0.5) * step;
                    let h = (value.remaining as f32 / 100. * (height - 10.)).max(1.);
                    let c = if (left..=right).contains(&x) {
                        blue.opacity(0.8)
                    } else {
                        muted.opacity(0.42)
                    };
                    w.paint_quad(quad(x - step * 0.41, height - 5. - h, step * 0.82, h, c));
                }
                if selection.len() < frame.len() {
                    w.paint_quad(
                        quad(left, 0., right - left, height, transparent_black())
                            .corner_radii(px(4.))
                            .border_widths(px(1.5))
                            .border_color(blue),
                    );
                    // A single centered grip indicates that the whole window moves.
                    let center = (left + right) / 2.;
                    w.paint_quad(quad(center - 15., 0., 30., 9., blue).corner_radii(px(4.)));
                    for x in [-4., 0., 4.] {
                        w.paint_quad(quad(center + x - 0.75, 2., 1.5, 5., grip));
                    }
                }
                if global {
                    // The thin rail is the full archive. The chart above it
                    // always shows local context at the current zoom level.
                    let y = height + RAIL_HEIGHT / 2. - 2.;
                    let a = domain.fraction(frame.start) * width;
                    let b = domain.fraction(frame.end) * width;
                    let size = (b - a).max(16.).min(width);
                    let x = ((a + b - size) / 2.).clamp(0., width - size);
                    w.paint_quad(quad(0., y, width, 4., muted.opacity(0.16)).corner_radii(px(2.)));
                    w.paint_quad(
                        quad(x, y - 1., size, 6., blue.opacity(0.75)).corner_radii(px(3.)),
                    );
                }
            },
        )
        .size_full();
        let area = div()
            .id("reset-overview")
            .aria_label(self.t("historyOverview"))
            .cursor(if self.timeline.dragging() {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .w_full()
            .h(px(SLIDER_HEIGHT + if global { RAIL_HEIGHT } else { 0. }))
            .child(track)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, e: &MouseDownEvent, w, cx| {
                    let b = rect.get();
                    w.focus(&v.plot_focus, cx);
                    v.hover = None;
                    let kind = if global && e.position.y >= b.origin.y + px(SLIDER_HEIGHT) {
                        DragKind::History
                    } else {
                        DragKind::Overview
                    };
                    v.timeline.begin(
                        e.position.x.into(),
                        b.origin.x.into(),
                        b.size.width.into(),
                        kind,
                    );
                    cx.notify();
                }),
            );
        let date = |t| {
            datetime(t)
                .with_timezone(&self.tz)
                .format(if frame.len() > 7. * DAY {
                    "%Y-%m-%d"
                } else {
                    "%m/%d %H:%M"
                })
                .to_string()
        };
        col().gap_1().ml(px(44.)).child(area).child(
            row()
                .justify_between()
                .gap_3()
                .child(note(date(frame.start), cx).flex_shrink_0())
                .child(
                    note(
                        self.t(if global {
                            "historyPanHint"
                        } else {
                            "historyMoveHint"
                        }),
                        cx,
                    )
                    .min_w_0()
                    .truncate(),
                )
                .child(note(date(frame.end), cx).flex_shrink_0()),
        )
    }
}
