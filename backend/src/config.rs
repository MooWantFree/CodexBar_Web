use anyhow::{anyhow, bail, ensure, Result};
use clap::Parser;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Parser)]
#[command(
    name = "codex-token-report",
    version,
    about = "Scan local Codex usage and serve the dashboard"
)]
pub struct Options {
    #[arg(long, env = "CODEX_TOKEN_REPORT_HOST", default_value = "127.0.0.1")]
    pub host: String,
    #[arg(long, env = "CODEX_TOKEN_REPORT_PORT", default_value_t = 8765)]
    pub port: u16,
    /// Overrides the saved log location for this launch.
    #[arg(long)]
    pub codex_home: Option<PathBuf>,
    #[arg(long, env = "CODEX_TOKEN_REPORT_DATA_DIR")]
    pub data_dir: Option<PathBuf>,
    #[arg(
        long,
        env = "CODEX_TOKEN_REPORT_TIMEZONE",
        default_value = "Asia/Taipei"
    )]
    pub timezone: String,
    /// 0 disables periodic scans and the log watcher.
    #[arg(
        long,
        env = "CODEX_TOKEN_REPORT_SCAN_INTERVAL_MINUTES",
        default_value_t = 60
    )]
    pub scan_interval_minutes: u32,
    #[arg(long)]
    pub scan_only: bool,
    #[arg(long)]
    pub no_browser: bool,
    #[arg(long)]
    pub tray: bool,
    #[arg(long, conflicts_with = "tray")]
    pub desktop: bool,
    /// Disable online price refresh and live Codex RPC. Saved data remains available.
    #[arg(long)]
    pub offline: bool,
    #[arg(long, hide = true)]
    pub pick_directory: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub home: PathBuf,
    pub data: PathBuf,
    pub timezone: String,
    pub scan_minutes: u32,
    pub offline: bool,
    pub explicit_home: bool,
}

pub fn canonical(path: &Path) -> Result<PathBuf> {
    let resolved = path.canonicalize()?;
    #[cfg(windows)]
    {
        let name = resolved.to_string_lossy();
        if !path.as_os_str().to_string_lossy().starts_with(r"\\?\") {
            if let Some(unc) = name.strip_prefix(r"\\?\UNC\") {
                return Ok(format!(r"\\{unc}").into());
            }
            if let Some(local) = name.strip_prefix(r"\\?\") {
                return Ok(local.into());
            }
        }
    }
    Ok(resolved)
}

pub fn absolute(path: &Path) -> Result<PathBuf> {
    let full = if let Ok(rest) = path.strip_prefix("~") {
        dirs::home_dir()
            .ok_or_else(|| anyhow!("无法确定用户主目录"))?
            .join(rest)
    } else {
        path.to_owned()
    };
    canonical(&full).or_else(|_| Ok(std::path::absolute(full)?))
}

impl Config {
    pub fn from_options(opts: &Options) -> Result<Self> {
        Self::resolve(
            opts.codex_home.clone(),
            opts.data_dir.clone(),
            opts.timezone.clone(),
            opts.scan_interval_minutes,
            opts.offline,
        )
    }

    pub fn resolve(
        codex_home: Option<PathBuf>,
        data_dir: Option<PathBuf>,
        timezone: String,
        scan_minutes: u32,
        offline: bool,
    ) -> Result<Self> {
        let user = dirs::home_dir().ok_or_else(|| anyhow!("无法确定用户主目录"))?;
        let data = data_dir
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("CodexTokenReport"))
            })
            .unwrap_or_else(|| user.join(".local/share/codex-token-report"));
        let explicit_home = codex_home.is_some();
        let home = codex_home
            .or_else(|| {
                std::env::var_os("CODEX_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| user.join(".codex"));
        ensure!(
            timezone.parse::<chrono_tz::Tz>().is_ok(),
            "无法识别时区 {}",
            timezone
        );
        Ok(Self {
            home: absolute(&home)?,
            data: absolute(&data)?,
            timezone,
            scan_minutes,
            offline,
            explicit_home,
        })
    }
    pub fn database(&self) -> PathBuf {
        self.data.join("usage.sqlite3")
    }
    pub fn load_home(&mut self, c: &rusqlite::Connection) -> Result<()> {
        if !self.explicit_home {
            if let Some(saved) =
                crate::db::metadata(c, "settings.codex_home")?.filter(|v| !v.trim().is_empty())
            {
                self.home = absolute(Path::new(&saved))?;
            }
        }
        Ok(())
    }
}

pub fn validate_home(value: &str) -> Result<PathBuf> {
    let value = value.trim();
    ensure!(!value.is_empty(), "400:Codex 目录不能为空。");
    let invalid = || anyhow!("400:Codex 目录无法读取，请检查访问权限。");
    let candidate = absolute(Path::new(value)).map_err(|_| invalid())?;
    match fs::metadata(&candidate) {
        Ok(m) => ensure!(m.is_dir(), "400:Codex 路径必须是目录。"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("400:Codex 目录不存在，请选择已有目录。")
        }
        Err(_) => return Err(invalid()),
    }
    let path = canonical(&candidate).map_err(|_| invalid())?;
    fs::read_dir(&path).map_err(|_| invalid())?;
    for key in ["sessions", "archived_sessions", "logs_2.sqlite"] {
        let p = path.join(key);
        let m = match fs::metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(invalid()),
        };
        let file = key == "logs_2.sqlite";
        ensure!(if file {m.is_file()}else{m.is_dir()},"400:Codex 目录结构无效：sessions 和 archived_sessions 必须是目录，logs_2.sqlite 必须是文件。");
        if file {
            fs::File::open(p).map_err(|_| invalid())?;
        } else {
            fs::read_dir(p).map_err(|_| invalid())?;
        }
    }
    Ok(path)
}
