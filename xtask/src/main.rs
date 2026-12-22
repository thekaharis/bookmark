//! Build helpers for Bookmark.
//!
//! ```text
//! cargo xtask icons    # render assets/brand/icon-light*.svg → Bookmark.icns + icon-256.png
//! cargo xtask bundle   # release build → target/release/Bookmark.app (macOS)
//!                      #   or target/release/Bookmark-<version>-linux-<arch>.tar.gz (Linux)
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use resvg::{tiny_skia, usvg};

const APP_NAME: &str = "Bookmark";
const BUNDLE_ID: &str = "io.github.thekaharis.bookmark";
const BINARY_NAME: &str = "bookmark";

/// The full-size app logo, generated on a pixel grid by `assets/brand/logo.py`.
const LOGO_SVG: &str = "assets/brand/icon-light.svg";
/// Hand-tuned masters for small sizes: a 1024 px pixel-art icon scaled down to
/// 16–64 px turns muddy, so small sizes are drawn one icon pixel per cell
/// (64 px is the 32 px master doubled).
const SMALL_LOGO_MASTERS: [(u32, &str); 2] = [
    (16, "assets/brand/icon-light-16.svg"),
    (32, "assets/brand/icon-light-32.svg"),
];

fn main() -> Result<()> {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    match std::env::args().nth(1).as_deref() {
        Some("icons") => generate_icons(&workspace_root),
        Some("bundle") if cfg!(target_os = "linux") => build_linux_tarball(&workspace_root),
        Some("bundle") => build_macos_bundle(&workspace_root),
        _ => bail!("usage: cargo xtask <icons|bundle>"),
    }
}

fn render_svg_to_png(tree: &usvg::Tree, size_px: u32, output_path: &Path) -> Result<()> {
    let mut pixmap = tiny_skia::Pixmap::new(size_px, size_px).context("allocating icon pixmap")?;
    let scale = size_px as f32 / tree.size().width();
    resvg::render(tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap.save_png(output_path).with_context(|| format!("writing {}", output_path.display()))
}

fn load_svg(workspace_root: &Path, relative_path: &str) -> Result<usvg::Tree> {
    let bytes = fs::read(workspace_root.join(relative_path)).with_context(|| format!("reading {relative_path}"))?;
    Ok(usvg::Tree::from_data(&bytes, &usvg::Options::default())?)
}

/// The logo masters, parsed.
struct Logo {
    full: usvg::Tree,
    small: Vec<(u32, usvg::Tree)>,
}

impl Logo {
    fn load(workspace_root: &Path) -> Result<Self> {
        let small = SMALL_LOGO_MASTERS
            .iter()
            .map(|&(px, rel)| Ok((px, load_svg(workspace_root, rel)?)))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { full: load_svg(workspace_root, LOGO_SVG)?, small })
    }

    /// Pick the small pixel-aligned master when rendering at its native size or 2x.
    fn master_for(&self, size_px: u32) -> &usvg::Tree {
        self.small
            .iter()
            .rev()
            .find(|(px, _)| size_px == *px || size_px == px * 2)
            .map_or(&self.full, |(_, tree)| tree)
    }
}

fn generate_icons(workspace_root: &Path) -> Result<()> {
    let logo = Logo::load(workspace_root)?;

    // macOS iconset: every standard size at 1x and 2x.
    let iconset_dir = workspace_root.join("target/icons/Bookmark.iconset");
    if iconset_dir.exists() {
        fs::remove_dir_all(&iconset_dir)?;
    }
    fs::create_dir_all(&iconset_dir)?;
    for base_px in [16u32, 32, 128, 256, 512] {
        render_svg_to_png(logo.master_for(base_px), base_px, &iconset_dir.join(format!("icon_{base_px}x{base_px}.png")))?;
        render_svg_to_png(
            logo.master_for(base_px * 2),
            base_px * 2,
            &iconset_dir.join(format!("icon_{base_px}x{base_px}@2x.png")),
        )?;
    }

    let icns_path = workspace_root.join("assets/brand/Bookmark.icns");
    let status = Command::new("iconutil").args(["-c", "icns"]).arg(&iconset_dir).arg("-o").arg(&icns_path).status()?;
    ensure!(status.success(), "iconutil failed");

    // Embedded PNG for the window/Dock icon when running outside the `.app` bundle.
    let png_256 = workspace_root.join("assets/brand/icon-256.png");
    render_svg_to_png(&logo.full, 256, &png_256)?;

    println!("wrote {}", icns_path.display());
    println!("wrote {}", png_256.display());
    Ok(())
}

fn cargo_build_release(workspace_root: &Path, packages: &[&str]) -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(workspace_root).args(["build", "--release", "--locked"]);
    for package in packages {
        cmd.args(["-p", package]);
    }
    ensure!(cmd.status()?.success(), "cargo build failed");
    Ok(())
}

