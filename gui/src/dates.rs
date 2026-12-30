//! Single-month range selection and the local reporting-day boundary.
use crate::{
    Board,
    desktop::Command,
    model::{Period, Slot},
    view::*,
};
use chrono::{NaiveTime, Timelike, Utc};
use chrono_tz::Tz;
use codex_report::range::Range;
use gpui_kit::{
    base::CalendarView,
    component::{
        ActiveTheme, Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
        calendar::{Calendar, CalendarState, Date, Matcher},
        popover::Popover,
        time_field::{TimeField, TimeFieldState},
    },
    prelude::FluentBuilder,
    *,
};
use jiff::civil::{DateTime, Time};

pub struct DateEditor {
    calendar: Entity<CalendarState>,
    times: [Entity<TimeFieldState>; 2],
    whole: bool,
    cutoff: Entity<TimeFieldState>,
}

fn clock(t: NaiveTime) -> Time {
    Time::new(t.hour() as i8, t.minute() as i8, 0, 0).unwrap()
}

impl DateEditor {
    pub fn new(start: NaiveTime, zone: Tz, w: &mut Window, cx: &mut Context<Board>) -> Self {
        let calendar = cx.new(|cx| {
            let mut calendar = CalendarState::new(w, cx);
            if let Ok(zone) = jiff::tz::TimeZone::get(zone.name()) {
                calendar.set_time_zone(Some(zone), cx);
            }
            calendar
        });
        let times = std::array::from_fn(|_| cx.new(|cx| TimeFieldState::new(w, cx)));
        let cutoff = cx.new(|cx| {
            let mut field = TimeFieldState::new(w, cx);
            field.set_time(clock(start), w, cx);
            field
        });
        // The first click only changes the calendar's draft. Keep the
        // report untouched until both endpoints are present and applied.
        cx.observe(&calendar, |_, _, cx| cx.notify()).detach();
        for field in times.iter().chain([&cutoff]) {
            cx.observe(field, |_, _, cx| cx.notify()).detach();
        }
        Self {
            calendar,
            times,
            whole: true,
            cutoff,
        }
    }

    fn period(&self, base: &Period, cx: &App) -> Option<Period> {
        let picked = self.calendar.read(cx).date();
        let mut times = self
            .times
            .each_ref()
            .map(|field| field.read(cx).time().strftime("%H:%M").to_string());
        if self.whole {
            times = ["00:00".into(), "23:59".into()];
        }
        Some(Period {
            days: None,
            this_cycle: false,
            whole_days: self.whole,
            start: format!("{} {}", picked.start()?, times[0]),
            end: format!("{} {}", picked.end()?, times[1]),
            exact: None,
            ..base.clone()
        })
    }
}

impl Board {
    fn calendar_mode(&mut self, whole: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.dates.whole = whole;
        let limit = if whole {
            self.today()
        } else {
            Utc::now().with_timezone(&self.tz).date_naive()
        };
        let limit = limit.to_string().parse::<jiff::civil::Date>().unwrap();
        self.dates.calendar.update(cx, |state, cx| {
            state.set_disabled_matcher(Matcher::interval(None, Some(limit)), w, cx);
            if let Date::Range(Some(a), Some(b)) = state.date()
                && b > limit
            {
                state.set_date((a.min(limit), limit), w, cx);
            }
            cx.notify();
        });
    }

    fn begin_range(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let range = &self.prefs.range;
        let [Ok(a), Ok(b)] = [&range.start, &range.end].map(|s| DateTime::strptime("%F %H:%M", s))
        else {
            return;
        };
        self.calendar_mode(range.is_whole(), w, cx);
        self.dates.calendar.update(cx, |state, cx| {
            state.set_view(CalendarView::Day);
            state.set_date((a.date(), b.date()), w, cx);
        });
        for (field, t) in self.dates.times.iter().zip([a.time(), b.time()]) {
            field.update(cx, |state, cx| state.set_time(t, w, cx));
        }
    }

    pub(crate) fn range_picker(&self, cx: &mut Context<Self>) -> Popover {
        let range = &self.prefs.range;
        let exact = range.exact.is_some() && !range.this_cycle;
        let label = self.t(if exact { "exact" } else { "custom" });
        let trigger = Button::new("custom-dates")
            .rounded(CONTROL_RADIUS)
            .small()
            .icon(Icon::default().path("report/calendar_ltr.svg"))
            .label(label)
            .when(exact, |b| b.tooltip(self.t("exactRangeHint")))
            .ghost();
        let trigger = if self.custom {
            open_button(trigger, cx)
        } else {
            selection(trigger, range.days.is_none() && !range.this_cycle, cx)
        };
        Popover::new("date-range")
            .trigger(trigger)
            .open(self.custom)
            .on_open_change(cx.listener(|v, open: &bool, w, cx| {
                v.custom = *open;
                if *open {
                    v.begin_range(w, cx);
                }
                cx.notify();
            }))
            .when(self.custom, |p| p.child(self.range_content(cx)))
    }

