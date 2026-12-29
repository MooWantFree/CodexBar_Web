#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app_icon;
mod board;
mod chrome;
mod dates;
mod desktop;
mod grid;
mod icons;
mod locale;
mod model;
mod plot;
mod quick;
mod quota;
mod settings;
#[cfg(test)]
mod tests;
mod update;
mod usage;
mod view;

use anyhow::Result;
use board::Board;
use clap::Parser;
use codex_report::{
    config::Config,
    instance::{self, Instance},
    service,
};
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about = "Codex Report · Native desktop")]
struct Args {
    /// Start in the tray, without opening a report window.
    #[arg(long, conflicts_with = "no_tray")]
    tray: bool,
    /// Exit the program when the last window closes.
    #[arg(long)]
    no_tray: bool,
    #[arg(long)]
    codex_home: Option<PathBuf>,
    #[arg(long, env = "CODEX_TOKEN_REPORT_DATA_DIR")]
    data_dir: Option<PathBuf>,
    #[arg(
        long,
        env = "CODEX_TOKEN_REPORT_TIMEZONE",
        default_value = "Asia/Taipei"
    )]
    timezone: String,
    #[arg(
        long,
        env = "CODEX_TOKEN_REPORT_SCAN_INTERVAL_MINUTES",
        default_value_t = 60
    )]
    scan_interval_minutes: u32,
    /// Avoid update checks, online price updates and account RPC.
    #[arg(long)]
    offline: bool,
    #[arg(long)]
    scan_only: bool,
}
fn run() -> Result<()> {
    let args = Args::parse();
    let cfg = Config::resolve(
        args.codex_home,
        args.data_dir,
        args.timezone,
        args.scan_interval_minutes,
        args.offline,
    )?;
    std::fs::create_dir_all(&cfg.data)?;
    if args.scan_only {
        let _lock = instance::scan_guard(&cfg.data)?;
        let (cfg, _db) = service::initialize(cfg)?;
        let mut c = codex_report::db::connect(&cfg.database())?;
        println!(
            "{}",
            codex_report::scan::scan(&mut c, &cfg.home, &cfg.timezone, false, None)?
        );
        return Ok(());
    }
    let Some(instance) = Instance::acquire_gui(&cfg.data)? else {
        return Ok(());
    };
    let (cfg, db) = {
        let _guard = instance::scan_guard(&cfg.data)?;
        service::initialize(cfg)?
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let s = service::Service::new(cfg);
    {
        let _runtime = rt.enter();
        service::start(&s);
    }
    instance.publish_gui()?;
    let data = s.config.data.clone();
    let exit = desktop::run(
        s,
        rt.handle().clone(),
        !args.no_tray && (!cfg!(target_os = "linux") || args.tray),
        args.tray,
    )?;
    drop(rt);
    drop(db);
    drop(instance);
    match exit {
        desktop::Exit::Quit => {}
        desktop::Exit::Restart => {
            std::process::Command::new(std::env::current_exe()?)
                .args(std::env::args_os().skip(1))
                .spawn()?;
        }
        desktop::Exit::Install(staged) => staged.install(&data)?,
    }
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e:#}");
        #[cfg(windows)]
        if !cfg!(debug_assertions) {
            rfd::MessageDialog::new()
                .set_title("Codex Report")
                .set_description(format!("{e:#}"))
                .set_level(rfd::MessageLevel::Error)
                .show();
        }
        std::process::exit(1)
    }
}
