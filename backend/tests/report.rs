//! End-to-end checks against the shared SQLite schema. No real logs or
//! external services are used.
use anyhow::Result;
use chrono::DateTime;
use codex_report::{db, report};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

fn setup() -> Result<(tempfile::TempDir, Connection)> {
    let tmp = tempfile::tempdir()?;
    let mut c = db::open(&tmp.path().join("usage.sqlite3"))?;
    report::init(&mut c)?;
    Ok((tmp, c))
}
fn add(
    c: &Connection,
    id: &str,
    session: &str,
    stamp: &str,
    model: &str,
    tier: &str,
) -> Result<()> {
    c.execute("INSERT INTO usage_events(event_id,source_file,session_id,source_kind,timestamp_utc,local_date,
        model,service_tier,input_tokens,cached_input_tokens,cache_write_input_tokens,output_tokens,
        reasoning_output_tokens,total_tokens,estimated_work_seconds,project_key,project_path)
        VALUES (?1,'sample.jsonl',?2,'token_usage_record',?3,substr(?3,1,10),?4,?5,
        100,20,0,10,1,110,2.5,'project','C:/work/sample')",params![id,session,stamp,model,tier])?;
    Ok(())
}
fn get(c: &mut Connection, path: &str, params: &[(&str, &str)]) -> Result<Value> {
    let q = params
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    report::handle(c, "UTC", "GET", path, &q, &Value::Null)
}
fn put(c: &mut Connection, model: &str, input: &str) -> Result<Value> {
    report::handle(
        c,
        "UTC",
        "PUT",
        &format!("/api/pricing/models/{model}/override"),
        &HashMap::new(),
        &json!({"input":input,"output":20,"cached_input":1,"cache_write":null}),
    )
}
fn scalar(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn history_is_pinned_and_manual_prices_are_normalized() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    add(
        &c,
        "a",
        "s",
        "2025-10-01T09:10:00+00:00",
        "gpt-5.4",
        "standard",
    )?;
    let first = get(&mut c, "/api/summary", &[])?;
    assert_eq!(first["total"]["api_usd_known"], 0.000355);
    assert_eq!(first["total"]["inferred_price_calls"], 1);
    assert_eq!(first["total"]["credits_known"], 0.008875);
    assert_eq!(first["total"]["output_tokens_per_second"], 4.);
    assert_eq!(first["total"]["unknown_price_calls"], 0);
    assert_eq!(first["hourly"][0]["label"], "10-01 09:00");
    assert_eq!(first["total"], get(&mut c, "/api/summary", &[])?["total"]);
    assert_eq!(scalar(&c, "SELECT COUNT(*) FROM price_revisions"), 1);
    assert_eq!(put(&mut c, "GPT-5.4", "3.25000")?["updated"], true);
    assert_eq!(get(&mut c, "/api/summary", &[])?["total"], first["total"]);
    let current = get(&mut c, "/api/summary", &[("price_mode", "current")])?;
    assert_eq!(current["total"]["api_usd_known"], 0.00048);
    let menu = get(&mut c, "/api/pricing", &[])?;
    let row = menu["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["model"] == "gpt-5.4")
        .unwrap();
    assert_eq!(row["override"]["input"], "3.25");
    assert!(row["effective"]["api_fast_multiplier"].is_null());
    assert_eq!(scalar(&c, "SELECT COUNT(*) FROM event_price_snapshots"), 1);
    assert_eq!(scalar(&c, "SELECT COUNT(*) FROM price_revisions"), 2);
    assert!(put(&mut c, "bad/name", "1")
        .unwrap_err()
        .to_string()
        .starts_with("400:"));
    assert!(put(&mut c, "gpt-5.4", "-1").is_err());
    let deleted = report::handle(
        &mut c,
        "UTC",
        "DELETE",
        "/api/pricing/models/gpt-5.4/override",
        &HashMap::new(),
        &Value::Null,
    )?;
    assert_eq!(deleted["deleted"], true);
    assert_eq!(
        get(&mut c, "/api/summary", &[("price_mode", "current")])?["total"],
        first["total"]
    );
    Ok(())
}

#[test]
fn auto_review_has_zero_usd_in_previous_snapshots_and_current_prices() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    // Simulate an existing database whose pinned catalog predates the rule.
    c.execute(
        r#"UPDATE price_revisions SET payload_json=json_remove(payload_json, '$.models."codex-auto-review"')"#,
        [],
    )?;
    let stamp = "2025-10-01T01:00:00+00:00";
    add(&c, "a", "s", stamp, "codex-auto-review", "standard")?;
    add(
        &c,
        "b",
        "s",
        stamp,
        "openai/codex-auto-review-2026-11-07",
        "priority",
    )?;
    c.execute(
        "UPDATE usage_events SET input_tokens=300000,cache_write_input_tokens=200,total_tokens=300010 WHERE event_id='b'",
        [],
    )?;
    report::capture_snapshots(&c, true)?;
    report::init(&mut c)?;
    report::warm(&mut c, "UTC")?;
    assert_eq!(scalar(&c, "SELECT COUNT(*) FROM price_revisions"), 2);
    assert_eq!(
        scalar(
            &c,
            "SELECT COUNT(*) FROM event_price_snapshots WHERE revision_id=1"
        ),
        2
    );
    assert_eq!(
        scalar(
            &c,
            r#"SELECT json_type(payload_json, '$.models."codex-auto-review"') IS NULL FROM price_revisions WHERE id=1"#
        ),
        1
    );
    for mode in ["snapshot", "current"] {
        let summary = get(&mut c, "/api/summary", &[("price_mode", mode)])?;
        let total = &summary["total"];
        assert_eq!(total["api_usd_known"], 0.);
        assert_eq!(total["total_tokens"], 300120);
        assert_eq!(total["priced_calls"], 2);
        assert_eq!(total["unknown_price_calls"], 0);
        assert_eq!(total["unknown_fast_price_calls"], 0);
        assert_eq!(total["unknown_credit_calls"], 2);
        assert_eq!(total["unpriced_tokens"], 0);
        assert_eq!(summary["unknown_models"], json!([]));
        let detail = get(
            &mut c,
            "/api/sessions/detail",
            &[("session", "s"), ("price_mode", mode)],
        )?;
        assert_eq!(detail["total"], *total);
        for row in detail["requests"].as_array().unwrap() {
            assert_eq!(row["api_cost_unknown"], false);
            assert_eq!(row["api_usd_known"], 0.);
            assert_eq!(row["price_snapshot"]["revision_id"], 1);
        }
    }
    Ok(())
}

