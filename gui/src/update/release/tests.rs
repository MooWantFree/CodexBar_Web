use super::*;
use codex_report::{config::Config, service};
use serde_json::json;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
};

// Signed using a disposable test key, Minisign 0.12 and LF line endings.
const KEY: &str = "RWQebcyogUKMRYtXzx8d9fx9EGUS06DfWvHNS4ihlvWikYKwy90wmyMM";
const HASH: &str = "11507a0e2f5e69d5dfa40a62a1bd7b6ee57e6bcd85c67c9b8431b36fff21c437";
const SIG: &str = "untrusted comment: signature from minisign secret key
RUQebcyogUKMRVWKbhGTvlCh88g+tXKFjwIzTiVNO7TtMD0KR7ineicoZOERiK8+vDdk1OH8b3Sf7Sof0zrE06aQFxUZtMVq9Ak=
trusted comment: codex-report-gui v0.0.1 42.2
Wb6X9pGdEcBYF4/AgalnAzVsSG7w2rPu3s3hULKSMlf5yP1Zi5WAyvszahg7azeLsNKBdf2fOXUyxVzsTC2cBA==
";

fn sample() -> Snapshot {
    Snapshot {
        at: 100,
        previews: false,
        tag: "v0.0.1".into(),
        notes: "changes".into(),
        manifest: Some(Manifest {
            sums: format!(
                "{HASH}  codex-report-gui-windows-x86_64.exe\n{HASH}  codex-report-gui-linux-x86_64\n"
            ),
            signature: SIG.into(),
            size: Some(3),
            digest: Some(format!("sha256:{HASH}")),
        }),
    }
}

#[test]
fn semver_selection_ignores_drafts_invalid_tags_and_unwanted_previews() -> Result<()> {
    let release = |tag: &str, draft, prerelease| {
        json!({
            "tag_name":tag, "draft":draft, "prerelease":prerelease, "assets":[]
        })
    };
    let rc = release("v0.0.10-rc.2", false, true);
    let list = json!([
        release("v0.0.9", false, false),
        rc,
        release("v0.0.10-rc.10", false, true),
        release("v1.0.0", true, false),
        release("../../other", false, false)
    ]);
    assert_eq!(
        select(&list.to_string(), true)?.unwrap().tag_name,
        "v0.0.10-rc.10"
    );
    assert!(select(&rc.to_string(), false)?.is_none());
    assert!(select(&release("v1.0.0-rc.1", false, false).to_string(), false)?.is_none());
    assert!(select(&release("v1.0.0", false, false).to_string(), false)?.is_some());
    Ok(())
}

#[test]
fn automatic_cache_expires_and_never_crosses_channels() {
    let options: Options = serde_json::from_str("{}").unwrap();
    assert!(options.auto && !options.previews);
    assert!(sample().fresh(options, 100 + DAY - 1));
    assert!(!sample().fresh(options, 100 + DAY));
    assert!(!sample().fresh(options, 99));
    assert!(!sample().fresh(
        Options {
            previews: true,
            ..options
        },
        100
    ));
}

#[test]
fn same_tag_only_changed_binary_is_offered_and_never_downgrades() -> Result<()> {
    if platform().is_none() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let exe = dir.path().join("app");
    fs::write(&exe, "old")?;
    let offer = |v, build| sample().offer(Some(KEY), v, Some(build), &exe);
    let changed = offer("0.0.1", "42.1")?.unwrap();
    assert_eq!(changed.file.unwrap().sha256, HASH);
    assert!(offer("0.0.1", "43.1")?.is_none());
    assert!(offer("0.0.2", "41.1")?.is_none());
    assert!(offer("0.0.1-rc.1", "42.1")?.is_some());
    assert!(
        sample()
            .offer(None, "0.0.0", None, &exe)?
            .unwrap()
            .file
            .is_none()
    );
    fs::write(&exe, "new")?;
    let mut edited = sample();
    edited.notes.push_str(" updated notes");
    assert!(
        edited
            .offer(Some(KEY), "0.0.1", Some("41.1"), &exe)?
            .is_none()
    );
    assert!(offer("0.0.1", "42.2")?.is_none());
    Ok(())
}

#[test]
fn latest_signed_assets_identify_a_rebuild_without_api_metadata() -> Result<()> {
    let mut manifest = sample().manifest.unwrap();
    manifest.size = None;
    manifest.digest = None;
    let snap = Snapshot::stable(manifest, KEY, 123)?;
    assert_eq!(snap.tag, "v0.0.1");
    assert!(!snap.previews);
    let mut cached: Snapshot = serde_json::from_slice(&serde_json::to_vec(&snap)?)?;
    if platform().is_some() {
        let dir = tempfile::tempdir()?;
        let exe = dir.path().join("app");
        fs::write(&exe, "old")?;
        let offer = cached
            .offer(Some(KEY), "0.0.1", Some("42.1"), &exe)?
            .unwrap();
        let file = offer.file.unwrap();
        assert_eq!(file.build, "42.2");
        assert_eq!(file.sha256, HASH);
        assert_eq!(file.size, None);
        fs::write(&exe, "new")?;
        assert!(
            cached
                .offer(Some(KEY), "0.0.1", Some("42.2"), &exe)?
                .is_none()
        );
        cached.tag = "v0.0.2".into();
        assert!(cached.offer(Some(KEY), "0.0.1", None, &exe).is_err());
    }
    let mut tampered = cached.manifest.unwrap();
    tampered.signature = SIG.replace("v0.0.1", "v0.0.2");
    assert!(Snapshot::stable(tampered, KEY, 124).is_err());
    Ok(())
}

