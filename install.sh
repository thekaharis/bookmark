#!/bin/sh
# Install or update Bookmark on Apple Silicon Macs without Gatekeeper quarantine.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/thekaharis/bookmark/main/install.sh | sh
#
# Optional environment overrides:
#   BOOKMARK_VERSION=v0.2.0            Install a specific release tag (default: latest)
#   BOOKMARK_INSTALL_DIR=/Applications Destination folder (falls back to ~/Applications)
#   BOOKMARK_REPO=thekaharis/bookmark  GitHub repository to download from

set -eu

REPO="${BOOKMARK_REPO:-thekaharis/bookmark}"
REQUESTED_VERSION="${BOOKMARK_VERSION:-}"

fail() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1 || fail "required command not found: $1"
}

# Parse the first non-draft GitHub release containing a macos-arm64.zip asset.
# Outputs three tab-separated fields: tag_name, browser_download_url, sha256_hex (may be empty).
# Uses built-in macOS JXA (osascript) for real JSON.parse without needing jq or Xcode CLT.
parse_release_json() {
    /usr/bin/osascript -l JavaScript - "$1" <<'EOF'
ObjC.import("Foundation");

function run(argv) {
    var data = $.NSData.dataWithContentsOfFile(argv[0]);
    if (!data) return "";
    var text = $.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding).js;
    var parsed = JSON.parse(text);
    var releases = Array.isArray(parsed) ? parsed : [parsed];

    for (var i = 0; i < releases.length; i++) {
        var rel = releases[i];
        if (!rel || rel.draft) continue;
        var assets = rel.assets || [];
        for (var j = 0; j < assets.length; j++) {
            var asset = assets[j];
            var name = String(asset.name || "").toLowerCase();
            if (/macos.*(arm64|aarch64).*\.zip$/.test(name) && asset.browser_download_url) {
                var digest = String(asset.digest || "").trim();
                var m = digest.match(/^sha256:([0-9a-fA-F]{64})$/i);
                var sha = m ? m[1].toLowerCase() : "";
                return String(rel.tag_name || "") + "\t" + String(asset.browser_download_url) + "\t" + sha;
            }
        }
    }
    return "";
}
EOF
}

main() {
    os="$(uname -s)"
    arch="$(uname -m)"
    [ "$os" = "Darwin" ] || fail "install.sh is for macOS only (detected $os)"
    [ "$arch" = "arm64" ] || fail "prebuilt macOS binaries currently require Apple Silicon (arm64; detected $arch)"

    need_cmd curl
    need_cmd ditto
    need_cmd shasum
    need_cmd awk
    need_cmd osascript
    need_cmd mktemp

    if [ -n "${BOOKMARK_INSTALL_DIR:-}" ]; then
        install_dir="$BOOKMARK_INSTALL_DIR"
    elif [ -w "/Applications" ]; then
        install_dir="/Applications"
    else
        install_dir="$HOME/Applications"
    fi
    mkdir -p "$install_dir"
    [ -w "$install_dir" ] || fail "cannot write to $install_dir (set BOOKMARK_INSTALL_DIR to a writable folder)"

    if [ -n "$REQUESTED_VERSION" ]; then
        case "$REQUESTED_VERSION" in
            v*) tag_query="$REQUESTED_VERSION" ;;
            *)  tag_query="v$REQUESTED_VERSION" ;;
        esac
        api_url="https://api.github.com/repos/$REPO/releases/tags/$tag_query"
    else
        api_url="https://api.github.com/repos/$REPO/releases?per_page=10"
    fi

    tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/bookmark-install.XXXXXX")"
    trap 'rm -rf "$tmp_dir"' EXIT INT TERM

    printf 'Checking %s for Bookmark releases...\n' "$REPO"
    release_json="$tmp_dir/releases.json"
    curl -fsSL \
        -H "Accept: application/vnd.github+json" \
        -H "X-GitHub-Api-Version: 2022-11-28" \
        -H "User-Agent: Bookmark-Installer" \
        "$api_url" -o "$release_json" || fail "could not fetch release metadata from GitHub"

    parsed="$(parse_release_json "$release_json")"
    [ -n "$parsed" ] || fail "no matching macOS arm64 release archive found"

    tag="$(printf '%s' "$parsed" | cut -f1)"
    download_url="$(printf '%s' "$parsed" | cut -f2)"
    expected_sha256="$(printf '%s' "$parsed" | cut -f3)"

    archive="$tmp_dir/Bookmark.zip"
    printf 'Downloading Bookmark %s...\n' "$tag"
    curl -fSL --progress-bar -H "User-Agent: Bookmark-Installer" "$download_url" -o "$archive" \
        || fail "download failed"

    if [ -n "$expected_sha256" ]; then
        actual_sha256="$(shasum -a 256 "$archive" | awk '{print tolower($1)}')"
        [ "$actual_sha256" = "$expected_sha256" ] \
            || fail "SHA-256 checksum mismatch (expected $expected_sha256, got $actual_sha256)"
    fi

    extract_dir="$tmp_dir/extract"
    mkdir -p "$extract_dir"
    ditto -xk "$archive" "$extract_dir"

    staged_app="$extract_dir/Bookmark.app"
    [ -x "$staged_app/Contents/MacOS/bookmark" ] || fail "archive did not contain a valid Bookmark.app"

    # Defensive: curl doesn't attach quarantine, but strip it just in case.
    xattr -dr com.apple.quarantine "$staged_app" 2>/dev/null || true

    dest_app="$install_dir/Bookmark.app"
    backup_app="$install_dir/.Bookmark.app.old.$$"
    had_existing=0

    if [ -e "$dest_app" ]; then
        had_existing=1
        rm -rf "$backup_app"
        mv "$dest_app" "$backup_app"
    fi

    if mv "$staged_app" "$dest_app"; then
        [ "$had_existing" -eq 1 ] && rm -rf "$backup_app"
    else
        [ "$had_existing" -eq 1 ] && mv "$backup_app" "$dest_app"
        fail "could not move Bookmark.app into $install_dir"
    fi

    printf '\nInstalled Bookmark %s to %s\n' "$tag" "$dest_app"
    printf 'Launch it from Spotlight/Applications or run:\n  open "%s"\n' "$dest_app"
}

main "$@"
