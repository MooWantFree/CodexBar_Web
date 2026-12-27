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
        Self::acquire_for(dir, open_page, false)
    }

    pub fn acquire_gui(dir: &Path) -> Result<Option<Self>> {
        Self::acquire_for(dir, true, true)
    }

    fn acquire_for(dir: &Path, open_page: bool, gui: bool) -> Result<Option<Self>> {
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
            if let Some(info) = fs::read(&ready)
                .ok()
                .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
            {
                if info["gui"] == true {
                    fs::write(dir.join(".gui-activate"), [])?;
                    return Ok(None);
                }
                if let Some(url) = info["url"].as_str().filter(|s| s.starts_with("http://")) {
                    if gui {
                        bail!("该数据目录已有 Web 服务运行，请先退出旧服务。")
                    }
                    if open_page {
                        open::that_detached(url.to_owned())?
                    }
                    return Ok(None);
                }
            }
            if start.elapsed() >= Duration::from_secs(30) {
                bail!("已有实例仍在启动或退出，请稍后重试。")
            }
            std::thread::sleep(Duration::from_millis(100))
        }
    }
    pub fn publish_gui(&self) -> Result<()> {
        self.publish_info(json!({"pid": std::process::id(), "gui": true}))
    }

    pub fn publish(&self, url: &str) -> Result<()> {
        self.publish_info(json!({"pid":std::process::id(),"url":url}))
    }
    fn publish_info(&self, info: Value) -> Result<()> {
        let temp = self.ready.with_extension("tmp");
        fs::write(&temp, info.to_string())?;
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
