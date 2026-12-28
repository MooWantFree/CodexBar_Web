//! The main chart and the overview use the same local quota history.
mod navigator;
mod timeline;
use crate::{Board, model::*, view::*};
use chrono::{DateTime, Utc};
use gpui_kit::{
    component::{ActiveTheme, Disableable},
    prelude::FluentBuilder,
    *,
};
use serde_json::Value;
use std::{cell::Cell, rc::Rc};
pub(crate) use timeline::Timeline;
use timeline::{BINS, DAY, DragKind, HOUR, Navigation, bins};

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

fn datetime(t: f64) -> DateTime<Utc> {
    DateTime::from_timestamp_micros((t * 1_000_000.).round() as i64).unwrap_or_default()
}

impl Board {
    pub fn cycle_plot(&self, data: &Value, cx: &mut Context<Self>) -> Div {
        let mut points: Vec<_> = rows(data, "observations")
            .iter()
            .filter_map(|row| {
                Some(Sample {
                    at: stamp(&row["fetched_at"])?,
                    x: 0.,
                    y: row["used_percent"].as_f64()?.clamp(0., 100.) as f32 / 100.,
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
        for p in &mut points {
            p.x = ((p.at - start).num_milliseconds() as f32 / duration).clamp(0., 1.);
        }
        let current = &points[self.hover.unwrap_or(points.len() - 1).min(points.len() - 1)];
        let label = format!(
            "{}    {:.1}%    {}",
            self.t("usedQuota"),
            current.y * 100.,
            current
                .at
                .with_timezone(&self.tz)
                .format("%Y-%m-%d %H:%M:%S")
        );
        col()
            .gap_2()
            .child(title(label))
            .child(self.chart_area(points, vec![], true, cx))
            .child(self.time_axis(start, end, cx))
    }

    fn navigate_chart(&mut self, action: Navigation) {
        self.timeline.finish();
        self.hover = None;
        if let Some(s) = self.timeline.series.get_mut(self.timeline.selected) {
            s.navigate(action);
        }
    }

    pub fn reset_chart(&self, cx: &mut Context<Self>) -> Div {
        let Some(series) = self.timeline.series.get(self.timeline.selected) else {
            return panel(cx).child(note(
                self.t(if self.results.pending(Slot::Usage) {
                    "loading"
                } else {
                    "noPercentageReadingsAreAvailable"
                }),
                cx,
            ));
        };
        let domain = series.domain();
        let view = series.view();
        let single = self.timeline.series.len() == 1;
        let mut header = row().gap_2().flex_wrap();
        for (i, item) in self.timeline.series.iter().enumerate() {
            if single {
                header = header.child(title(self.labels.window_name(&item.data.window)));
                break;
            }
            header = header.child(option_btn(
                format!("window-{i}"),
                self.labels.window_name(&item.data.window),
                i == self.timeline.selected,
                cx,
                move |v, _, _| {
                    v.timeline.finish();
                    v.timeline.selected = i;
                    v.hover = None;
                },
            ));
        }
        let latest = btn("latest", self.t("latestUsage"), false, cx, |v, _, _| {
            v.navigate_chart(Navigation::Latest);
        })
        .disabled(view.end >= domain.end);

        let samples = bins(&series.data.readings, view, BINS);
        let points: Vec<_> = samples
            .iter()
            .map(|(i, p)| Sample {
                at: datetime(p.at),
                x: (*i as f32 + 0.5) / BINS as f32,
                y: p.remaining as f32 / 100.,
            })
            .collect();
        let mut status = row().gap_2().flex_wrap();
        if let Some(current) = points.get(
            self.hover
                .unwrap_or(usize::MAX)
                .min(points.len().saturating_sub(1)),
        ) {
            status = status
                .child(note(self.t("quotaLeft"), cx))
                .child(title(format!("{:.1}%", current.y * 100.)).text_color(accent(cx)))
                .child(note(
                    current
                        .at
                        .with_timezone(&self.tz)
                        .format("%Y-%m-%d %H:%M")
                        .to_string(),
                    cx,
                ));
        } else {
            status = status.child(note(self.t("timeRangeEmpty"), cx));
        }
        let mut presets = row().gap_1();
        for (key, width) in [
            ("chart5h", 5. * HOUR),
            ("chart24h", DAY),
            ("chart7d", 7. * DAY),
            ("chart28d", 28. * DAY),
            ("allTime", f64::INFINITY),
        ] {
            if width.is_finite() && width >= domain.len() {
                continue;
            }
            let active = (view.len() - width.min(domain.len())).abs() < 0.5;
            presets = presets.child(option_btn(key, self.t(key), active, cx, move |v, _, _| {
                v.navigate_chart(Navigation::Width(width));
            }));
        }
        let controls = if single {
            col().child(
                header
                    .child(status)
                    .child(div().flex_1())
                    .child(presets)
                    .child(latest),
            )
        } else {
            col()
                .gap_3()
                .child(header.child(div().flex_1()).child(latest))
                .child(div().h(px(1.)).bg(rule(cx)))
                .child(status.child(div().flex_1()).child(presets))
        };
        let window = &series.data.window;
        let mut markers = vec![];
        let records = rows(self.get(Slot::Account), "reset_records");
        let times = &self.timeline.reset_times;
        let from = times.partition_point(|(t, _)| *t <= datetime(view.start));
        let to = times.partition_point(|(t, _)| *t <= datetime(view.end));
        for &(at, i) in times[from..to].iter().rev() {
            let record = &records[i];
            if num(&record["window_minutes"]) != num(&window["window_minutes"])
                || record["limit_id"] != window["limit_id"]
            {
                continue;
            }
            let t = at.timestamp_micros() as f64 / 1_000_000.;
            // Snap the reset to the edge that keeps the sampled value on the correct side.
            let pos = view.fraction(t) * BINS as f32;
            let bin = (pos.ceil() as usize).saturating_sub(1);
            let edge = samples
                .binary_search_by_key(&bin, |(i, _)| *i)
                .map_or(pos.round(), |i| {
                    (bin + usize::from(samples[i].1.at < t)) as f32
                });
            let marker = edge / BINS as f32;
            if markers.last().is_none_or(|&(x, _)| x != marker) {
                markers.push((marker, at));
            }
        }

        panel(cx)
            .child(controls)
            .child(self.chart_area(points, markers, false, cx))
            .child(self.time_axis(datetime(view.start), datetime(view.end), cx))
            .child(self.navigator(series, cx))
    }

    fn time_axis(&self, start: DateTime<Utc>, end: DateTime<Utc>, cx: &App) -> Div {
        let dt = |t: DateTime<Utc>| {
            t.with_timezone(&self.tz)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        };
        row()
            .pl(px(44.))
            .justify_between()
            .child(note(dt(start), cx))
            .child(note(dt(end), cx))
    }

    fn reset_marker(
        &self,
        (x, at): (f32, DateTime<Utc>),
        hit: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let label = format!(
            "{} {}",
            self.t("reset"),
            at.with_timezone(&self.tz).format("%F %T")
        );
        let selected = self.selected_reset == Some(at);
        let focus = accent(cx);
        let target = row()
            .absolute()
            .left(relative(x))
            .top_0()
            .ml(px(-hit * 0.5))
            .w(px(hit))
            .h_full()
            .justify_center()
            .cursor_pointer()
            .hover(|d| d.bg(rgb(0xef9542).opacity(0.18)))
            .child(
                div()
                    .h_full()
                    .w(px(if selected { 4. } else { 2. }))
                    .bg(rgb(0xef9542)),
            );
        hint(
            ("reset-marker", at.timestamp() as usize),
            target,
            label.clone(),
        )
        .role(Role::Button)
        .aria_label(label)
        .aria_selected(selected)
        .focusable()
        .tab_index(0)
        .focus_visible(move |d| d.border_2().border_color(focus))
        .on_click(cx.listener(move |v, e: &ClickEvent, w, cx| {
            // The marker moves along with a drag that starts on it.
            if let ClickEvent::Mouse(e) = e
                && (e.up.position.x - e.down.position.x).abs() > px(3.)
            {
                return;
            }
            v.select_reset(at, w, cx);
        }))
    }

    fn chart_area(
        &self,
        points: Vec<Sample>,
        markers: Vec<(f32, DateTime<Utc>)>,
        cycle: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let last = points.len().saturating_sub(1);
        let index = self.hover.unwrap_or(last).min(last);
        let color = accent(cx);
        let border = cx.theme().border;
        let rect = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let measure = rect.clone();
        let points = Rc::new(points);
        let paint = points.clone();
        let count = BINS;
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
                }
                let Some(s) = paint.get(index) else { return };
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
        let region = rect.clone();
        let area = div()
            .id("quota-plot")
            .track_focus(&self.plot_focus)
            .relative()
            .h(px(156.))
            .w_full()
            .child(chart)
            .children(markers.iter().enumerate().map(|(i, &m)| {
                // Markers run right to left. Bound the hit area by the closest
                // neighbour even on the minimum-width desktop window.
                let right = if i > 0 { markers[i - 1].0 } else { 2. };
                let left = markers.get(i + 1).map_or(-1., |m| m.0);
                let hit = ((right - m.0).min(m.0 - left) * 640.).clamp(2., 20.);
                self.reset_marker(m, hit, cx)
            }))
            .when(!cycle, |d| {
                d.cursor(if self.timeline.dragging() {
                    CursorStyle::ClosedHand
                } else {
                    CursorStyle::OpenHand
                })
            })
            .on_mouse_move(cx.listener(move |v, e: &MouseMoveEvent, _, cx| {
                if points.is_empty() || v.timeline.dragging() {
                    return;
                }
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
                if !hover && v.hover.take().is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                // GPUI focuses the innermost target on mouse-down. Let a
                // marker keep that focus while still allowing plot drags.
                cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                    if !cycle {
                        let b = region.get();
                        v.timeline.begin(
                            e.position.x.into(),
                            b.origin.x.into(),
                            b.size.width.into(),
                            DragKind::Detail,
                        );
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(move |v, e: &KeyDownEvent, _, cx| {
                match e.keystroke.key.as_str() {
                    "pageup" if !cycle => v.navigate_chart(Navigation::Step(-1.)),
                    "pagedown" if !cycle => v.navigate_chart(Navigation::Step(1.)),
                    "left" => v.hover = Some(index.saturating_sub(1)),
                    "right" => v.hover = Some((index + 1).min(last)),
                    "home" => v.hover = Some(0),
                    "end" | "escape" => v.hover = None,
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }));
        row()
            .gap_2()
            .child(
                col()
                    .w(px(36.))
                    .h(px(164.))
                    .justify_between()
                    .children(["100%", "50%", "0%"].map(|s| note(s, cx))),
            )
            .child(div().flex_1().child(area))
    }
}
