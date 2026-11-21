//! Build helpers for Bookmark.
//!
//! ```text
//! cargo xtask icons    # render assets/brand/icon-light*.svg → Bookmark.icns + icon-256.png
//! cargo xtask bundle   # release build → target/release/Bookmark.app (macOS)
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use resvg::{tiny_skia, usvg};

const APP_NAME: &str = "Bookmark";
const BUNDLE_ID: &str = "io.github.thekaharis.bookmark";
const BIN: &str = "bookmark";
/// The app logo, drawn on a pixel grid by assets/brand/logo.py. The other files
/// in assets/brand are alternates.
const LOGO: &str = "assets/brand/icon-light.svg";
/// Hand-tuned masters for small sizes: a 1024 pixel-art icon scaled down to
/// 16–64 px turns to mush, so those sizes are drawn one icon pixel per cell
/// (64 px is the 32 px master doubled).
const LOGO_SMALL: [(u32, &str); 2] = [(16, "assets/brand/icon-light-16.svg"), (32, "assets/brand/icon-light-32.svg")];

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    match std::env::args().nth(1).as_deref() {
        Some("icons") => icons(&root),
        Some("bundle") => bundle(&root),
        _ => bail!("usage: cargo xtask <icons|bundle>"),
    }
}

fn render_png(tree: &usvg::Tree, size: u32, out: &Path) -> Result<()> {
    let mut pixmap = tiny_skia::Pixmap::new(size, size).context("pixmap")?;
    let scale = size as f32 / tree.size().width();
    resvg::render(tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap.save_png(out).with_context(|| format!("writing {}", out.display()))
}

fn load_svg(root: &Path, rel: &str) -> Result<usvg::Tree> {
    let svg = fs::read(root.join(rel)).with_context(|| format!("reading {rel}"))?;
    Ok(usvg::Tree::from_data(&svg, &usvg::Options::default())?)
}

fn icons(root: &Path) -> Result<()> {
    let tree = load_svg(root, LOGO)?;
    let small = LOGO_SMALL.iter().map(|&(px, rel)| Ok((px, load_svg(root, rel)?))).collect::<Result<Vec<_>>>()?;
    // The master to render `size` px from: a small one drawn at that size or at half of it.
    let source = |size: u32| small.iter().rev().find(|(px, _)| size == *px || size == px * 2).map_or(&tree, |(_, t)| t);

    // macOS iconset: every size at 1x and 2x.
    let iconset = root.join("target/icons/Bookmark.iconset");
    if iconset.exists() {
        fs::remove_dir_all(&iconset)?;
    }
    fs::create_dir_all(&iconset)?;
    for base in [16u32, 32, 128, 256, 512] {
        render_png(source(base), base, &iconset.join(format!("icon_{base}x{base}.png")))?;
        render_png(source(base * 2), base * 2, &iconset.join(format!("icon_{base}x{base}@2x.png")))?;
    }

    let icns = root.join("assets/brand/Bookmark.icns");
    let status = Command::new("iconutil").arg("-c").arg("icns").arg(&iconset).arg("-o").arg(&icns).status()?;
    ensure!(status.success(), "iconutil failed");

    // Small PNG embedded in the binary for the window/dock icon when run outside the .app.
    render_png(&tree, 256, &root.join("assets/brand/icon-256.png"))?;

    println!("wrote {}", icns.display());
    println!("wrote {}", root.join("assets/brand/icon-256.png").display());
    Ok(())
}

fn bundle(root: &Path) -> Result<()> {
    ensure!(cfg!(target_os = "macos"), ".app bundles are macOS only");

    let icns = root.join("assets/brand/Bookmark.icns");
    if !icns.exists() {
        icons(root)?;
    }

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo).current_dir(root).args(["build", "--release", "-p", "bookmark-app"]).status()?;
    ensure!(status.success(), "cargo build failed");

    let app: PathBuf = root.join(format!("target/release/{APP_NAME}.app"));
    if app.exists() {
        fs::remove_dir_all(&app)?;
    }
    let contents = app.join("Contents");
    fs::create_dir_all(contents.join("MacOS"))?;
    fs::create_dir_all(contents.join("Resources"))?;

    fs::copy(root.join(format!("target/release/{BIN}")), contents.join("MacOS").join(BIN))?;
    fs::copy(&icns, contents.join("Resources/Bookmark.icns"))?;
    fs::write(contents.join("PkgInfo"), "APPL????")?;
    fs::write(contents.join("Info.plist"), info_plist(env!("CARGO_PKG_VERSION")))?;

    // Ad-hoc by default, so the bundle stays valid on Apple Silicon. macOS ties
    // folder permissions to the signature, and an ad-hoc one changes with every
    // build, so set BOOKMARK_SIGN_IDENTITY (e.g. "Apple Development: …" or a
    // self-signed code-signing certificate) to keep permissions across rebuilds.
    let identity = std::env::var("BOOKMARK_SIGN_IDENTITY").unwrap_or_else(|_| "-".into());
    let status = Command::new("codesign").args(["--force", "--sign", &identity]).arg(&app).status()?;
    ensure!(status.success(), "codesign failed");

    println!("built {}", app.display());
    Ok(())
}

fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>{APP_NAME}</string>
    <key>CFBundleDisplayName</key><string>{APP_NAME}</string>
    <key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
    <key>CFBundleExecutable</key><string>{BIN}</string>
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
