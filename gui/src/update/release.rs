//! Only the signed list may authorize installation. Never trust a download
//! URL, a version label or an executable path from the API or local cache.
use super::{Options, install};
use anyhow::{Context, Result, bail, ensure};
use codex_report::{db, quota, service::State};
use minisign_verify::{PublicKey, Signature};
use reqwest::{Client, Response, Url, redirect::Policy};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};

#[cfg(test)]
mod tests;

const REPO: &str = "MooWantFree/CodexBar_Web";
const SUMS: &str = "SHA256SUMS.txt";
const SIGNATURE: &str = "SHA256SUMS.txt.minisig";
const CACHE: &str = "update-check.json";
pub(super) const DAY: i64 = 86400;
pub(super) const VERSION: &str = env!("CARGO_PKG_VERSION");
const PUBLIC_KEY: Option<&str> = option_env!("UPDATE_PUBLIC_KEY");
pub(super) const BUILD: Option<&str> = option_env!("UPDATE_BUILD");

pub(super) fn platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("codex-report-gui-windows-x86_64.exe"),
        ("linux", "x86_64") => Some("codex-report-gui-linux-x86_64"),
        _ => None,
    }
}

pub(super) fn page(tag: &str) -> String {
    format!("https://github.com/{REPO}/releases/tag/{tag}")
}

fn asset_url(tag: &str, name: &str) -> String {
    format!("https://github.com/{REPO}/releases/download/{tag}/{name}")
}

fn allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "api.github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        )
}

async fn client(service: &State) -> Result<Client> {
    ensure!(!service.config.offline, "offline");
    let service = service.clone();
    let saved = tokio::task::spawn_blocking(move || {
        db::metadata(&service.connection()?, "settings.proxy_url")
    })
    .await??;
    let mut builder = Client::builder()
        .https_only(true)
        .user_agent(concat!("codex-report-gui/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .redirect(Policy::custom(|next| {
            if next.previous().len() < 5 && allowed(next.url()) {
                next.follow()
            } else {
                next.error("Unexpected release redirect")
            }
        }));
    if let Some(proxy) = quota::validate_proxy_url(saved.as_deref())? {
        // Explicit settings take precedence over system proxies and NO_PROXY.
        builder = builder.no_proxy().proxy(reqwest::Proxy::all(proxy)?);
    }
    Ok(builder.build()?)
}

async fn request(client: &Client, url: String, timeout: u64) -> Result<Response> {
    let url = Url::parse(&url)?;
    ensure!(allowed(&url), "Invalid release URL");
    let response = client
        .get(url)
        .timeout(Duration::from_secs(timeout))
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "GitHub HTTP {}",
        response.status()
    );
    Ok(response)
}

async fn text(client: &Client, url: String, limit: usize) -> Result<String> {
    let mut response = request(client, url, 25).await?;
    let mut body = Vec::new();
    while let Some(block) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            body.len() + block.len() <= limit,
            "Release metadata too large"
        );
        body.extend_from_slice(&block);
    }
    Ok(String::from_utf8(body)?)
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    body: Option<String>,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

fn version(tag: &str) -> Option<Version> {
    let v = Version::parse(tag.strip_prefix('v')?).ok()?;
    v.build.is_empty().then_some(v)
}

fn select(json: &str, previews: bool) -> Result<Option<Release>> {
    let releases: Vec<Release> = if previews {
        serde_json::from_str(json)?
    } else {
        vec![serde_json::from_str(json)?]
    };
    Ok(releases
        .into_iter()
        .filter_map(|r| {
            let v = version(&r.tag_name)?;
            (!r.draft && (previews || (!r.prerelease && v.pre.is_empty()))).then_some((v, r))
        })
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, r)| r))
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    at: i64,
    previews: bool,
    tag: String,
    notes: String,
    manifest: Option<Manifest>,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    sums: String,
    signature: String,
    size: u64,
    digest: Option<String>,
}

pub(super) struct Offer {
    pub tag: String,
    pub notes: String,
    pub file: Option<Download>,
}

#[derive(Clone)]
pub(super) struct Download {
    tag: String,
    size: u64,
    sha256: String,
    pub build: String,
}

fn build_number(value: &str) -> Result<(u64, u64)> {
    let (run, attempt) = value.split_once('.').context("Invalid build")?;
    Ok((run.parse()?, attempt.parse()?))
}

impl Manifest {
    fn verify(&self, key: &str, tag: &str, asset: &str) -> Result<(String, (u64, u64))> {
        let signature = Signature::decode(&self.signature)?;
        PublicKey::from_base64(key.trim())?.verify(self.sums.as_bytes(), &signature, false)?;
        let build = signature
            .trusted_comment()
            .strip_prefix(&format!("codex-report-gui {tag} "))
            .context("Wrong signed release")?;
        let mut hashes = self.sums.lines().filter_map(|line| {
            let (hash, name) = line.split_once("  ")?;
            (name == asset).then_some(hash)
        });
        let hash = hashes.next().context("Missing platform checksum")?;
        ensure!(
            hashes.next().is_none()
                && hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid platform checksum"
        );
        if let Some(digest) = &self.digest {
            ensure!(
                digest == &format!("sha256:{hash}"),
                "Release changed during publication"
            );
        }
        ensure!(
            (1..=256 * 1024 * 1024).contains(&self.size),
            "Invalid release size"
        );
        Ok((hash.to_owned(), build_number(build)?))
    }
}

