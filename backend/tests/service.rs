#![cfg(feature = "web")]

use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use codex_report::{
    api,
    config::Config,
    db, instance,
    range::Range,
    service::{self, Service, State},
};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    net::{SocketAddr, TcpListener},
    path::Path,
    time::Duration,
};
use tempfile::TempDir;
use tower::ServiceExt;

fn app(watch: bool) -> (TempDir, State) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir_all(home.join("sessions")).unwrap();
    let cfg = Config {
        home,
        data: root.path().join("stats"),
        timezone: "Asia/Taipei".to_owned(),
        scan_minutes: if watch { 60 } else { 0 },
        offline: true,
        explicit_home: true,
    };
    let (cfg, _) = service::initialize(cfg).unwrap();
    (root, Service::new(cfg))
}
fn append(path: &Path, n: u32) {
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    let row = json!({"timestamp":"2026-12-01T01:00:00.123Z","type":"token_usage_record","payload":{"response_id":format!("resp-{n}"),"usage":{"input_tokens":n}}});
    writeln!(f, "{row}").unwrap();
}

async fn request(s: &State, method: &str, path: &str, data: Value) -> (StatusCode, String) {
    let response = api::router(s.clone())
        .oneshot(
            Request::builder()
                .uri(path)
                .method(method)
                .header("host", "127.0.0.1:8765")
                .header("content-type", "application/json")
                .body(if data.is_null() {
                    Body::empty()
                } else {
                    Body::from(data.to_string())
                })
                .unwrap(),
        )
        .await
        .unwrap();
    (
        response.status(),
        String::from_utf8(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap(),
    )
}

async fn json_req(s: &State, method: &str, path: &str, data: Value) -> Value {
    let (status, body) = request(s, method, path, data).await;
    assert_eq!(status, 200, "{path} {body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn native_reports_match_web_and_export_the_same_bytes() {
    use codex_report::{
        csv,
        report::{query_report, Report},
    };
    let (_root, s) = app(false);
    append(&s.home().join("sessions/test.jsonl"), 34);
    s.run_scan(true, None, None).unwrap();
    let mut conn = s.connection().unwrap();
    for mode in ["current", "snapshot"] {
        let params = format!("start=2026-12-01&end=2026-12-01&price_mode={mode}");
        let query = serde_urlencoded::from_str(&params).unwrap();
        for (endpoint, op) in [
            ("summary", Report::Summary),
            ("projects", Report::Projects),
            ("sessions", Report::Sessions),
            ("pricing", Report::Prices),
        ] {
            let native = query_report(&mut conn, &s.config.timezone, op, &query).unwrap();
            let web = json_req(&s, "GET", &format!("/api/{endpoint}?{params}"), Value::Null).await;
            if op == Report::Summary {
                for field in ["total", "daily", "hourly", "models", "range"] {
                    assert_eq!(native[field], web[field], "{field}");
                }
                assert_eq!(native["total"]["input_tokens"], 34);
                let range = Range::parse(&query, &s.config.timezone).unwrap();
                for grain in ["hourly", "daily"] {
                    let (_, file) = csv::export(&range, grain, &native).unwrap();
                    let (code, response) = request(
                        &s,
                        "GET",
                        &format!("/api/export.csv?{params}&grain={grain}"),
                        Value::Null,
                    )
                    .await;
                    assert_eq!(code, 200);
                    assert_eq!(file, response);
                }
            } else {
                assert_eq!(native, web, "{endpoint}");
            }
        }
    }
}

#[test]
fn native_instance_wakes_existing_window_and_respects_web_lock() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let active = instance::Instance::acquire_gui(data).unwrap().unwrap();
    active.publish_gui().unwrap();
    assert!(instance::Instance::acquire_gui(data).unwrap().is_none());
    assert!(data.join(".gui-activate").is_file());
    drop(active);
    let web = instance::Instance::acquire(data, false).unwrap().unwrap();
    web.publish("http://127.0.0.1:8765").unwrap();
    assert!(instance::Instance::acquire_gui(data).is_err());
    drop(web);
    assert!(instance::Instance::acquire_gui(data).unwrap().is_some());
}

#[tokio::test]
async fn dashboard_routes_export_and_validation() {
    let (_dir, s) = app(false);
    let doc = json_req(&s, "GET", "/openapi.json", Value::Null).await;
    assert_eq!(doc["info"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(doc["paths"]["/api/scan"]["post"].is_object());
    assert!(doc["paths"]["/api/usage-events"]["get"].is_object());
    for page in ["/docs", "/docs/oauth2-redirect", "/redoc"] {
        assert_eq!(request(&s, "GET", page, Value::Null).await.0, 200);
    }
    for path in [
        "/",
        "/overview",
        "/daily",
        "/sessions",
        "/settings",
        "/pricing",
        "/projects",
        "/resets",
        "/quota-value",
    ] {
        let (status, page) = request(&s, "GET", path, Value::Null).await;
        assert_eq!(status, 200);
        assert!(page.contains("data-timezone=\"Asia/Taipei\""));
        assert!(!page.contains("{{"));
        assert!(page.contains("/static/webui/app.js?v="));
    }
    for name in ["app.js", "styles.css", "logo.svg"] {
        let (status, body) =
            request(&s, "GET", &format!("/static/webui/{name}"), Value::Null).await;
        assert_eq!(status, 200);
        assert!(!body.is_empty());
    }
    let p = s.home().join("sessions/test.jsonl");
    append(&p, 34);
    let result = json_req(&s, "POST", "/api/scan", Value::Null).await;
    assert_eq!(result["stored_events"], 1);
    assert_eq!(s.health()["usage_revision"], result["finished_at"]);
    let summary = json_req(
        &s,
        "GET",
        "/api/summary?start=2026-12-01&end=2026-12-01",
        Value::Null,
    )
    .await;
    assert_eq!(summary["total"]["input_tokens"], 34);
    let (_, csv) = request(&s, "GET", "/api/export.csv?grain=hourly", Value::Null).await;
    assert!(csv.starts_with("\u{feff}date,calls,"));
    assert!(csv.contains("2026-12-01T09:00:00+08:00,1,"));
    for bad in [
        "/api/summary?start=2026-13-01",
        "/api/sessions?price_mode=none",
        "/api/projects/daily",
        "/api/export.csv?grain=weekly",
        "/api/sessions/key/quota?offset=-1",
        "/api/quota/value/history?limit=200",
        "/api/sessions/detail?session=x&sort_direction=up",
    ] {
        assert_eq!(request(&s, "GET", bad, Value::Null).await.0, 400, "{bad}");
    }
    assert_eq!(
        request(&s, "GET", "/api/projects/daily?project=absent", Value::Null)
            .await
            .0,
        404
    );
    assert_eq!(
        request(&s, "GET", "/static/webui/../usage.sqlite3", Value::Null)
            .await
            .0,
        404
    );
}

#[tokio::test]
async fn settings_are_persistent_and_origin_checked() {
    let (root, s) = app(false);
    for (method, path) in [
        ("POST", "/api/settings/select-folder"),
        ("PUT", "/api/settings/proxy"),
        ("PUT", "/api/settings"),
    ] {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:8765")
            .header("origin", "http://evil.invalid")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(
            "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
        ));
        let response = api::router(s.clone()).oneshot(req).await.unwrap();
        assert_eq!(response.status(), 403);
    }
    let home = root.path().join("新目录 & new");
    fs::create_dir(&home).unwrap();
    assert_eq!(
        request(&s, "PUT", "/api/settings", json!({"codex_home":""}))
            .await
            .0,
        400
    );
    let r = json_req(&s, "PUT", "/api/settings", json!({"codex_home":home})).await;
    assert_eq!(r["ui_config"]["codexHome"], json!(home));
    let result = request(&s, "GET", "/", Value::Null).await;
    assert!(result.1.contains("新目录 &amp; new"));
    let cfg = &mut s.config.clone();
    cfg.explicit_home = false;
    cfg.load_home(&s.connection().unwrap()).unwrap();
    assert_eq!(cfg.home, home);
    assert_eq!(
        request(
            &s,
            "PUT",
            "/api/settings/proxy",
            json!({"proxy_url":"http://login:pass@localhost"})
        )
        .await
        .0,
        400
    );
    let r = json_req(
        &s,
        "PUT",
        "/api/settings/proxy",
        json!({"proxy_url":"127.0.0.1:7890"}),
    )
    .await;
    assert_eq!(r["proxy_url"], "http://127.0.0.1:7890");
    assert_eq!(
        json_req(&s, "GET", "/api/settings", Value::Null).await["proxy_url"],
        r["proxy_url"]
    );
}

#[tokio::test]
async fn watch_append_move_and_switch() {
    let (root, s) = app(true);
    let mut revision = s.revision.subscribe();
    service::start(&s);
    tokio::time::timeout(Duration::from_secs(10), revision.changed())
        .await
        .unwrap()
        .unwrap();
    let old = s.home();
    let log = old.join("sessions/first.jsonl");
    let check = async |n: i64| {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let sum = json_req(&s, "GET", "/api/summary", Value::Null).await;
                if sum["total"]["input_tokens"] == n {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap()
    };
    append(&log, 3);
    check(3).await;
    append(&log, 6);
    check(9).await;
    let last = json_req(&s, "GET", "/api/summary", Value::Null).await;
    assert_eq!(last["last_scan"]["incremental_files"], 1);
    let archive = old.join("archived_sessions");
    fs::create_dir(&archive).unwrap();
    let archived = archive.join("archived.jsonl");
    append(&archived, 10);
    check(19).await;
    let home = root.path().join("next");
    fs::create_dir_all(home.join("sessions")).unwrap();
    json_req(&s, "PUT", "/api/settings", json!({"codex_home":home})).await;
    append(&log, 12);
    append(&home.join("sessions/other.jsonl"), 14);
    check(33).await;
}

#[test]
fn first_open_backs_up_committed_wal_and_preserves_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let dbpath = tmp.path().join("data.sqlite3");
    let old = db::open(&dbpath).unwrap();
    db::set_metadata(&old, "migration_probe", "original").unwrap();
    old.execute("INSERT INTO usage_events(event_id,source_file,source_kind,timestamp_utc,local_date,input_tokens,cached_input_tokens,cache_write_input_tokens,output_tokens,reasoning_output_tokens,total_tokens) VALUES('abc','old','record','2020-01-01T00:00:00+00:00','2020-01-01',3,0,0,0,0,3)",[]).unwrap();
    old.execute_batch("DELETE FROM price_snapshot_pending; DELETE FROM metadata WHERE key='price_snapshot_queue_ready';").unwrap();
    let new = db::open_live(&dbpath).unwrap();
    let path = db::metadata(&new, "rust_backup_v1").unwrap().unwrap();
    db::set_metadata(&new, "migration_probe", "after").unwrap();
    let snapshot = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(
        db::metadata(&snapshot, "migration_probe").unwrap().unwrap(),
        "original"
    );
    assert_eq!(
        new.query_row("SELECT event_id FROM price_snapshot_pending", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "abc"
    );
    let c = db::open_live(&dbpath).unwrap();
    assert_eq!(db::metadata(&c, "rust_backup_v1").unwrap(), Some(path));
    // Reading the WAL-mode snapshot may also create -shm and -wal.
    assert_eq!(
        fs::read_dir(tmp.path().join("backups"))
            .unwrap()
            .filter(|file| file
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|s| s == "sqlite3"))
            .count(),
        1
    );
}

#[test]
fn scan_only_upgrades_pre_tier_history_without_the_original_file() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("usage.sqlite3");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(
        "
        CREATE TABLE usage_events (
            event_id TEXT PRIMARY KEY, source_file TEXT NOT NULL, source_kind TEXT NOT NULL,
            timestamp_utc TEXT NOT NULL, local_date TEXT NOT NULL, model TEXT,
            turn_id TEXT, response_id TEXT, input_tokens INTEGER NOT NULL,
            cached_input_tokens INTEGER NOT NULL, cache_write_input_tokens INTEGER NOT NULL,
            output_tokens INTEGER NOT NULL, reasoning_output_tokens INTEGER NOT NULL,
            total_tokens INTEGER NOT NULL
        );
        CREATE TABLE file_state (
            source_file TEXT PRIMARY KEY, mtime_ns INTEGER NOT NULL,
            size_bytes INTEGER NOT NULL, event_count INTEGER NOT NULL,
            parse_errors INTEGER NOT NULL, scanned_at TEXT NOT NULL
        );
        INSERT INTO usage_events VALUES ('legacy','gone.jsonl','token_usage_record',
            '2026-09-20T00:00:00+00:00','2026-09-20','gpt-5.6-sol','t','r',10,0,0,1,0,11);
        INSERT INTO file_state VALUES ('gone.jsonl',1,1,1,0,'2026-09-20');
    ",
    )
    .unwrap();
    drop(old);
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_codex-token-report"))
        .args(["--scan-only", "--offline", "--data-dir"])
        .arg(tmp.path())
        .arg("--codex-home")
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let scan: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(scan["tier_counts"]["unknown"], 1);
    let c = db::connect(&path).unwrap();
    let (tokens, offset, snapshots): (i64, i64, i64) = c
        .query_row(
            "SELECT total_tokens, mtime_ns, (SELECT COUNT(*) FROM event_price_snapshots)
         FROM usage_events JOIN file_state USING(source_file) WHERE event_id='legacy'
         AND tier_source IS NULL AND project_key IS NULL AND append_safe=0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((tokens, offset, snapshots), (11, -1, 1));
    let snapshot = db::metadata(&c, "rust_backup_v1").unwrap().unwrap();
    assert!(Path::new(&snapshot).is_file());
}

#[test]
fn fresh_install_never_needs_a_legacy_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("usage.sqlite3");
    drop(db::open_live(&path).unwrap());
    drop(db::open_live(&path).unwrap());
    assert!(!tmp.path().join("backups").exists());
}

#[tokio::test]
async fn dashboard_scan_queues_online_check_but_legacy_post_waits() {
    let (_dir, s) = app(false);
    let scan = json_req(&s, "POST", "/api/scan", json!({"background_prices":true})).await;
    assert_eq!(s.health()["usage_revision"], scan["finished_at"]);
    assert_eq!(s.health()["pricing_refresh"]["state"], "queued");
    tokio::time::timeout(Duration::from_secs(1), s.price_check.notified())
        .await
        .unwrap();
    json_req(&s, "POST", "/api/scan", Value::Null).await;
    assert_eq!(s.health()["pricing_refresh"]["state"], "skipped");
}

#[tokio::test]
async fn dashboard_gets_completed_scan_revision() {
    use tokio_stream::StreamExt;
    let (_dir, s) = app(false);
    let response = api::router(s.clone())
        .oneshot(
            Request::get("/api/usage-events")
                .header("host", "127.0.0.1:8765")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let mut stream = response.into_body().into_data_stream();
    for n in 1..=2 {
        append(&s.home().join("sessions/updates.jsonl"), n);
        let scan = json_req(&s, "POST", "/api/scan", Value::Null).await;
        let event = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            event.as_ref(),
            format!("data: {}\n\n", scan["finished_at"].as_str().unwrap()).as_bytes()
        );
    }
}

#[test]
fn exact_bounds_and_dst() {
    let q = serde_urlencoded::from_str("start=2026-03-08&start_time=02%3A30").unwrap();
    assert!(Range::parse(&q, "America/New_York").is_err());
    let q=serde_urlencoded::from_str("start=2026-09-20&end=2026-09-20&start_time=09%3A00&end_time=09%3A30&start_at=2026-09-20T01%3A00%3A30Z&end_at=2026-09-20T01%3A30%3A59.999999Z").unwrap();
    let r = Range::parse(&q, "Asia/Taipei").unwrap();
    assert_eq!(
        r.end_before.as_deref(),
        Some("2026-09-20T01:30:59.999999+00:00")
    );
    assert_eq!(r.public()["end_exclusive"], true);
}

#[test]
fn lock_port_and_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let lock = InstanceGuard::acquire(tmp.path(), false).unwrap().unwrap();
    let first = TcpListener::bind("127.0.0.1:0").unwrap();
    let (socket, url) = instance::bind("127.0.0.1", first.local_addr().unwrap().port()).unwrap();
    assert_ne!(socket.local_addr().unwrap(), first.local_addr().unwrap());
    lock.publish(&url).unwrap();
    assert!(InstanceGuard::acquire(tmp.path(), false).unwrap().is_none());
    drop(lock);
    assert!(!tmp.path().join(".instance.json").exists());
    assert!(InstanceGuard::acquire(tmp.path(), false).unwrap().is_some());
}
use instance::Instance as InstanceGuard;
