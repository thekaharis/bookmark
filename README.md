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

### Keyboard

Bookmark is driven WordStar-style, so your hands never leave the keyboard. Hold Ctrl (`^`) for movement, or press a prefix (`^K`, `^Q`, `^O`) and then a key, with or without Ctrl. Hesitate after a prefix and its menu appears. **`^J` shows every shortcut.**

| Keys | Action |
|---|---|
| `^E` `^X` / `^W` `^Z` / `^R` `^C` | scroll a line / half a screen / a screen (up / down) |
| `^A` `^F` · `^S` `^D` | previous / next page · scroll left / right |
| `^Q R` `^Q C` | start / end of document |
| `^Q E` `^Q X` · `^Q S` `^Q D` | previous / next section · previous / next chapter |
| `^Q I` · `^Q F` · `^Q P` | go to page · find in contents · back to previous position |
| `^K 0–9` · `^Q 0–9` | set marker · jump to marker (saved per file) |
| `^K O` `^K F` `^K S` `^K D` `^K X` | open · recent files · save a copy · close · quit |
| `^K R` · `^K W` | merge PDFs · split pages |
| `^N` `^P` | next / previous tab |
| `^O =` `^O −` `^O 1` `^O W` | zoom in / out / 100% / fit width |
| `^O B` `^O T` `^O C` `^O I` `^O D` | sidebar · tabs · contents · info · dark/light |

The usual macOS chords still work too (⌘O, ⌘W, ⌘⇧O, ⌘S, ⌘±, ⌘0, ⌘B, ⌘⇧B, ⌘[, ⌃Tab, ⌘1–9), as do arrows, Space, PgUp/PgDn, Home/End. Tabs can also be reordered by dragging and closed with a middle-click.

Bookmark remembers recently opened files, the page you were on, and your markers in `~/Library/Application Support/Bookmark/recent.tsv` (set `BOOKMARK_DATA_DIR` to use another folder). Reopening a file picks up where you left off.

On Windows and Linux, Ctrl+X/C/V are taken by the clipboard before Bookmark sees them; use the arrow and PgUp/PgDn alternatives there.

The UI follows the system light/dark setting (toggle with the ◐ button) and uses SF Mono from macOS, falling back to Menlo, then to the built-in Hack.

See [ROADMAP.md](ROADMAP.md) for architecture, measurements and plans.

License: AGPL-3.0-or-later (required by MuPDF).
