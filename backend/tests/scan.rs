//! Exercise the Rust scanner against disposable databases and generated logs only.
use anyhow::Result;
use codex_report::{
    db,
    scan::{prepare_scanner_version, scan},
};
use rusqlite::{types::FromSql, Connection};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::{tempdir, TempDir};

fn fixture() -> Result<(TempDir, Connection, PathBuf)> {
    let home = tempdir()?;
    fs::create_dir(home.path().join("sessions"))?;
    let file = home.path().join("sessions/rollout-child.jsonl");
    let c = db::open(&home.path().join("usage.sqlite3"))?;
    c.execute("INSERT INTO price_revisions(observed_at,payload_json) VALUES ('2026-01-01T00:00:00+00:00','{}')",[])?;
    Ok((home, c, file))
}

fn get<T: FromSql>(c: &Connection, sql: &str) -> T {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}
fn lines(p: &Path, rows: &[Value]) -> Result<()> {
    let mut f = OpenOptions::new().create(true).append(true).open(p)?;
    for row in rows {
        writeln!(f, "{}", row)?;
    }
    Ok(())
}
fn meta(id: &str) -> Value {
    json!({"type":"session_meta","payload":{"id":id}})
}
fn usage(id: &str, ordinal: i64) -> Value {
    json!({"timestamp":"2026-11-17T20:00:00.123Z","ordinal":ordinal,"type":"token_usage_record",
        "payload":{"turn_id":"turn","response_id":id,"usage":{
            "input_tokens":100,"output_tokens":10,"cache_read_input_tokens":120,
            "cached_input_tokens":40,"reasoning_output_tokens":12}}})
}
fn fallback(ordinal: i64) -> Value {
    json!({"timestamp":"2026-11-17T20:00:00.123Z","ordinal":ordinal,"type":"event_msg",
        "payload":{"type":"token_count","turn_id":"turn",
            "info":{"last_token_usage":{"input_tokens":73,"output_tokens":2}},
            "rate_limits":{"limit_id":"限额❤","plan_type":"计划","primary":{
                "used_percent":0.00001,"window_minutes":300,"resets_at":1795132800},
                "secondary":{"used_percent":101,"window_minutes":10080,"resets_at":1795132800}}}})
}
fn run(c: &mut Connection, h: &TempDir) -> Result<Value> {
    scan(c, h.path(), "Asia/Taipei", false, None)
}

#[test]
fn python_v9_identities_quota_timing_and_resumption() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    lines(
        &path,
        &[
            json!({"type":"session_meta","payload":{"id":"child","source":{"subagent":{
            "thread_spawn":{"parent_thread_id":"root"}}},"subagent_history_start_ordinal":3}}),
            usage("copied", 1),
            fallback(2),
            json!({"timestamp":"2026-11-17T19:59:50.123Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn"}}),
            json!({"timestamp":"2026-11-17T19:59:51Z","type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"service_tier":"fast"}}}),
            json!({"timestamp":"2026-11-17T19:59:52Z","type":"turn_context","payload":{"model":"gpt-x","turn_id":"turn"}}),
            json!({"timestamp":"2026-11-17T19:59:53Z","type":"response_item","payload":{"type":"function_call","call_id":"call","arguments":"private data"}}),
            usage("response-1", 7),
            fallback(8),
        ],
    )?;
    let first = run(&mut c, &home)?;
    assert_eq!(first["skipped_copied_events"], 1);
    assert_eq!(first["stored_events"], 1);
    assert_eq!(
        first["tier_counts"],
        json!({"priority":1,"standard":0,"unknown":0})
    );
    assert_eq!(
        get::<String>(&c, "SELECT parent_session_id FROM session_metadata"),
        "root"
    );
    assert_eq!(
        get::<String>(&c, "SELECT local_date FROM usage_events"),
        "2026-11-18"
    );
    assert_eq!(
        get::<i64>(&c, "SELECT cached_input_tokens FROM usage_events"),
        100
    );
    assert_eq!(
        get::<i64>(&c, "SELECT reasoning_output_tokens FROM usage_events"),
        10
    );
    assert_eq!(
        get::<f64>(&c, "SELECT estimated_work_seconds FROM usage_events"),
        10.
    );
    // Python hashlib.sha256 with utf-8 event ids and ASCII-escaped quota tuples.
    assert_eq!(
        get::<String>(&c, "SELECT event_id FROM usage_events"),
        "6b06b5010fdd7e3e2425858d6a10f69365c2aca9046c1c37e0d10ac8279daca5"
    );
    assert_eq!(
        get::<String>(&c, "SELECT observation_id FROM session_quota_observations"),
        "e187d736eb7a6f99411a18db05b3282aa47ccad6423f15919e2968af1654c40d"
    );
    assert_eq!(
        get::<i64>(&c, "SELECT ordinal FROM session_quota_observations"),
        8
    );
    assert_eq!(
        get::<i64>(&c, "SELECT count(*) FROM session_quota_observations"),
        1
    );
    let saved = get::<String>(&c, "SELECT parser_state_json FROM file_state");
    assert!(!saved.contains("private data"));
    assert_eq!(serde_json::from_str::<Value>(&saved)?["line_number"], 9);
    assert_eq!(run(&mut c, &home)?["unchanged_files"], 1);
    drop(c);
    let mut c = db::open(&home.path().join("usage.sqlite3"))?;
    let mut next = usage("response-2", 11);
    next["timestamp"] = "2026-11-17T20:00:35Z".into();
    lines(
        &path,
        &[
            json!({"timestamp":"2026-11-17T20:00:30Z","type":"response_item","payload":{
            "type":"function_call_output","call_id":"call","output":"private data"}}),
            next,
        ],
    )?;
    let second = scan(
        &mut c,
        home.path(),
        "Asia/Taipei",
        true,
        Some(&[path.clone(), path]),
    )?;
    assert_eq!(second["discovered_files"], 1);
    assert_eq!(second["incremental_files"], 1);
    assert_eq!(second["stored_events"], 1);
    assert_eq!(second["tier_counts"]["priority"], 2);
    assert_eq!(
        get::<f64>(
            &c,
            "SELECT estimated_work_seconds FROM usage_events WHERE response_id='response-2'"
        ),
        5.
    );
    assert_eq!(
        get::<i64>(&c, "SELECT count(*) FROM event_price_snapshots"),
        2
    );
    Ok(())
}

