use super::*;
use crate::report;
use rusqlite::params;

const BASE: f64 = 1_796_083_200.; // 2026-12-01 UTC
const H: f64 = 3600.;

fn fixture() -> (tempfile::TempDir, Connection, QuotaService) {
    let temp = tempfile::tempdir().unwrap();
    let mut c = db::open(&temp.path().join("usage.sqlite3")).unwrap();
    report::init(&mut c).unwrap();
    let mut service = QuotaService::new(temp.path(), "Asia/Taipei");
    service.set_offline(true);
    (temp, c, service)
}

fn reading(percent: f64, reset: f64) -> Value {
    normalize(
        &json!({"planType":"pro"}),
        &json!({"rateLimits":{
            "primary":{"windowDurationMins":300,"usedPercent":percent,"resetsAt":reset}
        }}),
    )
}

fn request(service: &mut QuotaService, c: &mut Connection, path: &str, query: &str) -> Value {
    let q = serde_urlencoded::from_str(query).unwrap();
    service.handle(c, "GET", path, &q).unwrap()
}

fn insert(c: &Connection, id: &str, at: f64, model: &str) {
    c.execute(
        "INSERT INTO usage_events
       (event_id,source_file,source_kind,timestamp_utc,local_date,model,input_tokens,
        cached_input_tokens,cache_write_input_tokens,output_tokens,reasoning_output_tokens,
        total_tokens,service_tier,pricing_model)
       VALUES(?1,'fixture','token_usage_record',?2,'2026-12-01',?3,1000000,
        0,0,0,0,1000000,'standard',?3)",
        params![id, iso(at), model],
    )
    .unwrap();
}

#[test]
fn hashes_use_legacy_python_serialization() {
    let account = json!({"email":" A@Example.org ","accountId":"一🙂"});
    let raw = r#"["/test", "\u4e00\ud83d\ude42", "a@example.org"]"#;
    assert_eq!(account_key(Path::new("/test"), &account), Some(hash(raw)));
    assert!(account_key(Path::new("/test"), &json!({})).is_none());
    assert_eq!(
        py_array(&[&json!("codex"), &json!("primary"), &json!(300.)]),
        r#"["codex", "primary", 300.0]"#
    );
}

#[test]
fn validate_proxy_and_preserve_unknowns() {
    for invalid in [
        "http://",
        "localhost:0",
        "localhost:99999",
        "http://x/a",
        "user:pass@localhost",
        "socks5://localhost:90",
        "http://local\thost",
        "http://localhost?x",
        "http://localhost:",
    ] {
        assert!(validate_proxy_url(Some(invalid)).is_err());
    }
    assert_eq!(
        validate_proxy_url(Some(" 127.0.0.1:7890 "))
            .unwrap()
            .unwrap(),
        "http://127.0.0.1:7890"
    );
    assert_eq!(
        validate_proxy_url(Some("https://[::1]:7890/"))
            .unwrap()
            .unwrap(),
        "https://[::1]:7890"
    );
    assert_eq!(validate_proxy_url(None).unwrap(), None);
    let value = normalize(
        &json!({"email":"private","planType":"plus"}),
        &json!({
            "rateLimitsByLimitId":{
                "codex":{"planType":"pro","primary":{"usedPercent":2,"windowDurationMins":300},
                      "credits":{"balance":"NaN","unlimited":false}},
                "other":{"secondary":{"usedPercent":120,"resetsAt":1e100},"rateLimitReachedType":"rate_limit_reached"}
            },
            "ordinaryUsageAllowed":0,
            "rateLimitResetCredits":{"availableCount":1.5,"credits":[
                {"status":"available","id":"private","expiresAt":null},
                {"status":"redeemed","title":"private"},
                {"status":"available","expiresAt":1e100}
            ]}
        }),
    );
    assert!(!value.to_string().contains("private"));
    assert_eq!(value["plan_type"], "pro");
    assert_eq!(n(&value["windows"][0]["remaining_percent"]), 98.);
    assert_eq!(n(&value["windows"][1]["remaining_percent"]), 0.);
    assert!(value["windows"][1]["resets_at"].is_null());
    assert_eq!(value["reset_credits"][0]["expiry_known"], true);
    assert_eq!(value["reset_credits"][1]["expiry_known"], false);
    assert!(value["credits"]["balance"].is_null());
    assert!(value["reset_credits_available"].is_null());
    assert!(value["ordinary_usage_allowed"].is_null());
}

