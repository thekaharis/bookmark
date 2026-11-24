//! Self-updater: checks GitHub Releases for a newer version of Bookmark,
//! downloads and verifies the release archive on a background thread, and
//! swaps the installed app bundle (or standalone binary) on restart.
//!
//! No polling runs while idle: a single check runs on a short-lived thread at
//! startup (when enabled) or when the user asks in Preferences. HTTP and
//! archive work uses the OS tools (`curl`, `ditto`/`tar`/`unzip`, `shasum`)
//! so the binary stays lean and inherits the system's TLS trust store and
//! proxy configuration.

use std::cmp::Ordering;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use eframe::egui;
use serde::Deserialize;

use crate::links;

pub const REPO: &str = "thekaharis/bookmark";

/// The running app's version (overridable via `BOOKMARK_CURRENT_VERSION` for testing).
pub fn current_version_str() -> String {
    std::env::var("BOOKMARK_CURRENT_VERSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

pub fn current_version() -> Version {
    Version::parse(&current_version_str()).unwrap_or(Version { major: 0, minor: 0, patch: 0, pre: Vec::new() })
}

// --------------------------------------------------------------------- semver

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreIdent {
    Num(u64),
    Alpha(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PreIdent::Num(a), PreIdent::Num(b)) => a.cmp(b),
            // SemVer 2.0 §11.4.3: numeric identifiers always have lower precedence than non-numeric.
            (PreIdent::Num(_), PreIdent::Alpha(_)) => Ordering::Less,
            (PreIdent::Alpha(_), PreIdent::Num(_)) => Ordering::Greater,
            (PreIdent::Alpha(a), PreIdent::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreIdent>,
}

impl Version {
    /// Parse `v0.1.4`, `0.1.4`, `1.2.3-beta.1+meta`, etc.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let s = s.strip_prefix('v').or_else(|| s.strip_prefix('V')).unwrap_or(s);
        let s = s.split('+').next()?;
        let (core, pre_str) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let mut pre = Vec::new();
        if let Some(p) = pre_str {
            if p.is_empty() {
                return None;
            }
            for ident in p.split('.') {
                if ident.is_empty() {
                    return None;
                }
                if ident.bytes().all(|b| b.is_ascii_digit()) {
                    pre.push(PreIdent::Num(ident.parse().ok()?));
                } else {
                    pre.push(PreIdent::Alpha(ident.to_owned()));
                }
            }
        }
        Some(Self { major, minor, patch, pre })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)).then_with(|| {
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                // A release without pre-release identifiers has higher precedence.
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (i, id) in self.pre.iter().enumerate() {
                if i > 0 {
                    f.write_str(".")?;
                }
                match id {
                    PreIdent::Num(n) => write!(f, "{n}")?,
                    PreIdent::Alpha(s) => f.write_str(s)?,
                }
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------ release models

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub size: u64,
    pub browser_download_url: String,
    pub api_url: String,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: Version,
    pub name: String,
    pub html_url: String,
    pub body: String,
    pub asset: Option<ReleaseAsset>,
    /// True when the release listing required authentication (private repo).
    pub authenticated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallTarget {
    /// macOS `.app` bundle directory (e.g. `/Applications/Bookmark.app`).
    MacAppBundle(PathBuf),
    /// Standalone executable file.
    Binary(PathBuf),
}

impl InstallTarget {
    pub fn path(&self) -> &Path {
        match self {
            InstallTarget::MacAppBundle(p) | InstallTarget::Binary(p) => p,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedUpdate {
    pub staging_dir: PathBuf,
    pub payload_path: PathBuf,
    pub target: InstallTarget,
}

#[derive(Clone, Debug)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(ReleaseInfo),
    Downloading { release: ReleaseInfo, downloaded: u64, total: u64 },
    Installing { release: ReleaseInfo },
    ReadyToRestart { release: ReleaseInfo, staged: StagedUpdate },
    Error(String),
}

impl UpdateState {
    /// The newest available release, if one has been found.
    pub fn release(&self) -> Option<&ReleaseInfo> {
        match self {
            UpdateState::Available(r)
            | UpdateState::Downloading { release: r, .. }
            | UpdateState::Installing { release: r }
            | UpdateState::ReadyToRestart { release: r, .. } => Some(r),
            _ => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self, UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Installing { .. })
    }
}

/// Download percentage (`0..=100`), or `None` when total size is unknown.
pub fn progress_pct(downloaded: u64, total: u64) -> Option<u64> {
    downloaded.saturating_mul(100).checked_div(total).map(|p| p.min(100))
}

/// Notifications the viewer needs to react to immediately.
#[derive(Debug)]
pub enum UpdateNotice {
    /// Download and extraction succeeded; ready to close and swap.
    ReadyToRestart,
    /// Download or install failed (the state has reverted to Available).
    Failed(String),
}

enum WorkerMsg {
    CheckDone { manual: bool, result: Result<Option<ReleaseInfo>, String> },
    Progress { downloaded: u64, total: u64 },
    Installing,
    Ready { release: ReleaseInfo, staged: StagedUpdate },
    InstallFailed { release: ReleaseInfo, error: String },
}

// ------------------------------------------------------------------- updater

pub struct Updater {
    state: UpdateState,
    tx: Sender<WorkerMsg>,
    rx: Receiver<WorkerMsg>,
    /// Keep staged files on disk once we hand them off to the restart helper.
    handed_off: bool,
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Updater {
    fn drop(&mut self) {
        if !self.handed_off
            && let UpdateState::ReadyToRestart { staged, .. } = &self.state
        {
            let _ = fs::remove_dir_all(&staged.staging_dir);
        }
    }
}

impl Updater {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let state = mock_state_from_env().unwrap_or(UpdateState::Idle);
        Self { state, tx, rx, handed_off: false }
    }

    pub fn state(&self) -> &UpdateState {
        &self.state
    }

    /// Check once in the background; network failures stay quiet.
    pub fn check_in_background(&mut self, ctx: &egui::Context) {
        if !matches!(self.state, UpdateState::Idle) {
            return;
        }
        self.start_check(ctx, false);
    }

    /// User-triggered check (e.g. from Preferences); errors are shown.
    pub fn check_now(&mut self, ctx: &egui::Context) {
        if self.state.is_busy() {
            return;
        }
        self.start_check(ctx, true);
    }

    fn start_check(&mut self, ctx: &egui::Context, manual: bool) {
        self.state = UpdateState::Checking;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = check_latest_release().map_err(|e| format!("{e:#}"));
            let _ = tx.send(WorkerMsg::CheckDone { manual, result });
            ctx.request_repaint();
        });
    }

    /// Start downloading and staging the available update.
    ///
    /// Returns an optional immediate status/toast message (for example when
    /// the release has no automatic binary for this platform and the browser
    /// was opened instead, or when the app isn't in a writable location).
    pub fn start_update(&mut self, ctx: &egui::Context) -> Option<String> {
        let release = match &self.state {
            UpdateState::Available(r) => r.clone(),
            _ => return None,
        };
        let Some(asset) = release.asset.clone() else {
            return match links::open_external(&release.html_url) {
                Ok(()) => Some(format!("Opened Bookmark {} release page", release.version)),
                Err(e) => Some(format!("Error: {e}")),
            };
        };

        let target = match detect_install_target().and_then(|t| validate_install_target(&t).map(|()| t)) {
            Ok(t) => t,
            Err(e) => return Some(format!("Error: {e:#}")),
        };

        let total = asset.size;
        self.state = UpdateState::Downloading { release: release.clone(), downloaded: 0, total };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            match download_and_stage(&release, &asset, &target, &tx, &ctx) {
                Ok(staged) => {
                    let _ = tx.send(WorkerMsg::Ready { release, staged });
                }
                Err(e) => {
                    let _ = tx.send(WorkerMsg::InstallFailed { release, error: format!("{e:#}") });
                }
            }
            ctx.request_repaint();
        });
        None
    }

    /// Process messages from the background thread.
    pub fn poll(&mut self) -> Option<UpdateNotice> {
        let mut notice = None;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                WorkerMsg::CheckDone { manual, result } => match result {
                    Ok(Some(release)) => self.state = UpdateState::Available(release),
                    Ok(None) => self.state = UpdateState::UpToDate,
                    Err(e) => {
                        self.state = if manual { UpdateState::Error(e) } else { UpdateState::Idle };
                    }
                },
                WorkerMsg::Progress { downloaded, total } => {
                    if let UpdateState::Downloading { downloaded: d, total: t, .. } = &mut self.state {
                        *d = downloaded;
                        if total > 0 {
                            *t = total;
                        }
                    }
                }
                WorkerMsg::Installing => {
                    if let UpdateState::Downloading { release, .. } = &self.state {
                        self.state = UpdateState::Installing { release: release.clone() };
                    }
                }
                WorkerMsg::Ready { release, staged } => {
                    self.state = UpdateState::ReadyToRestart { release, staged };
                    notice = Some(UpdateNotice::ReadyToRestart);
                }
                WorkerMsg::InstallFailed { release, error } => {
                    self.state = UpdateState::Available(release);
                    notice = Some(UpdateNotice::Failed(error));
                }
            }
        }
        notice
    }

    /// Spawn the detached helper that waits for this process to exit, swaps the
    /// staged app/binary into place, and relaunches it with `open_files`.
    pub fn apply_and_relaunch(&mut self, open_files: &[PathBuf]) -> Result<()> {
        let staged = match &self.state {
            UpdateState::ReadyToRestart { staged, .. } => staged.clone(),
            _ => bail!("no update is ready to install"),
        };
        validate_install_target(&staged.target)?;
        spawn_apply_helper(&staged, std::process::id(), open_files)?;
        self.handed_off = true;
        Ok(())
    }
}

/// Optional mock state for UI testing and `devshot` (`BOOKMARK_UPDATE_MOCK=0.2.0`).
fn mock_state_from_env() -> Option<UpdateState> {
    let raw = std::env::var("BOOKMARK_UPDATE_MOCK").ok()?;
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (mode, ver_str) = raw.split_once(':').unwrap_or(("available", raw));
    let version = Version::parse(ver_str)?;
    let tag = format!("v{version}");
    let release = ReleaseInfo {
        tag: tag.clone(),
        version,
        name: format!("Bookmark {tag}"),
        html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
        body: String::new(),
        asset: Some(ReleaseAsset {
            name: format!("Bookmark-{ver_str}-macos-arm64.zip"),
            size: 5_500_000,
            browser_download_url: format!("https://github.com/{REPO}/releases/download/{tag}/Bookmark-{ver_str}-macos-arm64.zip"),
            api_url: String::new(),
            sha256: None,
        }),
        authenticated: false,
    };
    match mode {
        "downloading" => Some(UpdateState::Downloading { release, downloaded: 2_310_000, total: 5_500_000 }),
        "installing" => Some(UpdateState::Installing { release }),
        "ready" => Some(UpdateState::ReadyToRestart {
            release,
            staged: StagedUpdate {
                staging_dir: PathBuf::new(),
                payload_path: PathBuf::new(),
                target: InstallTarget::MacAppBundle(PathBuf::from("/Applications/Bookmark.app")),
            },
        }),
        _ => Some(UpdateState::Available(release)),
    }
}

// ------------------------------------------------------------- GitHub API

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    browser_download_url: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    digest: Option<String>,
}