#[test]
fn fallback_prefix_partial_lines_and_replacement() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    lines(&path, &[meta("child"), fallback(1)])?;
    run(&mut c, &home)?;
    let original = get::<String>(&c, "SELECT event_id FROM usage_events");
    let mut f = OpenOptions::new().append(true).open(&path)?;
    let row = usage("confirmed", 2).to_string();
    write!(f, "{}", &row[..19])?;
    let partial = run(&mut c, &home)?;
    assert_eq!(partial["stored_events"], 0);
    assert_eq!(partial["parse_errors"], 1);
    assert!(!get::<bool>(&c, "SELECT append_safe FROM file_state"));
    writeln!(f, "{}", &row[19..])?;
    drop(f);
    assert_eq!(run(&mut c, &home)?["incremental_files"], 0);
    assert_eq!(
        get::<i64>(&c, "SELECT count(*) FROM reportable_usage_events"),
        1
    );
    assert_eq!(
        get::<String>(
            &c,
            "SELECT event_id FROM usage_event_exclusions WHERE active=1"
        ),
        original
    );
    assert_eq!(
        get::<i64>(&c, "SELECT count(*) FROM event_price_snapshots"),
        2
    );
    // An apparently longer replacement must not jump to the stale offset.
    fs::write(&path, b"")?;
    lines(
        &path,
        &[
            meta("child"),
            usage("new", 1),
            usage("other", 2),
            usage("tail", 3),
            usage("end", 4),
        ],
    )?;
    let result = run(&mut c, &home)?;
    assert_eq!(result["incremental_files"], 0);
    assert_eq!(result["stored_events"], 4);
    assert_eq!(
        get::<i64>(&c, "SELECT count(*) FROM reportable_usage_events"),
        5
    );
    Ok(())
}

#[test]
fn appended_authoritative_usage_revisits_fallback_and_copied_history() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    lines(&path, &[meta("child"), fallback(4)])?;
    run(&mut c, &home)?;
    lines(&path, &[usage("new", 5)])?;
    assert_eq!(run(&mut c, &home)?["incremental_files"], 0);
    assert_eq!(
        get::<String>(&c, "SELECT source_kind FROM reportable_usage_events"),
        "token_usage_record"
    );
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM usage_events"), 2);
    assert_eq!(
        get::<i64>(
            &c,
            "SELECT count(*) FROM usage_event_exclusions WHERE active=1"
        ),
        1
    );
    Ok(())
}

