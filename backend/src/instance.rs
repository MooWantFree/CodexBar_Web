use anyhow::{bail, Result};
use fs2::FileExt;
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub struct Instance {
    _lock: File,
    ready: PathBuf,
}
impl Instance {
    pub fn acquire(dir: &Path, open_page: bool) -> Result<Option<Self>> {
        fs::create_dir_all(dir)?;
        let ready = dir.join(".instance.json");
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(dir.join(".instance.lock"))?;
        if file.metadata()?.len() == 0 {
            file.write_all(&[0])?;
            file.flush()?;
        }
        let start = Instant::now();
        loop {
            match FileExt::try_lock_exclusive(&file) {
                Ok(()) => {
                    if let Err(err) = fs::remove_file(&ready) {
                        if err.kind() != ErrorKind::NotFound {
                            return Err(err.into());
                        }
                    }
                    return Ok(Some(Self { _lock: file, ready }));
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.raw_os_error() == Some(33) => {}
                Err(e) => return Err(e.into()),
            }
            if let Some(url) = fs::read(&ready)
                .ok()
                .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
                .and_then(|v| {
                    v["url"]
                        .as_str()
                        .filter(|s| s.starts_with("http://"))
                        .map(str::to_owned)
                })
            {
                if open_page {
                    open::that_detached(url)?
                }
                return Ok(None);
            }
            if start.elapsed() >= Duration::from_secs(30) {
                bail!("已有实例仍在启动或退出，请稍后重试。")
            }
            std::thread::sleep(Duration::from_millis(100))
        }
    }
    pub fn publish(&self, url: &str) -> Result<()> {
        let temp = self.ready.with_extension("tmp");
        fs::write(
            &temp,
            json!({"pid":std::process::id(),"url":url}).to_string(),
        )?;
        fs::rename(temp, &self.ready)?;
        Ok(())
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.ready);
    }
}

pub fn bind(host: &str, preferred: u16) -> Result<(TcpListener, String)> {
    for port in std::iter::once(preferred).chain((20001..=u16::MAX).filter(|p| *p != preferred)) {
        match TcpListener::bind((host, port)) {
            Ok(listener) => {
                listener.set_nonblocking(true)?;
                let host = match host {
                    "0.0.0.0" => "127.0.0.1".into(),
                    "::" => "[::1]".into(),
                    v if v.contains(':') => format!("[{v}]"),
                    v => v.to_owned(),
                };
                let url = format!("http://{host}:{}", listener.local_addr()?.port());
                return Ok((listener, url));
            }
            Err(e) if matches!(e.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied) => {
                continue
            }
            Err(e) => return Err(e.into()),
        }
    }
    bail!("无法绑定端口 {preferred}，且 20001–65535 没有可用端口。")
}

pub fn scan_guard(dir: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .read(true)
        .open(dir.join(".scan.lock"))?;
    FileExt::lock_exclusive(&file)?;
    Ok(file)
}