#[test]
fn auto_review_does_not_hide_other_missing_prices_or_replace_manual_rates() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    let stamp = "2025-10-01T01:00:00+00:00";
    add(&c, "paid", "s", stamp, "gpt-5.4", "standard")?;
    add(&c, "free", "s", stamp, "codex-auto-review", "standard")?;
    add(
        &c,
        "other",
        "s",
        stamp,
        "codex-auto-review-other",
        "standard",
    )?;
    let summary = get(&mut c, "/api/summary", &[])?;
    assert_eq!(
        summary["unknown_models"],
        json!(["codex-auto-review-other"])
    );
    assert_eq!(summary["total"]["priced_calls"], 2);
    assert_eq!(summary["total"]["api_usd_known"], 0.000355);
    put(&mut c, "codex-auto-review", "4")?;
    let current = get(&mut c, "/api/summary", &[("price_mode", "current")])?;
    assert_eq!(current["total"]["api_usd_known"], 0.000895);
    assert_eq!(get(&mut c, "/api/summary", &[])?["total"], summary["total"]);
    Ok(())
}

#[test]
fn first_known_model_revision_is_backfilled_without_replacing_pinned_data() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    add(
        &c,
        "x",
        "s",
        "2025-10-01T01:00:00+00:00",
        "gpt-future",
        "standard",
    )?;
    let args = [("session", "s")];
    let first = get(&mut c, "/api/sessions/detail", &args)?;
    assert_eq!(first["total"]["unknown_price_calls"], 1);
    put(&mut c, "gpt-future", "4")?;
    put(&mut c, "gpt-future", "8")?;
    let later = get(&mut c, "/api/sessions/detail", &args)?;
    let snapshot = &later["requests"][0]["price_snapshot"];
    assert_eq!(
        snapshot["revision_id"],
        first["requests"][0]["price_snapshot"]["revision_id"]
    );
    assert_eq!(snapshot["backfilled_revision_id"], 2);
    assert_eq!(snapshot["source"], "override");
    assert_eq!(later["total"]["api_usd_known"], 0.00054);
    assert_eq!(
        get(&mut c, "/api/summary", &[("price_mode", "current")])?["total"]["api_usd_known"],
        0.00086
    );
    Ok(())
}