#[test]
fn archived_headerless_tail_keeps_prices_and_survives_upgrade_and_removal() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    lines(
        &path,
        &[
            json!({"type":"session_meta","payload":{"id":"child","parent_thread_id":"main"}}),
            json!({"type":"turn_context","payload":{"model":"model-a"}}),
            usage("first", 1),
            usage("second", 2),
        ],
    )?;
    run(&mut c, &home)?;
    let archived = home.path().join("archived_sessions");
    fs::create_dir(&archived)?;
    let dst = archived.join(path.file_name().unwrap());
    fs::rename(&path, &dst)?;
    let mut corrected = usage("second", 2);
    corrected["payload"]["usage"]["input_tokens"] = 40.into();
    fs::write(&dst, b"")?;
    lines(&dst, &[corrected])?;
    c.execute("INSERT INTO price_revisions(observed_at,payload_json) VALUES ('2026-10-01T00:00:00+00:00','{}')",[])?;
    db::set_metadata(&c, "scanner_parser_version", "7")?;
    assert!(prepare_scanner_version(&mut c)?);
    assert_eq!(run(&mut c, &home)?["scanned_files"], 1);
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM file_state"), 1);
    assert_eq!(
        get::<i64>(
            &c,
            "SELECT count(*) FROM usage_events WHERE session_id='child' AND model='model-a'"
        ),
        2
    );
    assert_eq!(
        get::<i64>(&c, "SELECT sum(total_tokens) FROM reportable_usage_events"),
        160
    );
    assert_eq!(
        get::<i64>(
            &c,
            "SELECT count(*) FROM event_price_snapshots WHERE revision_id=1"
        ),
        2
    );
    assert_eq!(
        get::<String>(&c, "SELECT parent_session_id FROM session_metadata"),
        "main"
    );
    assert!(get::<String>(&c, "SELECT source_file FROM usage_events").contains("archived_sessions"));
    fs::remove_file(&dst)?;
    db::set_metadata(&c, "scanner_parser_version", "6")?;
    assert_eq!(run(&mut c, &home)?["scanned_files"], 0);
    assert_eq!(
        get::<i64>(&c, "SELECT count(*) FROM reportable_usage_events"),
        2
    );
    Ok(())
}

#[test]
fn sidechat_upgrade_reclaims_copied_rows_and_live_copies_keep_checkpoints() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    lines(&path, &[meta("child"), usage("copied", 1), usage("own", 3)])?;
    run(&mut c, &home)?;
    fs::write(&path, b"")?;
    lines(
        &path,
        &[
            json!({"type":"session_meta","payload":{"id":"child","attached_thread":true,
            "history_base":{"thread_id":"root","end_ordinal_exclusive":3}}}),
            usage("copied", 1),
            usage("own", 3),
        ],
    )?;
    let dir = home.path().join("archived_sessions");
    fs::create_dir(&dir)?;
    fs::copy(&path, dir.join(path.file_name().unwrap()))?;
    let result = run(&mut c, &home)?;
    assert_eq!(result["skipped_copied_events"], 2);
    assert_eq!(
        get::<i64>(
            &c,
            "SELECT count(*) FROM reportable_usage_events WHERE is_sidechat=1 AND is_subagent=0"
        ),
        1
    );
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM usage_events"), 2);
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM file_state"), 2);
    assert_eq!(
        get::<String>(
            &c,
            "SELECT reason FROM usage_event_exclusions WHERE active=1"
        ),
        "copied_subagent_history"
    );
    assert_eq!(run(&mut c, &home)?["unchanged_files"], 2);
    lines(&path, &[usage("new", 4)])?;
    assert_eq!(run(&mut c, &home)?["incremental_files"], 1);
    assert_eq!(
        get::<i64>(&c, "SELECT count(*) FROM reportable_usage_events"),
        2
    );
    Ok(())
}

#[test]
fn rollback_on_failed_write_and_recover_interrupted_classification() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    lines(&path, &[meta("child"), usage("r", 1), fallback(2)])?;
    c.execute_batch(
        "CREATE TRIGGER stop_checkpoint BEFORE INSERT ON file_state
        BEGIN SELECT RAISE(ABORT,'intentional failure'); END;",
    )?;
    assert!(run(&mut c, &home).is_err());
    for table in [
        "file_state",
        "usage_events",
        "session_metadata",
        "session_quota_observations",
    ] {
        assert_eq!(get::<i64>(&c, &format!("SELECT count(*) FROM {table}")), 0);
    }
    assert!(db::metadata(&c, "last_scan")?.is_none());
    c.execute_batch(
        "DROP TRIGGER stop_checkpoint;
        CREATE TRIGGER stop_classification BEFORE DELETE ON tier_classification_pending
        BEGIN SELECT RAISE(ABORT,'intentional failure'); END;",
    )?;
    assert!(run(&mut c, &home).is_err());
    assert!(db::metadata(&c, "last_scan")?.is_none());
    assert_eq!(
        get::<i64>(&c, "SELECT count(*) FROM tier_classification_pending"),
        1
    );
    c.execute_batch("DROP TRIGGER stop_classification")?;
    let result = scan(&mut c, home.path(), "UTC", true, None)?;
    assert_eq!(result["unchanged_files"], 1);
    assert_eq!(result["tier_counts"]["unknown"], 1);
    assert_eq!(
        get::<i64>(&c, "SELECT count(*) FROM event_price_snapshots"),
        1
    );
    assert_eq!(
        get::<i64>(&c, "SELECT count(*) FROM tier_classification_pending"),
        0
    );
    Ok(())
}

