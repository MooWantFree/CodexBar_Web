use crate::{locale::Labels, model::*};
use chrono::{DateTime, Utc};
use chrono_tz::{America::New_York, Asia::Taipei};
use codex_report::range::{Range, reporting_date};
use serde_json::json;

#[test]
fn old_selection_cannot_overwrite_newer_results() {
    let mut results = Results::default();
    let slow = results.start(Slot::Session);
    let account = results.start(Slot::Account);
    let current = results.start(Slot::Session);
    assert!(!results.accept(Slot::Session, slow));
    assert!(results.pending(Slot::Session));
    assert!(results.accept(Slot::Session, current));
    results.store(Slot::Session, json!("new"));
    assert!(results.accept(Slot::Account, account));
    assert!(!results.accept(Slot::Session, slow));
    assert_eq!(results.get(Slot::Session), "new");
    let pending = results.start(Slot::Session);
    results.invalidate(Slot::Session);
    assert!(!results.accept(Slot::Session, pending));
    assert!(results.get(Slot::Session).is_null());
}

#[test]
fn brief_watcher_scans_keep_the_previous_timestamp_until_completion() {
    let mut results = Results::default();
    let previous = json!({"state":"complete","finished_at":"2026-12-30T11:59:59Z"});
    let running = json!({"state":"running","started_at":"2026-12-30T12:00:00Z"});
    let done = json!({"state":"complete","finished_at":"2026-12-30T12:00:00.084Z"});
    let now = stamp(&running["started_at"]).unwrap() + chrono::Duration::milliseconds(50);
    assert!(results.update_scan(&previous, now));
    assert!(!results.update_scan(&running, now));
    assert!(!results.scanning());
    assert_eq!(results.get(Slot::Scan), &previous);
    let finished = stamp(&done["finished_at"]).unwrap();
    assert!(results.update_scan(&done, finished));
    assert_eq!(results.get(Slot::Scan), &done);
    assert!(!results.update_scan(&done, finished));
}

#[test]
fn manual_and_long_background_scans_still_show_progress_and_errors() {
    let mut results = Results::default();
    let running = json!({"state":"running","started_at":"2026-12-30T12:00:00Z"});
    let start = stamp(&running["started_at"]).unwrap();
    let ticket = results.start(Slot::Scan);
    assert!(results.scanning());
    assert!(!results.update_scan(&running, start));
    assert!(results.scanning());
    assert!(results.accept(Slot::Scan, ticket));
    assert!(!results.scanning());

    let later = start + chrono::Duration::seconds(1);
    assert!(results.update_scan(&running, later));
    assert!(results.scanning());
    let failed = json!({"state":"error","error":"unavailable"});
    assert!(results.update_scan(&failed, later));
    assert!(!results.scanning());
    assert_eq!(results.get(Slot::Scan), &failed);
}

#[test]
fn cycle_shortcut_uses_the_codex_week_and_preserves_exact_reset_times() {
    let fetched = "2026-12-28T09:11:22Z";
    let mut account = json!({"status":"ready","fetched_at":fetched});
    let report = json!({"fetched_at":fetched,"windows":[
        {"limit_id":"codex","window_minutes":300,"cycle_start_at":"2026-12-28T09:00:00Z"},
        {"limit_id":"other","window_minutes":10080,"cycle_start_at":"2026-12-25T04:00:00Z"},
        {"limit_id":"codex","window_minutes":10080.0,
         "cycle_start_at":"2026-12-28T04:34:56.123456Z","cycle_start_estimated":true,
         "resets_at":"2027-01-04T04:34:56Z"}
    ]});
    account["weekly_cycle"] = weekly_cycle(&account, &report).unwrap();
    let now = stamp(&json!("2026-12-30T17:30:02Z")).unwrap();
    let start = cycle_start(&account, now).unwrap();
    assert_eq!(account["weekly_cycle"]["estimated"], true);
    let mut range = Period {
        current: true,
        hourly: true,
        ..Period::default()
    };
    range.cycle_to_now(start, now, Taipei);
    assert!(range.this_cycle && range.days.is_none() && !range.is_whole());
    assert_eq!(range.start, "2026-12-28 12:34");
    assert_eq!(range.end, "2026-12-31 01:30");
    let cutoff = "04:00".parse().unwrap();
    let parsed = Range::parse(&range.params(cutoff), Taipei.name()).unwrap();
    assert_eq!(
        parsed.start_at.as_deref(),
        Some("2026-12-28T04:34:56.123456+00:00")
    );
    assert_eq!(
        parsed.end_before.as_deref(),
        Some("2026-12-30T17:30:02+00:00")
    );
    let mut restored: Period =
        serde_json::from_value(serde_json::to_value(&range).unwrap()).unwrap();
    assert_eq!(restored, range);
    let later = now + chrono::Duration::hours(8);
    restored.cycle_to_now(start, later, Taipei);
    assert_eq!(restored.end, "2026-12-31 09:30");
    assert!(restored.current && restored.hourly);
    restored.shortcut(7, later.date_naive(), None);
    assert!(!restored.this_cycle && restored.exact.is_none());
    range.between(start, now, Taipei);
    assert!(!range.this_cycle && range.exact.is_some());
}