#[test]
fn fast_fallback_is_not_counted_as_confirmed_in_quota_or_display() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    add(
        &c,
        "fast",
        "s",
        "2025-10-01T01:00:00+00:00",
        "gpt-5.4",
        "priority",
    )?;
    let first = get(&mut c, "/api/summary", &[])?;
    assert_eq!(first["total"]["api_usd_known"], 0.000355);
    assert_eq!(first["total"]["fast_standard_fallback_calls"], 1);
    assert_eq!(first["total"]["unknown_fast_price_calls"], 1);
    assert_eq!(first["total"]["price_coverage_percent"], 0.);
    let start = DateTime::parse_from_rfc3339("2025-10-01T00:00:00+00:00")?.to_utc();
    let end = DateTime::parse_from_rfc3339("2025-10-01T02:00:00+00:00")?.to_utc();
    let (quota, basis) = report::quota_totals(&c, start, end, "snapshot")?;
    assert_eq!(quota["api_usd_known"], 0.);
    assert_eq!(basis["unpriced_calls"], 1);
    let speed = json!({"models":{"gpt-5.4":{"fast":{"included_usage":2.5,"credits":2}}}});
    db::set_metadata(&c, "codex_speed_multipliers_v1", &speed.to_string())?;
    let (quota, basis) = report::quota_totals(&c, start, end, "snapshot")?;
    assert_eq!(quota["api_usd_known"], 0.0008875);
    assert_eq!(basis["models"]["gpt-5.4"], 0.01775);
    let later = get(&mut c, "/api/summary", &[])?;
    assert_eq!(later["total"], quota);
    assert_eq!(later["total"]["fast_surcharge_usd"], 0.0005325);
    assert_eq!(later["total"]["unknown_price_calls"], 0);
    Ok(())
}