#[test]
fn scheduled_and_early_confirmation_persist_without_idle_duplicates() {
    let (_tmp, mut c, service) = fixture();
    let key = "a";
    let reset = BASE + 5. * H;
    history::observe(&mut c, key, &reading(72., reset), BASE + H).unwrap();
    history::observe(&mut c, key, &reading(0., reset + 5. * H), reset + 1.).unwrap();
    let records = history::records(&c, key, reset + 1., service.timezone).unwrap();
    assert_eq!(records[0]["method"], "scheduled");
    assert_eq!(records[0]["reset_at"], iso(reset));
    for i in 0..6 {
        let now = reset + f64::from(i) * 60.;
        let mut q = reading(0., now + 5. * H);
        q["fetched_at"] = json!(iso(now));
        archive::save(&c, &service.home_key, key, &q).unwrap();
    }
    let now = reset + 360.;
    history::observe(&mut c, key, &reading(45., now + 5. * H), now).unwrap();
    let raw = history::records(&c, key, now, service.timezone).unwrap();
    assert_eq!(raw[0]["method"], "estimated");
    let visible = archive::timeline(&c, &service.home_key, key, &raw).unwrap();
    assert_eq!(visible[0]["method"], "scheduled");
    let early = now + 1800.;
    for delta in [5., 40., 70.] {
        history::observe(&mut c, key, &reading(3., early + 5. * H), early + delta).unwrap();
        let records = history::records(&c, key, early + delta, service.timezone).unwrap();
        assert_eq!(
            records[0]["method"],
            if delta >= 65. { "early" } else { "estimated" }
        );
    }
    assert!(history::records(&c, "other", early + 70., service.timezone)
        .unwrap()
        .is_empty());
}

#[test]
fn rolling_zero_never_invents_an_early_reset() {
    let (_tmp, mut c, service) = fixture();
    history::observe(&mut c, "a", &reading(50., BASE + 5. * H), BASE + 1.).unwrap();
    for delta in [65., 130., 195., 260.] {
        let now = BASE + delta + H;
        history::observe(&mut c, "a", &reading(0., now + 5. * H), now).unwrap();
    }
    let rows = history::records(&c, "a", BASE + 4. * H, service.timezone).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["method"], "estimated");
}

#[test]
fn native_timeline_is_scoped_incremental_and_preserves_long_gaps() {
    let (_tmp, mut c, mut service) = fixture();
    let end = BASE + 400. * 86400.;
    for (time, used) in [(BASE, 7.), (end - 120., 13.), (end, 28.)] {
        service.record(&mut c, Some("a".into()), reading(used, time + 5. * H), time);
    }
    let mut foreign = reading(99., end);
    foreign["fetched_at"] = json!(iso(BASE + H));
    archive::save(&c, "elsewhere", "a", &foreign).unwrap();
    archive::save(&c, &service.home_key, "b", &foreign).unwrap();
    let scope = service.cached["reset_history_scope"]
        .as_str()
        .unwrap()
        .to_owned();
    let locked = Mutex::new(service);
    let result = usage_timeline(&locked, &c, &scope, None).unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].readings.len(), 3);
    assert_eq!(result[0].readings[0].at, BASE);
    assert_eq!(result[0].readings[2].remaining, 72.);
    let update = usage_timeline(&locked, &c, &scope, Some(end - 120.)).unwrap();
    assert_eq!(update[0].readings.len(), 1);
    assert_eq!(update[0].readings[0].at, end);
    assert!(usage_timeline(&locked, &c, &scope, Some(end))
        .unwrap()
        .is_empty());
    assert!(usage_timeline(&locked, &c, "previous-account", None)
        .unwrap()
        .is_empty());
}

