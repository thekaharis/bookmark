//! Downloading, verifying, extracting, staging, and swapping an update on restart.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use eframe::egui;

use super::github::{curl_bin, env_token, gh_cli_token, spawn_curl_with_auth};
use super::{InstallTarget, ReleaseAsset, ReleaseInfo, StagedUpdate, WorkerMsg, current_version_str};

// --------------------------------------------------- download, verify, stage

pub(crate) fn download_and_stage(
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
        verify_download(&archive_path, asset)?;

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

fn verify_download(archive_path: &Path, asset: &ReleaseAsset) -> Result<()> {
    let meta = fs::metadata(archive_path).context("checking downloaded archive")?;
    if meta.len() == 0 {
        bail!("downloaded archive was empty");
    }
    if asset.size > 0 && meta.len() != asset.size {
        bail!("download was incomplete ({} of {} bytes)", meta.len(), asset.size);
    }
    if let Some(expected) = &asset.sha256 {
        let actual = sha256_file(archive_path)?;
        if !actual.eq_ignore_ascii_case(expected) {
            bail!("checksum mismatch (expected {expected}, got {actual})");
        }
    }
    Ok(())
}

fn download_asset(
    release: &ReleaseInfo,
    asset: &ReleaseAsset,
    dst: &Path,
    tx: &Sender<WorkerMsg>,
    ctx: &egui::Context,
) -> Result<()> {
    let user_agent = format!("Bookmark/{}", current_version_str());
    let token = if release.authenticated { env_token().or_else(gh_cli_token) } else { None };
    let (url, use_api_octet_stream) = if token.is_some() && !asset.api_url.is_empty() {
        (asset.api_url.as_str(), true)
    } else {
        (asset.browser_download_url.as_str(), false)
    };
    if url.is_empty() {
        bail!("release asset has no download URL");
    }

    let mut cmd = Command::new(curl_bin());
    cmd.args(["-fsSL", "--connect-timeout", "15", "--max-time", "600", "-H", &format!("User-Agent: {user_agent}")]);
    if use_api_octet_stream {
        cmd.args(["-H", "Accept: application/octet-stream"]);
    }
    cmd.arg("-o").arg(dst).arg(url).stdout(Stdio::null()).stderr(Stdio::piped());

    let mut child = spawn_curl_with_auth(&mut cmd, token.as_deref())?;
    let mut last_reported_bytes = 0u64;
    loop {
        if let Some(status) = child.try_wait().context("polling download")? {
            if !status.success() {
                let mut stderr_text = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    use std::io::Read;
                    let _ = stderr.read_to_string(&mut stderr_text);
                }
                let trimmed = stderr_text.trim();
                bail!("{}", if trimmed.is_empty() { "download failed" } else { trimmed });
            }
            let final_bytes = fs::metadata(dst).map(|m| m.len()).unwrap_or(asset.size);
            let _ = tx.send(WorkerMsg::Progress { downloaded: final_bytes, total: asset.size.max(final_bytes) });
            ctx.request_repaint();
            return Ok(());
        }
        let current_bytes = fs::metadata(dst).map(|m| m.len()).unwrap_or(0);
        if current_bytes != last_reported_bytes {
            last_reported_bytes = current_bytes;
            let _ = tx.send(WorkerMsg::Progress { downloaded: current_bytes, total: asset.size });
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

fn run_checked(mut cmd: Command, tool_name: &str, context_msg: &str) -> Result<()> {
    let out = cmd.output().with_context(|| context_msg.to_owned())?;
    if !out.status.success() {
        bail!("{tool_name} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

fn extract_archive(archive: &Path, dst: &Path) -> Result<()> {
    let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        let mut cmd = Command::new("tar");
        cmd.args(["-xzf"]).arg(archive).arg("-C").arg(dst);
        return run_checked(cmd, "tar", "extracting tar.gz");
    }
    if name.ends_with(".zip") {
        #[cfg(target_os = "macos")]
        {
            let mut cmd = Command::new("/usr/bin/ditto");
            cmd.args(["-x", "-k"]).arg(archive).arg(dst);
            return run_checked(cmd, "ditto", "extracting zip with ditto");
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let mut cmd = Command::new("unzip");
            cmd.args(["-q", "-o"]).arg(archive).arg("-d").arg(dst);
            return run_checked(cmd, "unzip", "extracting zip");
        }
        #[cfg(windows)]
        {
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", "Expand-Archive -LiteralPath $args[0] -DestinationPath $args[1] -Force"])
                .arg(archive)
                .arg(dst);
            return run_checked(cmd, "Expand-Archive", "extracting zip");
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

/// Determine whether `exe` lives inside a macOS `.app` bundle or is a standalone binary.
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
    probe_writable(parent).with_context(|| {
        format!("no write permission for {}; update manually or move Bookmark to a writable folder", parent.display())
    })
}

fn probe_writable(dir: &Path) -> Result<()> {
    let probe = dir.join(format!(".bookmark-update-probe-{}", std::process::id()));
    fs::OpenOptions::new().write(true).create_new(true).open(&probe)?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

fn find_payload(extract_dir: &Path, target: &InstallTarget) -> Result<PathBuf> {
    let is_app_bundle = |p: &Path| {
        p.is_dir() && p.extension().is_some_and(|e| e == "app") && p.join("Contents/MacOS/bookmark").is_file()
    };
    match target {
        InstallTarget::MacAppBundle(_) => find_in_dir(extract_dir, 2, &is_app_bundle)
            .ok_or_else(|| anyhow!("update archive did not contain a valid Bookmark.app bundle")),
        InstallTarget::Binary(dst_exe) => {
            let expected_name = dst_exe.file_name().and_then(|n| n.to_str()).unwrap_or("bookmark");
            if let Some(app) = find_in_dir(extract_dir, 2, &is_app_bundle) {
                let inner_bin = app.join("Contents/MacOS/bookmark");
                if inner_bin.is_file() {
                    return Ok(inner_bin);
                }
            }
            let default_name = if cfg!(windows) { "bookmark.exe" } else { "bookmark" };
            find_named_file(extract_dir, expected_name, 3)
                .or_else(|| find_named_file(extract_dir, default_name, 3))
                .ok_or_else(|| anyhow!("update archive did not contain the bookmark binary"))
        }
    }
}

fn find_named_file(dir: &Path, expected_name: &str, max_depth: usize) -> Option<PathBuf> {
    find_in_dir(dir, max_depth, &|path| {
        path.is_file() && path.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(expected_name))
    })
}

/// Depth-limited breadth-first search under `dir` skipping macOS `__MACOSX` metadata folders.
fn find_in_dir(dir: &Path, max_depth: usize, matches: &impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        if entry.file_name() == "__MACOSX" {
            continue;
        }
        let path = entry.path();
        if matches(&path) {
            return Some(path);
        }
        if path.is_dir() {
            subdirs.push(path);
        }
    }
    if max_depth > 0 {
        for subdir in subdirs {
            if let Some(found) = find_in_dir(&subdir, max_depth - 1, matches) {
                return Some(found);
            }
        }
    }
    None
}

// ------------------------------------------------------ apply and relaunch

pub(crate) fn spawn_apply_helper(staged: &StagedUpdate, pid: u32, open_files: &[PathBuf]) -> Result<()> {
    #[cfg(unix)]
    {
        // Wait up to 30 s for the running process to exit, atomically move the
        // old app/binary aside, move the staged payload into place (rolling back
        // if that fails), clean up temporary files, and relaunch with open files.
        let (post_swap, relaunch) = match &staged.target {
            InstallTarget::MacAppBundle(_) => (
                r#"rm -rf "$backup" "$staging"
  xattr -dr com.apple.quarantine "$dst" 2>/dev/null || true"#,
                r#"if [ "$#" -gt 0 ]; then
    open -n "$dst" --args "$@"
  else
    open -n "$dst"
  fi"#,
            ),
            InstallTarget::Binary(_) => (
                r#"chmod +x "$dst" || true
  rm -rf "$backup" "$staging""#,
                r#""$dst" "$@" >/dev/null 2>&1 &"#,
            ),
        };
        let script = format!(
            r#"pid="$1"; src="$2"; dst="$3"; staging="$4"; shift 4
i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -ge 300 ]; then break; fi
  sleep 0.1
done
backup="${{dst}}.old.$$"
rm -rf "$backup"
if [ -e "$dst" ]; then
  mv "$dst" "$backup" || exit 1
fi
if mv "$src" "$dst"; then
  {post_swap}
  {relaunch}
else
  if [ -e "$backup" ]; then
    mv "$backup" "$dst" || true
  fi
  exit 1
fi"#
        );

        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(&script)
            .arg("bookmark-updater")
            .arg(pid.to_string())
            .arg(&staged.payload_path)
            .arg(staged.target.path())
            .arg(&staged.staging_dir);
        for file in open_files {
            cmd.arg(file);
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
        for file in open_files {
            cmd.arg(file);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        cmd.spawn().context("launching Windows update helper")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// The layout `cargo xtask bundle` produces on Linux.
    #[cfg(target_os = "linux")]
    #[test]
    fn extracts_linux_tarball_and_finds_binary() {
        let root = std::env::temp_dir().join(format!("bookmark-tar-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let name = "Bookmark-0.3.1-linux-x86_64";
        let exe = root.join(name).join("bin/bookmark");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"fake-elf").unwrap();
        let archive = root.join(format!("{name}.tar.gz"));
        let status = Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(&root).arg(name).status().unwrap();
        assert!(status.success(), "tar failed");

        let extract = root.join("extract");
        fs::create_dir_all(&extract).unwrap();
        extract_archive(&archive, &extract).unwrap();
        let payload = find_payload(&extract, &InstallTarget::Binary(PathBuf::from("/home/me/.local/bin/bookmark"))).unwrap();
        assert_eq!(payload, extract.join(name).join("bin/bookmark"));

        let _ = fs::remove_dir_all(&root);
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
