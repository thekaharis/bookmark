# Bookmark

A small, fast, low-memory PDF reader written in Rust on top of MuPDF.

## Build

Needs Rust (stable) and a C toolchain (Xcode Command Line Tools on macOS). MuPDF is
compiled from source by the `mupdf-sys` crate on first build (a few minutes).

```bash
cargo build --release
```

macOS app bundle (with the icon from `assets/brand/icon-light.svg`):

```bash
cargo xtask bundle     # → target/release/Bookmark.app
cargo xtask icons      # re-render Bookmark.icns + icon-256.png after changing the logo
```

## Run

```bash
target/release/bookmark path/to/file.pdf      # viewer
target/release/bm info file.pdf               # metadata
target/release/bm toc file.pdf                # chapters / outline
target/release/bm merge -o out.pdf a.pdf b.pdf
target/release/bm split file.pdf -r "1-3; 4; 5-end" -o outdir
target/release/bm bench file.pdf              # render every page, report timings
```

Viewer keys: ⌘O open · ⌘B sidebar · ⌘⇧B tabs · ⌘+ / ⌘− zoom · ⌘0 fit width · ← → page · Space / PageUp / PageDown · Home / End.

Tabs (right-hand pane): ⌘W close · ⌃Tab / ⌃⇧Tab or ⌘⇧] / ⌘⇧[ next/previous · ⌘1–⌘8 jump, ⌘9 last · drag to reorder · middle-click to close. Opening a file that is already open focuses its tab; several files on the command line open as several tabs.

The UI follows the system light/dark setting (toggle with the ◐ button) and uses SF Mono from macOS, falling back to Menlo, then to the built-in Hack.

See [ROADMAP.md](ROADMAP.md) for architecture, measurements and plans.

License: AGPL-3.0-or-later (required by MuPDF).