#[test]
fn model_tiers_keep_separate_charges_tokens_and_timing_in_the_same_hour() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    let speed = json!({"models":{"gpt-5.4":{"fast":{"included_usage":2.5,"credits":2}}}});
    db::set_metadata(&c, "codex_speed_multipliers_v1", &speed.to_string())?;
    for (id, minute, tier) in [
        ("s", "11", "standard"),
        ("f", "12", "priority"),
        ("u", "13", "unknown"),
        ("a", "14", "fast"),
    ] {
        add(
            &c,
            id,
            "s",
            &format!("2025-10-01T12:{minute}:00+00:00"),
            "gpt-5.4",
            tier,
        )?;
    }
    c.execute("UPDATE usage_events SET estimated_work_seconds=1,output_tokens=20,total_tokens=120 WHERE event_id='f'", [])?;
    for mode in ["snapshot", "current"] {
        let report = get(&mut c, "/api/summary", &[("price_mode", mode)])?;
        assert_eq!(report["models"].as_array().unwrap().len(), 1);
        assert_eq!(report["daily"][0]["models"].as_array().unwrap().len(), 1);
        assert_eq!(report["total"]["calls"], 4);
        assert_eq!(report["total"]["total_tokens"], 450);
        let rows = report["models_by_tier"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let fast = &rows[0];
        let regular = &rows[1];
        assert_eq!(fast["key"], regular["key"]);
        assert_eq!(fast["fast_calls"], 2);
        assert_eq!(fast["calls"], 2);
        assert_eq!(fast["total_tokens"], 230);
        assert_eq!(fast["estimated_work_seconds"], 3.5);
        assert_eq!(fast["output_tokens_per_second"], 30. / 3.5);
        assert_eq!(
            fast["fast_surcharge_usd"],
            report["total"]["fast_surcharge_usd"]
        );
        assert!(fast["fast_surcharge_usd"].as_f64().unwrap() > 0.);
        assert_eq!(regular["fast_calls"], 0);
        assert_eq!(regular["calls"], 2);
        assert_eq!(regular["unknown_tier_calls"], 1);
        assert_eq!(regular["tier_coverage_percent"], 50.);
        assert_eq!(regular["fast_surcharge_usd"], 0.);
        assert_eq!(regular["total_tokens"], 220);
        assert_eq!(regular["output_tokens_per_second"], 4.);
        for key in ["api_usd_known", "credits_known"] {
            let sum: f64 = rows.iter().map(|r| r[key].as_f64().unwrap()).sum();
            assert!((report["total"][key].as_f64().unwrap() - sum).abs() < 1e-12);
        }
        // A partial hour reads the same calls directly, bypassing the cache.
        let raw = get(
            &mut c,
            "/api/summary",
            &[
                ("price_mode", mode),
                ("start", "2025-10-01"),
                ("end", "2025-10-01"),
                ("start_time", "12:10"),
                ("end_time", "12:15"),
            ],
        )?;
        assert_eq!(raw["models_by_tier"], report["models_by_tier"]);
    }
    c.execute("UPDATE usage_events SET service_tier='standard'", [])?;
    let changed = get(&mut c, "/api/summary", &[])?;
    assert_eq!(changed["models_by_tier"].as_array().unwrap().len(), 1);
    assert_eq!(changed["models_by_tier"][0]["fast_calls"], 0);
    Ok(())
}