fn releases_api_url() -> String {
    if let Ok(url) = std::env::var("BOOKMARK_UPDATE_URL")
        && !url.trim().is_empty()
    {
        return url;
    }
    let repo = std::env::var("BOOKMARK_UPDATE_REPO").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| REPO.to_owned());
    format!("https://api.github.com/repos/{repo}/releases?per_page=10")
}

fn env_token() -> Option<String> {
    std::env::var("BOOKMARK_GITHUB_TOKEN")
        .ok()
        .or_else(|| std::env::var("GITHUB_TOKEN").ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Ask the GitHub CLI for a token when checking a private repo on a developer machine.
fn gh_cli_token() -> Option<String> {
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &["gh", "/opt/homebrew/bin/gh", "/usr/local/bin/gh"]
    } else {
        &["gh"]
    };
    for bin in candidates {
        let Ok(out) = Command::new(bin).args(["auth", "token"]).stdin(Stdio::null()).stderr(Stdio::null()).output() else {
            continue;
        };
        if out.status.success() {
            let tok = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !tok.is_empty() {
                return Some(tok);
            }
        }
    }
    None
}

fn check_latest_release() -> Result<Option<ReleaseInfo>> {
    let url = releases_api_url();
    let explicit_token = env_token();
    let mut used_auth = explicit_token.is_some();

    let (status, body) = fetch_json(&url, explicit_token.as_deref())?;
    let (status, body) = if status == 404 && explicit_token.is_none() {
        // Private repo fallback (e.g. during alpha development before public launch).
        if let Some(tok) = gh_cli_token() {
            used_auth = true;
            fetch_json(&url, Some(&tok))?
        } else {
            (status, body)
        }
    } else {
        (status, body)
    };

    if !(200..300).contains(&status) {
        bail!("GitHub returned HTTP {status}");
    }
    let current = current_version();
    select_update_from_json(&body, &current, std::env::consts::OS, std::env::consts::ARCH, used_auth)
}

/// Parse GitHub's `/releases` JSON array (or a single release object) and pick
/// the newest non-draft release strictly greater than `current`.
pub fn select_update_from_json(
    json: &str,
    current: &Version,
    os: &str,
    arch: &str,
    authenticated: bool,
) -> Result<Option<ReleaseInfo>> {
    let releases: Vec<GhRelease> = if json.trim_start().starts_with('[') {
        serde_json::from_str(json).context("parsing GitHub releases JSON")?
    } else {
        vec![serde_json::from_str(json).context("parsing GitHub release JSON")?]
    };

    let mut candidates: Vec<ReleaseInfo> = releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| {
            let version = Version::parse(&r.tag_name)?;
            if version <= *current {
                return None;
            }
            let asset = pick_asset(&r.assets, os, arch);
            let name = r.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| r.tag_name.clone());
            Some(ReleaseInfo {
                tag: r.tag_name,
                version,
                name,
                html_url: r.html_url,
                body: r.body.unwrap_or_default(),
                asset,
                authenticated,
            })
        })
        .collect();

    // Prefer the highest version; if a brand-new release has no matching asset yet
    // while an older newer-than-current release does, prefer one that can auto-install.
    candidates.sort_by(|a, b| a.asset.is_some().cmp(&b.asset.is_some()).then_with(|| a.version.cmp(&b.version)));
    Ok(candidates.pop())
}