#[test]
fn cycle_shortcut_rejects_expired_missing_or_unrelated_readings() {
    let mut account = json!({"status":"unavailable","history_directory_verified":true,
                            "history_fetched_at":"2026-12-30T04:00:00Z"});
    let report = json!({"saved":true,"fetched_at":"2026-12-30T04:00:00Z","windows":[
        {"limit_id":"codex","window_minutes":10080,"cycle_start_at":"2026-12-25T01:00:00Z",
         "resets_at":"2027-01-01T01:00:00Z"}
    ]});
    let reset = stamp(&report["windows"][0]["resets_at"]).unwrap();
    assert!(cycle_start(&account, reset).is_none());
    account["weekly_cycle"] = weekly_cycle(&account, &report).unwrap();
    assert!(cycle_start(&account, reset - chrono::Duration::seconds(1)).is_some());
    assert!(cycle_start(&account, reset).is_none());
    account["history_directory_verified"] = json!(false);
    assert!(weekly_cycle(&account, &report).is_none());
    account["history_directory_verified"] = json!(true);
    account["history_fetched_at"] = json!("2026-12-30T04:01:00Z");
    assert!(weekly_cycle(&account, &report).is_none());
}

#[test]
fn two_reset_markers_keep_microseconds_and_use_an_exclusive_end() {
    let mut period = Period::default();
    let start = stamp(&json!("2024-01-01T16:45:29.123456Z")).unwrap();
    let end = stamp(&json!(1704732329.765432)).unwrap();
    period.between(end, start, Taipei);
    assert_eq!(period.start, "2024-01-02 00:45");
    let cutoff = "04:00:00".parse().unwrap();
    period.validate(Taipei, cutoff).unwrap();
    let query = Range::parse(&period.params(cutoff), Taipei.name()).unwrap();
    let instant = |s: Option<String>| s.unwrap().parse::<DateTime<Utc>>().unwrap();
    assert_eq!(instant(query.start_at), start);
    assert_eq!(instant(query.end_before), end);
    assert_eq!(end.timestamp_subsec_micros(), 765432);
    period.between(start, start, Taipei);
    assert!(period.validate(Taipei, cutoff).is_err());
}

#[test]
fn existing_custom_times_survive_day_start_changes_and_full_days_roll_over() {
    let mut prefs: Preferences = serde_json::from_value(json!({"range":{
        "days":null,"start":"2024-03-01 00:00","end":"2024-03-01 23:59"
    }}))
    .unwrap();
    assert_eq!(prefs.cutoff(), chrono::NaiveTime::MIN);
    prefs.day_start = "04:30".into();
    let explicit = Range::parse(&prefs.report_params(), Taipei.name()).unwrap();
    assert_eq!(explicit.start_time, "00:00");
    assert_eq!(explicit.end_time, "23:59");
    prefs.range.whole_days = true;
    let full = Range::parse(&prefs.report_params(), Taipei.name()).unwrap();
    assert_eq!(full.start_time, "04:30");
    assert_eq!(full.end_time, "04:29");
    assert_eq!(full.end.as_deref(), Some("2024-03-02"));
    let today = |s| {
        reporting_date(
            DateTime::parse_from_rfc3339(s)
                .unwrap()
                .with_timezone(&Taipei),
            prefs.cutoff(),
        )
        .to_string()
    };
    assert_eq!(today("2024-03-01T04:29:59+08:00"), "2024-02-29");
    assert_eq!(today("2024-03-01T04:30:00+08:00"), "2024-03-01");
}