#[test]
fn ancestry_and_project_filters_include_missing_parents_and_cycles() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    c.execute_batch("INSERT INTO session_metadata VALUES ('leaf','root',0,1),('cycle-a','cycle-b',1,0),('cycle-b','cycle-a',1,0);
        INSERT INTO session_titles VALUES('root','测试标题');")?;
    add(
        &c,
        "a",
        "leaf",
        "2025-10-01T10:00:00+00:00",
        "gpt-5.4",
        "standard",
    )?;
    add(
        &c,
        "b",
        "leaf",
        "2025-10-01T10:00:00+00:00",
        "another-provider",
        "standard",
    )?;
    add(
        &c,
        "c",
        "cycle-a",
        "2025-10-01T11:00:00+00:00",
        "gpt-5.4",
        "unknown",
    )?;
    let rows = get(&mut c, "/api/sessions", &[])?;
    let groups = rows["sessions"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    let tree = groups.iter().find(|r| r["key"] == "root").unwrap();
    assert_eq!(tree["title"], "测试标题");
    assert_eq!(tree["members"][0]["calls"], 0);
    assert_eq!(tree["members"][1]["is_sidechat"], true);
    assert_eq!(tree["session_ids"], json!(["root", "leaf"]));
    assert_eq!(
        groups.iter().find(|r| r["key"] == "cycle-a").unwrap()["lineage_cycle"],
        true
    );
    let single = get(&mut c, "/api/sessions/detail", &[("session", "root")])?;
    assert_eq!(single["request_count"], 0);
    let all = get(
        &mut c,
        "/api/sessions/detail",
        &[
            ("session", "root"),
            ("scope", "tree"),
            ("sort_by", "api_usd_known"),
            ("limit", "1"),
        ],
    )?;
    assert_eq!(all["request_count"], 2);
    assert_eq!(all["requests"][0]["key"], "a");
    let project = get(&mut c, "/api/projects/daily", &[("project", "project")])?;
    assert_eq!(project["project"]["display_name"], "sample");
    assert_eq!(project["total"]["calls"], 3);
    assert_eq!(project["total"], get(&mut c, "/api/summary", &[])?["total"]);
    assert!(
        get(&mut c, "/api/sessions/detail", &[("session", "missing")])
            .unwrap_err()
            .to_string()
            .starts_with("404:")
    );
    assert!(
        get(&mut c, "/api/projects/daily", &[("project", "missing")])
            .unwrap_err()
            .to_string()
            .starts_with("404:")
    );
    Ok(())
}

#[test]
fn reporting_days_split_cached_hours_without_changing_event_times() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    let stamps = [
        "2025-10-01T04:29:59+00:00",
        "2025-10-01T04:30:00+00:00",
        "2025-10-02T00:10:00+00:00",
        "2025-10-02T04:29:59+00:00",
        "2025-10-02T04:30:00+00:00",
        "2025-10-03T04:29:59+00:00",
        "2025-10-03T04:30:00+00:00",
    ];
    for stamp in stamps {
        add(&c, stamp, "s", stamp, "gpt-5.4", "standard")?;
    }
    // Populate the normal cache before changing the cutoff.
    let original = get(&mut c, "/api/summary", &[])?;
    let params = [
        ("day_start", "04:30"),
        ("whole_days", "true"),
        ("start", "2025-10-01"),
        ("end", "2025-10-02"),
    ];
    let summary = get(&mut c, "/api/summary", &params)?;
    assert_eq!(summary["total"]["calls"], 5);
    assert_eq!(summary["total"]["estimated_work_seconds"], 12.5);
    assert_eq!(summary["daily"].as_array().unwrap().len(), 2);
    assert_eq!(summary["daily"][0]["key"], "2025-10-01");
    assert_eq!(summary["daily"][0]["calls"], 3);
    assert_eq!(summary["daily"][1]["key"], "2025-10-02");
    assert_eq!(summary["daily"][1]["calls"], 2);
    assert_eq!(summary["hourly"][2]["key"], "2025-10-02T04:00:00+00:00");
    assert_eq!(summary["hourly"][2]["calls"], 2);
    for (route, extra) in [
        ("/api/projects/daily", ("project", "project")),
        ("/api/sessions/detail", ("session", "s")),
    ] {
        let mut query = params.to_vec();
        query.push(extra);
        let raw = get(&mut c, route, &query)?;
        for k in ["total", "daily", "hourly"] {
            assert_eq!(raw[k], summary[k], "{route} {k}");
        }
    }
    let minute = get(
        &mut c,
        "/api/summary",
        &[
            ("day_start", "04:30"),
            ("start", "2025-10-02"),
            ("start_time", "04:29"),
            ("end", "2025-10-02"),
            ("end_time", "04:29"),
        ],
    )?;
    assert_eq!(minute["total"]["calls"], 1);
    assert_eq!(minute["daily"][0]["key"], "2025-10-01");
    let unchanged = get(&mut c, "/api/summary", &[])?;
    assert_eq!(unchanged["daily"], original["daily"]);
    assert_eq!(unchanged["total"]["calls"], 7);
    assert!(get(&mut c, "/api/summary", &[("day_start", "24:00")]).is_err());
    Ok(())
}

#[test]
fn cached_hours_only_serve_full_intervals_and_recompute_on_exclusion() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    for i in 0..24 {
        add(
            &c,
            &i.to_string(),
            "s",
            &format!("2025-10-01T{i:02}:30:30.123456+00:00"),
            "gpt-5.4",
            "standard",
        )?;
    }
    report::warm(&mut c, "UTC")?;
    assert_eq!(scalar(&c, "SELECT COUNT(*) FROM summary_hours"), 48);
    let slice = get(
        &mut c,
        "/api/summary",
        &[
            ("start", "2025-10-01"),
            ("end", "2025-10-01"),
            ("start_time", "05:31"),
            ("end_time", "12:30"),
        ],
    )?;
    assert_eq!(slice["total"]["calls"], 7);
    let first = get(&mut c, "/api/summary", &[])?;
    assert_eq!(first["total"]["calls"], 24);
    c.execute(
        "INSERT INTO usage_event_exclusions VALUES ('6','test',1,'2025-10-01')",
        [],
    )?;
    let next = get(&mut c, "/api/summary", &[])?;
    assert_eq!(next["total"]["calls"], 23);
    assert_eq!(next["total"]["estimated_work_seconds"], 57.5);
    assert_eq!(
        next["total"],
        get(&mut c, "/api/projects/daily", &[("project", "project")])?["total"]
    );
    Ok(())
}

