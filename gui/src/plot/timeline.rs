//! One viewport per quota window. All coordinates are Unix seconds until paint.
use crate::model::{num, stamp};
use chrono::{DateTime, Utc};
use codex_report::quota::{QuotaPoint, QuotaSeries};
use serde_json::Value;
use std::time::Instant;

pub(super) const HOUR: f64 = 3600.;
pub(super) const DAY: f64 = 24. * HOUR;
const MIN_SPAN: f64 = HOUR / 4.;
const CONTEXT_WINDOWS: f64 = 4.;
pub(super) const BINS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Span {
    pub start: f64,
    pub end: f64,
}

impl Span {
    pub fn len(self) -> f64 {
        self.end - self.start
    }
    pub fn fraction(self, t: f64) -> f32 {
        ((t - self.start) / self.len()).clamp(0., 1.) as f32
    }
    fn place(self, start: f64, length: f64) -> Self {
        let length = length.clamp(MIN_SPAN, self.len());
        let start = start.clamp(self.start, (self.end - length).max(self.start));
        Self {
            start,
            end: (start + length).min(self.end),
        }
    }

    fn time(self, fraction: f64) -> f64 {
        self.start + self.len() * fraction.clamp(0., 1.)
    }
}

// Keep the last actual reading per bin. A binary search per bin makes dragging
// cost independent of the number of points in the selected interval.
pub(super) fn bins(points: &[QuotaPoint], span: Span, count: usize) -> Vec<(usize, QuotaPoint)> {
    let mut next = points.partition_point(|p| p.at < span.start);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let edge = if i + 1 == count {
            span.end
        } else {
            span.start + span.len() * (i + 1) as f64 / count as f64
        };
        let end = next + points[next..].partition_point(|p| p.at <= edge);
        if end > next {
            out.push((i, points[end - 1]));
            next = end;
        }
    }
    out
}

pub(super) struct Series {
    pub data: QuotaSeries,
    frame_start: Option<f64>,
    pub increases: Vec<(f64, f64, f64)>,
    width: f64,
    // None follows the latest reading. Historical selections stay put.
    end: Option<f64>,
}

impl Series {
    fn new(data: QuotaSeries) -> Self {
        let available = data.readings.last().unwrap().at - data.readings[0].at;
        let preferred = if num(&data.window["window_minutes"]) <= 360. {
            DAY
        } else {
            28. * DAY
        };
        let width = [28. * DAY, 7. * DAY, DAY, 5. * HOUR]
            .into_iter()
            .find(|w| *w <= preferred && *w < available)
            .unwrap_or(preferred);
        let mut series = Self {
            data,
            width,
            end: None,
            frame_start: None,
            increases: vec![],
        };
        series.update(0);
        series
    }

    pub fn domain(&self) -> Span {
        let points = &self.data.readings;
        let end = points.last().unwrap().at;
        Span {
            start: points[0].at.min(end - MIN_SPAN),
            end,
        }
    }

    pub fn view(&self) -> Span {
        let domain = self.domain();
        let len = self.width.min(domain.len());
        domain.place(self.end.unwrap_or(domain.end) - len, len)
    }