fn parse_sha256_digest(digest: Option<&str>) -> Option<String> {
    let raw = digest?.trim();
    let hex = raw
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("sha256:"))
        .map(|_| &raw[7..])
        .unwrap_or(raw)
        .trim();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
}

fn pick_asset(assets: &[GhAsset], os: &str, arch: &str) -> Option<ReleaseAsset> {
    let mut best: Option<(u32, &GhAsset)> = None;
    for a in assets {
        let Some(score) = asset_match_score(&a.name, os, arch) else { continue };
        if best.is_none_or(|(s, _)| score > s) {
            best = Some((score, a));
        }
    }
    best.map(|(_, a)| ReleaseAsset {
        name: a.name.clone(),
        size: a.size,
        browser_download_url: a.browser_download_url.clone(),
        api_url: a.url.clone(),
        sha256: parse_sha256_digest(a.digest.as_deref()),
    })
}

/// Higher score wins; `None` means the asset doesn't fit `(os, arch)`.
fn asset_match_score(name: &str, os: &str, arch: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    // Skip checksum/signature sidecars.
    if lower.ends_with(".sha256") || lower.ends_with(".sig") || lower.ends_with(".asc") || lower.ends_with(".txt") {
        return None;
    }

    let os_ok = match os {
        "macos" => lower.contains("macos") || lower.contains("darwin") || lower.contains("osx"),
        "linux" => lower.contains("linux"),
        "windows" => lower.contains("windows") || lower.contains("win64") || lower.contains("win32"),
        _ => false,
    };
    if !os_ok {
        return None;
    }

    let is_arm64 = lower.contains("arm64") || lower.contains("aarch64");
    let is_x64 = lower.contains("x86_64") || lower.contains("amd64") || lower.contains("x64") || lower.contains("win64");
    let is_universal = lower.contains("universal");

    let arch_score = match arch {
        "aarch64" if is_arm64 => 20,
        "aarch64" if is_universal && os == "macos" => 10,
        "x86_64" if is_x64 => 20,
        "x86_64" if is_universal && os == "macos" => 10,
        _ => return None,
    };

    let ext_score = match os {
        "macos" if lower.ends_with(".zip") => 10,
        "macos" if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") => 5,
        "linux" if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") => 10,
        "linux" if lower.ends_with(".zip") => 5,
        "windows" if lower.ends_with(".zip") => 10,
        "windows" if lower.ends_with(".exe") => 5,
        _ => return None,
    };

    Some(arch_score + ext_score)
}