#[test]
fn out_of_order_and_duplicate_revision_dates_choose_maximum_qualifying_id() -> Result<()> {
    let (_tmp, c) = setup()?;
    c.execute_batch("UPDATE price_revisions SET observed_at='2025-09-30T00:00:00+00:00';
        INSERT INTO price_revisions(observed_at,payload_json) SELECT '2025-10-03T00:00:00+00:00',payload_json FROM price_revisions WHERE id=1;
        INSERT INTO price_revisions(observed_at,payload_json) SELECT '2025-10-01T00:00:00+00:00',payload_json FROM price_revisions WHERE id=1;
        INSERT INTO price_revisions(observed_at,payload_json) SELECT '2025-10-01T00:00:00+00:00',payload_json FROM price_revisions WHERE id=1;")?;
    add(
        &c,
        "a",
        "s",
        "2025-09-01T00:00:00+00:00",
        "gpt-5.4",
        "standard",
    )?;
    add(
        &c,
        "b",
        "s",
        "2025-10-04T00:00:00+00:00",
        "gpt-5.4",
        "standard",
    )?;
    report::capture_snapshots(&c, true)?;
    assert_eq!(
        scalar(
            &c,
            "SELECT revision_id FROM event_price_snapshots WHERE event_id='a'"
        ),
        1
    );
    assert_eq!(
        scalar(
            &c,
            "SELECT inferred FROM event_price_snapshots WHERE event_id='a'"
        ),
        1
    );
    assert_eq!(
        scalar(
            &c,
            "SELECT revision_id FROM event_price_snapshots WHERE event_id='b'"
        ),
        4
    );
    assert_eq!(scalar(&c, "SELECT COUNT(*) FROM price_snapshot_pending"), 0);
    Ok(())
}

#[test]
fn legacy_hours_are_rebuilt_once_then_reused_after_restart() -> Result<()> {
    let (tmp, mut c) = setup()?;
    add(
        &c,
        "py",
        "s",
        "2025-10-01T12:30:00+00:00",
        "gpt-5.4",
        "standard",
    )?;
    report::capture_snapshots(&c, true)?;
    // Generated with summary_hours._aggregate and _pricing_key for this
    // synthetic event, revision 1 and no cached credit or speed table.
    let key = "c23c842c1e9dcd5c396a1b4e2b88f70ac532afc805d56bc7e8d3f29a9e8fecdf";
    let payload = r#"[[["2025-10-01","2025-10-01T12:00:00+00:00","gpt-5.4",{
        "calls":1,"timed_calls":1,"timed_output_tokens":10,"input_tokens":100,
        "uncached_input_tokens":80,"cached_input_tokens":20,"cache_write_input_tokens":0,
        "output_tokens":10,"reasoning_output_tokens":1,"total_tokens":110,"long_context_calls":0,
        "standard_calls":1,"fast_calls":0,"unknown_tier_calls":0,"fast_tokens":0,
        "priced_calls":1,"unpriced_tokens":0,"api_usd_known":"0.000355",
        "standard_api_usd_known":"0.000355","fast_surcharge_usd":"0.000000",
        "unknown_fast_price_calls":0,"fast_standard_fallback_calls":0,
        "fast_standard_fallback_usd":"0","credits_known":"0.008875",
        "standard_credits_known":"0.008875","credit_priced_calls":1,
        "inferred_price_calls":1}]],[[0,2.5]]]"#;
    c.execute(
        "INSERT INTO summary_hours(price_mode,hour,usage_version,pricing_key,payload)
        SELECT 'snapshot',hour,version,?1,?2 FROM quota_usage_hours WHERE hour='2025-10-01T12'",
        params![key, payload],
    )?;
    let rebuilt = get(&mut c, "/api/summary", &[])?;
    assert_eq!(rebuilt["models_by_tier"][0]["calls"], 1);
    let new_key: String = c.query_row("SELECT pricing_key FROM summary_hours", [], |r| r.get(0))?;
    assert_ne!(new_key, key);
    c.execute_batch(
        "CREATE TRIGGER no_rebuild BEFORE INSERT ON summary_hours
        BEGIN SELECT RAISE(ABORT,'unexpected summary rebuild'); END;",
    )?;
    // Vary whitespace and key order as older Python json.dumps did.
    let raw: String = c.query_row("SELECT payload_json FROM price_revisions", [], |r| r.get(0))?;
    let mut value: Value = serde_json::from_str(&raw)?;
    value.sort_all_objects();
    c.execute(
        "UPDATE price_revisions SET payload_json=?",
        [serde_json::to_string_pretty(&value)?],
    )?;
    drop(c);
    let mut c = db::open(&tmp.path().join("usage.sqlite3"))?;
    report::init(&mut c)?;
    assert_eq!(scalar(&c, "SELECT COUNT(*) FROM price_revisions"), 1);
    let cached = get(&mut c, "/api/summary", &[])?;
    assert_eq!(cached["models_by_tier"], rebuilt["models_by_tier"]);
    let raw = get(&mut c, "/api/projects/daily", &[("project", "project")])?;
    for k in ["daily", "hourly", "models", "unknown_models", "total"] {
        assert_eq!(cached[k], raw[k], "{k}");
    }
    Ok(())
}

