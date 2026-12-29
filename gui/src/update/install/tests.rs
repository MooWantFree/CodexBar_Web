use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

fn fixture(exe: &Path) -> Result<Staged> {
    fs::write(exe, "old")?;
    let staged = Staged::new(exe, format!("{:x}", Sha256::digest(b"new")))?;
    fs::write(staged.path(), "new")?;
    Ok(staged)
}

#[test]
fn changed_download_is_rejected_before_touching_the_running_copy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let exe = dir.path().join("report.exe");
    let staged = fixture(&exe)?;
    staged.verify()?;
    fs::write(staged.path(), "bad")?;
    assert!(staged.replace(&exe, || panic!("must not launch")).is_err());
    assert_eq!(fs::read(exe)?, b"old");
    Ok(())
}

#[test]
fn failed_launch_restores_backup_and_keeps_settings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let exe = dir.path().join("用户 renamed.exe");
    let prefs = dir.path().join("desktop.json");
    fs::write(&prefs, "{}")?;
    let staged = fixture(&exe)?;
    let result = staged.replace(&exe, || {
        assert_eq!(fs::read(&exe)?, b"new");
        bail!("simulated startup failure")
    });
    assert!(result.is_err());
    assert_eq!(fs::read(&exe)?, b"old");
    assert_eq!(fs::read(&prefs)?, b"{}");
    assert!(!dir.path().join("用户 renamed.exe.update-backup").exists());
    Ok(())
}

#[test]
fn replacement_works_while_the_old_executable_is_running() -> Result<()> {
    // Run a copy of this test binary from a disposable directory. Never
    // replace the executable in Cargo's target directory.
    let dir = tempfile::tempdir()?;
    let exe = dir.path().join("running copy.exe");
    fs::copy(std::env::current_exe()?, &exe)?;
    let old = hash(&exe)?;
    let staged = Staged::new(&exe, format!("{:x}", Sha256::digest(b"new")))?;
    fs::write(staged.path(), "new")?;
    let mut child = Command::new(&exe)
        .arg("--exact")
        .arg("update::install::tests::wait_for_parent")
        .arg("--ignored")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()?;
    assert!(child.try_wait()?.is_none());
    let result = staged.replace(&exe, || {
        assert!(child.try_wait()?.is_none());
        assert_eq!(fs::read(&exe)?, b"new");
        Ok(())
    });
    drop(child.stdin.take());
    assert!(child.wait()?.success());
    result?;
    assert_eq!(
        hash(&dir.path().join("running copy.exe.update-backup"))?,
        old
    );
    Ok(())
}

#[test]
#[ignore = "subprocess helper for the live executable test"]
fn wait_for_parent() {
    let _ = std::io::stdin().read(&mut [0]);
}

#[test]
fn bounded_stream_rejects_truncation_extra_bytes_and_bad_sha256() -> Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    for (body, expected, length, valid) in [
        ("ne", Some(3), Some(2), false),
        ("new!", Some(3), Some(4), false),
        ("bad", Some(3), Some(3), false),
        ("new", Some(3), Some(3), true),
        ("new", None, Some(3), true),
        ("new", None, None, true),
        ("bad", None, None, false),
        ("", None, None, false),
        ("new", None, Some(MAX_SIZE + 1), false),
        ("ne", Some(3), None, false),
        ("new!", Some(3), None, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = thread::spawn(move || -> Result<()> {
            let (mut stream, _) = listener.accept()?;
            let _ = stream.read(&mut [0; 1024])?;
            let header = length
                .map(|n| format!("Content-Length: {n}\r\n"))
                .unwrap_or_default();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\n{header}Connection: close\r\n\r\n{body}"
            )?;
            Ok(())
        });
        rt.block_on(async {
            let response = reqwest::Client::builder()
                .no_proxy()
                .build()?
                .get(format!("http://{addr}"))
                .send()
                .await?;
            let progress = std::cell::Cell::new(0);
            let staged = stage(
                response,
                expected,
                format!("{:x}", Sha256::digest(b"new")),
                |p| progress.set(p),
            )
            .await;
            assert_eq!(staged.is_ok(), valid);
            if let Ok(staged) = staged {
                assert_eq!(progress.get(), 100);
                let path = staged.path();
                assert_eq!(fs::read(&path)?, b"new");
                drop(staged);
                assert!(!path.exists());
            }
            Ok::<_, anyhow::Error>(())
        })?;
        server.join().unwrap()?;
    }
    Ok(())
}