// ---------------------------------------------------------------------- curl

fn curl_bin() -> &'static str {
    if cfg!(target_os = "macos") && Path::new("/usr/bin/curl").exists() {
        "/usr/bin/curl"
    } else {
        "curl"
    }
}

/// Write an Authorization header via curl's `--config -` on stdin so tokens
/// never appear in process argument lists.
fn spawn_curl_with_auth(cmd: &mut Command, token: Option<&str>) -> Result<std::process::Child> {
    if let Some(tok) = token {
        let clean: String = tok.chars().filter(|c| !matches!(c, '\r' | '\n' | '"')).collect();
        cmd.args(["--config", "-"]).stdin(Stdio::piped());
        let mut child = cmd.spawn().context("running curl")?;
        if let Some(mut stdin) = child.stdin.take() {
            writeln!(stdin, "header = \"Authorization: Bearer {clean}\"").context("passing auth header to curl")?;
        }
        Ok(child)
    } else {
        cmd.stdin(Stdio::null());
        cmd.spawn().context("running curl")
    }
}

fn fetch_json(url: &str, token: Option<&str>) -> Result<(u16, String)> {
    let ua = format!("Bookmark/{}", current_version_str());
    let mut cmd = Command::new(curl_bin());
    cmd.args([
        "-sSL",
        "--connect-timeout",
        "15",
        "--max-time",
        "30",
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        "X-GitHub-Api-Version: 2022-11-28",
        "-H",
        &format!("User-Agent: {ua}"),
        "-w",
        "\n%{http_code}",
        url,
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let child = spawn_curl_with_auth(&mut cmd, token)?;
    let out = child.wait_with_output().context("waiting for curl")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        bail!("{}", if err.is_empty() { "network request failed".to_owned() } else { err });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, code_str) = text.rsplit_once('\n').ok_or_else(|| anyhow!("unexpected curl response"))?;
    let status: u16 = code_str.trim().parse().context("parsing HTTP status code")?;
    Ok((status, body.to_owned()))
}

// --------------------------------------------------- download, verify, stage

fn download_and_stage(
    release: &ReleaseInfo,
    asset: &ReleaseAsset,
    target: &InstallTarget,
    tx: &Sender<WorkerMsg>,
    ctx: &egui::Context,
) -> Result<StagedUpdate> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let staging_dir = std::env::temp_dir().join(format!("bookmark-update-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&staging_dir).context("creating temporary update folder")?;

    let result = (|| -> Result<StagedUpdate> {
        let safe_name = Path::new(&asset.name)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("Bookmark-update.zip");
        let archive_path = staging_dir.join(safe_name);

        download_asset(release, asset, &archive_path, tx, ctx)?;

        let meta = fs::metadata(&archive_path).context("checking downloaded archive")?;
        if meta.len() == 0 {
            bail!("downloaded archive was empty");
        }
        if asset.size > 0 && meta.len() != asset.size {
            bail!("download was incomplete ({} of {} bytes)", meta.len(), asset.size);
        }
        if let Some(expected) = &asset.sha256 {
            let actual = sha256_file(&archive_path)?;
            if !actual.eq_ignore_ascii_case(expected) {
                bail!("checksum mismatch (expected {expected}, got {actual})");
            }
        }

        let _ = tx.send(WorkerMsg::Installing);
        ctx.request_repaint();

        let extract_dir = staging_dir.join("extract");
        fs::create_dir_all(&extract_dir).context("creating extraction folder")?;
        extract_archive(&archive_path, &extract_dir)?;

        let payload_path = find_payload(&extract_dir, target)?;
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("/usr/bin/xattr")
                .args(["-dr", "com.apple.quarantine"])
                .arg(&payload_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }

        Ok(StagedUpdate { staging_dir: staging_dir.clone(), payload_path, target: target.clone() })
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    result
}

fn download_asset(
    release: &ReleaseInfo,
    asset: &ReleaseAsset,
    dst: &Path,
    tx: &Sender<WorkerMsg>,
    ctx: &egui::Context,
) -> Result<()> {
    let ua = format!("Bookmark/{}", current_version_str());
    let token = if release.authenticated { env_token().or_else(gh_cli_token) } else { None };
    let (url, accept_octet) = if token.is_some() && !asset.api_url.is_empty() {
        (asset.api_url.as_str(), true)
    } else {
        (asset.browser_download_url.as_str(), false)
    };
    if url.is_empty() {
        bail!("release asset has no download URL");
    }

    let mut cmd = Command::new(curl_bin());
    cmd.args(["-fsSL", "--connect-timeout", "15", "--max-time", "600", "-H", &format!("User-Agent: {ua}")]);
    if accept_octet {
        cmd.args(["-H", "Accept: application/octet-stream"]);
    }
    cmd.arg("-o").arg(dst).arg(url).stdout(Stdio::null()).stderr(Stdio::piped());

    let mut child = spawn_curl_with_auth(&mut cmd, token.as_deref())?;
    let mut last_bytes = 0u64;
    loop {
        if let Some(status) = child.try_wait().context("polling download")? {
            if !status.success() {
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    use std::io::Read;
                    let _ = stderr.read_to_string(&mut err);
                }
                let err = err.trim();
                bail!("{}", if err.is_empty() { "download failed" } else { err });
            }
            let final_bytes = fs::metadata(dst).map(|m| m.len()).unwrap_or(asset.size);
            let _ = tx.send(WorkerMsg::Progress { downloaded: final_bytes, total: asset.size.max(final_bytes) });
            ctx.request_repaint();
            return Ok(());
        }
        let bytes = fs::metadata(dst).map(|m| m.len()).unwrap_or(0);
        if bytes != last_bytes {
            last_bytes = bytes;
            let _ = tx.send(WorkerMsg::Progress { downloaded: bytes, total: asset.size });
            ctx.request_repaint();
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

fn sha256_file(path: &Path) -> Result<String> {
    #[cfg(unix)]
    {
        let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
            &[("/usr/bin/shasum", &["-a", "256"]), ("shasum", &["-a", "256"]), ("sha256sum", &[])]
        } else {
            &[("sha256sum", &[]), ("shasum", &["-a", "256"])]
        };
        for (bin, args) in candidates {
            let Ok(out) = Command::new(bin).args(*args).arg(path).stdin(Stdio::null()).output() else {
                continue;
            };
            if out.status.success()
                && let Some(hex) = String::from_utf8_lossy(&out.stdout).split_whitespace().next()
                && hex.len() == 64
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Ok(hex.to_ascii_lowercase());
            }
        }
        bail!("couldn't verify SHA-256 checksum (shasum/sha256sum not found)");
    }
    #[cfg(windows)]
    {
        let out = Command::new("certutil")
            .args(["-hashfile"])
            .arg(path)
            .arg("SHA256")
            .stdin(Stdio::null())
            .output()
            .context("running certutil")?;
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let hex: String = line.chars().filter(|c| !c.is_whitespace()).collect();
                if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Ok(hex.to_ascii_lowercase());
                }
            }
        }
        bail!("couldn't verify SHA-256 checksum");
    }
}

fn extract_archive(archive: &Path, dst: &Path) -> Result<()> {
    let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        let out = Command::new("tar").args(["-xzf"]).arg(archive).arg("-C").arg(dst).output().context("extracting tar.gz")?;
        if !out.status.success() {
            bail!("tar failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        return Ok(());
    }
    if name.ends_with(".zip") {
        #[cfg(target_os = "macos")]
        {
            let out = Command::new("/usr/bin/ditto")
                .args(["-x", "-k"])
                .arg(archive)
                .arg(dst)
                .output()
                .context("extracting zip with ditto")?;
            if !out.status.success() {
                bail!("ditto failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            }
            return Ok(());
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let out = Command::new("unzip").args(["-q", "-o"]).arg(archive).arg("-d").arg(dst).output().context("extracting zip")?;
            if !out.status.success() {
                bail!("unzip failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            }
            return Ok(());
        }
        #[cfg(windows)]
        {
            let out = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", "Expand-Archive -LiteralPath $args[0] -DestinationPath $args[1] -Force"])
                .arg(archive)
                .arg(dst)
                .output()
                .context("extracting zip")?;
            if !out.status.success() {
                bail!("Expand-Archive failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            }
            return Ok(());
        }
    }
    if name.ends_with(".exe") {
        fs::copy(archive, dst.join("bookmark.exe")).context("staging executable")?;
        return Ok(());
    }
    bail!("unsupported archive format: {name}");
}

// -------------------------------------------------- install target & payload

pub fn detect_install_target() -> Result<InstallTarget> {
    let exe = std::env::current_exe().context("locating running Bookmark executable")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    Ok(classify_exe(&exe))
}

/// Given the path to the running executable, determine whether we're inside a
/// macOS `.app` bundle or running as a standalone binary.
pub fn classify_exe(exe: &Path) -> InstallTarget {
    if let Some(macos_dir) = exe.parent()
        && macos_dir.file_name().is_some_and(|n| n == "MacOS")
        && let Some(contents_dir) = macos_dir.parent()
        && contents_dir.file_name().is_some_and(|n| n == "Contents")
        && let Some(bundle_dir) = contents_dir.parent()
        && bundle_dir.extension().is_some_and(|e| e == "app")
    {
        return InstallTarget::MacAppBundle(bundle_dir.to_path_buf());
    }
    InstallTarget::Binary(exe.to_path_buf())
}

pub fn validate_install_target(target: &InstallTarget) -> Result<()> {
    let path = target.path();
    if path.to_string_lossy().contains("/AppTranslocation/") {
        bail!("Move Bookmark.app to Applications first to enable automatic updates");
    }
    let parent = path.parent().ok_or_else(|| anyhow!("cannot determine install folder for {}", path.display()))?;
    probe_writable(parent).with_context(|| format!("no write permission for {}; update manually or move Bookmark to a writable folder", parent.display()))?;
    Ok(())
}

fn probe_writable(dir: &Path) -> Result<()> {
    let probe = dir.join(format!(".bookmark-update-probe-{}", std::process::id()));
    fs::OpenOptions::new().write(true).create_new(true).open(&probe)?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

fn find_payload(extract_dir: &Path, target: &InstallTarget) -> Result<PathBuf> {
    match target {
        InstallTarget::MacAppBundle(_) => {
            find_app_bundle(extract_dir, 2).ok_or_else(|| anyhow!("update archive did not contain a valid Bookmark.app bundle"))
        }
        InstallTarget::Binary(dst_exe) => {
            let expected_name = dst_exe.file_name().and_then(|n| n.to_str()).unwrap_or("bookmark");
            if let Some(app) = find_app_bundle(extract_dir, 2) {
                let inner = app.join("Contents/MacOS/bookmark");
                if inner.is_file() {
                    return Ok(inner);
                }
            }
            find_binary(extract_dir, expected_name, 3)
                .or_else(|| find_binary(extract_dir, if cfg!(windows) { "bookmark.exe" } else { "bookmark" }, 3))
                .ok_or_else(|| anyhow!("update archive did not contain the bookmark binary"))
        }
    }
}

fn find_app_bundle(dir: &Path, depth: usize) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let name = entry.file_name();
        if name == "__MACOSX" {
            continue;
        }
        if p.extension().is_some_and(|e| e == "app") && p.join("Contents/MacOS/bookmark").is_file() {
            return Some(p);
        }
        subdirs.push(p);
    }
    if depth > 0 {
        for sub in subdirs {
            if let Some(found) = find_app_bundle(&sub, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_binary(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
            return Some(p);
        }
        if p.is_dir() && entry.file_name() != "__MACOSX" {
            subdirs.push(p);
        }
    }
    if depth > 0 {
        for sub in subdirs {
            if let Some(found) = find_binary(&sub, name, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

// ------------------------------------------------------ apply and relaunch

fn spawn_apply_helper(staged: &StagedUpdate, pid: u32, open_files: &[PathBuf]) -> Result<()> {
    #[cfg(unix)]
    {
        let script = match &staged.target {
            InstallTarget::MacAppBundle(_) => {
                r#"pid="$1"; src="$2"; dst="$3"; staging="$4"; shift 4
i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -ge 300 ]; then break; fi
  sleep 0.1
done
backup="${dst}.old.$$"
rm -rf "$backup"
if [ -e "$dst" ]; then
  mv "$dst" "$backup" || exit 1
fi
if mv "$src" "$dst"; then
  rm -rf "$backup" "$staging"
  xattr -dr com.apple.quarantine "$dst" 2>/dev/null || true
  if [ "$#" -gt 0 ]; then
    open -n "$dst" --args "$@"
  else
    open -n "$dst"
  fi
else
  if [ -e "$backup" ]; then
    mv "$backup" "$dst" || true
  fi
  exit 1
fi"#
            }
            InstallTarget::Binary(_) => {
                r#"pid="$1"; src="$2"; dst="$3"; staging="$4"; shift 4
i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -ge 300 ]; then break; fi
  sleep 0.1
done
backup="${dst}.old.$$"
rm -f "$backup"
if [ -e "$dst" ]; then
  mv "$dst" "$backup" || exit 1
fi
if mv "$src" "$dst"; then
  chmod +x "$dst" || true
  rm -rf "$backup" "$staging"
  "$dst" "$@" >/dev/null 2>&1 &
else
  if [ -e "$backup" ]; then
    mv "$backup" "$dst" || true
  fi
  exit 1
fi"#
            }
        };

        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(script)
            .arg("bookmark-updater")
            .arg(pid.to_string())
            .arg(&staged.payload_path)
            .arg(staged.target.path())
            .arg(&staged.staging_dir);
        for f in open_files {
            cmd.arg(f);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        cmd.spawn().context("launching update helper")?;
        Ok(())
    }
    #[cfg(windows)]
    {
        let script = r#"
param($PidToWait, $Src, $Dst, $Staging)
for ($i = 0; $i -lt 300; $i++) {
    if (-not (Get-Process -Id $PidToWait -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 100
}
$Backup = "$Dst.old"
if (Test-Path $Backup) { Remove-Item -Force $Backup -ErrorAction SilentlyContinue }
if (Test-Path $Dst) { Move-Item -Force $Dst $Backup }
try {
    Move-Item -Force $Src $Dst
    if (Test-Path $Backup) { Remove-Item -Force $Backup -ErrorAction SilentlyContinue }
    if (Test-Path $Staging) { Remove-Item -Recurse -Force $Staging -ErrorAction SilentlyContinue }
    if ($args.Count -gt 0) {
        Start-Process -FilePath $Dst -ArgumentList $args
    } else {
        Start-Process -FilePath $Dst
    }
} catch {
    if (Test-Path $Backup) { Move-Item -Force $Backup $Dst }
    exit 1
}
"#;
        let script_path = staged.staging_dir.join("apply-update.ps1");
        fs::write(&script_path, script).context("writing Windows update script")?;
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script_path)
            .arg(pid.to_string())
            .arg(&staged.payload_path)
            .arg(staged.target.path())
            .arg(&staged.staging_dir);
        for f in open_files {
            cmd.arg(f);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        cmd.spawn().context("launching Windows update helper")?;
        Ok(())
    }
}

// --------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_ordering() {
        let v = |s| Version::parse(s).unwrap();
        assert_eq!(v("v0.1.3"), v("0.1.3"));
        assert_eq!(v("V1.2.3+build.9"), v("1.2.3"));
        assert!(v("0.1.4") > v("0.1.3"));
        assert!(v("0.2.0") > v("0.1.99"));
        assert!(v("1.0.0") > v("0.9.9"));
        assert!(v("0.1.4") > v("0.1.4-alpha.1"));
        assert!(v("0.1.4-alpha.10") > v("0.1.4-alpha.2"));
        assert!(v("0.1.4-beta.1") > v("0.1.4-alpha.9"));
        assert!(v("0.1.4-1") < v("0.1.4-alpha"));
        assert!(Version::parse("").is_none());
        assert!(Version::parse("not-a-version").is_none());
        assert!(Version::parse("1.2.3.4").is_none());
        assert!(Version::parse("1.2.3-").is_none());
        assert_eq!(v("v0.1.4-rc.1").to_string(), "0.1.4-rc.1");
    }

    #[test]
    fn selects_newest_non_draft_release_and_matching_asset() {
        let json = r#"[
            {
                "tag_name": "v0.1.5",
                "name": "Draft 0.1.5",
                "html_url": "https://github.com/thekaharis/bookmark/releases/tag/v0.1.5",
                "draft": true,
                "prerelease": false,
                "assets": []
            },
            {
                "tag_name": "v0.1.4",
                "name": "Bookmark 0.1.4",
                "html_url": "https://github.com/thekaharis/bookmark/releases/tag/v0.1.4",
                "body": "Bug fixes",
                "draft": false,
                "prerelease": true,
                "assets": [
                    {
                        "name": "Bookmark-0.1.4-macos-universal.zip",
                        "size": 8000000,
                        "browser_download_url": "https://example.com/universal.zip",
                        "url": "https://api.github.com/assets/1"
                    },
                    {
                        "name": "Bookmark-0.1.4-macos-arm64.zip",
                        "size": 5500000,
                        "browser_download_url": "https://example.com/arm64.zip",
                        "url": "https://api.github.com/assets/2",
                        "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                    },
                    {
                        "name": "Bookmark-0.1.4-macos-arm64.zip.sha256",
                        "size": 90,
                        "browser_download_url": "https://example.com/arm64.zip.sha256",
                        "url": "https://api.github.com/assets/3"
                    }
                ]
            },
            {
                "tag_name": "v0.1.3",
                "name": "v0.1.3",
                "html_url": "https://github.com/thekaharis/bookmark/releases/tag/v0.1.3",
                "draft": false,
                "prerelease": true,
                "assets": []
            }
        ]"#;

        let cur = Version::parse("0.1.3").unwrap();
        let rel = select_update_from_json(json, &cur, "macos", "aarch64", false).unwrap().expect("update found");
        assert_eq!(rel.tag, "v0.1.4");
        assert_eq!(rel.version, Version::parse("0.1.4").unwrap());
        let asset = rel.asset.expect("arm64 asset");
        assert_eq!(asset.name, "Bookmark-0.1.4-macos-arm64.zip");
        assert_eq!(asset.sha256.as_deref(), Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"));

        // Intel Mac falls back to universal when no x86_64 build exists.
        let intel = select_update_from_json(json, &cur, "macos", "x86_64", false).unwrap().expect("update found");
        assert_eq!(intel.asset.expect("universal asset").name, "Bookmark-0.1.4-macos-universal.zip");

        // Linux sees the release with no auto-install asset (opens browser).
        let linux = select_update_from_json(json, &cur, "linux", "x86_64", false).unwrap().expect("update found");
        assert!(linux.asset.is_none());

        // Already on 0.1.4: no update.
        let same = Version::parse("0.1.4").unwrap();
        assert!(select_update_from_json(json, &same, "macos", "aarch64", false).unwrap().is_none());
    }

    #[test]
    fn prefers_release_with_matching_asset_over_incomplete_newer_release() {
        let json = r#"[
            {
                "tag_name": "v0.1.5",
                "html_url": "https://example.com/v0.1.5",
                "draft": false,
                "assets": []
            },
            {
                "tag_name": "v0.1.4",
                "html_url": "https://example.com/v0.1.4",
                "draft": false,
                "assets": [
                    {
                        "name": "Bookmark-0.1.4-macos-arm64.zip",
                        "size": 100,
                        "browser_download_url": "https://example.com/a.zip",
                        "url": "https://api.github.com/assets/1"
                    }
                ]
            }
        ]"#;
        let cur = Version::parse("0.1.3").unwrap();
        let rel = select_update_from_json(json, &cur, "macos", "aarch64", false).unwrap().unwrap();
        assert_eq!(rel.tag, "v0.1.4");
    }

    #[test]
    fn classifies_app_bundle_and_standalone_binary() {
        assert_eq!(
            classify_exe(Path::new("/Applications/Bookmark.app/Contents/MacOS/bookmark")),
            InstallTarget::MacAppBundle(PathBuf::from("/Applications/Bookmark.app"))
        );
        assert_eq!(
            classify_exe(Path::new("/usr/local/bin/bookmark")),
            InstallTarget::Binary(PathBuf::from("/usr/local/bin/bookmark"))
        );
    }

    #[test]
    fn rejects_app_translocation() {
        let translocated = InstallTarget::MacAppBundle(PathBuf::from(
            "/private/var/folders/xx/yy/T/AppTranslocation/1234/d/Bookmark.app",
        ));
        let err = validate_install_target(&translocated).unwrap_err();
        assert!(err.to_string().contains("Applications"));
    }

    #[test]
    fn finds_app_bundle_in_extracted_dir() {
        let dir = std::env::temp_dir().join(format!("bookmark-updater-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let exe = dir.join("Bookmark.app/Contents/MacOS/bookmark");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"bin").unwrap();

        let bundle = find_payload(&dir, &InstallTarget::MacAppBundle(PathBuf::from("/Applications/Bookmark.app"))).unwrap();
        assert_eq!(bundle, dir.join("Bookmark.app"));

        let bin = find_payload(&dir, &InstallTarget::Binary(PathBuf::from("/usr/local/bin/bookmark"))).unwrap();
        assert_eq!(bin, exe);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha256_matches_known_digest() {
        let path = std::env::temp_dir().join(format!("bookmark-sha-test-{}", std::process::id()));
        // NIST FIPS 180-4 test vector for "abc".
        fs::write(&path, b"abc").unwrap();
        let got = sha256_file(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert_eq!(got, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn progress_pct_handles_zero_and_clamps() {
        assert_eq!(progress_pct(0, 0), None);
        assert_eq!(progress_pct(0, 100), Some(0));
        assert_eq!(progress_pct(42, 100), Some(42));
        assert_eq!(progress_pct(150, 100), Some(100));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn extracts_macos_zip_and_finds_bundle() {
        let root = std::env::temp_dir().join(format!("bookmark-zip-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        let exe = src.join("Bookmark.app/Contents/MacOS/bookmark");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"fake-macho").unwrap();

        let zip = root.join("Bookmark-0.2.0-macos-arm64.zip");
        let status = Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(src.join("Bookmark.app"))
            .arg(&zip)
            .status()
            .unwrap();
        assert!(status.success(), "ditto zip failed");

        let extract = root.join("extract");
        fs::create_dir_all(&extract).unwrap();
        extract_archive(&zip, &extract).unwrap();

        let payload = find_payload(&extract, &InstallTarget::MacAppBundle(PathBuf::from("/Applications/Bookmark.app"))).unwrap();
        assert_eq!(payload, extract.join("Bookmark.app"));
        assert_eq!(fs::read(payload.join("Contents/MacOS/bookmark")).unwrap(), b"fake-macho");

        let _ = fs::remove_dir_all(&root);
    }
}
