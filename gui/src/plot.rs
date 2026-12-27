//! The history grid uses fixed time bins. Cycle details use actual reading times.
use crate::{Board, model::*, view::*};
use chrono::{DateTime, Utc};
use gpui_kit::{component::ActiveTheme, *};
use serde_json::Value;
use std::{cell::Cell, rc::Rc};

#[derive(Clone)]
struct Sample {
    at: DateTime<Utc>,
    x: f32,
    y: f32,
}
fn nearest(series: &[Sample], x: f32) -> usize {
    let mut index = series.partition_point(|s| s.x < x).min(series.len() - 1);
    if index > 0 && (x - series[index - 1].x).abs() < (series[index].x - x).abs() {
        index -= 1
    }
    index
}
impl Board {
    pub fn plot(&self, data: &Value, cycle: bool, cx: &mut Context<Self>) -> Div {
        let values = rows(data, if cycle { "observations" } else { "intervals" });
        let key = if cycle {
            "used_percent"
        } else {
            "remaining_percent"
        };
        let mut points: Vec<_> = values
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                Some(Sample {
                    at: stamp(&row["fetched_at"])?,
                    x: (i as f32 + 0.5) / values.len() as f32,
                    y: row[key].as_f64()?.clamp(0., 100.) as f32 / 100.,
                })
            })
            .collect();
        if points.is_empty() {
            return note(self.t("noPercentageReadingsAreAvailable"), cx);
        }
        points.sort_by_key(|p| p.at);
        let start = stamp(&data["start_at"]).unwrap_or(points[0].at);
        let end = stamp(&data["end_at"]).unwrap_or(points.last().unwrap().at);
        let duration = (end - start).num_milliseconds().max(1) as f32;
        let fraction =
            |t: DateTime<Utc>| ((t - start).num_milliseconds() as f32 / duration).clamp(0., 1.);
        if cycle {
            for p in &mut points {
                p.x = fraction(p.at);
            }
        }
        let mut markers = vec![];
        let mut buttons = row().flex_wrap().gap_2();
        if !cycle {
            for (i, r) in rows(self.get(Slot::Account), "reset_records")
                .iter()
                .enumerate()
            {
                if num(&r["window_minutes"]) != num(&data["window_minutes"])
                    || r["limit_id"] != data["limit_id"]
                {
                    continue;
                }
                let Some(at) = stamp(&r["reset_at"]).filter(|t| *t > start && *t <= end) else {
                    continue;
                };
                let pos = fraction(at) * values.len() as f32;
                let bin = (pos.ceil() as usize).saturating_sub(1);
                let edge = values
                    .get(bin)
                    .and_then(|r| stamp(&r["fetched_at"]))
                    .map_or(pos.round(), |t| (bin + usize::from(t < at)) as f32);
                markers.push(edge / values.len() as f32);
                buttons = buttons.child(btn(
                    format!("marker-{i}"),
                    format!(
                        "{} {}",
                        self.t("reset"),
                        at.with_timezone(&self.tz).format("%m/%d %H:%M")
                    ),
                    self.selected_reset == Some(at),
                    cx,
                    move |v, w, cx| v.select_reset(at, w, cx),
                ));
            }
        }
        let last = points.len() - 1;
        let index = self.hover.unwrap_or(last).min(last);
        let current = &points[index];
        let label = format!(
            "{}    {:.1}%    {}",
            if cycle {
                self.t("usedQuota")
            } else {
                self.labels.window_name(data)
            },
            current.y * 100.,
            current
                .at
                .with_timezone(&self.tz)
                .format("%Y-%m-%d %H:%M:%S")
        );
        let color = accent(cx);
        let border = cx.theme().border;
        let rect = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let measure = rect.clone();
        let points = Rc::new(points);
        let paint = points.clone();
        let count = values.len();
        let chart = canvas(
            move |b, _, _| measure.set(b),
            move |b, _, w, _| {
                let width = f32::from(b.size.width);
                let height = f32::from(b.size.height);
                let point_at = |x: f32, y: f32| {
                    point(
                        b.origin.x + px(x * width),
                        b.origin.y + px(height * (1. - y)),
                    )
                };
                for h in [0., 0.25, 0.5, 0.75, 1.] {
                    w.paint_quad(fill(
                        Bounds::new(point_at(0., h), size(b.size.width, px(1.))),
                        border,
                    ));
                }
                if cycle {
                    let mut path = PathBuilder::stroke(px(2.));
                    for (i, s) in paint.iter().enumerate() {
                        let p = point_at(s.x, s.y);
                        if i == 0 {
                            path.move_to(p)
                        } else {
                            path.line_to(p)
                        }
                    }
                    if let Ok(p) = path.build() {
                        w.paint_path(p, color);
                    }
                } else {
                    let width = (width / count as f32 * 0.8).max(1.);
                    for (i, s) in paint.iter().enumerate() {
                        let mut p = point_at(s.x, s.y);
                        p.x -= px(width / 2.);
                        w.paint_quad(fill(
                            Bounds::new(p, size(px(width), px((height * s.y).max(1.)))),
                            if index == i {
                                color
                            } else {
                                color.opacity(0.65)
                            },
                        ));
                    }
                    for x in markers {
                        w.paint_quad(fill(
                            Bounds::new(point_at(x, 1.), size(px(2.), b.size.height)),
                            rgb(0xef9542),
                        ));
                    }
                }
                let s = &paint[index];
                w.paint_quad(fill(
                    Bounds::new(point_at(s.x, 1.), size(px(1.), b.size.height)),
                    color,
                ));
                let p = point_at(s.x, s.y);
                w.paint_quad(fill(
                    Bounds::new(point(p.x - px(3.), p.y - px(3.)), size(px(6.), px(6.))),
                    color,
                ));
            },
        )
        .size_full();
        let area = div()
            .id("quota-plot")
            .track_focus(&self.plot_focus)
            .h(px(156.))
            .w_full()
            .child(chart)
            .on_mouse_move(cx.listener(move |v, e: &MouseMoveEvent, _, cx| {
                let bounds = rect.get();
                let x = f32::from(e.position.x - bounds.origin.x)
                    / f32::from(bounds.size.width).max(1.);
                let i = nearest(&points, x);
                if v.hover != Some(i) {
                    v.hover = Some(i);
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|v, hover: &bool, _, cx| {
                if !hover {
                    v.hover = None;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, w, cx| w.focus(&v.plot_focus, cx)),
            )
            .on_key_down(cx.listener(move |v, e: &KeyDownEvent, _, cx| {
                v.hover = match e.keystroke.key.as_str() {
                    "left" => Some(index.saturating_sub(1)),
                    "right" => Some((index + 1).min(last)),
                    "home" => Some(0),
                    "end" | "escape" => None,
                    _ => return,
                };
                cx.stop_propagation();
                cx.notify();
            }));
        let dt = |t: DateTime<Utc>| t.with_timezone(&self.tz).format("%m/%d %H:%M").to_string();
        col()
            .gap_2()
            .child(title(label))
            .child(
                row()
                    .gap_2()
                    .child(
                        col()
                            .h(px(164.))
                            .justify_between()
                            .children(["100%", "50%", "0%"].map(|s| note(s, cx))),
                    )
                    .child(div().flex_1().child(area)),
            )
            .child(
                row()
                    .justify_between()
                    .child(note(dt(start), cx))
                    .child(note(dt(end), cx)),
            )
            .child(buttons)
    }
}
