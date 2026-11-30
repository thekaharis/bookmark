//! Self-updater: checks GitHub Releases for a newer version of Bookmark,
//! downloads and verifies the release archive on a background thread, and
//! swaps the installed app bundle (or standalone binary) on restart.
//!
//! No polling runs while idle: a single check runs on a short-lived thread at
//! startup (when enabled) or when requested in Preferences. HTTP and archive
//! operations shell out to OS tools (`curl`, `ditto`/`tar`/`unzip`, `shasum`)
//! so the binary stays lean and inherits the system TLS store and proxy settings.

mod github;
mod install;
mod version;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use anyhow::{Result, bail};
use eframe::egui;

use crate::links;

pub use version::Version;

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
    /// True when the release listing required authentication (private repository).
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
    /// The newest available release, if one has been discovered.
    pub fn release(&self) -> Option<&ReleaseInfo> {
        match self {
            UpdateState::Available(rel)
            | UpdateState::Downloading { release: rel, .. }
            | UpdateState::Installing { release: rel }
            | UpdateState::ReadyToRestart { release: rel, .. } => Some(rel),
            _ => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self, UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Installing { .. })
    }
}

/// Download progress percentage (`0..=100`), or `None` when total size is unknown.
pub fn progress_pct(downloaded: u64, total: u64) -> Option<u64> {
    downloaded.saturating_mul(100).checked_div(total).map(|pct| pct.min(100))
}

/// Notifications the viewer reacts to immediately when polling the updater.
#[derive(Debug)]
pub enum UpdateNotice {
    /// Download and extraction succeeded; ready to close and swap.
    ReadyToRestart,
    /// Download or install failed (state reverted to [`UpdateState::Available`]).
    Failed(String),
}

pub(crate) enum WorkerMsg {
    CheckDone { manual: bool, result: Result<Option<ReleaseInfo>, String> },
    Progress { downloaded: u64, total: u64 },
    Installing,
    Ready { release: ReleaseInfo, staged: StagedUpdate },
    InstallFailed { release: ReleaseInfo, error: String },
}

pub struct Updater {
    state: UpdateState,
    tx: Sender<WorkerMsg>,
    rx: Receiver<WorkerMsg>,
    /// Preserves staged files on disk once handed off to the detached restart helper.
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

    /// Check once in the background; network errors stay silent.
    pub fn check_in_background(&mut self, ctx: &egui::Context) {
        if !matches!(self.state, UpdateState::Idle) {
            return;
        }
        self.start_check(ctx, false);
    }

    /// User-triggered check (from Preferences); errors are surfaced in the UI.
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
            let result = github::check_latest_release().map_err(|err| format!("{err:#}"));
            let _ = tx.send(WorkerMsg::CheckDone { manual, result });
            ctx.request_repaint();
        });
    }

    /// Begin downloading and staging the available update.
    ///
    /// Returns an optional immediate toast message (e.g. when no platform asset
    /// exists and the release page was opened in the browser, or when the
    /// install directory is not writable).
    pub fn start_update(&mut self, ctx: &egui::Context) -> Option<String> {
        let release = match &self.state {
            UpdateState::Available(rel) => rel.clone(),
            _ => return None,
        };
        let Some(asset) = release.asset.clone() else {
            return match links::open_external(&release.html_url) {
                Ok(()) => Some(format!("Opened Bookmark {} release page", release.version)),
                Err(err) => Some(format!("Error: {err}")),
            };
        };

        let target = match install::detect_install_target().and_then(|t| install::validate_install_target(&t).map(|()| t)) {
            Ok(target) => target,
            Err(err) => return Some(format!("Error: {err:#}")),
        };

        let total = asset.size;
        self.state = UpdateState::Downloading { release: release.clone(), downloaded: 0, total };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            match install::download_and_stage(&release, &asset, &target, &tx, &ctx) {
                Ok(staged) => {
                    let _ = tx.send(WorkerMsg::Ready { release, staged });
                }
                Err(err) => {
                    let _ = tx.send(WorkerMsg::InstallFailed { release, error: format!("{err:#}") });
                }
            }
            ctx.request_repaint();
        });
        None
    }

    /// Drain status updates from background worker threads.
    pub fn poll(&mut self) -> Option<UpdateNotice> {
        let mut notice = None;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                WorkerMsg::CheckDone { manual, result } => match result {
                    Ok(Some(release)) => self.state = UpdateState::Available(release),
                    Ok(None) => self.state = UpdateState::UpToDate,
                    Err(err) => self.state = if manual { UpdateState::Error(err) } else { UpdateState::Idle },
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

    /// Spawn a detached helper that waits for this process to exit, swaps the
    /// staged app/binary into place, and relaunches it with `open_files`.
    pub fn apply_and_relaunch(&mut self, open_files: &[PathBuf]) -> Result<()> {
        let staged = match &self.state {
            UpdateState::ReadyToRestart { staged, .. } => staged.clone(),
            _ => bail!("no update is ready to install"),
        };
        install::validate_install_target(&staged.target)?;
        install::spawn_apply_helper(&staged, std::process::id(), open_files)?;
        self.handed_off = true;
        Ok(())
    }
}

/// Optional mock state for UI testing and `devshot` (`BOOKMARK_UPDATE_MOCK=0.2.0`
/// or `downloading:0.2.0`, `installing:0.2.0`, `ready:0.2.0`).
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_pct_handles_zero_and_clamps() {
        assert_eq!(progress_pct(0, 0), None);
        assert_eq!(progress_pct(0, 100), Some(0));
        assert_eq!(progress_pct(42, 100), Some(42));
        assert_eq!(progress_pct(150, 100), Some(100));
    }
}
