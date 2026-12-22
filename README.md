# Bookmark

A small, fast, low-memory PDF reader written in Rust on top of MuPDF.

## Install (macOS on Apple Silicon, Linux on x86_64)

```bash
curl -fsSL https://raw.githubusercontent.com/thekaharis/bookmark/main/install.sh | sh
```

This downloads the latest release from GitHub, verifies its SHA-256 checksum, and installs it:

- **macOS:** `Bookmark.app` in `/Applications`, without triggering Gatekeeper quarantine.
- **Linux:** `bookmark` and `bm` in `~/.local/bin`, plus an app menu entry and icons in `~/.local/share` (set `BOOKMARK_INSTALL_DIR` to use another prefix). Needs glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36, or later), Vulkan or OpenGL ES graphics, and Wayland or X11. File dialogs use xdg-desktop-portal, printing uses CUPS (`lp`).

If you never chose a default PDF reader, Linux may start opening PDFs in Bookmark once it is installed. To choose it explicitly (or another app, by its `.desktop` name): `xdg-mime default io.github.thekaharis.bookmark.desktop application/pdf`.

## Build

Needs Rust (stable) and a C toolchain (Xcode Command Line Tools on macOS; a C/C++ compiler, make, pkg-config and libclang on Linux). MuPDF is
compiled from source by the `mupdf-sys` crate on first build (a few minutes). That crate
comes from a [fork](https://github.com/thekaharis/mupdf-rs/tree/bookmark-0.8.0) with one
build-time patch (parallel JPEG 2000 decoding), so the first build also fetches it and
MuPDF's sources from GitHub.

```bash
cargo build --release
```

App bundle on macOS, install archive on Linux (with the icon from `assets/brand/icon-light.svg`):

```bash
cargo xtask bundle     # → target/release/Bookmark.app or Bookmark-<version>-linux-x86_64.tar.gz
BOOKMARK_ARCHIVE=target/release/Bookmark-<version>-linux-x86_64.tar.gz ./install.sh   # Linux: install that archive
python3 assets/brand/logo.py   # redraw the logo SVGs (pixel grids live in that script)
cargo xtask icons      # re-render Bookmark.icns + icon-256.png after changing the logo
```

## Run

```bash
target/release/bookmark path/to/file.pdf      # viewer
target/release/bm info file.pdf               # metadata (pass --password for encrypted PDFs)
target/release/bm toc file.pdf                # chapters / outline
target/release/bm merge -o out.pdf a.pdf b.pdf
target/release/bm split file.pdf -r "1-3; 4; 5-end" -o outdir
target/release/bm rotate file.pdf -d 90 -p "1-3" -o rotated.pdf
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
| `^Q F` (⌘F) · `^L` (⌘G) · ⌘⇧G | search the text · next match · previous match |
| `^Q I` · `^Q T` · `^Q P` | go to page · find in contents · back to previous position |
| `^K 0–9` · `^Q 0–9` | set marker · jump to marker (saved per file) |
| `^K O` `^K F` `^K S` `^K A` | find & open any PDF · recent files · save · save a copy |
| `^K L` (⌘⌥O) · `^K P` (⌘P) | browse for a file · print |
| `^K D` `^K Q` `^K X` | save & close · close without saving · quit |
| `^K C` (⌘C) | copy the selected text |
| `V` `H` `P` `E` · `^U` / ⌘Z · ⌘⇧Z | select / highlight / draw / erase tool · undo · redo |
| `^K R` · `^K W` | merge PDFs · split pages |
| `^N` `^P` | next / previous tab |
| `^O =` `^O −` `^O 1` `^O W` `^O F` | zoom in / out / 100% / fit width / fit page |
| `^O R` (⌘R) · `^O L` (⌘L) · `^O S` | rotate page CW / CCW (view) · apply rotation & save (`^O ]`/`^O [` for all pages) |
| `^O B` `^O T` `^O C` `^O I` `^O D` | sidebar · tabs · contents · info · dark/light |
| `^O P` · ⌘, | preferences |

The usual macOS chords still work too (⌘O, ⌘W, ⌘⇧O, ⌘S, ⌘±, ⌘0, ⌘B, ⌘⇧B, ⌘[, ⌃Tab, ⌘1–9), as do arrows, Space, PgUp/PgDn, Home/End. Tabs can also be reordered by dragging and closed with a middle-click. Every shortcut can be changed (see *Preferences* below).

**Selecting and copying text.** With the Select tool, drag across text to select it, even across pages (drag past the top or bottom edge and the view scrolls along). Double-click selects a word, triple-click a line, Shift+click or Shift+drag extends the selection; Esc or a click clears it. ⌘C (or `^K C`) copies it, one line per line of the page.

**Searching.** ⌘F (or `^Q F`) opens a search bar at the top of the page, filled in with the selected text if there is some. Matches appear as you type: the search starts at the page you're reading, runs in the background between page renders (so scrolling stays smooth), and marks every match on the pages. Enter and Shift+Enter (or `^L` / ⌘G and ⌘⇧G, which also work with the bar closed) step through them; the view only scrolls when the next match is off screen. Esc closes the bar. Searching ignores case.

**Highlighting and drawing.** The *Markup* tab in the sidebar (`^O M`) holds the tools: Highlight (drag across text), Draw (freehand, five colours, three widths), Erase (click or drag over marks) and Select (click a mark, ⌫ deletes; Esc steps back). It lists every highlight and drawing in the document with its text; click one to jump there. Marks are standard PDF annotations, so other readers show them. Saving (`^K S`, ⌘S) appends the changes to the file; closing or quitting with unsaved marks asks first. Files inside app bundles can't be saved in place; use *Save a copy*.

**Filling in forms.** With the Select tool, fillable fields get a soft tint. Click a text field or dropdown (or press Tab) and it moves into a spotlight: the page dims slightly and the field sits in a box, where you type or pick. Tab and Shift+Tab glide the box to the next or previous field, scrolling it into view; Space toggles a checkbox or radio, Enter opens a dropdown, Enter in a one-line field keeps the text, and Esc or a click outside leaves. Checkboxes and radios also toggle with a plain click. Changes are undoable (`^U`) and saved into the PDF like annotations; the Info tab shows how much is filled in and can reset the form. Form JavaScript (calculations, validation) isn't run.

**Finding files.** `^K O` (or ⌘O) opens a quick finder: type a few letters and fzy-style fuzzy matching ranks your PDFs, highlighting the matched letters (`qrep` finds **Q**uarterly **Rep**ort). Tab switches between *Recent* and *All PDFs* (every PDF in your home folder, found with Spotlight; other platforms scan Documents, Downloads and Desktop). Matches in the file name beat matches in folder names, and recent files win ties. ⌘1–⌘9 open the first nine results on screen directly (each row shows its key); plain digits stay part of your search. For the system's file dialog, click **Browse…** in the finder or press ⌘O again (⌘O ⌘O); `^K L` or ⌘⌥O opens it straight away, starting in the current document's folder. The first time you search *All PDFs*, macOS asks whether Bookmark may access Documents, Downloads, Desktop and your cloud drives; until you allow it, Spotlight leaves those files out, and the finder names the places it can't search (click to open the right System Settings pane). macOS ties these permissions to the app's signature: set `BOOKMARK_SIGN_IDENTITY` to a stable code-signing identity when running `cargo xtask bundle` so rebuilds don't ask again.

Bookmark also opens PDFs from Finder: double-click one, use *Open With*, or drop it on the Dock icon; each opens as a tab. To make it the default, choose *Get Info* on a PDF, pick Bookmark under *Open with*, and click *Change All…*.

Bookmark remembers recently opened files, the page you were on, and your markers in `~/Library/Application Support/Bookmark/recent.tsv` (set `BOOKMARK_DATA_DIR` to use another folder). Reopening a file picks up where you left off.

On Windows and Linux, Ctrl is also the ⌘ key, and the WordStar meaning wins where both exist: Ctrl+F turns the page, Ctrl+Z and Ctrl+C scroll, Ctrl+O opens the onscreen menu. Use the `^K`, `^Q` and `^O` forms there (`^K O` open, `^K S` save, `^K C` copy, `^Q F` search, `^U` undo), or rebind them in Preferences; the shortcut sheet (`^J`) lists only what works. In text boxes and the finder, Ctrl+X/C/V are the clipboard.

### Preferences, themes and shortcuts

Preferences (⌘, or `^O P`, or the gear in the title bar) has six pages: *Appearance* (light/dark/system, a light and a dark theme, accent colour, font, text size, corner roundness, reduced motion), *Themes* (browse, duplicate and edit themes, colour by colour), *Viewing* (default zoom: fit width, fit page or a fixed percentage; page gap; page recolouring for night reading; line-scroll distance; which panes show at startup), *Markup* (default highlighter, pen and width; your author name, saved with your marks), *Files* (reopen at the last page, reopen last session's tabs, how many recent files to keep) and *Shortcuts* (click + and press keys; two-key sequences after a prefix work too; a key already in use moves over and you're told from where).

Everything there is stored in plain TOML files that are just as easy to edit by hand:

```text
~/.config/bookmark/          (%APPDATA%\Bookmark on Windows; BOOKMARK_CONFIG_DIR overrides)
  settings.toml              every preference, each with a comment
  keys.toml                  every command and its shortcuts, e.g. save = ["ctrl+k s", "cmd+s"]
  themes/*.toml              your themes
```

Files are only written when you change something in Preferences, and writing keeps your comments and layout. Edits made in an editor apply within a second of saving; a file with a mistake is reported (with the line) and the last good version stays in use. In `keys.toml`, any chord that starts a two-key shortcut becomes a prefix with its own menu, so you can make your own `^G …` family; `[]` turns a command off.

A theme needs only a name, `appearance = "light"` or `"dark"`, and whatever colours you want to set: anything left out is derived from its background, text and accent, so three colours make a complete theme. The six built-in themes (Bookmark Light and Dark, Paper, Mist, Ink, Ember) live in [`assets/themes`](assets/themes) and make good starting points. *Recolour pages* turns white paper and black ink into the theme's paper and ink colours while keeping hues, so diagrams stay readable at night.

The default font is SF Mono from macOS (falling back to Menlo, then the built-in Hack, which is the default elsewhere); any installed family or a font file can be chosen instead. Symbols a chosen font lacks, such as ⌘ ⌥ ⇧ in the shortcut hints, come from SF Mono and Apple Symbols.

See [ROADMAP.md](ROADMAP.md) for architecture, measurements and plans.

License: AGPL-3.0-or-later (required by MuPDF).