#[test]
fn trace_requests_tags_and_submissions_apply_incrementally_without_filling_gaps() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    let mut rows = vec![meta("child")];
    for (id, time) in [
        ("ws", "00:30"),
        ("tag", "00:30"),
        ("sub", "00:30"),
        ("covered", "00:30"),
        ("gap", "03:30"),
        ("late", "05:30"),
    ] {
        let mut record = usage(id, rows.len() as i64);
        record["timestamp"] = format!("2026-09-20T{time}:00Z").into();
        record["payload"]["turn_id"] = id.into();
        rows.push(record);
    }
    lines(&path, &rows)?;
    let traces = home.path().join("logs_2.sqlite");
    let src = Connection::open(&traces)?;
    src.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE logs(id INTEGER PRIMARY KEY,ts INTEGER,feedback_log_body TEXT);
        INSERT INTO logs VALUES (1,1789862400,NULL),(99,1789866000,NULL);")?;
    let bodies = [
        r#"turn.id="ws" thread_id=child websocket request: {"type":"response.create","service_tier":"priority","model":"sol"} trailing"#,
        r#"session_loop{thread_id=child}:turn{turn.id=tag model=sol}: tags_json={"service_tier":"fast"}"#,
        r#"thread_id=child Submission sub=Submission { id: "sub", service_tier: Some(Some("priority")) }"#,
        r#"turn_id=sub websocket request: {"type":"response.create","model":"sol"}"#,
    ];
    for (i, body) in bodies.iter().enumerate() {
        src.execute(
            "INSERT INTO logs VALUES (?,1789864200,?)",
            rusqlite::params![i + 2, body],
        )?;
    }
    let first = run(&mut c, &home)?;
    assert_eq!(first["priority_trace"]["scanned_rows"], 4);
    assert_eq!(first["priority_trace"]["discovered_priority_turns"], 3);
    assert_eq!(
        first["tier_counts"],
        json!({"standard":1,"priority":3,"unknown":2})
    );
    assert_eq!(
        get::<i64>(
            &c,
            "SELECT count(*) FROM usage_events WHERE pricing_model='sol'"
        ),
        3
    );
    let next = scan(&mut c, home.path(), "UTC", true, Some(&[]))?;
    assert_eq!(next["priority_trace"]["scanned_rows"], 0);
    src.execute("INSERT INTO logs VALUES(100,1789865600,?)",
        [r#"turn_id=ws websocket request: {"type":"response.create","service_tier":"default","model":"standard-model"}"#])?;
    let late = scan(&mut c, home.path(), "UTC", true, Some(&[]))?;
    assert_eq!(late["priority_trace"]["scanned_rows"], 1);
    assert_eq!(
        late["tier_counts"],
        json!({"standard":2,"priority":2,"unknown":2})
    );
    assert_eq!(
        get::<String>(
            &c,
            "SELECT pricing_model FROM usage_events WHERE turn_id='ws'"
        ),
        "standard-model"
    );
    src.execute_batch(
        "DELETE FROM logs;
        INSERT INTO logs VALUES(1,1789880400,NULL),(4,1789884000,NULL);",
    )?;
    src.execute(
        "INSERT INTO logs VALUES(3,1789882200,?)",
        [r#"turn.id=late tags_json={"service_tier":"priority"}"#],
    )?;
    let reset = scan(&mut c, home.path(), "UTC", true, None)?;
    assert_eq!(reset["priority_trace"]["reset"], true);
    assert_eq!(
        reset["tier_counts"],
        json!({"standard":2,"priority":3,"unknown":1})
    );
    assert_eq!(
        get::<String>(
            &c,
            "SELECT service_tier FROM usage_events WHERE turn_id='gap'"
        ),
        "unknown"
    );
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM trace_coverage"), 2);
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM priority_turns"), 4);
    drop(src);
    fs::remove_file(&traces)?;
    let missing = run(&mut c, &home)?;
    assert_eq!(missing["priority_trace"]["available"], false);
    assert_eq!(missing["tier_counts"], reset["tier_counts"]);
    Ok(())
}

#[test]
fn metadata_titles_wal_and_legacy_databases() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    lines(&path, &[meta("root")])?;
    let index = home.path().join("session_index.jsonl");
    lines(
        &index,
        &[json!({"id":"thread","thread_name":" New title "})],
    )?;
    let old = Connection::open(home.path().join("state_1.sqlite"))?;
    old.execute_batch(
        "CREATE TABLE threads(id TEXT,title TEXT);
        INSERT INTO threads VALUES ('old','Legacy')",
    )?;
    let state = Connection::open(home.path().join("state_5.sqlite"))?;
    state.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE threads(id TEXT,title TEXT,source TEXT,parent_thread_id TEXT,attached_thread_parent_id TEXT);
        INSERT INTO threads VALUES ('thread','Old',NULL,NULL,NULL),('other','Saved','subagent','root',NULL)")?;
    let first = run(&mut c, &home)?;
    assert_eq!(first["metadata_changed"], true);
    assert_eq!(
        get::<String>(
            &c,
            "SELECT title FROM session_titles WHERE session_id='thread'"
        ),
        "New title"
    );
    assert_eq!(
        get::<String>(
            &c,
            "SELECT title FROM session_titles WHERE session_id='old'"
        ),
        "Legacy"
    );
    assert_eq!(
        get::<String>(
            &c,
            "SELECT parent_session_id FROM session_metadata WHERE session_id='other'"
        ),
        "root"
    );
    assert_eq!(
        scan(&mut c, home.path(), "UTC", true, Some(&[]))?["metadata_changed"],
        false
    );
    state.execute(
        "UPDATE threads SET attached_thread_parent_id='root' WHERE id='thread'",
        [],
    )?;
    assert_eq!(
        scan(&mut c, home.path(), "UTC", true, Some(&[]))?["metadata_changed"],
        true
    );
    assert!(get::<bool>(
        &c,
        "SELECT is_sidechat FROM session_metadata WHERE session_id='thread'"
    ));
    lines(&index, &[json!({"thread_id":"thread","title":"Revised"})])?;
    assert_eq!(
        scan(&mut c, home.path(), "UTC", true, Some(&[]))?["metadata_changed"],
        true
    );
    assert_eq!(
        get::<String>(
            &c,
            "SELECT title FROM session_titles WHERE session_id='thread'"
        ),
        "Revised"
    );
    Ok(())
}

#[test]
fn scoped_rename_fallback_alias_and_unavailable_file_retry() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    let mut no_ordinal = fallback(1);
    no_ordinal.as_object_mut().unwrap().remove("ordinal");
    lines(&path, &[meta("child"), no_ordinal.clone()])?;
    run(&mut c, &home)?;
    let original = get::<String>(&c, "SELECT event_id FROM usage_events");
    fs::write(&path, b"")?;
    lines(&path, &[no_ordinal])?;
    scan(
        &mut c,
        home.path(),
        "UTC",
        true,
        Some(std::slice::from_ref(&path)),
    )?;
    assert_eq!(
        get::<String>(&c, "SELECT event_id FROM usage_events"),
        original
    );
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM usage_events"), 1);
    let added = path.with_file_name("another.jsonl");
    lines(&added, &[meta("another"), usage("r2", 1)])?;
    let gone = path.with_file_name("gone.jsonl");
    let watched = scan(&mut c, home.path(), "UTC", true, Some(&[gone]))?;
    assert_eq!(watched["retry_required"], true);
    assert_eq!(watched["parse_errors"], 1);
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM usage_events"), 1);
    let reconciled = scan(&mut c, home.path(), "UTC", true, None)?;
    assert_eq!(reconciled["scanned_files"], 1);
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM usage_events"), 2);
    Ok(())
}