#[test]
fn cache_fallbacks_use_the_bundled_provider_and_honor_manual_overrides() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    let cache = json!({"fetched_at":"2025-10-01T12:00:00+00:00","catalog":{"openai":{"models":{
        "gpt-5.4":{"cost":{"input":3,"output":30}},
        "gpt-future":{"cost":{"input":"2","output":15,"cache_read":0.1,"tiers":[{
            "tier":{"type":"context","size":50},"input":6,"output":50
        }]}}
    }},"other":{"models":{"alien":{"cost":{"input":1,"output":2}}}}}});
    db::set_metadata(&c, "models_dev_catalog_v1", &cache.to_string())?;
    add(
        &c,
        "a",
        "s",
        "2025-10-01T13:00:00+00:00",
        "gpt-future",
        "standard",
    )?;
    add(
        &c,
        "b",
        "t",
        "2025-10-01T13:30:00+00:00",
        "alien",
        "standard",
    )?;
    let catalog = get(&mut c, "/api/pricing", &[])?;
    let models = catalog["models"].as_array().unwrap();
    let row = |id: &str| models.iter().find(|r| r["model"] == id).unwrap();
    assert_eq!(row("gpt-5.4")["official"]["cached_input"], 0.25);
    assert_eq!(row("gpt-5.4")["official"]["cache_write"], 3.125);
    assert_eq!(row("gpt-future")["source"], "models_dev");
    assert!(row("alien")["official"].is_null());
    let detail = get(
        &mut c,
        "/api/sessions/detail",
        &[("session", "s"), ("price_mode", "current")],
    )?;
    assert_eq!(detail["total"]["long_context_calls"], 1);
    assert_eq!(detail["total"]["api_usd_known"], 0.000982);
    put(&mut c, "gpt-future", "4")?;
    let overridden = get(
        &mut c,
        "/api/sessions/detail",
        &[("session", "s"), ("price_mode", "current")],
    )?;
    assert_eq!(overridden["total"]["api_usd_known"], 0.00098);
    Ok(())
}

#[test]
fn quota_basis_retains_old_credit_windows_and_future_models() -> Result<()> {
    let (_tmp, c) = setup()?;
    let table = json!({"models":{"gpt-future":[200,10,1000]}});
    db::set_metadata(&c, "codex_credit_rates_v1", &table.to_string())?;
    let rates = report::CreditRates::load(&c)?;
    let charge = |name: &str, date: &str| rates.charge(name, "standard", 1_000_000, 0, 0, date);
    assert_eq!(charge("openai/gpt-5.6", "2026-11-21").1, 100.);
    assert_eq!(charge("gpt-5.6-sol", "2026-11-22").0, None);
    assert_eq!(charge("gpt-5.6-sol", "2026-12-09").1, 125.);
    assert_eq!(charge("gpt-future-2026-01-01", "2026-12-09").1, 200.);
    assert_eq!(
        charge("gpt-6.2-sol-work", "2026-12-09").0.as_deref(),
        Some("gpt-6.2-sol")
    );
    assert_eq!(
        rates
            .charge("gpt-future", "priority", 100, 0, 1, "2026-12-09")
            .0,
        None
    );
    Ok(())
}