    fn range_content(&self, cx: &mut Context<Self>) -> Div {
        let whole = self.dates.whole;
        let mode = row()
            .gap_1()
            .children(
                [(true, "wholeDays"), (false, "byMinute")].map(|(days, key)| {
                    option_btn(key, self.t(key), whole == days, cx, move |v, w, cx| {
                        v.calendar_mode(days, w, cx)
                    })
                }),
            );
        let date = self.dates.calendar.read(cx).date();
        let mut fields = row().gap_2();
        for (i, value) in [date.start(), date.end()].into_iter().enumerate() {
            let label = self.t(if i == 0 { "startTime" } else { "endTime" });
            let missing_date = value.is_none();
            let value = value
                .map(|d| d.to_string())
                .unwrap_or_else(|| self.t("chooseEnd"));
            fields = fields.child(
                col()
                    .flex_1()
                    .gap_1()
                    .child(note(label, cx))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(value),
                    )
                    .when(!whole, |d| {
                        d.child(TimeField::new(&self.dates.times[i]).disabled(missing_date))
                    }),
            );
        }
        let picked = self.dates.period(&self.prefs.range, cx);
        let invalid = picked
            .as_ref()
            .and_then(|p| p.validate(self.tz, self.prefs.cutoff()).err());
        let enabled = picked.is_some() && invalid.is_none();
        let footer = row()
            .gap_2()
            .justify_end()
            .child(btn(
                "cancel-dates",
                self.t("cancel"),
                false,
                cx,
                |v, _, _| v.custom = false,
            ))
            .child(
                btn("apply-dates", self.t("apply"), true, cx, |v, w, cx| {
                    if let Some(period) = v.dates.period(&v.prefs.range, cx)
                        && period.validate(v.tz, v.prefs.cutoff()).is_ok()
                    {
                        v.prefs.range = period;
                        v.change_range(w, cx);
                    }
                })
                .disabled(!enabled),
            );
        col()
            .w(px(296.))
            .gap_2()
            .text_size(px(14.))
            .child(mode)
            .child(
                Calendar::new(&self.dates.calendar)
                    .w_full()
                    .border_0()
                    .p_0(),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .pt_2()
                    .child(fields),
            )
            .when(whole && self.prefs.cutoff() != NaiveTime::MIN, |d| {
                d.child(note(self.day_description(self.prefs.cutoff()), cx))
            })
            .when_some(invalid, |d, e| {
                d.child(note(self.labels.backend(&e.to_string()), cx).text_color(cx.theme().danger))
            })
            .child(footer)
    }

    pub(crate) fn range_description(&self) -> String {
        let period = &self.prefs.range;
        if period.this_cycle {
            let account = self.get(Slot::Account);
            let cycle = &account["weekly_cycle"];
            let mut text = format!("{}  →  {}", self.date(&cycle["start_at"]), self.t("now"));
            if cycle["estimated"] == true {
                text += &format!("  ·  {}", self.t("estimatedStart"));
            }
            if account["status"] != "ready" {
                text += &format!("  ·  {}", self.t("localHistory"));
            }
            return text;
        }
        if let Some([a, b]) = &period.exact {
            return format!(
                "{}  →  {}",
                self.date(&a.clone().into()),
                self.date(&b.clone().into()),
            );
        }
        if period.is_whole()
            && self.prefs.cutoff() != NaiveTime::MIN
            && let Ok(range) = Range::parse(&self.prefs.report_params(), self.tz.name())
            && let (Some(a), Some(b)) = (range.start, range.end)
        {
            return format!("{a} {}  →  {b} {}", range.start_time, range.end_time);
        }
        format!("{}  →  {}", period.start, period.end)
    }

    fn day_description(&self, start: NaiveTime) -> String {
        let last = start - chrono::Duration::minutes(1);
        let key = if start == NaiveTime::MIN {
            "sameDayHours"
        } else {
            "nextDayHours"
        };
        self.labels.fill(
            key,
            &[
                ("start", start.format("%H:%M").to_string()),
                ("end", last.format("%H:%M").to_string()),
            ],
        )
    }

    pub(crate) fn day_settings(&self, cx: &mut Context<Self>) -> Div {
        let selected = self.dates.cutoff.read(cx).time();
        let time =
            NaiveTime::from_hms_opt(selected.hour() as u32, selected.minute() as u32, 0).unwrap();
        let mut line = row()
            .gap(FORM_GAP)
            .flex_wrap()
            .child(div().w(FORM_LABEL).child(title(self.t("dayStart"))))
            .child(TimeField::new(&self.dates.cutoff));
        for hour in [0, 4, 12, 14] {
            let choice = Time::new(hour, 0, 0, 0).unwrap();
            line = line.child(
                option_btn(
                    format!("day-{hour}"),
                    format!("{hour:02}:00"),
                    selected == choice,
                    cx,
                    move |v, w, cx| {
                        v.dates
                            .cutoff
                            .update(cx, |field, cx| field.set_time(choice, w, cx));
                    },
                )
                .with_size(component::Size::Medium),
            );
        }
        line = line.child(
            btn("apply-day", self.t("apply"), true, cx, |v, w, cx| {
                v.prefs.day_start = v.dates.cutoff.read(cx).time().strftime("%H:%M").to_string();
                if let Some(days) = v.prefs.range.days {
                    v.shortcut(days, w, cx);
                } else {
                    v.change_range(w, cx);
                }
                v.host.send(Command::LocalChange);
                v.feedback(crate::board::Feedback::Saved(v.t("saved")), cx);
            })
            .with_size(component::Size::Medium)
            .disabled(self.prefs.cutoff() == time),
        );
        col().gap_2().child(line).child(
            note(
                format!("{}   ·   {}", self.day_description(time), self.tz),
                cx,
            )
            .pl(FORM_LABEL + FORM_GAP),
        )
    }
}
