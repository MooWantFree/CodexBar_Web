//! Read-only Codex app-server client. Credentials stay with the CLI.
//! Neither child output nor unfiltered account responses may reach the API.
use super::{account_key, empty, normalize, number, text, values};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

const TIMEOUT: Duration = Duration::from_secs(30);
type Result<T> = std::result::Result<T, Failure>;

struct Failure(&'static str, &'static str);
impl Failure {
    fn public(&self) -> Value {
        let mut v = empty(self.1);
        v["error_code"] = json!(self.0);
        v
    }
}
const CLOSED: Failure = Failure(
    "unavailable",
    "Codex 额度连接已中断，请检查 CLI 和登录状态。",
);
const TIMED_OUT: Failure = Failure("timeout", "读取 Codex 额度超时，请稍后刷新。");

fn process(parts: &[PathBuf]) -> Command {
    let mut cmd = Command::new(&parts[0]);
    cmd.args(&parts[1..]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

fn stop(child: &mut Child, timeout: Duration) -> bool {
    let until = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn proxy_environment(command: &mut Command, proxy: &str) {
    const NAMES: [&str; 6] = [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "WS_PROXY",
        "WSS_PROXY",
        "NO_PROXY",
    ];
    for name in env::vars_os().map(|(name, _)| name) {
        if NAMES.contains(&name.to_string_lossy().to_ascii_uppercase().as_str()) {
            command.env_remove(name);
        }
    }
    for name in NAMES {
        let value = if name == "NO_PROXY" {
            "localhost,127.0.0.1,::1"
        } else {
            proxy
        };
        command.env(name, value);
        if !cfg!(windows) {
            command.env(name.to_lowercase(), value);
        }
    }
}

struct Rpc {
    child: Child,
    receiver: Receiver<Value>,
    pending: Arc<AtomicU64>,
    deadline: Instant,
    id: u64,
}

impl Drop for Rpc {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        stop(&mut self.child, Duration::from_secs(1));
    }
}

impl Rpc {
    fn start(parts: &[PathBuf], home: &Path, proxy: Option<&str>) -> Result<Self> {
        let mut cmd = process(parts);
        cmd.env("CODEX_HOME", home)
            .args(["-s", "read-only", "-a", "never"]);
        if let Some(proxy) = proxy {
            proxy_environment(&mut cmd, proxy);
            cmd.args(["-c", "features.respect_system_proxy=false"]);
        }
        cmd.arg("app-server");
        Self::launch(cmd)
    }

    fn launch(mut cmd: Command) -> Result<Self> {
        let deadline = Instant::now() + TIMEOUT;
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Failure("unavailable", "无法启动 Codex CLI，请检查可执行文件路径。"))?;
        let reader = child.stdout.take().expect("piped stdout");
        let (send, receiver) = mpsc::sync_channel(1);
        let pending = Arc::new(AtomicU64::new(0));
        let mut rpc = Self {
            child,
            receiver,
            pending: pending.clone(),
            deadline,
            id: 0,
        };
        thread::Builder::new()
            .name("quota-rpc".into())
            .spawn(move || {
                for line in BufReader::new(reader)
                    .lines()
                    .map_while(std::result::Result::ok)
                {
                    let Ok(message) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    // Drop notifications, stale responses and duplicate IDs even
                    // when the connection is idle between two samples.
                    let Some(id) = message["id"].as_u64().filter(|v| *v != 0) else {
                        continue;
                    };
                    if message.get("method").is_none()
                        && pending
                            .compare_exchange(id, 0, Ordering::Relaxed, Ordering::Relaxed)
                            .is_ok()
                        && send.send(message).is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|_| CLOSED)?;
        rpc.request(
            "initialize",
            json!({"clientInfo":{"name":"codex_token_report","version":env!("CARGO_PKG_VERSION")}}),
        )?;
        rpc.send(&json!({"method":"initialized","params":{}}))?;
        Ok(rpc)
    }

    fn send(&mut self, value: &Value) -> Result<()> {
        let stream = self.child.stdin.as_mut().ok_or(CLOSED)?;
        writeln!(stream, "{value}")
            .and_then(|_| stream.flush())
            .map_err(|_| CLOSED)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        self.pending.store(self.id, Ordering::Relaxed);
        self.send(&json!({"id":self.id,"method":method,"params":params}))?;
        loop {
            let remaining = self
                .deadline
                .checked_duration_since(Instant::now())
                .ok_or(TIMED_OUT)?;
            let message = self.receiver.recv_timeout(remaining).map_err(|e| match e {
                RecvTimeoutError::Timeout => TIMED_OUT,
                RecvTimeoutError::Disconnected => CLOSED,
            })?;
            if message["id"].as_u64() != Some(self.id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                let detail = error["message"].as_str().unwrap_or("").to_lowercase();
                let auth = [
                    "401",
                    "unauthorized",
                    "token expired",
                    "token has expired",
                    "authentication required",
                    "invalid access token",
                ]
                .iter()
                .any(|s| detail.contains(s));
                return Err(Failure(
                    if auth { "authentication" } else { "rpc_error" },
                    "Codex 无法读取额度，请检查 ChatGPT 登录状态或稍后重试。",
                ));
            }
            if !message["result"].is_object() {
                return Err(Failure(
                    "unavailable",
                    "Codex 返回的额度格式不兼容，请更新 CLI。",
                ));
            }
            return Ok(message["result"].clone());
        }
    }

    fn account(&mut self, refresh: bool) -> Result<Value> {
        let result = self.request("account/read", json!({"refreshToken":refresh}))?;
        if !result["account"].is_object() {
            return Err(Failure(
                "logged_out",
                "Codex 尚未登录，请先在 Codex 中登录 ChatGPT 账号。",
            ));
        }
        Ok(result["account"].clone())
    }

    fn reading(&mut self, home: &Path) -> Result<Reading> {
        let mut refreshed = false;
        let mut account = match self.account(false) {
            Err(Failure("authentication", _)) => {
                refreshed = true;
                self.account(true)?
            }
            result => result?,
        };
        if matches!(account["type"].as_str(), Some("apiKey" | "amazonBedrock")) {
            let mut v = empty("当前使用 API Key / Bedrock，无法读取订阅额度。");
            v["plan_type"] = json!(if account["type"] == "apiKey" {
                "API Key"
            } else {
                "Amazon Bedrock"
            });
            return Ok((None, v));
        }
        let mut result = self.request("account/rateLimits/read", json!({}));
        if !refreshed && matches!(result, Err(Failure("authentication", _))) {
            result = match self.account(true) {
                Ok(updated) if updated["type"] == "chatgpt" => {
                    account = updated;
                    self.request("account/rateLimits/read", json!({}))
                }
                Ok(_) | Err(Failure("logged_out", _)) => {
                    return Err(Failure("logged_out", "刷新登录后无法识别 ChatGPT 账号。"))
                }
                Err(error) => Err(error),
            };
        }
        let value = match result {
            Ok(response) => normalize(&account, &response),
            Err(error) => {
                let mut v = error.public();
                v["plan_type"] = json!(text(&account["planType"]));
                v
            }
        };
        Ok((account_key(home, &account), value))
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Stamp(SystemTime, u64, Option<SystemTime>);

fn file_stamp(path: &Path) -> Option<Stamp> {
    let meta = path.metadata().ok()?;
    Some(Stamp(
        meta.modified().ok()?,
        meta.len(),
        meta.created().ok(),
    ))
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Candidate {
    parts: Vec<PathBuf>,
    versions: Vec<Option<Stamp>>,
}

fn candidate(parts: Vec<PathBuf>) -> Candidate {
    let versions = parts.iter().map(|p| file_stamp(p)).collect();
    Candidate { parts, versions }
}

fn protocol(candidate: &Candidate) -> Option<u8> {
    // Offline schema inspection. Re-probe only when the installed binary changes.
    let dir = tempfile::tempdir().ok()?;
    let mut child = process(&candidate.parts)
        .args(["app-server", "generate-json-schema", "--out"])
        .arg(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if !stop(&mut child, Duration::from_secs(5)) {
        return None;
    }
    let raw = fs::read(dir.path().join("v2/GetAccountRateLimitsResponse.json")).ok()?;
    let schema: Value = serde_json::from_slice(&raw).ok()?;
    schema["properties"].get("rateLimitResetCredits")?;
    Some(
        if schema["definitions"]["RateLimitResetCreditsSummary"]["properties"]
            .get("credits")
            .is_some()
        {
            2
        } else {
            1
        },
    )
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}

fn path_dirs() -> Vec<PathBuf> {
    env::var_os("PATH")
        .map(|p| env::split_paths(&p).filter(|p| p.is_absolute()).collect())
        .unwrap_or_default()
}

fn parts(path: &Path, dirs: &[PathBuf]) -> Option<Vec<PathBuf>> {
    if !is_executable(path) {
        return None;
    }
    let suffix = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if matches!(suffix.as_str(), "cmd" | "bat" | "ps1") {
        // Never run a shell shim or interpolate command strings.
        if !cfg!(windows) {
            return None;
        }
        let script = path
            .parent()?
            .join("node_modules/@openai/codex/bin/codex.js");
        let node = dirs
            .iter()
            .map(|d| d.join("node.exe"))
            .find(|p| p.is_file())?;
        return script.is_file().then_some(vec![node, script]);
    }
    Some(vec![path.to_owned()])
}

#[cfg(windows)]
fn desktop_windows(base: &Path) -> Vec<PathBuf> {
    let dir = base.join("OpenAI/Codex/bin");
    let mut paths = vec![dir.join("codex.exe")];
    paths.extend(
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|p| p.path().join("codex.exe")),
    );
    paths.retain(|p| p.is_file());
    paths.sort_by_cached_key(|p| std::cmp::Reverse(file_stamp(p).map(|s| s.0)));
    paths
}
fn desktop() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let Some(base) = env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|p| p.join("AppData/Local")))
        else {
            return vec![];
        };
        desktop_windows(&base)
    }
    #[cfg(target_os = "macos")]
    {
        [
            Some(PathBuf::from("/Applications")),
            dirs::home_dir().map(|p| p.join("Applications")),
        ]
        .into_iter()
        .flatten()
        .map(|p| p.join("Codex.app/Contents/Resources/codex"))
        .collect()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        vec![]
    }
}

fn commands() -> Result<Vec<Candidate>> {
    let configured = env::var("CODEX_TOKEN_REPORT_CODEX_BIN").unwrap_or_default();
    discover(&configured, &path_dirs(), desktop)
}

fn discover(
    configured: &str,
    dirs: &[PathBuf],
    desktop: impl FnOnce() -> Vec<PathBuf>,
) -> Result<Vec<Candidate>> {
    let configured = configured.trim().trim_matches('"');
    if !configured.is_empty() {
        let re = regex::Regex::new(r"%([A-Za-z_][A-Za-z0-9_]*)%|\$\{?([A-Za-z_][A-Za-z0-9_]*)\}?")
            .unwrap();
        let path = re.replace_all(configured, |c: &regex::Captures| {
            env::var(c.get(1).or_else(|| c.get(2)).unwrap().as_str())
                .unwrap_or_else(|_| c[0].to_owned())
        });
        let path = Path::new(path.as_ref());
        // A bare command follows PATH. Only an explicit relative path may
        // select an executable in the working directory. Windows npm also
        // installs an extensionless POSIX script next to the native shim.
        let bare = path.components().count() == 1;
        let roots: Vec<_> = if bare {
            dirs.iter()
                .filter(|d| d.is_absolute())
                .map(|d| d.join(path))
                .collect()
        } else {
            vec![path.to_owned()]
        };
        let paths = roots.into_iter().flat_map(|path| {
            if cfg!(windows) && path.extension().is_none() {
                let mut result = vec![
                    path.with_extension("exe"),
                    path.with_extension("cmd"),
                    path.with_extension("bat"),
                    path.with_extension("ps1"),
                ];
                if !bare {
                    result.push(path);
                }
                result
            } else {
                vec![path]
            }
        });
        for path in paths {
            let Ok(path) = crate::config::absolute(&path) else {
                continue;
            };
            if !path.is_file() {
                continue;
            }
            return parts(&path, dirs)
                .map(|v| vec![candidate(v)])
                .ok_or(Failure(
                    "unavailable",
                    "无法使用配置的 Codex CLI，请指定 codex.exe 的路径。",
                ));
        }
        return Err(Failure(
            "unavailable",
            "CODEX_TOKEN_REPORT_CODEX_BIN 指向的文件不存在，请检查路径。",
        ));
    }
    let names: &[&str] = if cfg!(windows) {
        &["codex.exe", "codex.cmd", "codex.bat", "codex.ps1"]
    } else {
        &["codex"]
    };
    let paths = names
        .iter()
        .flat_map(|name| dirs.iter().map(move |dir| dir.join(name)));
    let mut seen = HashSet::new();
    let mut commands = Vec::new();
    for path in paths.chain(desktop()) {
        let Some(parts) = parts(&path, dirs) else {
            continue;
        };
        let identity: Vec<_> = parts
            .iter()
            .map(|p| {
                let s = p
                    .canonicalize()
                    .unwrap_or_else(|_| p.clone())
                    .to_string_lossy()
                    .into_owned();
                if cfg!(windows) {
                    s.to_lowercase()
                } else {
                    s
                }
            })
            .collect();
        if seen.insert(identity) {
            commands.push(candidate(parts));
        }
    }
    if commands.is_empty() {
        return Err(Failure(
            "cli_missing",
            "未找到 Codex CLI。请安装 CLI，或设置 CODEX_TOKEN_REPORT_CODEX_BIN。",
        ));
    }
    Ok(commands)
}

#[derive(PartialEq)]
struct LoginStamp {
    stamp: Stamp,
    file_id: (u64, u128),
}

fn login_stamp(path: &Path) -> Option<LoginStamp> {
    // Atomic login replacement can preserve the size and modification time.
    // Ask Windows only for metadata, never for access to credential bytes.
    #[cfg(windows)]
    let (meta, file_id) = {
        use std::os::windows::fs::OpenOptionsExt;
        let file = fs::OpenOptions::new()
            .read(true)
            .access_mode(0)
            .open(path)
            .ok()?;
        (file.metadata().ok()?, crate::scan::file_id(&file).ok()?)
    };
    #[cfg(unix)]
    let (meta, file_id) = {
        use std::os::unix::fs::MetadataExt;
        let meta = path.metadata().ok()?;
        let id = (meta.dev(), meta.ino() as u128);
        (meta, id)
    };
    #[cfg(not(any(windows, unix)))]
    let (meta, file_id) = (path.metadata().ok()?, (0, 0));
    if !meta.is_file() {
        return None;
    }
    Some(LoginStamp {
        stamp: Stamp(meta.modified().ok()?, meta.len(), meta.created().ok()),
        file_id,
    })
}

#[derive(PartialEq)]
struct Fingerprint {
    command: Candidate,
    auth: LoginStamp,
    config: Option<LoginStamp>,
    proxy: Option<String>,
}
fn fingerprint(home: &Path, cmd: &Candidate, proxy: Option<&str>) -> Option<Fingerprint> {
    // Observe metadata only. For external stores or profiles, use a new process.
    let auth = login_stamp(&home.join("auth.json"))?;
    let path = home.join("config.toml");
    let config = match path.try_exists().ok()? {
        true => {
            let before = login_stamp(&path)?;
            let raw = fs::read_to_string(&path).ok()?;
            let config: toml::Table = toml::from_str(&raw).ok()?;
            if config.contains_key("profile")
                || config
                    .get("cli_auth_credentials_store")
                    .is_some_and(|v| v.as_str() != Some("file"))
            {
                return None;
            }
            if login_stamp(&path)? != before {
                return None;
            }
            Some(before)
        }
        false => None,
    };
    Some(Fingerprint {
        command: cmd.clone(),
        auth,
        config,
        proxy: proxy.map(str::to_owned),
    })
}

type Reading = (Option<String>, Value);
fn quality(v: &Value) -> i8 {
    if v["status"] != "ready" {
        return -1;
    }
    let available = number(&v["reset_credits_available"]);
    let known = values(&v["reset_credits"])
        .iter()
        .filter(|c| c["expiry_known"] == true)
        .count();
    if available.is_some_and(|a| known as f64 >= a) {
        3
    } else if known > 0 {
        2
    } else if available.is_some() {
        1
    } else {
        0
    }
}

struct Selection {
    candidates: Vec<Candidate>,
    chosen: Candidate,
    key: Option<String>,
    quality: i8,
    retry: Instant,
}

#[derive(Default)]
pub(super) struct Client {
    connection: Option<(Fingerprint, Rpc)>,
    probes: HashMap<Candidate, u8>,
    selection: Option<Selection>,
}

impl Client {
    pub(super) fn fetch(&mut self, home: &Path, proxy: Option<&str>) -> Reading {
        let result = self
            .select(home, proxy)
            .unwrap_or_else(|e| (None, e.public()));
        if result.1["status"] != "ready" {
            self.connection = None
        }
        result
    }

    fn read(&mut self, home: &Path, cmd: &Candidate, proxy: Option<&str>) -> Result<Reading> {
        let fingerprint = fingerprint(home, cmd, proxy);
        let old = self.connection.take();
        if let Some((stamp, mut rpc)) = old {
            if Some(&stamp) == fingerprint.as_ref() && matches!(rpc.child.try_wait(), Ok(None)) {
                rpc.deadline = Instant::now() + TIMEOUT;
                let result = rpc.reading(home)?;
                if result.1["status"] == "ready" {
                    self.connection = Some((stamp, rpc))
                }
                return Ok(result);
            }
        }
        let mut rpc = Rpc::start(&cmd.parts, home, proxy)?;
        let result = rpc.reading(home)?;
        if let Some(stamp) = fingerprint.filter(|_| result.1["status"] == "ready") {
            self.connection = Some((stamp, rpc));
        }
        Ok(result)
    }

    fn select(&mut self, home: &Path, proxy: Option<&str>) -> Result<Reading> {
        let mut candidates = commands()?;
        if candidates.len() == 1 {
            return self.read(home, &candidates[0], proxy);
        }
        self.probes
            .retain(|command, _| candidates.contains(command));
        candidates.sort_by_cached_key(|cmd| {
            std::cmp::Reverse(
                *self
                    .probes
                    .entry(cmd.clone())
                    .or_insert_with(|| protocol(cmd).unwrap_or(0)),
            )
        });
        let previous = self
            .selection
            .take()
            .filter(|s| s.candidates == candidates && Instant::now() < s.retry);
        let mut ordered = candidates.clone();
        if let Some(s) = &previous {
            ordered.sort_by_key(|cmd| cmd != &s.chosen)
        }
        let mut best: Option<Reading> = None;
        let mut first_error = None;
        let mut chosen = ordered[0].clone();
        let mut score = -1;
        for command in ordered {
            let reading = match self.read(home, &command, proxy) {
                Err(error) if error.0 == "logged_out" && best.is_none() => return Err(error),
                Err(error) => {
                    first_error.get_or_insert(error);
                    continue;
                }
                Ok(value) => value,
            };
            if best
                .as_ref()
                .is_some_and(|b| reading.0.is_none() || b.0 != reading.0)
            {
                continue;
            }
            let q = quality(&reading.1);
            if previous.as_ref().is_some_and(|s| {
                s.chosen == command && s.key == reading.0 && q >= 0 && q == s.quality
            }) {
                self.selection = previous;
                return Ok(reading);
            }
            let done = q == 3 || reading.0.is_none();
            if best.is_none() || q > score {
                score = q;
                best = Some(reading);
                chosen = command;
            }
            if done {
                break;
            }
        }
        let result = best.ok_or_else(|| first_error.unwrap_or(CLOSED))?;
        self.selection = Some(Selection {
            candidates,
            chosen,
            key: result.0.clone(),
            quality: score,
            retry: Instant::now() + Duration::from_secs(600),
        });
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    // Spawn this test in an isolated copy of the native test binary so the
    // handshake, notification filtering and bounded authentication retry use
    // real pipes without a CLI installation or access to account credentials.
    #[test]
    fn simulated_cli() {
        let Ok(mode) = env::var("CODEX_REPORT_QUOTA_TEST_CHILD") else {
            return;
        };
        let mut retried = false;
        let mut initialized = false;
        println!();
        for line in io::stdin()
            .lock()
            .lines()
            .map_while(std::result::Result::ok)
        {
            let request: Value = serde_json::from_str(&line).unwrap();
            let id = &request["id"];
            let result = match request["method"].as_str().unwrap() {
                "initialize" => json!({"userAgent":"test"}),
                "initialized" => {
                    initialized = true;
                    continue;
                }
                "account/read" => {
                    assert!(initialized);
                    if request["params"]["refreshToken"] == true {
                        assert!(!retried);
                        retried = true;
                    }
                    if mode == "signed-out" {
                        json!({"account":null})
                    } else {
                        json!({"account":{"type":"chatgpt","email":"sensitive@example.invalid","planType":"pro"}})
                    }
                }
                "account/rateLimits/read" => {
                    if !retried || mode == "denied" {
                        println!(
                            "{}",
                            json!({"id":id,"error":{"message":"401 secret response"}})
                        );
                        io::stdout().flush().unwrap();
                        continue;
                    }
                    json!({"rateLimits":{"primary":{"usedPercent":25,"windowDurationMins":300}}})
                }
                _ => panic!("unexpected request"),
            };
            println!("startup trace");
            println!(
                "{}",
                json!({"id":id.as_u64().unwrap()+1,"result":{"account":null}})
            );
            println!("{}", json!({"method":"notification","id":id}));
            println!("{}", json!({"result":result,"id":id}));
            io::stdout().flush().unwrap();
        }
    }

    #[test]
    fn local_rpc_filters_notifications_retries_once_and_redacts_errors() {
        for mode in ["ready", "denied", "signed-out"] {
            let mut cmd = Command::new(env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "quota::rpc::tests::simulated_cli",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("CODEX_REPORT_QUOTA_TEST_CHILD", mode);
            let mut rpc = Rpc::launch(cmd).unwrap_or_else(|e| panic!("{}", e.0));
            let result = rpc.reading(Path::new("dummy"));
            if mode == "signed-out" {
                assert!(matches!(result, Err(Failure("logged_out", _))));
                continue;
            }
            let (key, reading) = result.unwrap_or_else(|e| panic!("{}", e.0));
            assert!(key.is_some());
            assert!(!reading.to_string().contains("sensitive"));
            assert!(!reading.to_string().contains("secret"));
            if mode == "ready" {
                assert_eq!(reading["status"], "ready");
                assert_eq!(reading["windows"][0]["remaining_percent"], 75.);
            } else {
                assert_eq!(reading["error_code"], "authentication");
            }
        }
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;

    #[test]
    fn cli_connection_reuse_depends_on_login_identity_and_store() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let command = candidate(vec![home.join("mock-cli")]);
        let auth = home.join("auth.json");
        let config = home.join("config.toml");
        assert!(fingerprint(home, &command, None).is_none());
        fs::write(&auth, b"fixture").unwrap();
        let before = fingerprint(home, &command, None).unwrap();
        assert!(Some(&before) == fingerprint(home, &command, None).as_ref());
        assert!(
            Some(&before) != fingerprint(home, &command, Some("http://127.0.0.1:7890")).as_ref()
        );
        let replace = home.join("other");
        fs::write(&replace, b"fixture").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&replace)
            .unwrap()
            .set_modified(auth.metadata().unwrap().modified().unwrap())
            .unwrap();
        fs::rename(&auth, home.join("previous")).unwrap();
        fs::rename(replace, &auth).unwrap();
        let after = fingerprint(home, &command, None).unwrap();
        assert_ne!(before.auth.file_id, after.auth.file_id);
        fs::write(&config, r#"cli_auth_credentials_store="keyring""#).unwrap();
        assert!(fingerprint(home, &command, None).is_none());
        fs::write(&config, r#"profile="work""#).unwrap();
        assert!(fingerprint(home, &command, None).is_none());
        fs::write(&config, "malformed = [").unwrap();
        assert!(fingerprint(home, &command, None).is_none());
        fs::write(&config, r#"cli_auth_credentials_store="file""#).unwrap();
        assert!(fingerprint(home, &command, None).is_some());
    }

    #[cfg(windows)]
    #[test]
    fn desktop_uses_mtime_and_windows_npm_chooses_node_not_a_shell() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let bin = base.join("OpenAI/Codex/bin");
        let old = bin.join("zz-old/codex.exe");
        let new = bin.join("aa-new/codex.exe");
        fs::create_dir_all(bin.join("empty")).unwrap();
        for (path, seconds) in [(&old, 10), (&new, 20)] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let f = fs::File::create(path).unwrap();
            f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
                .unwrap();
        }
        assert_eq!(desktop_windows(base), vec![new, old]);
        let node = base.join("node.exe");
        let script = base.join("node_modules/@openai/codex/bin/codex.js");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        for path in [
            node.clone(),
            script.clone(),
            base.join("codex"),
            base.join("codex.cmd"),
        ] {
            fs::write(path, b"test").unwrap();
        }
        let dirs = [base.to_owned()];
        let configured = discover("codex", &dirs, || panic!("unexpected desktop search"))
            .unwrap_or_else(|err| panic!("{}", err.0));
        assert_eq!(configured.len(), 1);
        assert_eq!(configured[0].parts, vec![node, script]);
        let exe = base.join("codex.exe");
        fs::write(&exe, b"test").unwrap();
        let auto =
            discover("", &dirs, || vec![exe.clone()]).unwrap_or_else(|err| panic!("{}", err.0));
        assert_eq!(auto.len(), 2);
        assert_eq!(auto[0].parts, vec![exe]);
    }
}