#[test]
fn archive_usage_tracks_gaps_and_deadline_corrections() {
    let (_tmp, mut c, mut service) = fixture();
    for (secs, used, deadline) in [
        (1., 14., 5.),
        (50., 10., 5.),
        (70., 8., 5.01),
        (10_000., 15., 5.01),
    ] {
        service.record(
            &mut c,
            Some("a".into()),
            reading(used, BASE + deadline * H),
            BASE + secs,
        );
    }
    let result = request(&mut service, &mut c, "/api/quota/usage", "");
    let w = &result["windows"][0];
    assert_eq!(values(&w["increases"]).len(), 1);
    assert_eq!(n(&w["increases"][0]["before"]), 86.);
    assert_eq!(n(&w["increases"][0]["after"]), 90.);
    assert_eq!(values(&w["intervals"]).len(), 64);
    assert_eq!(
        values(&w["intervals"])
            .iter()
            .filter(|x| !x.is_null())
            .count(),
        2
    );
    assert!(service
        .handle(
            &mut c,
            "GET",
            "/api/quota/usage",
            &HashMap::from([("through".into(), "oops".into())])
        )
        .is_err());
}

#[test]
fn value_window_half_open_boundary_and_cache_invalidation() {
    let (_tmp, mut c, mut service) = fixture();
    let start = BASE + 0.5;
    let end = start + H;
    for (id, at) in [
        ("early", start - 0.0001),
        ("first", start),
        ("inside", end - 0.0001),
        ("last", end),
    ] {
        insert(&c, id, at, "gpt-5.4");
    }
    service.record(&mut c, Some("a".into()), reading(25., start + 5. * H), end);
    assert_eq!(service.cached["value_history_status"], "recording");
    let before = request(
        &mut service,
        &mut c,
        "/api/quota/value",
        "include_credits=false",
    );
    let row = &before["windows"][0];
    assert_eq!(row["total"]["calls"], 2);
    assert_eq!(row["status"], "ready");
    assert!(before.get("history_directory_verified").is_none());
    assert!(row.get("credit_estimate").is_none());
    assert_eq!(
        n(&row["full_quota_usd"]),
        4. * n(&row["total"]["api_usd_known"])
    );
    insert(&c, "late", start + 1., "gpt-5.4");
    let after = request(
        &mut service,
        &mut c,
        "/api/quota/value",
        "include_credits=false",
    );
    assert_eq!(after["windows"][0]["total"]["calls"], 3);
    let frozen = request(
        &mut service,
        &mut c,
        "/api/quota/value/history",
        "include_credits=false",
    );
    assert_eq!(frozen["cycles"][0]["total"]["calls"], 2);
}

#[test]
fn offline_restart_directory_scope_and_history_pagination() {
    let (tmp, mut c, mut service) = fixture();
    let key = "private-account";
    for (hour, percent, reset) in [(1., 12., 5.), (2., 32., 5.), (6., 5., 10.)] {
        service.record(
            &mut c,
            Some(key.into()),
            reading(percent, BASE + reset * H),
            BASE + hour * H,
        );
    }
    let url = "/api/quota/value/history";
    let current = request(&mut service, &mut c, url, "limit=1");
    assert_eq!(current["total"], 2);
    assert_eq!(current["cycles"][0]["is_current"], true);
    assert_eq!(current["has_more"], true);
    assert!(!current.to_string().contains(key));
    let filtered = request(
        &mut service,
        &mut c,
        url,
        "include_current=false&price_mode=current",
    );
    assert_eq!(filtered["total"], 1);
    let old = &filtered["cycles"][0];
    assert_eq!(old["observation_count"], 2);
    assert_eq!(n(&old["used_percent"]), 32.);
    let detail = format!("{url}/{}", old["id"]);
    let rows = request(&mut service, &mut c, &detail, "price_mode=current");
    assert_eq!(values(&rows["observations"]).len(), 2);
    assert_eq!(rows["cycle"], rows["observations"][0]);
    for query in [
        "limit=0",
        "limit=101",
        "offset=-1",
        "current_window_minutes=0",
        "price_mode=x",
    ] {
        let q = serde_urlencoded::from_str(query).unwrap();
        assert!(service.handle(&mut c, "GET", url, &q).is_err());
    }
    let mut restarted = QuotaService::new(tmp.path(), "UTC");
    restarted.set_offline(true);
    let snapshot = request(&mut restarted, &mut c, "/api/quota", "");
    assert_eq!(snapshot["history_mode"], "offline");
    let saved = request(&mut restarted, &mut c, "/api/quota/value", "");
    assert_eq!(saved["saved"], true);
    assert_eq!(saved["history_directory_verified"], true);
    assert_eq!(n(&saved["windows"][0]["used_percent"]), 5.);
    let mut other = QuotaService::new(&tmp.path().join("different"), "UTC");
    other.set_offline(true);
    assert_eq!(
        request(&mut other, &mut c, "/api/quota", "")["history_mode"],
        "unavailable"
    );
    service.record(
        &mut c,
        Some("second-account".into()),
        reading(10., BASE + 10. * H),
        BASE + 7. * H,
    );
    assert!(service
        .handle(&mut c, "GET", &detail, &HashMap::new())
        .unwrap_err()
        .to_string()
        .starts_with("404:"));
}