#[test]
fn full_discovery_finds_unannounced_appends_rewrites_and_new_files() -> Result<()> {
    let (home, mut c, _) = fixture()?;
    let old = home.path().join("sessions/2020/01/01/历史");
    let archive = home.path().join("archived_sessions");
    fs::create_dir_all(&old)?;
    fs::create_dir_all(&archive)?;
    for i in 0..160 {
        let dir = if i % 2 == 0 { &old } else { &archive };
        let file = dir.join(format!("rollout-{i:03}.jsonl"));
        lines(&file, &[meta(&format!("session-{i}")), usage("base", 1)])?;
    }
    fs::write(old.join("unrelated.jsonl.bak"), b"invalid")?;
    let active = old.join("rollout-active.JSONL");
    lines(&active, &[meta("active"), usage("start", 1)])?;
    let manual = |c: &mut Connection| scan(c, home.path(), "UTC", true, None);
    let first = manual(&mut c)?;
    assert_eq!(first["discovered_files"], 161);
    assert_eq!(first["scanned_files"], 161);
    assert_eq!(first["parse_errors"], 0);
    assert_eq!(manual(&mut c)?["unchanged_files"], 161);

    // Do not close the writer or send a watcher event. A directory listing
    // alone can still show the previous size on Windows.
    let mut writer = OpenOptions::new().append(true).open(&active)?;
    writeln!(writer, "{}", usage("next", 2))?;
    assert_eq!(
        scan(&mut c, home.path(), "UTC", true, Some(&[]))?["discovered_files"],
        0
    );
    let appended = manual(&mut c)?;
    assert_eq!(appended["incremental_files"], 1);
    assert_eq!(appended["stored_events"], 1);
    assert_eq!(appended["unchanged_files"], 160);
    assert_eq!(appended["retry_required"], false);
    drop(writer);
    manual(&mut c)?;

    // Change only the time and content, keeping the byte length identical.
    let changed = archive.join("rollout-001.jsonl");
    let previous = changed.metadata()?;
    let body =
        fs::read_to_string(&changed)?.replace("\"input_tokens\":100", "\"input_tokens\":101");
    assert_eq!(body.len() as u64, previous.len());
    fs::write(&changed, body)?;
    fs::File::options()
        .write(true)
        .open(&changed)?
        .set_modified(previous.modified()? + std::time::Duration::from_secs(10))?;
    lines(&old.join("new.jsonl"), &[meta("new"), usage("added", 1)])?;
    let found = manual(&mut c)?;
    assert_eq!(found["scanned_files"], 2);
    assert_eq!(found["unchanged_files"], 160);
    assert_eq!(found["retry_required"], false);
    assert_eq!(
        get::<i64>(
            &c,
            "SELECT input_tokens FROM usage_events WHERE session_id='session-1'"
        ),
        101
    );
    assert_eq!(get::<usize>(&c, "SELECT count(*) FROM usage_events"), 163);
    assert_eq!(manual(&mut c)?["unchanged_files"], 162);
    Ok(())
}

