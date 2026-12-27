use crate::{
    config::{validate_home, Config},
    db,
    quota::QuotaService,
    range::iso,
    report, scan,
};
use anyhow::{bail, Result};
use chrono::Utc;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::sync::{watch, Notify};

pub type State = Arc<Service>;

pub struct Service {
    pub config: Config,
    pub home: watch::Sender<PathBuf>,
    pub revision: watch::Sender<String>,
    pub status: RwLock<Value>,
    scan: Mutex<()>,
    pub quota: Mutex<QuotaService>,
    pub prices: Mutex<()>,
    pub price_check: Notify,
    pub warm: Notify,
    pub picker: tokio::sync::Mutex<()>,
}

pub fn initialize(mut config: Config) -> Result<(Config, Connection)> {
    let mut c = db::open_live(&config.database())?;
    config.load_home(&c)?;
    report::init(&mut c)?;
    scan::prepare_scanner_version(&mut c)?;
    Ok((config, c))
}

impl Service {
    pub fn new(config: Config) -> State {
        let mut quota = QuotaService::new(&config.home, &config.timezone);
        quota.set_offline(config.offline);
        let status = json!({"status":"ok","scan":{"state":"queued","started_at":null,"finished_at":null,"error":null},
            "usage_revision":null,"pricing_refresh":{"state":"queued","started_at":null,"finished_at":null,"error":null},
            "database":config.database()});
        let (home, _) = watch::channel(config.home.clone());
        Arc::new(Self {
            config,
            home,
            revision: watch::channel(String::new()).0,
            status: RwLock::new(status),
            scan: Mutex::new(()),
            quota: Mutex::new(quota),
            prices: Mutex::new(()),
            price_check: Notify::new(),
            warm: Notify::new(),
            picker: tokio::sync::Mutex::new(()),
        })
    }
    pub fn connection(&self) -> Result<Connection> {
        db::connect(&self.config.database())
    }
    pub fn home(&self) -> PathBuf {
        self.home.borrow().clone()
    }
    pub fn health(&self) -> Value {
        let mut health = self.status.read().unwrap().clone();
        health["codex_home_exists"] = self.home().exists().into();
        health["usage_push"] = true.into();
        health
    }
    pub fn set_home(&self, c: &Connection, input: &str) -> Result<Value> {
        let path = validate_home(input)?;
        // Match scan -> quota ordering. Do not publish half a switch on a failed write.
        let _scan = self.scan.lock().unwrap();
        let mut old = self.quota.lock().unwrap();
        let path = validate_home(&path.to_string_lossy())?;
        let mut quota = QuotaService::new(&path, &self.config.timezone);
        quota.set_offline(self.config.offline);
        db::set_metadata(c, "settings.codex_home", &path.to_string_lossy())
            .map_err(|_| anyhow::anyhow!("503:保存 Codex 目录失败，请稍后重试。"))?;
        *old = quota;
        self.home.send_replace(path.clone());
        Ok(json!({"codex_home":path,"codex_home_exists":true,"ui_config":self.ui_config(c)?}))
    }
    pub fn set_proxy(&self, c: &Connection, raw: Option<&str>) -> Result<Value> {
        let proxy = crate::quota::validate_proxy_url(raw)?;
        db::set_metadata(
            c,
            "settings.proxy_url",
            proxy.as_deref().unwrap_or_default(),
        )
        .map_err(|_| anyhow::anyhow!("503:保存代理设置失败，请稍后重试。"))?;
        Ok(json!({"proxy_url":proxy}))
    }

    pub fn change_price(
        &self,
        c: &mut Connection,
        model: &str,
        prices: Option<&Value>,
    ) -> Result<Value> {
        let _lock = self.prices.lock().unwrap();
        let result = report::set_override(c, model, prices)?;
        self.warm.notify_one();
        Ok(result)
    }