impl Snapshot {
    fn fresh(&self, options: Options, now: i64) -> bool {
        self.previews == options.previews && (0..DAY).contains(&now.saturating_sub(self.at))
    }

    fn offer(
        self,
        key: Option<&str>,
        current: &str,
        build: Option<&str>,
        exe: &Path,
    ) -> Result<Option<Offer>> {
        let remote = version(&self.tag).context("Invalid release version")?;
        let local = Version::parse(current)?;
        if remote < local || (!self.previews && !remote.pre.is_empty()) {
            return Ok(None);
        }
        let file = match (
            self.manifest,
            key.filter(|k| !k.trim().is_empty()),
            platform(),
        ) {
            (Some(m), Some(key), Some(name)) => {
                let (sha256, revision) = m.verify(key, &self.tag, name)?;
                if remote == local {
                    if let Some(id) = build
                        && revision < build_number(id)?
                    {
                        return Ok(None);
                    }
                    if install::hash(exe)? == sha256 {
                        return Ok(None);
                    }
                }
                Some(Download {
                    tag: self.tag.clone(),
                    size: m.size,
                    sha256,
                    build: format!("{}.{}", revision.0, revision.1),
                })
            }
            // A source build without a pinned key can only open the release page.
            _ if remote > local => None,
            _ => return Ok(None),
        };
        Ok(Some(Offer {
            tag: self.tag,
            notes: self.notes,
            file,
        }))
    }
}

async fn fetch(client: &Client, previews: bool, now: i64) -> Result<Snapshot> {
    let suffix = if previews { "?per_page=100" } else { "/latest" };
    let url = format!("https://api.github.com/repos/{REPO}/releases{suffix}");
    let json = text(client, url, 8 * 1024 * 1024).await?;
    let release = select(&json, previews)?.context("No compatible GitHub release")?;
    let mut snap = Snapshot {
        at: now,
        previews,
        tag: release.tag_name,
        notes: release
            .body
            .unwrap_or_default()
            .trim()
            .chars()
            .take(8192)
            .collect(),
        manifest: None,
    };
    if version(&snap.tag).unwrap() < Version::parse(VERSION)? {
        return Ok(snap);
    }
    let Some(name) = platform() else {
        return Ok(snap);
    };
    let find = |name: &str| release.assets.iter().find(|a| a.name == name);
    if PUBLIC_KEY.is_some_and(|k| !k.trim().is_empty()) {
        let asset = find(name).context("Missing executable")?;
        if find(SUMS).is_none() || find(SIGNATURE).is_none() {
            bail!("Unsigned or incomplete release");
        }
        snap.manifest = Some(Manifest {
            sums: text(client, asset_url(&snap.tag, SUMS), 16384).await?,
            signature: text(client, asset_url(&snap.tag, SIGNATURE), 4096).await?,
            size: asset.size,
            digest: asset.digest.clone(),
        });
    }
    Ok(snap)
}

pub(super) async fn check(
    service: &State,
    options: Options,
    manual: bool,
) -> Result<(Option<Offer>, i64, bool)> {
    ensure!(!service.config.offline, "offline");
    let path = service.config.data.join(CACHE);
    let now = chrono::Utc::now().timestamp();
    let cached = if !manual
        && tokio::fs::metadata(&path)
            .await
            .is_ok_and(|m| m.len() < 131072)
    {
        tokio::fs::read(&path)
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<Snapshot>(&b).ok())
            .filter(|snap| snap.fresh(options, now))
    } else {
        None
    };
    let (snapshot, save) = match cached {
        Some(snapshot) => (snapshot, None),
        None => {
            let snapshot = fetch(&client(service).await?, options.previews, now).await?;
            let bytes = serde_json::to_vec(&snapshot)?;
            (snapshot, Some(bytes))
        }
    };
    let next_check = snapshot.at + DAY;
    let offer = tokio::task::spawn_blocking(move || {
        snapshot.offer(PUBLIC_KEY, VERSION, BUILD, &std::env::current_exe()?)
    })
    .await??;
    let fresh = save.is_some();
    if let Some(bytes) = save {
        let tmp = path.with_extension("tmp");
        if tokio::fs::write(&tmp, bytes).await.is_ok() {
            let _ = tokio::fs::rename(tmp, path).await;
        }
    }
    Ok((offer, next_check, fresh))
}

pub(super) async fn download(
    service: &State,
    file: Download,
    progress: impl Fn(u8),
) -> Result<install::Staged> {
    let client = client(service).await?;
    let name = platform().context("Unsupported platform")?;
    let response = request(&client, asset_url(&file.tag, name), 300).await?;
    install::stage(response, file.size, file.sha256, progress).await
}