    fn update(&mut self, old_count: usize) {
        let points = &self.data.readings;
        for pair in points[old_count.saturating_sub(1)..].windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if b.remaining > a.remaining
                && a.deadline == b.deadline
                && b.deadline.is_some_and(|d| b.at < d)
            {
                self.increases.push((b.at, a.remaining, b.remaining));
            }
        }
    }

    // Keep the overview at four times the detail scale, independent of archive
    // length. Its origin moves when the selection would otherwise leave it.
    pub fn frame(&self) -> Span {
        let domain = self.domain();
        let view = self.view();
        let length = (view.len() * CONTEXT_WINDOWS).min(domain.len());
        let centered = (view.start + view.end - length) / 2.;
        let left = self
            .frame_start
            .unwrap_or(centered)
            .clamp((view.end - length).min(view.start), view.start);
        domain.place(left, length)
    }

    fn set(&mut self, range: Span) {
        self.end = (range.end < self.domain().end).then_some(range.end);
    }

    pub fn navigate(&mut self, action: Navigation) {
        let view = self.view();
        let domain = self.domain();
        self.frame_start = None;
        match action {
            Navigation::Latest => self.end = None,
            Navigation::Width(seconds) => {
                self.width = seconds;
                if self.end.is_some() {
                    let center = (view.start + view.end) / 2.;
                    let range = domain.place(center - seconds / 2., seconds);
                    self.end = (range.end < domain.end).then_some(range.end);
                }
            }
            Navigation::Step(direction) => {
                let points = &self.data.readings;
                let mut next = domain.place(view.start + direction * view.len(), view.len());
                // Skip empty pages, e.g. when Codex wasn't used for months.
                if direction < 0. {
                    let i = points.partition_point(|p| p.at < view.start);
                    if i > 0 && points[i - 1].at < next.start {
                        next = domain.place(points[i - 1].at - view.len(), view.len());
                    }
                } else {
                    let i = points.partition_point(|p| p.at <= view.end);
                    if i < points.len() && points[i].at > next.end {
                        next = domain.place(points[i].at, view.len());
                    }
                }
                self.set(next);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Navigation {
    Width(f64),
    Step(f64),
    Latest,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum DragKind {
    Detail,
    Overview,
    History,
}

struct Drag {
    kind: DragKind,
    origin: f32,
    pixels: f32,
    initial: Span,
    frame: Span,
    velocity: f64,
    last_tick: Instant,
}

#[derive(Default)]
pub(crate) struct Timeline {
    pub(super) series: Vec<Series>,
    pub(super) selected: usize,
    pub reset_times: Vec<(DateTime<Utc>, usize)>,
    drag: Option<Drag>,
}

impl Timeline {
    pub fn index_resets(&mut self, records: &[Value]) {
        self.reset_times = records
            .iter()
            .enumerate()
            .filter_map(|(index, record)| Some((stamp(&record["reset_at"])?, index)))
            .collect();
        self.reset_times.sort_unstable_by_key(|(time, _)| *time);
    }

    pub fn latest(&self) -> Option<f64> {
        self.series
            .iter()
            .map(|s| s.domain().end)
            .max_by(f64::total_cmp)
    }

    pub fn append(&mut self, updates: Vec<QuotaSeries>) {
        let first_load = self.series.is_empty();
        for update in updates {
            if update.readings.is_empty() {
                continue;
            }
            if let Some(existing) = self.series.iter_mut().find(|s| {
                s.data.window["limit_id"] == update.window["limit_id"]
                    && s.data.window["window_minutes"] == update.window["window_minutes"]
            }) {
                let old = existing.data.readings.len();
                existing.data.readings.extend(update.readings);
                existing.update(old);
            } else {
                self.series.push(Series::new(update));
            }
        }
        if first_load {
            self.selected = self
                .series
                .iter()
                .position(|s| {
                    s.data.window["limit_id"] == "codex"
                        && num(&s.data.window["window_minutes"]) == 10080.
                })
                .unwrap_or(0);
        }
    }

    pub fn finish(&mut self) -> bool {
        self.drag.take().is_some()
    }

    pub(super) fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn begin(&mut self, x: f32, origin: f32, pixels: f32, kind: DragKind) {
        let Some(s) = self.series.get_mut(self.selected) else {
            return;
        };
        let frame = s.frame();
        let view = s.view();
        let pixels = pixels.max(1.);
        let pos = f64::from((x - origin) / pixels);
        match kind {
            DragKind::History => {
                let domain = s.domain();
                s.set(domain.place(domain.time(pos) - view.len() / 2., view.len()));
                s.frame_start = None;
            }
            DragKind::Overview => {
                let at = frame.time(pos);
                if at < view.start || at > view.end {
                    s.set(frame.place(at - view.len() / 2., view.len()));
                }
                s.frame_start = Some(frame.start);
            }
            DragKind::Detail => s.frame_start = Some(frame.start),
        }
        self.drag = Some(Drag {
            kind,
            origin: x,
            pixels,
            initial: s.view(),
            frame,
            velocity: 0.,
            last_tick: Instant::now(),
        });
    }

    pub(super) fn drag_to(&mut self, x: f32) {
        let Some(drag) = &mut self.drag else { return };
        let s = &mut self.series[self.selected];
        let domain = s.domain();
        let dx = f64::from((x - drag.origin) / drag.pixels);
        let view = drag.initial;
        match drag.kind {
            DragKind::Detail => {
                s.set(domain.place(view.start - dx * view.len(), view.len()));
                s.frame_start = Some(s.frame().start);
            }
            DragKind::History => {
                s.set(domain.place(view.start + dx * domain.len(), view.len()));
            }
            DragKind::Overview => {
                let length = drag.frame.len();
                let offset = view.start - drag.frame.start + dx * length;
                let frame = s.frame();
                s.set(frame.place(frame.start + offset, view.len()));
                // Accelerate towards the edge. Only actual dragging starts
                // auto-scroll, so a single click always lands at a stable time.
                let margin = length * 0.06;
                let speed = if (x - drag.origin).abs() < 2. {
                    0.
                } else if offset < margin && frame.start > domain.start {
                    -(1. - offset / margin)
                } else if offset + view.len() > length - margin && frame.end < domain.end {
                    1. + (offset + view.len() - length) / margin
                } else {
                    0.
                };
                if drag.velocity == 0. {
                    drag.last_tick = Instant::now();
                }
                drag.velocity = speed.clamp(-1.5, 1.5) * view.len() * 0.65;
            }
        }
    }

    pub(super) fn scrolling(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.velocity != 0.)
    }

    pub(super) fn tick(&mut self, now: Instant) -> bool {
        let Some(drag) = &mut self.drag else {
            return false;
        };
        if drag.velocity == 0. {
            return false;
        }
        let elapsed = now
            .saturating_duration_since(drag.last_tick)
            .as_secs_f64()
            .min(0.05);
        drag.last_tick = now;
        let s = &mut self.series[self.selected];
        let frame = s.frame();
        let view = s.view();
        let domain = s.domain();
        let next = domain.place(frame.start + drag.velocity * elapsed, frame.len());
        s.frame_start = Some(next.start);
        s.set(next.place(next.start + (view.start - frame.start), view.len()));
        if (drag.velocity < 0. && next.start <= domain.start)
            || (drag.velocity > 0. && next.end >= domain.end)
        {
            drag.velocity = 0.;
        }
        next != frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn series(minutes: u64, times: &[f64]) -> QuotaSeries {
        QuotaSeries {
            window: json!({"limit_id":"codex", "window_minutes":minutes}),
            readings: times
                .iter()
                .map(|&at| QuotaPoint {
                    at,
                    remaining: 50.,
                    deadline: None,
                })
                .collect(),
        }
    }

    fn history() -> Timeline {
        let mut chart = Timeline::default();
        chart.append(vec![series(10080, &[0., 200. * DAY, 400. * DAY])]);
        chart
    }

    #[test]
    fn dragging_an_edge_moves_the_entire_selection_without_resizing() {
        for x in [750., 876., 1000.] {
            let mut chart = history();
            let initial = chart.series[0].view();
            let frame = chart.series[0].frame();
            assert_eq!(frame.len(), 112. * DAY);
            chart.begin(x, 0., 1000., DragKind::Overview);
            chart.drag_to(x - 250.);
            let moved = chart.series[0].view();
            assert_eq!(moved.len(), initial.len());
            assert_eq!(moved.end, initial.end - 28. * DAY);
            assert_eq!(chart.series[0].frame(), frame);
            assert!(!chart.scrolling());
        }
    }

    #[test]
    fn auto_pan_advances_frame_and_detail_together_until_released() {
        let mut chart = history();
        chart.begin(875., 0., 1000., DragKind::Overview);
        chart.drag_to(110.);
        let frame = chart.series[0].frame();
        let view = chart.series[0].view();
        let time = chart.drag.as_ref().unwrap().last_tick + Duration::from_millis(30);
        assert!(chart.scrolling());
        assert!(chart.tick(time));
        let after = chart.series[0].frame();
        let selection = chart.series[0].view();
        assert!(after.start < frame.start);
        // Compare timestamp differences at the archive's microsecond precision.
        assert!((after.len() - frame.len()).abs() < 1e-6);
        assert!((selection.len() - view.len()).abs() < 1e-6);
        assert!(((selection.start - after.start) - (view.start - frame.start)).abs() < 1e-6);
        chart.finish();
        assert!(!chart.tick(time + Duration::from_secs(1)));
        assert_eq!(chart.series[0].view(), selection);
    }

    #[test]
    fn dragging_past_an_edge_stops_at_the_first_or_last_reading() {
        let mut chart = history();
        for (x, edge) in [(-100., 0.), (1100., 400. * DAY)] {
            chart.begin(500., 0., 1000., DragKind::History);
            chart.finish();
            chart.begin(500., 0., 1000., DragKind::Overview);
            chart.drag_to(x);
            let start = chart.drag.as_ref().unwrap().last_tick;
            for tick in 1..=300 {
                if !chart.tick(start + Duration::from_millis(tick * 50)) {
                    break;
                }
            }
            assert!(!chart.scrolling());
            let view = chart.series[0].view();
            assert_eq!(if x < 0. { view.start } else { view.end }, edge);
            chart.finish();
        }
    }

    #[test]
    fn rail_jump_fine_drag_and_latest_preserve_a_five_hour_span() {
        let mut chart = history();
        chart.series[0].navigate(Navigation::Width(5. * HOUR));
        chart.begin(500., 0., 1000., DragKind::History);
        chart.finish();
        let center = chart.series[0].view();
        assert_eq!(center.start + 2.5 * HOUR, 200. * DAY);
        assert_eq!(chart.series[0].frame().len(), 20. * HOUR);
        chart.begin(300., 0., 1000., DragKind::Detail);
        chart.drag_to(550.);
        chart.finish();
        assert_eq!(chart.series[0].view().start, center.start - 1.25 * HOUR);
        chart.series[0].navigate(Navigation::Latest);
        assert_eq!(chart.series[0].view().end, 400. * DAY);
        assert_eq!(chart.series[0].view().len(), 5. * HOUR);
    }

    #[test]
    fn bins_preserve_holes_and_use_last_observation_including_the_end() {
        let data = series(300, &[0., 1., 2., 50., 98., 100.]);
        let points = bins(
            &data.readings,
            Span {
                start: 1.,
                end: 100.,
            },
            10,
        );
        assert_eq!(
            points.iter().map(|(i, p)| (*i, p.at)).collect::<Vec<_>>(),
            [(0, 2.), (4, 50.), (9, 100.)]
        );
        assert!(
            bins(
                &data.readings,
                Span {
                    start: 3.,
                    end: 49.
                },
                BINS
            )
            .is_empty()
        );
    }

    #[test]
    fn refresh_tracks_latest_but_does_not_move_historical_views() {
        let mut chart = history();
        chart.append(vec![series(10080, &[401. * DAY])]);
        assert_eq!(chart.series[0].view().end, 401. * DAY);
        chart.series[0].navigate(Navigation::Step(-1.));
        let previous = chart.series[0].view();
        assert_eq!(previous.end, 200. * DAY);
        chart.append(vec![series(10080, &[402. * DAY])]);
        assert_eq!(chart.series[0].view(), previous);
        chart.series[0].navigate(Navigation::Step(1.));
        assert_eq!(chart.series[0].view().end, 402. * DAY);
    }

    #[test]
    fn short_series_stays_in_bounds_and_all_time_has_no_pan() {
        let mut chart = Timeline::default();
        chart.append(vec![series(300, &[2.]), series(10080, &[0., 2. * DAY])]);
        assert_eq!(chart.selected, 1);
        assert!(chart.series[0].domain().len() >= MIN_SPAN);
        chart.series[1].navigate(Navigation::Width(f64::INFINITY));
        chart.begin(50., 0., 100., DragKind::Overview);
        chart.drag_to(-300.);
        assert!(!chart.scrolling());
        assert_eq!(chart.series[1].view(), chart.series[1].domain());
    }
}