/// A tarball laid out like an install prefix (`bin/`, `share/`), which `install.sh` copies
/// into `~/.local`. The in-app updater looks for this file name and for `bookmark` inside.
fn build_linux_tarball(workspace_root: &Path) -> Result<()> {
    cargo_build_release(workspace_root, &["bookmark-app", "bookmark-cli"])?;

    let release_dir = workspace_root.join("target/release");
    let name = format!("{APP_NAME}-{}-linux-{}", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH);
    let stage = release_dir.join(&name);
    if stage.exists() {
        fs::remove_dir_all(&stage)?;
    }

    let bin_dir = stage.join("bin");
    fs::create_dir_all(&bin_dir)?;
    for binary in [BINARY_NAME, "bm"] {
        fs::copy(release_dir.join(binary), bin_dir.join(binary)).with_context(|| format!("copying {binary}"))?;
    }

    let applications_dir = stage.join("share/applications");
    fs::create_dir_all(&applications_dir)?;
    fs::write(applications_dir.join(format!("{BUNDLE_ID}.desktop")), DESKTOP_ENTRY)?;

    let logo = Logo::load(workspace_root)?;
    for size_px in [16u32, 32, 48, 64, 128, 256, 512] {
        let icon_dir = stage.join(format!("share/icons/hicolor/{size_px}x{size_px}/apps"));
        fs::create_dir_all(&icon_dir)?;
        render_svg_to_png(logo.master_for(size_px), size_px, &icon_dir.join(format!("{BUNDLE_ID}.png")))?;
    }

    let archive = release_dir.join(format!("{name}.tar.gz"));
    let status = Command::new("tar")
        .args(["--owner=0", "--group=0", "-czf"])
        .arg(&archive)
        .arg("-C")
        .arg(&release_dir)
        .arg(&name)
        .status()?;
    ensure!(status.success(), "tar failed");

    println!("built {}", archive.display());
    Ok(())
}

/// `install.sh` replaces `bookmark` in `Exec` with the full path. The file is named after
/// the window's app ID (`APP_ID` in bookmark-app), which is how Wayland finds the icon.
const DESKTOP_ENTRY: &str = "\
[Desktop Entry]
Type=Application
Name=Bookmark
GenericName=PDF Reader
Comment=Read, annotate and rearrange PDF documents
Exec=bookmark %F
Icon=io.github.thekaharis.bookmark
Terminal=false
Categories=Office;Viewer;
Keywords=pdf;reader;annotate;merge;split;
MimeType=application/pdf;
StartupWMClass=io.github.thekaharis.bookmark
";

fn build_macos_bundle(workspace_root: &Path) -> Result<()> {
    ensure!(cfg!(target_os = "macos"), ".app bundles are macOS only");

    let icns_path = workspace_root.join("assets/brand/Bookmark.icns");
    if !icns_path.exists() {
        generate_icons(workspace_root)?;
    }

    cargo_build_release(workspace_root, &["bookmark-app"])?;

    let app_dir: PathBuf = workspace_root.join(format!("target/release/{APP_NAME}.app"));
    if app_dir.exists() {
        fs::remove_dir_all(&app_dir)?;
    }
    let contents_dir = app_dir.join("Contents");
    fs::create_dir_all(contents_dir.join("MacOS"))?;
    fs::create_dir_all(contents_dir.join("Resources"))?;

    fs::copy(workspace_root.join(format!("target/release/{BINARY_NAME}")), contents_dir.join("MacOS").join(BINARY_NAME))?;
    fs::copy(&icns_path, contents_dir.join("Resources/Bookmark.icns"))?;
    fs::write(contents_dir.join("PkgInfo"), "APPL????")?;
    fs::write(contents_dir.join("Info.plist"), build_info_plist(env!("CARGO_PKG_VERSION")))?;

    // Ad-hoc signed by default so the bundle launches on Apple Silicon. macOS ties
    // folder permissions to the signature and an ad-hoc one changes each build, so set
    // BOOKMARK_SIGN_IDENTITY to a stable signing identity to preserve permissions across rebuilds.
    let identity = std::env::var("BOOKMARK_SIGN_IDENTITY").unwrap_or_else(|_| "-".into());
    let status = Command::new("codesign").args(["--force", "--sign", &identity]).arg(&app_dir).status()?;
    ensure!(status.success(), "codesign failed");

    println!("built {}", app_dir.display());
    Ok(())
}

fn build_info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>{APP_NAME}</string>
    <key>CFBundleDisplayName</key><string>{APP_NAME}</string>
    <key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
    <key>CFBundleExecutable</key><string>{BINARY_NAME}</string>
    <key>CFBundleIconFile</key><string>Bookmark</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>{version}</string>
    <key>CFBundleVersion</key><string>{version}</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
    <!-- Offer Bookmark for PDFs in Finder (Open With, and as the default app). -->
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>PDF document</string>
            <key>CFBundleTypeRole</key><string>Editor</string>
            <key>LSHandlerRank</key><string>Alternate</string>
            <key>LSItemContentTypes</key><array><string>com.adobe.pdf</string></array>
        </dict>
    </array>
    <!-- Shown by macOS when quick open first searches these places for PDFs. -->
    <key>NSDocumentsFolderUsageDescription</key><string>Bookmark searches your Documents folder for PDFs to open.</string>
    <key>NSDownloadsFolderUsageDescription</key><string>Bookmark searches your Downloads folder for PDFs to open.</string>
    <key>NSDesktopFolderUsageDescription</key><string>Bookmark searches your Desktop for PDFs to open.</string>
    <key>NSFileProviderDomainUsageDescription</key><string>Bookmark searches your cloud drives for PDFs to open.</string>
</dict>
</plist>
"#
    )
}
