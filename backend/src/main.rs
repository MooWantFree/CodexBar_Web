use anyhow::{Context, Result};
use clap::Parser;
use codex_report::{
    api,
    config::{canonical, Config, Options},
    instance::{self, Instance},
    native, scan,
    service::{self, Service},
};
use std::{fs, io::Write, net::SocketAddr, path::Path, time::Duration};

fn main() -> Result<()> {
    let opts = Options::parse();
    if let Some(dir) = opts.pick_directory {
        let selected = native::choose(&dir)?.map(|p| canonical(&p)).transpose()?;
        println!("{}", serde_json::json!({"path":selected}));
        return Ok(());
    }
    let config = Config::from_options(&opts)?;
    fs::create_dir_all(&config.data)?;
    let result = run(&opts, &config);
    if let Err(error) = &result {
        if opts.tray {
            log_tray(&config.data, &format!("Error: {error}"));
        }
    }
    result
}
fn log_tray(dir: &Path, line: &str) {
    let path = dir.join("tray.log");
    if path.metadata().is_ok_and(|m| m.len() >= 2 * 1024 * 1024) {
        let _ = fs::rename(dir.join("tray.log.1"), dir.join("tray.log.2"));
        let _ = fs::rename(&path, dir.join("tray.log.1"));
    }
    if let Ok(mut f) = fs::OpenOptions::new().append(true).create(true).open(path) {
        let _ = writeln!(f, "{} {line}", chrono::Local::now());
    }
}

async fn interrupted() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {_=term.recv()=>(),_=tokio::signal::ctrl_c()=>()}
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn run(opts: &Options, config: &Config) -> Result<()> {
    if opts.scan_only {
        let _guard = instance::scan_guard(&config.data)?;
        // Startup may have built a TEMP price lookup. Use a private scan
        // connection, as the HTTP worker does, and keep the WAL open.
        let (cfg, _db) = service::initialize(config.clone())?;
        let mut c = codex_report::db::connect(&cfg.database())?;
        let result = scan::scan(&mut c, &cfg.home, &cfg.timezone, false, None)?;
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    let Some(instance) = Instance::acquire(&config.data, !opts.no_browser)? else {
        return Ok(());
    };
    let (listener, url) = instance::bind(&opts.host, opts.port)?;
    let port = listener.local_addr()?.port();
    let (cfg, _db) = {
        let _guard = instance::scan_guard(&config.data)?;
        service::initialize(config.clone())?
    };
    // Keep one connection open while serving. It avoids reopening and
    // checkpointing the WAL on every short-lived HTTP connection.
    let app = Service::new(cfg);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let (exit_tx, exit_rx) = tokio::sync::oneshot::channel::<()>();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let server = {
        let _enter = rt.enter();
        let tcp = tokio::net::TcpListener::from_std(listener)?;
        service::start(&app);
        let router = api::router(app);
        rt.spawn(async move {
            let (stop, stopping) = tokio::sync::oneshot::channel();
            let serve = axum::serve(
                tcp,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = stopping.await;
            });
            let mut serving = std::pin::pin!(std::future::IntoFuture::into_future(serve));
            let res = tokio::select! {
                outcome=&mut serving=>outcome,
                _=async {tokio::select!{_=exit_rx=>(),_=interrupted()=>()}}=>{
                    let _=stop.send(());
                    // Long-lived event streams must not block tray exit or restart.
                    tokio::time::timeout(Duration::from_secs(2),serving).await.unwrap_or(Ok(()))
                }
            };
            let _ = ui_tx.send(());
            res
        })
    };
    instance.publish(&url)?;
    if opts.tray {
        log_tray(&config.data, &format!("Serving {url}"));
    }
    eprintln!("Codex Token Report {url}");
    if !opts.no_browser && !opts.desktop {
        let _ = open::that_detached(&url);
    }
    let action = if opts.tray || opts.desktop {
        let action = native::run(opts.tray, &url, &ui_rx);
        let _ = exit_tx.send(());
        action
    } else {
        Ok(false)
    };
    rt.block_on(server)??;
    // Dropping the runtime waits for active blocking imports to commit or roll back.
    drop(rt);
    drop(_db);
    drop(instance);
    if action? {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command
            .args([
                "--tray",
                "--no-browser",
                "--host",
                &opts.host,
                "--port",
                &port.to_string(),
                "--timezone",
                &opts.timezone,
                "--scan-interval-minutes",
                &opts.scan_interval_minutes.to_string(),
            ])
            .arg("--data-dir")
            .arg(&config.data);
        if config.explicit_home {
            command.arg("--codex-home").arg(&config.home);
        }
        if config.offline {
            command.arg("--offline");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        command.spawn().context("托盘重启失败")?;
    }
    Ok(())
}