#[test]
fn many_files_use_bounded_batches_stable_order_and_worktree_identity() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    let repo = home.path().join("repo");
    let git = repo.join(".git/worktrees/secondary");
    fs::create_dir_all(&git)?;
    fs::write(git.join("commondir"), "../..")?;
    let work = home.path().join("work");
    fs::create_dir_all(&work)?;
    fs::write(work.join(".git"), format!("gitdir: {}", git.display()))?;
    for i in 0..82 {
        let file = path.with_file_name(format!("rollout-{i:03}.jsonl"));
        lines(
            &file,
            &[
                meta(&format!("session-{i}")),
                json!({"type":"turn_context","payload":{"model":"test","turn_id":"turn","cwd":work}}),
                usage("same-response", 1),
            ],
        )?;
    }
    let first = scan(&mut c, home.path(), "America/New_York", false, None)?;
    assert_eq!(first["scanned_files"], 82);
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM usage_events"), 82);
    assert_eq!(
        get::<String>(&c, "SELECT local_date FROM usage_events"),
        "2026-11-17"
    );
    assert_eq!(
        get::<i64>(&c, "SELECT count(DISTINCT project_key) FROM usage_events"),
        1
    );
    let project = get::<String>(&c, "SELECT project_path FROM usage_events");
    assert_eq!(fs::canonicalize(project)?, fs::canonicalize(repo)?);
    assert_eq!(run(&mut c, &home)?["unchanged_files"], 82);
    Ok(())
}

