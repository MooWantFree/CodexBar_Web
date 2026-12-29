//! Keep the old process alive as a supervisor after GPUI, SQLite and the
//! single-instance lock have shut down. Renaming the running image (including
//! on Windows) avoids overwriting it in place or launching a shell script.
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;

#[cfg(test)]
mod tests;
pub(super) const MAX_SIZE: u64 = 256 * 1024 * 1024;

pub(super) fn hash(path: &Path) -> Result<String> {
    let mut digest = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

pub struct Staged {
    dir: tempfile::TempDir,
    sha256: String,
}

impl Staged {
    fn new(exe: &Path, sha256: String) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix(".codex-update-")
            .tempdir_in(exe.parent().context("No application directory")?)?;
        Ok(Self { dir, sha256 })
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("download")
    }

    fn verify(&self) -> Result<()> {
        ensure!(
            self.path().symlink_metadata()?.is_file() && hash(&self.path())? == self.sha256,
            "Downloaded executable failed SHA-256 verification"
        );
        Ok(())
    }

    fn replace(&self, exe: &Path, launch: impl FnOnce() -> Result<()>) -> Result<()> {
        // Recheck after the potentially long interval waiting for user consent.
        self.verify()?;
        let mut backup = exe.as_os_str().to_owned();
        backup.push(".update-backup");
        let backup = PathBuf::from(backup);
        fs::rename(exe, &backup).context("Could not back up the running application")?;
        let result = fs::rename(self.path(), exe)
            .map_err(anyhow::Error::from)
            .and_then(|()| launch());
        if let Err(err) = result {
            fs::rename(&backup, exe).with_context(|| {
                format!(
                    "Cannot restore {} after {err:#}. Backup saved at {}",
                    exe.display(),
                    backup.display()
                )
            })?;
            return Err(err.context("Update failed. Restored previous version"));
        }
        Ok(())
    }

    pub fn install(self, data: &Path) -> Result<()> {
        let exe = std::env::current_exe()?;
        let launch = || Command::new(&exe).args(std::env::args_os().skip(1)).spawn();
        let result = self.replace(&exe, || {
            let mut child = launch()?;
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(30) {
                if let Some(status) = child.try_wait()? {
                    if !status.success() {
                        bail!("New application exited with {status}");
                    }
                    break;
                }
                let ready = fs::read(data.join(".instance.json"))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
                if ready.is_some_and(|v| v["gui"] == true && v["pid"] == child.id()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            // A slow startup might be migrating the database. Do not interrupt it.
            Ok(())
        });
        if result.is_err() && exe.is_file() {
            let _ = launch();
        }
        result
    }
}

pub(super) async fn stage(
    mut response: reqwest::Response,
    expected: Option<u64>,
    sha256: String,
    progress: impl Fn(u8),
) -> Result<Staged> {
    let length = response.content_length();
    if let (Some(expected), Some(actual)) = (expected, length) {
        ensure!(expected == actual, "Unexpected download size");
    }
    let size = expected.or(length);
    let limit = size.unwrap_or(MAX_SIZE);
    ensure!((1..=MAX_SIZE).contains(&limit), "Invalid release size");
    let staged = Staged::new(&std::env::current_exe()?, sha256)?;
    let mut out = tokio::fs::File::create_new(staged.path()).await?;
    let mut bytes = 0;
    let mut last = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        bytes += chunk.len() as u64;
        ensure!(bytes <= limit, "Download exceeds expected size");
        out.write_all(&chunk).await?;
        if let Some(percent) = size.map(|n| (bytes * 100 / n) as u8)
            && percent != last
        {
            progress(percent);
            last = percent;
        }
    }
    ensure!(
        bytes > 0 && size.is_none_or(|n| n == bytes),
        "Incomplete download"
    );
    if last != 100 {
        progress(100);
    }
    out.flush().await?;
    out.sync_all().await?;
    drop(out);
    tokio::task::spawn_blocking(move || {
        staged.verify()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(staged.path(), fs::Permissions::from_mode(0o755))?;
        }
        Ok(staged)
    })
    .await?
}
