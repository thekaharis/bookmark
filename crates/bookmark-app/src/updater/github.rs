//! GitHub Releases API queries, authentication, and platform asset matching.

use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

use super::{REPO, ReleaseAsset, ReleaseInfo, Version, current_version, current_version_str};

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
    let repo = std::env::var("BOOKMARK_UPDATE_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| REPO.to_owned());
    format!("https://api.github.com/repos/{repo}/releases?per_page=10")
}

pub(crate) fn env_token() -> Option<String> {
    std::env::var("BOOKMARK_GITHUB_TOKEN")
        .ok()
        .or_else(|| std::env::var("GITHUB_TOKEN").ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Ask the GitHub CLI for a token when checking a private repo on a developer machine.
pub(crate) fn gh_cli_token() -> Option<String> {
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
            let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !token.is_empty() {
                return Some(token);
            }
        }
    }
    None
}

pub(crate) fn check_latest_release() -> Result<Option<ReleaseInfo>> {
    let url = releases_api_url();
    let explicit_token = env_token();
    let mut used_auth = explicit_token.is_some();

    let (mut status, mut body) = fetch_json(&url, explicit_token.as_deref())?;
    if status == 404 && explicit_token.is_none()
        && let Some(token) = gh_cli_token()
    {
        // Private repo fallback (e.g. during development before public launch).
        used_auth = true;
        (status, body) = fetch_json(&url, Some(&token))?;
    }

    if !(200..300).contains(&status) {
        bail!("GitHub returned HTTP {status}");
    }
    let current = current_version();
    select_update_from_json(&body, &current, std::env::consts::OS, std::env::consts::ARCH, used_auth)
}

/// Parse GitHub's `/releases` JSON array (or single release object) and pick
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
        .filter(|rel| !rel.draft)
        .filter_map(|rel| {
            let version = Version::parse(&rel.tag_name)?;
            if version <= *current {
                return None;
            }
            let asset = pick_best_asset(&rel.assets, os, arch);
            let name = rel.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| rel.tag_name.clone());
            Some(ReleaseInfo {
                tag: rel.tag_name,
                version,
                name,
                html_url: rel.html_url,
                body: rel.body.unwrap_or_default(),
                asset,
                authenticated,
            })
        })
        .collect();

    // Prefer releases that have a matching auto-install asset for this platform,
    // breaking ties by highest version.
    candidates.sort_by(|a, b| a.asset.is_some().cmp(&b.asset.is_some()).then_with(|| a.version.cmp(&b.version)));
    Ok(candidates.pop())
}

fn parse_sha256_digest(digest: Option<&str>) -> Option<String> {
    let raw = digest?.trim();
    let hex = raw
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("sha256:"))
        .map(|_| &raw[7..])
        .unwrap_or(raw)
        .trim();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
}

fn pick_best_asset(assets: &[GhAsset], os: &str, arch: &str) -> Option<ReleaseAsset> {
    let best = assets
        .iter()
        .filter_map(|asset| asset_match_score(&asset.name, os, arch).map(|score| (score, asset)))
        .max_by_key(|(score, _)| *score)
        .map(|(_, asset)| asset)?;

    Some(ReleaseAsset {
        name: best.name.clone(),
        size: best.size,
        browser_download_url: best.browser_download_url.clone(),
        api_url: best.url.clone(),
        sha256: parse_sha256_digest(best.digest.as_deref()),
    })
}

/// Score how well an asset filename fits `(os, arch)`. Higher wins; `None` disqualifies it.
fn asset_match_score(name: &str, os: &str, arch: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".sha256") || lower.ends_with(".sig") || lower.ends_with(".asc") || lower.ends_with(".txt") {
        return None;
    }

    let os_matches = match os {
        "macos" => lower.contains("macos") || lower.contains("darwin") || lower.contains("osx"),
        "linux" => lower.contains("linux"),
        "windows" => lower.contains("windows") || lower.contains("win64") || lower.contains("win32"),
        _ => false,
    };
    if !os_matches {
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

pub(crate) fn curl_bin() -> &'static str {
    if cfg!(target_os = "macos") && Path::new("/usr/bin/curl").exists() {
        "/usr/bin/curl"
    } else {
        "curl"
    }
}

/// Pass an Authorization header to `curl` via `--config -` on stdin so tokens
/// never appear in process argument lists.
pub(crate) fn spawn_curl_with_auth(cmd: &mut Command, token: Option<&str>) -> Result<Child> {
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
    let user_agent = format!("Bookmark/{}", current_version_str());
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
        &format!("User-Agent: {user_agent}"),
        "-w",
        "\n%{http_code}",
        url,
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let child = spawn_curl_with_auth(&mut cmd, token)?;
    let out = child.wait_with_output().context("waiting for curl")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        bail!("{}", if stderr.is_empty() { "network request failed".to_owned() } else { stderr });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, code_str) = text.rsplit_once('\n').ok_or_else(|| anyhow!("unexpected curl response"))?;
    let status: u16 = code_str.trim().parse().context("parsing HTTP status code")?;
    Ok((status, body.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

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

        let intel = select_update_from_json(json, &cur, "macos", "x86_64", false).unwrap().expect("update found");
        assert_eq!(intel.asset.expect("universal asset").name, "Bookmark-0.1.4-macos-universal.zip");

        let linux = select_update_from_json(json, &cur, "linux", "x86_64", false).unwrap().expect("update found");
        assert!(linux.asset.is_none());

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
}