#[test]
fn a_skipped_or_repeated_start_time_has_one_boundary() {
    let mut period = Period::default();
    period.shortcut(1, "2024-03-10".parse().unwrap(), None);
    let spring = "02:30:00".parse().unwrap();
    let range = Range::parse(&period.params(spring), New_York.name()).unwrap();
    assert_eq!(range.start_time, "03:00");
    assert_eq!(range.end_time, "02:29");
    let fall = "01:30:00".parse().unwrap();
    period.shortcut(1, "2024-11-03".parse().unwrap(), None);
    let range = Range::parse(&period.params(fall), New_York.name()).unwrap();
    assert_eq!(range.start_at.as_deref(), Some("2024-11-03T05:30:00+00:00"));
    let date = |s| {
        reporting_date(
            DateTime::parse_from_rfc3339(s)
                .unwrap()
                .with_timezone(&New_York),
            fall,
        )
        .to_string()
    };
    assert_eq!(date("2024-11-03T01:15:00-04:00"), "2024-11-02");
    assert_eq!(date("2024-11-03T01:15:00-05:00"), "2024-11-03");
}

#[test]
fn shortcuts_follow_calendar_days_even_across_dst_and_drop_exact_filter() {
    let day = "2024-03-10".parse().unwrap();
    let mut period = Period {
        current: true,
        hourly: true,
        exact: Some(["a".into(), "b".into()]),
        ..Period::default()
    };
    period.shortcut(7, day, None);
    assert!(period.exact.is_none());
    assert_eq!(period.grain(), "hourly");
    let parsed = Range::parse(&period.params(Default::default()), New_York.name()).unwrap();
    assert_eq!(parsed.price_mode, "current");
    assert_eq!(
        parsed.start_at.as_deref(),
        Some("2024-03-04T05:00:00+00:00")
    );
    assert_eq!(
        parsed.end_before.as_deref(),
        Some("2024-03-11T04:00:00+00:00")
    );
    period.start = "2024-03-10 02:30".into();
    assert!(period.validate(New_York, Default::default()).is_err());
    period.shortcut(0, day, Some("2022-06-01".parse().unwrap()));
    assert_eq!(period.start, "2022-06-01 00:00");
}

#[test]
fn price_editor_keeps_zero_and_distinguishes_blank_optional_fields() {
    let fields = |a: &str, b: &str, c: &str, d: &str, e: &str| [a, b, c, d, e].map(String::from);
    let saved = price_input(fields(" 0 ", "2.5", "", "4", "")).unwrap();
    assert_eq!(
        saved,
        json!({"input":"0","cached_input":"2.5","cache_write":null,"output":"4","api_fast_multiplier":null})
    );
    for bad in ["", "-1", "NaN", "inf", "free"] {
        assert!(price_input(fields(bad, "0", "", "1", "")).is_err());
    }
    assert!(price_input(fields("0", "1", "", "2", "-2")).is_err());
}

#[test]
fn distinguishes_real_zero_unknown_and_partial_cost() {
    let key = "api_usd_known";
    let mut row = json!({"api_usd_known":0,"priced_calls":1,"unknown_price_calls":0});
    assert_eq!(price_label(&row, key, "unknown"), "$0.0000");
    row["unknown_price_calls"] = json!(2);
    assert_eq!(price_label(&row, key, "unknown"), "$0.0000");
    row[key] = json!(1.25);
    assert_eq!(price_label(&row, key, "unknown"), "$1.2500");
    row["fast_surcharge_usd"] = json!(0.5);
    row["unknown_fast_price_calls"] = json!(1);
    assert_eq!(
        price_label(&row, "fast_surcharge_usd", "unknown"),
        "$0.5000"
    );
    row["priced_calls"] = json!(0);
    assert_eq!(price_label(&row, key, "unknown"), "unknown");
    assert_eq!(count(&json!(123456789)), "123,456,789");
    assert_eq!(count(&json!(null)), "—");
}

#[test]
fn localized_labels_cover_navigation_and_injected_values() {
    for lang in ["zh-CN", "ja-JP", "en-US"] {
        let l = Labels::new(lang);
        for p in Page::ALL {
            assert_ne!(l.get(p.label()), p.label());
        }
        for key in [
            "windowMinimize",
            "windowMaximize",
            "windowRestore",
            "windowClose",
            "navProjects",
            "navSessions",
            "sessionsShort",
            "projectsShort",
            "priceSaved",
            "priceCurrent",
            "thisCycle",
            "cycleHint",
            "cycleUnavailable",
            "shortPartial",
            "outputShort",
            "showAllDates",
            "clearSearch",
            "noMatches",
            "expandSession",
            "collapseSession",
            "pickResets",
            "pickSecondReset",
            "backResets",
            "backHistory",
            "fullUsd",
            "fullCredit",
            "panColumns",
            "resizePane",
            "dismissMessage",
            "invalidPrice",
            "emptyRates",
        ] {
            assert_ne!(l.get(key), key);
        }
        for (key, field) in [
            ("moreTrends", "count"),
            ("uncachedShort", "n"),
            ("reasoningShort", "n"),
        ] {
            let value = l.fill(key, &[(field, "42".into())]);
            assert!(value.contains("42") && !value.contains("{{"), "{value}");
        }
        assert_ne!(l.get("pickSecondReset"), l.get("nextReset"));
        let cost = l.fill("standardRateFallback", &[("count", "3".into())]);
        assert!(cost.contains('3') && !cost.contains("{{"), "{cost}");
        assert!(
            !l.window_name(&json!({"window_minutes":300.0}))
                .contains("{{")
        );
    }
}