#[test]
fn resumes_python_serialized_checkpoint_with_pending_turn() -> Result<()> {
    let (home, mut c, file) = fixture()?;
    let prefix = concat!(
        r#"{"timestamp":"2026-11-17T19:59:50Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn"}}"#,
        "\n"
    );
    fs::write(&file, prefix)?;
    // Exact compact JSON representation saved by the original v9 parser.
    let serialized = concat!(
        r#"{"current_model":"prior","current_project":null,"current_service_tier":"priority","current_turn_id":"turn","is_sidechat":false,"is_subagent":false,"line_number":1,"model_by_turn":{"turn":"prior"},"parent_session_id":null,"pending_tier_turn_id":"turn","#,
        r#""prefix_anchor":"38704ba213ab13686b57e28849a4b94711c3d29ce1b381739438dc4a7bdca496","project_by_turn":{},"request_timing":{"turn":{"boundary":1794945590.0,"pending":[],"seen":{}}},"session_id":"child","sidechat_history_start_ordinal":null,"subagent_history_start_ordinal":null,"tier_by_turn":{"turn":"priority"}}"#
    );
    let native = fs::canonicalize(&file)?;
    let source = native.to_string_lossy();
    let source = source.strip_prefix(r"\\?\").unwrap_or(&source);
    db::set_metadata(&c, "scanner_parser_version", "9")?;
    c.execute("INSERT INTO file_state(source_file,session_id,mtime_ns,size_bytes,event_count,parse_errors,
        scanned_at,parser_mode,parser_state_json,append_safe)
        VALUES (?,'child',0,107,0,0,'2026-11-17T19:59:50+00:00','none',?,1)",
        rusqlite::params![source,serialized])?;
    let mut next = usage("next", 2);
    next["timestamp"] = "2026-11-17T20:00:00Z".into();
    lines(&file, &[next])?;
    let resumed = run(&mut c, &home)?;
    assert_eq!(resumed["incremental_files"], 1);
    assert_eq!(resumed["tier_counts"]["priority"], 1);
    assert_eq!(get::<String>(&c, "SELECT model FROM usage_events"), "prior");
    assert_eq!(
        get::<f64>(&c, "SELECT estimated_work_seconds FROM usage_events"),
        10.
    );
    Ok(())
}

#[test]
fn indexed_suffixes_are_filters_and_not_session_identity() -> Result<()> {
    let (home, mut c, file) = fixture()?;
    let filename = "rollout-2026-11-17T20-00-00-11111111-1111-1111-1111-abcdef012345.jsonl";
    let original = file.with_file_name(filename);
    let unrelated = file.with_file_name(filename.replace("11111111", "22222222"));
    let one = "11111111-1111-1111-1111-abcdef012345";
    let two = "22222222-1111-1111-1111-abcdef012345";
    lines(&original, &[meta(one), usage("same", 1)])?;
    lines(&unrelated, &[meta(two), usage("same", 1)])?;
    run(&mut c, &home)?;
    let archive = home.path().join("archived_sessions");
    fs::create_dir(&archive)?;
    let moved = archive.join(filename);
    fs::rename(&original, &moved)?;
    lines(&moved, &[usage("new", 2)])?;
    let result = scan(&mut c, home.path(), "UTC", true, Some(&[moved]))?;
    assert_eq!(result["incremental_files"], 1);
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM usage_events"), 3);
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM file_state"), 2);
    assert_eq!(
        get::<i64>(
            &c,
            "SELECT count(*) FROM usage_events WHERE source_file LIKE '%archived_sessions%'"
        ),
        2
    );
    assert!(get::<String>(
        &c,
        "SELECT source_file FROM usage_events WHERE session_id LIKE '22222222%'"
    )
    .contains("22222222-"));
    Ok(())
}

/// Manual throughput check. Run with --ignored --nocapture on the same
/// machine and profile. No performance threshold or real session data.
#[test]
#[ignore = "synthetic bulk import timing"]
fn generated_bulk_import() -> Result<()> {
    let (home, mut c, file) = fixture()?;
    const FILES: usize = 260;
    const EVENTS: usize = 42;
    let body = "x".repeat(4096);
    for i in 0..FILES {
        let session = format!("11111111-1234-4567-8701-{i:012}");
        let path = file.with_file_name(format!("rollout-2026-11-17T19-55-00-{session}.jsonl"));
        let mut rows = vec![
            meta(&session),
            json!({"type":"turn_context","timestamp":"2026-11-17T19:55:00Z",
            "payload":{"turn_id":format!("turn-{i}"),"model":"model-one"}}),
        ];
        for j in 0..EVENTS {
            let response = format!("response-{i}-{j}");
            let stamp = format!("2026-11-17T20:00:{j:02}.123Z");
            rows.push(json!({"type":"response_item","timestamp":stamp,"payload":{"type":"message","text":body}}));
            let mut used = usage(&response, j as i64);
            used["timestamp"] = stamp.clone().into();
            used["payload"]["turn_id"] = format!("turn-{i}").into();
            let mut backup = fallback(j as i64);
            backup["timestamp"] = stamp.into();
            backup["payload"]["turn_id"] = format!("turn-{i}").into();
            rows.extend([used, backup]);
        }
        lines(&path, &rows)?;
    }
    let first = run(&mut c, &home)?;
    println!(
        "generated import {FILES} files, {} events: {}",
        FILES * EVENTS,
        first["timings_seconds"]
    );
    assert_eq!(first["stored_events"], FILES * EVENTS);
    assert_eq!(first["scanned_files"], FILES);
    assert_eq!(first["retry_required"], false);
    for table in [
        "usage_events",
        "session_quota_observations",
        "usage_event_exclusions",
        "event_price_snapshots",
    ] {
        assert_eq!(
            get::<usize>(&c, &format!("SELECT count(*) FROM {table}")),
            FILES * EVENTS
        );
    }
    let later = run(&mut c, &home)?;
    assert_eq!(later["unchanged_files"], FILES);
    Ok(())
}

