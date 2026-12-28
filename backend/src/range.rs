use anyhow::{anyhow, ensure, Result};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Range {
    pub day_start: NaiveTime,
    pub start: Option<String>,
    pub end: Option<String>,
    pub start_time: String,
    pub end_time: String,
    pub start_at: Option<String>,
    pub end_before: Option<String>,
    pub start_exact: Option<String>,
    pub end_exact: Option<String>,
    pub price_mode: String,
}

pub fn iso(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(
        if t.timestamp_subsec_micros() == 0 {
            SecondsFormat::Secs
        } else {
            SecondsFormat::Micros
        },
        false,
    )
}

/// Local calendar date on which the reporting day started. A repeated
/// clock hour must not send the second occurrence back to yesterday.
pub fn reporting_date(local: DateTime<Tz>, start: NaiveTime) -> NaiveDate {
    let date = local.date_naive();
    if local.time() < start
        && local
            .timezone()
            .from_local_datetime(&date.and_time(start))
            .earliest()
            .is_none_or(|t| t > local)
    {
        return date.pred_opt().unwrap_or(date);
    }
    date
}

// Resolve each local boundary independently, so a reporting day can be
// 23 or 25 hours. A skipped time advances to the first valid local minute.
fn boundary(date: NaiveDate, start: NaiveTime, zone: Tz) -> Result<DateTime<Tz>> {
    let clock = date.and_time(start);
    (0..=1440)
        .find_map(|m| {
            zone.from_local_datetime(&(clock + Duration::minutes(m)))
                .earliest()
        })
        .ok_or_else(|| anyhow!("400:所选时间在当前时区不存在"))
}