#[test]
fn signature_binds_both_platforms_tag_build_and_github_digest() -> Result<()> {
    let win = "codex-report-gui-windows-x86_64.exe";
    let linux = "codex-report-gui-linux-x86_64";
    let mut manifest = sample().manifest.unwrap();
    for name in [win, linux] {
        assert_eq!(
            manifest.verify(KEY, "v0.0.1", name)?,
            (HASH.into(), (42, 2))
        );
    }
    assert!(manifest.verify(KEY, "v0.0.2", win).is_err());
    assert!(manifest.verify(KEY, "v0.0.1", "other").is_err());
    manifest.signature = SIG.replace("42.2", "43.2");
    assert!(manifest.verify(KEY, "v0.0.1", win).is_err());
    manifest.signature = SIG.into();
    manifest.digest = Some("sha256:other".into());
    assert!(manifest.verify(KEY, "v0.0.1", win).is_err());
    manifest.digest = None;
    manifest.sums.push('\n');
    assert!(manifest.verify(KEY, "v0.0.1", win).is_err());
    Ok(())
}

#[test]
fn redirects_are_limited_to_https_release_hosts() {
    for blocked in [
        "http://github.com/file",
        "https://github.com.example.com/",
        "https://cdn.example.com/",
        "https://user@github.com/",
        "https://github.com:8443/",
    ] {
        assert!(!allowed(&Url::parse(blocked).unwrap()));
    }
    assert!(allowed(
        &Url::parse("https://release-assets.githubusercontent.com/x").unwrap()
    ));
}

fn isolated_service(dir: &Path, offline: bool) -> Result<State> {
    let cfg = Config {
        home: dir.join("home"),
        data: dir.join("data"),
        offline,
        timezone: "UTC".into(),
        scan_minutes: 0,
        explicit_home: true,
    };
    let (cfg, _db) = service::initialize(cfg)?;
    Ok(service::Service::new(cfg))
}

fn proxy(service: &State) -> Result<TcpListener> {
    let proxy = TcpListener::bind("127.0.0.1:0")?;
    service.set_proxy(
        &service.connection()?,
        Some(&proxy.local_addr()?.to_string()),
    )?;
    Ok(proxy)
}

#[test]
fn saved_proxy_covers_api_checksums_signature_download_and_redirects() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let service = isolated_service(dir.path(), false)?;
    let rt = tokio::runtime::Runtime::new()?;
    let file = Download {
        build: "42.2".into(),
        tag: "v0.0.1".into(),
        size: Some(3),
        sha256: HASH.into(),
    };
    for (i, host) in [
        "api.github.com",
        "github.com",
        "github.com",
        "github.com",
        "release-assets.githubusercontent.com",
        "github.com",
        "github.com",
        "api.github.com",
    ]
    .into_iter()
    .enumerate()
    {
        // Change the saved port before each operation. Reject every tunnel:
        // no request should fall back to a direct connection.
        let listener = proxy(&service)?;
        let handle = thread::spawn(move || -> Result<String> {
            listener.set_nonblocking(true)?;
            let start = std::time::Instant::now();
            loop {
                if let Ok((mut stream, _)) = listener.accept() {
                    stream.set_nonblocking(false)?;
                    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                    let mut first = String::new();
                    BufReader::new(&stream).read_line(&mut first)?;
                    stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")?;
                    return Ok(first);
                }
                ensure!(start.elapsed() < Duration::from_secs(5), "No proxy request");
                thread::sleep(Duration::from_millis(5));
            }
        });
        rt.block_on(async {
            match i {
                0 => assert!(
                    check(
                        &service,
                        Options {
                            previews: true,
                            ..Options::default()
                        },
                        true
                    )
                    .await
                    .is_err()
                ),
                3 => assert!(download(&service, file.clone(), |_| {}).await.is_err()),
                7 => assert!(
                    optional_notes(&client(&service).await?, &file.tag)
                        .await
                        .is_none()
                ),
                _ => {
                    let url = match i {
                        1 => asset_url(&file.tag, SUMS),
                        2 => asset_url(&file.tag, SIGNATURE),
                        4 => format!("https://{host}/asset"),
                        5 => latest_asset_url(SUMS),
                        6 => latest_asset_url(SIGNATURE),
                        _ => unreachable!(),
                    };
                    assert!(request(&client(&service).await?, url, 5).await.is_err());
                }
            }
            Ok::<_, anyhow::Error>(())
        })?;
        assert!(
            handle
                .join()
                .unwrap()?
                .starts_with(&format!("CONNECT {host}:443 "))
        );
    }
    Ok(())
}

#[test]
fn offline_blocks_network_and_an_automatic_cache_hit_needs_no_proxy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = tokio::runtime::Runtime::new()?;
    for offline in [true, false] {
        let service = isolated_service(dir.path(), offline)?;
        let listener = proxy(&service)?;
        listener.set_nonblocking(true)?;
        let mut snap = sample();
        snap.at = chrono::Utc::now().timestamp();
        snap.tag = "v0.0.0".into();
        fs::write(service.config.data.join(CACHE), serde_json::to_vec(&snap)?)?;
        let result = rt.block_on(check(&service, Options::default(), offline));
        if offline {
            assert!(result.is_err());
            assert!(rt.block_on(client(&service)).is_err());
        } else {
            assert!(result?.0.is_none());
        }
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    Ok(())
}