#[test]
fn failing_writer_cancels_bounded_workers_and_can_restart() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    const FILES: usize = 140;
    for i in 0..FILES {
        let file = path.with_file_name(format!("rollout-{i:03}.jsonl"));
        lines(&file, &[meta(&format!("session-{i}")), usage("call", 1)])?;
    }
    let indexes = |conn: &Connection| -> Result<Vec<String>> {
        let mut stmt = conn.prepare(
            "SELECT sql FROM sqlite_schema WHERE type='index' AND sql IS NOT NULL ORDER BY name",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    c.execute_batch(
        "DROP INDEX idx_usage_model;
        CREATE INDEX idx_usage_model ON usage_events(model, local_date);
        CREATE TRIGGER fail_pipeline BEFORE INSERT ON file_state
        WHEN NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='idx_usage_report_tier')
            AND EXISTS(SELECT 1 FROM sqlite_schema WHERE name='idx_usage_model')
        BEGIN SELECT RAISE(ABORT,'stop multi-file writer'); END;",
    )?;
    let original = indexes(&c)?;
    let err = run(&mut c, &home).unwrap_err();
    assert!(format!("{err:#}").contains("stop multi-file writer"));
    assert_eq!(indexes(&c)?, original);
    assert_eq!(get::<i64>(&c, "PRAGMA temp_store"), 0);
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM file_state"), 0);
    assert_eq!(get::<i64>(&c, "SELECT count(*) FROM usage_events"), 0);
    assert!(db::metadata(&c, "last_scan")?.is_none());
    c.execute_batch("DROP TRIGGER fail_pipeline")?;
    assert_eq!(run(&mut c, &home)?["stored_events"], FILES);
    assert_eq!(indexes(&c)?, original);
    assert_eq!(get::<i64>(&c, "PRAGMA temp_store"), 0);
    assert_eq!(get::<i64>(&c, "PRAGMA foreign_keys"), 1);
    assert_eq!(get::<String>(&c, "PRAGMA journal_mode"), "wal");

    // A large backlog on a populated database must keep the indexes online.
    c.execute_batch(
        "CREATE TRIGGER ensure_index BEFORE INSERT ON file_state
        WHEN NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='idx_usage_report_tier')
        BEGIN SELECT RAISE(ABORT,'dropped historical index'); END;",
    )?;
    for i in FILES..2 * FILES {
        let file = path.with_file_name(format!("rollout-{i:03}.jsonl"));
        lines(&file, &[meta(&format!("session-{i}")), usage("call", 1)])?;
    }
    assert_eq!(run(&mut c, &home)?["stored_events"], FILES);
    assert_eq!(
        get::<usize>(&c, "SELECT count(*) FROM usage_events"),
        2 * FILES
    );
    assert_eq!(indexes(&c)?, original);
    Ok(())
}

#[test]
fn import_preserves_caller_temp_tables_and_explicit_storage_policy() -> Result<()> {
    let (home, mut c, path) = fixture()?;
    c.execute_batch("CREATE TEMP TABLE sentinel AS SELECT 42 AS value")?;
    lines(&path, &[meta("child"), usage("call", 1)])?;
    assert_eq!(run(&mut c, &home)?["stored_events"], 1);
    assert_eq!(get::<i64>(&c, "SELECT value FROM temp.sentinel"), 42);
    c.pragma_update(None, "temp_store", "FILE")?;
    lines(&path, &[usage("call-2", 2)])?;
    assert_eq!(run(&mut c, &home)?["stored_events"], 1);
    assert_eq!(get::<i64>(&c, "PRAGMA temp_store"), 1);
    Ok(())
}