impl Range {
    pub fn parse(query: &HashMap<String, String>, tz: &str) -> Result<Self> {
        let z: Tz = tz.parse()?;
        let get = |k: &str| query.get(k).filter(|s| !s.is_empty()).cloned();
        let day_start = get("day_start").unwrap_or_else(|| "00:00".into());
        ensure!(
            day_start.len() == 5 && day_start.as_bytes()[2] == b':',
            "400:day_start 必须是 HH:MM"
        );
        let day_start = NaiveTime::parse_from_str(&day_start, "%H:%M")
            .map_err(|_| anyhow!("400:day_start 必须是 HH:MM"))?;
        let start = get("start");
        let end = get("end");
        let start_time = query
            .get("start_time")
            .cloned()
            .unwrap_or_else(|| "00:00".into());
        let end_time = query
            .get("end_time")
            .cloned()
            .unwrap_or_else(|| "23:59".into());
        let price_mode = query
            .get("price_mode")
            .cloned()
            .unwrap_or_else(|| "snapshot".into());
        ensure!(
            matches!(price_mode.as_str(), "current" | "snapshot"),
            "400:请求参数无效"
        );
        // Whole days use the selected reporting dates. Explicit minute and
        // quota-reset ranges below always retain their actual timestamps.
        if get("whole_days").as_deref() == Some("true") {
            ensure!(
                get("start_at").is_none()
                    && get("end_at").is_none()
                    && get("start_time").is_none()
                    && get("end_time").is_none(),
                "400:请求参数无效"
            );
            let date = |s: &Option<String>| -> Result<NaiveDate> {
                let s = s.as_deref().ok_or_else(|| anyhow!("400:请求参数无效"))?;
                let d = NaiveDate::parse_from_str(s, "%Y-%m-%d")
                    .map_err(|_| anyhow!("400:请求参数无效"))?;
                ensure!(d.year() >= 1 && s.len() == 10, "400:请求参数无效");
                Ok(d)
            };
            let first = boundary(date(&start)?, day_start, z)?;
            let after = boundary(
                date(&end)?
                    .succ_opt()
                    .ok_or_else(|| anyhow!("400:结束时间超出支持范围"))?,
                day_start,
                z,
            )?;
            ensure!(first < after, "400:开始时间不能晚于结束时间");
            ensure!(after.year() <= 9999, "400:结束时间超出支持范围");
            let last = after - Duration::minutes(1);
            return Ok(Self {
                day_start,
                start: Some(first.date_naive().to_string()),
                end: Some(last.date_naive().to_string()),
                start_time: first.format("%H:%M").to_string(),
                end_time: last.format("%H:%M").to_string(),
                start_at: Some(iso(first.to_utc())),
                end_before: Some(iso(after.to_utc())),
                start_exact: None,
                end_exact: None,
                price_mode,
            });
        }
        let bound =
            |day: &Option<String>, clock: &str, key: &str| -> Result<Option<DateTime<Utc>>> {
                let msg = format!("400:{key}_time 必须是 HH:MM（00:00–23:59）");
                ensure!(clock.len() == 5 && clock.as_bytes()[2] == b':', "{msg}");
                let h = NaiveTime::parse_from_str(clock, "%H:%M").map_err(|_| anyhow!("{msg}"))?;
                let Some(day) = day else { return Ok(None) };
                let date = NaiveDate::parse_from_str(day, "%Y-%m-%d")
                    .map_err(|_| anyhow!("400:{key} 必须是 YYYY-MM-DD"))?;
                ensure!(
                    date.year() >= 1 && day.len() == 10,
                    "400:{key} 必须是 YYYY-MM-DD"
                );
                let local = z
                    .from_local_datetime(&date.and_time(h))
                    .earliest()
                    .ok_or_else(|| anyhow!("400:所选时间在当前时区不存在"))?;
                Ok(Some(local.with_timezone(&Utc)))
            };
        let mut first = bound(&start, &start_time, "start")?;
        let mut last = bound(&end, &end_time, "end")?;
        let exact = get("start_at").is_some() || get("end_at").is_some();
        if exact {
            let (Some(a), Some(b), Some(s), Some(e)) =
                (get("start_at"), get("end_at"), &start, &end)
            else {
                anyhow::bail!("400:精确范围需要两个重置时刻及对应日期")
            };
            let parse = |input: &str, day: &str, clock: &str| -> Result<DateTime<Utc>> {
                let msg = "400:重置时刻必须含时区且与日期时分一致";
                let v = DateTime::parse_from_rfc3339(input).map_err(|_| anyhow!("{msg}"))?;
                ensure!(
                    v.with_timezone(&z).format("%Y-%m-%d %H:%M").to_string()
                        == format!("{day} {clock}"),
                    "{msg}"
                );
                Ok(v.with_timezone(&Utc))
            };
            first = Some(parse(&a, s, &start_time)?);
            last = Some(parse(&b, e, &end_time)?);
            ensure!(
                first < last,
                "400:两个重置时刻必须不同，开始时间须早于结束时间"
            );
        }
        if let (Some(a), Some(b)) = (first, last) {
            ensure!(a <= b, "400:开始时间不能晚于结束时间");
        }
        if !exact {
            last = last.map(|v| v + Duration::minutes(1));
            ensure!(
                last.is_none_or(|t| t.year() <= 9999),
                "400:结束时间超出支持范围"
            );
        }
        let start_at = first.map(iso);
        let end_before = last.map(iso);
        Ok(Self {
            day_start,
            start,
            end,
            start_time,
            end_time,
            price_mode,
            start_exact: if exact { start_at.clone() } else { None },
            end_exact: if exact { end_before.clone() } else { None },
            start_at,
            end_before,
        })
    }
    pub fn public(&self) -> Value {
        let mut value = json!({"start":self.start,"end":self.end,"start_time":self.start_time,
             "end_time":self.end_time,"price_mode":self.price_mode});
        if self.day_start != NaiveTime::MIN {
            value["day_start"] = json!(self.day_start.format("%H:%M").to_string());
        }
        if self.start_exact.is_some() {
            value["start_at"] = json!(self.start_exact);
            value["end_at"] = json!(self.end_exact);
            value["end_exclusive"] = true.into();
        }
        value
    }
}