#[test]
fn fall_back_keeps_two_offset_aware_hours_and_exact_half_open_bounds() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    let zone = "America/Los_Angeles";
    for (id, stamp) in [
        ("first", "2025-11-02T08:15:30+00:00"),
        ("second", "2025-11-02T09:15:29.999999+00:00"),
        ("cutoff", "2025-11-02T09:15:30+00:00"),
    ] {
        add(&c, id, "s", stamp, "gpt-5.4", "standard")?;
    }
    let query = HashMap::from([
        ("start".into(), "2025-11-02".into()),
        ("end".into(), "2025-11-02".into()),
        ("start_time".into(), "01:15".into()),
        ("end_time".into(), "01:15".into()),
        ("start_at".into(), "2025-11-02T01:15:30-07:00".into()),
        ("end_at".into(), "2025-11-02T01:15:30-08:00".into()),
    ]);
    let report = report::handle(&mut c, zone, "GET", "/api/summary", &query, &Value::Null)?;
    assert_eq!(report["total"]["calls"], 2);
    assert_eq!(report["range"]["end_exclusive"], true);
    assert_eq!(report["hourly"][0]["key"], "2025-11-02T01:00:00-07:00");
    assert_eq!(report["hourly"][1]["key"], "2025-11-02T01:00:00-08:00");
    Ok(())
}

#[test]
fn session_sort_ties_favor_later_rows_and_unknown_cost_is_always_last() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    for (id, price) in [
        ("one", "gpt-5.4"),
        ("two", "gpt-5.4"),
        ("unknown", "custom"),
    ] {
        add(&c, id, "s", "2025-10-01T10:00:00+00:00", price, "standard")?;
    }
    for direction in ["ascending", "descending"] {
        let results = get(
            &mut c,
            "/api/sessions/detail",
            &[
                ("session", "s"),
                ("sort_by", "api_usd_known"),
                ("sort_direction", direction),
            ],
        )?;
        let keys = results["requests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["key"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(keys, ["two", "one", "unknown"]);
    }
    let paged = get(
        &mut c,
        "/api/sessions/detail",
        &[("session", "s"), ("offset", "1"), ("limit", "1")],
    )?;
    assert_eq!(paged["requests"][0]["key"], "two");
    assert_eq!(paged["request_count"], 3);
    for (key, value) in [
        ("limit", "0"),
        ("limit", "201"),
        ("offset", "-1"),
        ("sort_by", "model"),
        ("scope", "other"),
    ] {
        let error = get(
            &mut c,
            "/api/sessions/detail",
            &[("session", "s"), (key, value)],
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "400:请求参数无效");
    }
    Ok(())
}

#[test]
fn automatic_refresh_observes_shared_cooldown_and_fresh_tables() -> Result<()> {
    let (_tmp, mut c) = setup()?;
    let stamp = chrono::Utc::now().to_rfc3339();
    db::set_metadata(&c, "models_dev_last_attempt", &stamp)?;
    assert_eq!(report::refresh(&mut c, "UTC", false)?, Value::Null);
    c.execute(
        "DELETE FROM metadata WHERE key='models_dev_last_attempt'",
        [],
    )?;
    for key in [
        "models_dev_catalog_v1",
        "codex_speed_multipliers_v1",
        "codex_credit_rates_v1",
    ] {
        db::set_metadata(
            &c,
            key,
            &json!({"fetched_at":stamp,"models":{},"catalog":{"openai":{"models":{}}}}).to_string(),
        )?;
    }
    assert!(report::refresh(&mut c, "UTC", false)?.is_null());
    assert!(db::metadata(&c, "models_dev_last_attempt")?.is_none());
    Ok(())
}