#[test]
fn credits_follow_observed_deltas_and_ignore_other_accounts() {
    let (_tmp, mut c, mut service) = fixture();
    for (index, model) in [
        "gpt-6.2-sol",
        "gpt-6.2-sol",
        "gpt-6.2-astra",
        "codex-auto-review",
    ]
    .iter()
    .enumerate()
    {
        insert(
            &c,
            &index.to_string(),
            BASE + index as f64 * H + 600.,
            model,
        );
    }
    for (hour, percent) in [(1., 20.), (2., 24.), (4., 48.)] {
        service.record(
            &mut c,
            Some("a".into()),
            reading(percent, BASE + 5. * H),
            BASE + hour * H,
        );
    }
    let before = request(&mut service, &mut c, "/api/quota/value/history", "");
    let estimate = &before["cycles"][0]["credit_estimate"];
    assert_eq!(n(&estimate["public_credits"]), 250.);
    assert_eq!(n(&estimate["unpriced_calls"]), 1.);
    assert!((n(&estimate["full"]) - 1250.).abs() < 1e-5);
    assert!((n(&estimate["used"]) - 600.).abs() < 1e-5);
    c.execute("DELETE FROM usage_events", []).unwrap();
    let saved = request(&mut service, &mut c, "/api/quota/value/history", "");
    assert_eq!(&saved["cycles"][0]["credit_estimate"], estimate);
    let mut foreign = reading(0., BASE + 5. * H);
    foreign["fetched_at"] = json!(iso(BASE + 3. * H));
    archive::save(&c, &service.home_key, "other", &foreign).unwrap();
    let isolated = request(&mut service, &mut c, "/api/quota/value/history", "");
    assert!(isolated["cycles"][0]["credit_estimate"]["full"].is_null());
}