#[test]
fn missing_preferences_default_and_invalid_pages_are_rejected() {
    let p: Preferences = serde_json::from_str(r#"{"lang":"zh","range":{"days":30}}"#).unwrap();
    assert!(p.widths.is_empty());
    assert_eq!(p.range.days, Some(30));
    assert!(!p.range.this_cycle);
    assert!(!p.range.hourly);
    assert_eq!(p.page, Page::Overview);
    assert!(serde_json::from_str::<Preferences>(r#"{"page":"absent"}"#).is_err());
}

#[test]
fn desktop_jobs_work_with_an_isolated_sqlite_database() -> anyhow::Result<()> {
    use codex_report::{config::Config, quota::QuotaRequest, report::Report, service};
    use std::{fs, time::Instant};
    let dir = tempfile::tempdir()?;
    let cfg = Config {
        data: dir.path().join("data"),
        home: dir.path().join("codex"),
        offline: true,
        timezone: "Asia/Taipei".into(),
        scan_minutes: 0,
        explicit_home: false,
    };
    fs::create_dir_all(cfg.home.join("sessions"))?;
    let row = json!({"timestamp":"2024-02-11T00:00:00Z","type":"token_usage_record","payload":{"response_id":"r1","usage":{"input_tokens":120,"output_tokens":17}}});
    fs::write(cfg.home.join("sessions/sample.jsonl"), format!("{row}\n"))?;
    let (cfg, _db) = service::initialize(cfg)?;
    let service = service::Service::new(cfg);
    let run = |job: Job| job.run(service.clone(), Instant::now());
    run(Job::Scan { quota: false })?;
    let config = run(Job::Config)?;
    assert_eq!(config["minimumDate"], "2024-02-11");
    let first = stamp(&config["firstUsage"]).unwrap().with_timezone(&Taipei);
    let noon = "12:00:00".parse().unwrap();
    let min = reporting_date(first, noon);
    assert_eq!(min.to_string(), "2024-02-10");
    let mut all = Period::default();
    all.shortcut(0, "2024-02-12".parse()?, Some(min));
    let shifted = run(Job::Report(Report::Summary, all.params(noon)))?;
    assert_eq!(shifted["daily"][0]["key"], "2024-02-10");
    assert_eq!(shifted["total"]["calls"], 1);
    let summary = run(Job::Report(Report::Summary, Params::new()))?;
    assert_eq!(summary["total"]["input_tokens"], 120);
    assert_eq!(summary["total"]["output_tokens"], 17);
    let q = run(Job::Quota(
        QuotaRequest::Account { refresh: false },
        Params::new(),
    ))?;
    assert_ne!(q["status"], "ready");
    assert!(run(Job::Proxy("http://host:0/path".into())).is_err());
    run(Job::Proxy("127.0.0.1:8050".into()))?;
    assert_eq!(run(Job::Config)?["proxy_url"], "http://127.0.0.1:8050");
    run(Job::Proxy(String::new()))?;
    let model = "gpt-5.4";
    let price = price_input(["0", "1.2", "", "2", "3"].map(String::from))?;
    let has_override = || -> anyhow::Result<bool> {
        let catalog = run(Job::Report(Report::Prices, Params::new()))?;
        Ok(rows(&catalog, "models")
            .iter()
            .any(|m| m["model"] == model && !m["override"].is_null()))
    };
    run(Job::Override(model.into(), Some(price)))?;
    assert!(has_override()?);
    run(Job::Override(model.into(), None))?;
    assert!(!has_override()?);
    let next = dir.path().join("other");
    fs::create_dir_all(next.join("sessions"))?;
    run(Job::Home(next.to_string_lossy().into()))?;
    assert!(service.home().ends_with("other"));
    Ok(())
}