    pub fn ui_config(&self, c: &Connection) -> Result<Value> {
        let tz: chrono_tz::Tz = self.config.timezone.parse()?;
        let today = Utc::now().with_timezone(&tz).date_naive().to_string();
        let (min,max):(Option<String>,Option<String>)=c.query_row(
            "SELECT (SELECT local_date FROM reportable_usage_events ORDER BY local_date LIMIT 1),
                    (SELECT local_date FROM reportable_usage_events ORDER BY local_date DESC LIMIT 1)",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
        Ok(
            json!({"defaultStart":today,"defaultEnd":today,"minimumDate":min.as_ref().unwrap_or(&today),
        "maximumDate":max.as_ref().unwrap_or(&today),"timezone":self.config.timezone,"codexHome":self.home()}),
        )
    }
    pub fn run_scan(
        &self,
        incremental: bool,
        expected_home: Option<&Path>,
        paths: Option<&[PathBuf]>,
    ) -> Result<Value> {
        let _guard = self.scan.lock().unwrap();
        let home = self.home();
        if expected_home.is_some_and(|h| h != home) {
            return Ok(Value::Null);
        }
        let _file_lock = crate::instance::scan_guard(&self.config.data)?;
        let started = iso(Utc::now());
        self.status.write().unwrap()["scan"] =
            json!({"state":"running","started_at":started,"finished_at":null,"error":null});
        let result = self
            .connection()
            .and_then(|mut c| scan::scan(&mut c, &home, &self.config.timezone, incremental, paths));
        let mut status = self.status.write().unwrap();
        match &result {
            Ok(r) => {
                status["scan"] = json!({"state":"complete","started_at":r["started_at"],"finished_at":r["finished_at"],"error":null});
                if expected_home.is_none()
                    || r["scanned_files"].as_u64().unwrap_or_default() > 0
                    || r["metadata_changed"] == true
                    || r["priority_trace"]["scanned_rows"]
                        .as_u64()
                        .unwrap_or_default()
                        > 0
                    || r["priority_trace"]["reset"] == true
                {
                    status["usage_revision"] = r["finished_at"].clone();
                    if let Some(revision) = r["finished_at"].as_str() {
                        self.revision.send_replace(revision.to_owned());
                    }
                }
                if expected_home.is_none() {
                    self.warm.notify_one();
                }
            }
            Err(e) => {
                status["scan"] = json!({"state":"error","started_at":started,"finished_at":iso(Utc::now()),"error":e.to_string()})
            }
        }
        result
    }

    pub fn refresh(&self, force: bool) -> Result<Value> {
        let _guard = self.prices.lock().unwrap();
        if self.config.offline && force {
            bail!("503:当前为离线模式，无法刷新价格。")
        }
        let started = iso(Utc::now());
        self.status.write().unwrap()["pricing_refresh"] =
            json!({"state":"running","started_at":started,"finished_at":null,"error":null});
        let result = if self.config.offline {
            Ok(Value::Null)
        } else {
            self.connection()
                .and_then(|mut c| report::refresh(&mut c, &self.config.timezone, force))
        };
        let (state, error) = match &result {
            Err(e) => ("error", Some(e.to_string())),
            Ok(v) if v.is_null() => ("skipped", None),
            Ok(v) => {
                let failures = v["failed_models"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .map(|(k, v)| format!("{k}: {}", v.as_str().unwrap_or("")))
                            .collect::<Vec<_>>()
                            .join("; ")
                    })
                    .filter(|s| !s.is_empty());
                let changed = v["updated_models"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
                    || v["speed_multipliers_updated"] == true
                    || v["credit_rates_updated"] == true;
                if changed || force {
                    self.warm.notify_one();
                }
                if changed && !force {
                    self.status.write().unwrap()["pricing_revision"] = iso(Utc::now()).into();
                }
                (
                    match (failures.is_some(), changed) {
                        (true, true) => "partial",
                        (true, false) => "error",
                        _ => "complete",
                    },
                    failures,
                )
            }
        };
        self.status.write().unwrap()["pricing_refresh"] =
            json!({"state":state,"started_at":started,"finished_at":iso(Utc::now()),"error":error});
        result
    }
}

pub async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(job).await?
}

async fn run_job(state: &State, job: fn(State) -> Result<()>) {
    let s = state.clone();
    if let Err(e) = blocking(move || job(s)).await {
        eprintln!("Background task: {e}")
    }
}

pub fn start(state: &State) {
    let s = state.clone();
    tokio::spawn(async move {
        loop {
            s.warm.notified().await;
            run_job(&s, |s| {
                report::warm(&mut s.connection()?, &s.config.timezone)
            })
            .await;
        }
    });
    if !state.config.offline {
        let s = state.clone();
        tokio::spawn(async move {
            loop {
                run_job(&s, |s| s.quota.lock().unwrap().sample(&mut s.connection()?)).await;
                tokio::time::sleep(Duration::from_secs(65)).await;
            }
        });
    }
    let s = state.clone();
    let home = s.home.subscribe();
    let (ready, registered) = tokio::sync::oneshot::channel();
    if s.config.scan_minutes > 0 {
        tokio::spawn(crate::watcher::run(s.clone(), home, ready));
    } else {
        drop(ready)
    }
    tokio::spawn(async move {
        let _ = registered.await;
        run_job(&s, |s| s.run_scan(false, None, None).map(|_| ())).await;
        run_job(&s, |s| s.refresh(false).map(|_| ())).await;
        let refresh = s.clone();
        if !s.config.offline {
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _=tokio::time::sleep(Duration::from_secs(900)) => (),
                        _=refresh.price_check.notified() => (),
                    }
                    run_job(&refresh, |s| s.refresh(false).map(|_| ())).await;
                }
            });
        }
        if s.config.scan_minutes > 0 {
            loop {
                tokio::time::sleep(Duration::from_secs(s.config.scan_minutes as u64 * 60)).await;
                run_job(&s, |s| s.run_scan(false, None, None).map(|_| ())).await;
                s.price_check.notify_one();
            }
        }
    });
}