#[test]
fn disabled_rpc_does_not_fetch_or_persist_unverified_readings() {
    let (_tmp, mut c, mut service) = fixture();
    let first = request(&mut service, &mut c, "/api/quota/value", "");
    assert_eq!(first["status"], "unavailable");
    assert!(first.get("history_directory_verified").is_none());
    assert!(service.checked.is_none());
    service.sample(&mut c).unwrap();
    assert_eq!(service.cached["status"], "unavailable");
    assert!(service.cached["fetched_at"].is_null());
    service.record(&mut c, None, reading(25., BASE + 5. * H), BASE + H);
    assert_eq!(
        service.cached["value_history_status"],
        "identity_unavailable"
    );
    assert_eq!(
        c.query_row("SELECT count(*) FROM quota_account_reads", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn current_week_precedes_previous_cycles_and_empty_rolling_windows_stay_unvalued() {
    let (_tmp, mut c, mut service) = fixture();
    let mut first = reading(20., BASE + 5. * H);
    let mut week = first["windows"][0].clone();
    week["slot"] = json!("secondary");
    week["window_minutes"] = json!(10080.);
    week["resets_at"] = json!(BASE + 168. * H);
    first["windows"].as_array_mut().unwrap().push(week.clone());
    service.record(&mut c, Some("a".into()), first, BASE + H);
    let url = "/api/quota/value/history";
    let q = "current_window_minutes=10080&limit=1";
    let prior = request(&mut service, &mut c, url, q);
    assert_eq!(prior["total"], 1);
    let mut second = reading(35., BASE + 10. * H);
    second["windows"].as_array_mut().unwrap().push(week);
    service.record(&mut c, Some("a".into()), second, BASE + 6. * H);
    let page = request(&mut service, &mut c, url, q);
    assert_eq!(page["total"], 2);
    assert_eq!(page["cycles"][0]["id"], prior["cycles"][0]["id"]);
    assert_eq!(page["cycles"][0]["is_current"], true);
    assert_eq!(page["cycles"][0]["observation_count"], 2);
    service.record(
        &mut c,
        Some("b".into()),
        reading(0., BASE + 6. * H),
        BASE + H,
    );
    let empty = request(&mut service, &mut c, "/api/quota/value", "");
    assert_eq!(empty["windows"][0]["status"], "no_usage");
    assert!(empty["windows"][0]["full_quota_usd"].is_null());
    assert_eq!(request(&mut service, &mut c, url, "")["total"], 0);
}

#[test]
fn legacy_archive_has_explicit_uncertain_directory_label_and_storage_errors_stay_private() {
    let (_tmp, mut c, mut service) = fixture();
    c.execute(
        "INSERT INTO quota_reset_events VALUES ('private','codex','Codex',300,?1,?1,'scheduled')",
        [BASE],
    )
    .unwrap();
    let result = request(&mut service, &mut c, "/api/quota", "");
    assert_eq!(result["history_mode"], "offline");
    assert_eq!(result["history_directory_verified"], false);
    assert!(result["history_label"]
        .as_str()
        .unwrap()
        .contains("归属未确认"));
    assert!(!result.to_string().contains("private"));
    assert_eq!(values(&result["reset_events"]).len(), 1);
    c.execute_batch("DROP TABLE quota_value_observations")
        .unwrap();
    service.record(
        &mut c,
        Some("private".into()),
        reading(10., BASE + 5. * H),
        BASE + H,
    );
    assert_eq!(service.cached["status"], "ready");
    assert_eq!(service.cached["value_history_status"], "error");
    let failed = service
        .handle(&mut c, "GET", "/api/quota/value/history", &HashMap::new())
        .unwrap_err();
    assert!(failed.to_string().starts_with("503:"));
    assert!(!failed.to_string().contains("quota_value_observations"));
}

#[test]
fn simultaneous_refreshes_share_a_read_and_dollar_only_queries_skip_the_credit_lock() {
    let (_tmp, mut c, mut service) = fixture();
    let queued = Instant::now();
    service.record(
        &mut c,
        Some("a".into()),
        reading(30., BASE + 5. * H),
        BASE + H,
    );
    let credits = service.credits.clone();
    let guard = credits.lock().unwrap();
    let locked = Mutex::new(service);
    let merged = handle_locked(
        &locked,
        &mut c,
        "POST",
        "/api/quota/refresh",
        &HashMap::new(),
        queued,
    )
    .unwrap();
    assert_eq!(merged["status"], "ready");
    let q = HashMap::from([("include_credits".into(), "false".into())]);
    let result = handle_locked(
        &locked,
        &mut c,
        "GET",
        "/api/quota/value",
        &q,
        Instant::now(),
    )
    .unwrap();
    assert!(result.get("credit_fits").is_none());
    drop(guard);
    let enriched = handle_locked(
        &locked,
        &mut c,
        "GET",
        "/api/quota/value",
        &HashMap::new(),
        Instant::now(),
    )
    .unwrap();
    assert!(enriched["credit_fits"].is_array());
}

#[test]
fn legacy_current_only_without_credit_basis_matches_new_index_after_retroactive_edits() {
    let (_tmp, mut c, mut service) = fixture();
    let account = "legacy-account";
    c.execute(
        "INSERT INTO quota_value_cycles
        (account_key,plan_type,limit_id,slot,window_minutes,cycle_start_at,resets_at)
        VALUES (?1,'pro','codex','primary',300,?2,?3)",
        params![account, BASE, BASE + 5. * H],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    for (hour, percent) in [(1., 20.), (2., 24.), (4., 48.)] {
        let t = BASE + hour * H;
        let saved = json!({"status":"ready","limit_id":"codex","slot":"primary","plan_type":"pro",
            "window_minutes":300,"used_percent":percent,"cycle_start_at":iso(BASE),
            "resets_at":iso(BASE+5.*H),"fetched_at":iso(t),"price_mode":"current",
            "total":{"api_usd_known":1.234}});
        c.execute("INSERT INTO quota_value_observations
            (account_key,cycle_id,fetched_at,price_mode,payload_json) VALUES (?1,?2,?3,'current',?4)",
            params![account,id,t,saved.to_string()]).unwrap();
    }
    insert(&c, "baseline", BASE + 600., "gpt-6.2-sol");
    insert(&c, "one", BASE + H + 600., "gpt-6.2-sol");
    insert(&c, "two", BASE + 2. * H + 600., "gpt-6.2-astra");
    let snapshot = request(&mut service, &mut c, "/api/quota", "");
    assert_eq!(snapshot["history_mode"], "offline");
    let url = "/api/quota/value/history";
    let query = "price_mode=current";
    let mut check = |conn: &mut Connection| {
        let incremental = request(&mut service, conn, url, query);
        let mut fresh = QuotaService::new(&service.home, "Asia/Taipei");
        fresh.set_offline(true);
        request(&mut fresh, conn, "/api/quota", "");
        assert_eq!(incremental, request(&mut fresh, conn, url, query));
        let latest = request(&mut service, conn, "/api/quota/value", query);
        assert_eq!(latest["windows"][0]["total"]["api_usd_known"], 1.234);
        assert_eq!(
            latest["windows"][0]["credit_estimate"],
            incremental["cycles"][0]["credit_estimate"]
        );
        n(&incremental["cycles"][0]["credit_estimate"]["public_credits"])
    };
    assert_eq!(check(&mut c), 250.);
    insert(&c, "backdated", BASE + H + 100., "gpt-6.2-sol");
    assert_eq!(check(&mut c), 300.);
    c.execute(
        "UPDATE usage_events SET input_tokens=2000000 WHERE event_id='two'",
        [],
    )
    .unwrap();
    assert_eq!(check(&mut c), 500.);
    c.execute(
        "INSERT INTO usage_event_exclusions VALUES ('two','duplicate',1,'')",
        [],
    )
    .unwrap();
    assert_eq!(check(&mut c), 100.);
    c.execute("UPDATE usage_event_exclusions SET active=0", [])
        .unwrap();
    assert_eq!(check(&mut c), 500.);
    db::set_metadata(
        &c,
        "codex_credit_rates_v1",
        r#"{"models":{"gpt-6.2-sol":[100,5,500]}}"#,
    )
    .unwrap();
    assert_eq!(check(&mut c), 600.);
    let err = service
        .handle(
            &mut c,
            "GET",
            "/api/quota/value/history/12345",
            &HashMap::new(),
        )
        .unwrap_err();
    assert_eq!(err.to_string(), "404:当前账号没有此周期的历史记录。");
}

#[test]
fn aware_usage_bound_accepts_legacy_numeric_and_iso_forms() {
    assert_eq!(through_stamp("1796083200.123"), Some(1796083200.123));
    assert_eq!(through_stamp("1796083200123"), Some(1796083200.123));
    assert_eq!(
        through_stamp("2026-12-01T00:00+00:00"),
        through_stamp("2026-12-01T00:00:00Z")
    );
    assert!(through_stamp("2026-12-01").is_none());
    assert!(through_stamp("-1").is_none());
}
