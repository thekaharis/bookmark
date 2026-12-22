# Bookmark: architecture and roadmap

A PDF reader that opens fast, stays small in memory, and does six things well:
view, navigate (outline/metadata), annotate (highlight + draw), merge/split,
fill forms, and place a signature image.

## Architecture

```
crates/
  bookmark-core   Rust API over MuPDF. The only crate that touches FFI.
                  Doc (open, page sizes, render, outline, metadata), ops (merge, split),
                  cache (per-thread MuPDF resource-cache cap).
  bookmark-app    The viewer (egui/eframe on wgpu/Metal). `bookmark [file.pdf]`
  bookmark-cli    `bm`: info, toc, merge, split, render, bench. Headless testing + scripting.
```

### Key decisions

| Decision | Choice | Why |
|---|---|---|
| PDF engine | **MuPDF** via `mupdf` crate (0.8), built with only `base14-fonts` | Fastest and leanest engine available; covers rendering, outlines, annotations, AcroForms, page grafting and image insertion in one library. Building without JS/XPS/EPUB/HTML/OCR keeps the binary at **8.8 MB**. License is **AGPL-3.0**, so Bookmark must be open source if distributed. |
| GUI | **egui + eframe, wgpu (Metal on macOS) backend** | Immediate mode, so no retained widget tree; repaints only on input or when a page arrives, so **0% CPU when idle**. wgpu instead of glow: no AppKit backing-store copies, **~48 MB less** baseline memory. |
| Threading | One **worker thread** owns the `Doc`; up to **3 raster threads** draw pages | MuPDF documents are thread-bound (`!Send`), display lists are not: the worker records a page (cheap) and a raster thread replays it, decoding images in parallel. Stock MuPDF decodes only one JPEG 2000 image at a time across all threads, so `mupdf-sys` comes from a fork that makes that decoder thread-local (comic at full screen: 4.6 → 7.0 pages/s on 3 threads). The UI never blocks: each frame it posts the wanted-page list, which *replaces* the previous one; renders of pages scrolled past are cancelled through a MuPDF cookie, and renders that finish after an edit are discarded. Slow documents prefetch 2–5 pages ahead depending on scroll speed, within a 192 MB budget. |
| Memory | Full-resolution textures only for visible pages and the page on either side (skipped only at deep zoom, above 128 MB a page), plus pages further ahead on slow documents. MuPDF store capped at **32 MB**, shared by all render threads (default is 256 MB). Blocks ≥ 1 MB (MuPDF and Rust) come from a pool (`bigalloc`) that is unmapped once the render worker idles | Memory scales with window size and zoom, not with document length. macOS malloc otherwise keeps freed large blocks as dirty memory (300+ MB after an image-heavy PDF) and `malloc_zone_pressure_relief` no longer releases them. |
| Editing model | All edits go through MuPDF objects, then save **incrementally** where possible | Saving is fast and the original bytes stay intact. Annotations stay real PDF annotations, so other readers see them. |

### Measured (M1 prototype, Apple Silicon, release build)

| | VirtualBox manual (10 MB, 1,198 pp) | DaVinci Resolve manual (183 MB, 4,351 pp) |
|---|---|---|
| Open + read all page sizes | 29 ms | 424 ms |
| Render per page @ 2× (p50 / p95) | 3.2 / 3.9 ms | 7.7 / 21 ms |
| Peak memory, render every page (`bm bench`) | 43 MB | 132 MB (was 480 MB with MuPDF's default cache) |
| Viewer footprint, document open (1280×820 @2×) | 88 MB (was 155–180 MB on glow), of which ~63 MB is the empty-window baseline (33 MB = two Metal drawables) | — |

## Roadmap

### M1: Fast viewer + merge/split ✅ (this prototype)
- [x] Workspace, MuPDF build with only the features we need
- [x] Continuous-scroll view, lazy rendering on a worker thread, stale-request dropping
- [x] Zoom (buttons, ⌘±, pinch / ⌘-scroll, fit width) anchored on viewport centre
- [x] Outline sidebar (click to jump, current section highlighted) and Info tab (metadata, page size)
- [x] Page navigation: page box, ◀ ▶, ←/→, Space/PageUp/PageDown, Home/End
- [x] Merge dialog (reorder list) and Split dialog (`1-3; 4; 5-end`, `each`), run off the UI thread
- [x] `bm` CLI with `bench` for regression-testing speed and memory
- [x] Open via ⌘O, drag-and-drop, command-line argument, or from Finder (double-click, Open With, the Dock icon)
- [x] WordStar keyboard control: Ctrl diamond, ^K/^Q/^O prefixes with hesitation menus, ^J help sheet, markers 0–9, back history, section/chapter jumps
- [x] Recent files (^K F): keyboard-driven; last page and markers restored on reopen
- [x] Quick open (^K O / ⌘O): fzy fuzzy matching over recent files and every PDF in the home folder (Spotlight), name matches first, highlighted
- [x] Vertical tabs (right pane): one render thread and one MuPDF cache for all tabs; only the active tab holds page textures

### M2: Viewer polish and performance
- **Tiled rendering at high zoom**: render only visible tiles. Today a page is capped at an 8192 px texture, which costs up to 256 MB at extreme zoom.
- [x] Render on up to 3 threads from display lists (`bookmark_core::RenderPlan`).
- Display-list cache for a few pages, so re-zoom skips content-stream parsing.
- Low-res first pass for image-heavy pages. MuPDF decodes JPEG 2000 at full resolution whatever the output size (≈180 ms per comic page even at ¼ scale), so this needs reduced-resolution decoding in MuPDF first.
- [x] Cancel in-flight renders via MuPDF `Cookie` when a page leaves the viewport.
- Lazy page sizes for huge files: read `/MediaBox` from the page tree instead of loading each page (424 ms → ~50 ms).
- [x] Text selection (across pages; word and line snapping) and copy.
- [x] Search: streamed from the worker between renders, starting at the reading position; matches marked; next/previous.
- [x] Clickable links (internal cross-references, TOC links and external URLs).
- [x] Password-protected PDFs (prompt, then `authenticate`, preserving encryption on save).
- [x] Printing (print dialog with printer discovery, page ranges, copies, duplex, orientation and fit-to-page).
- [x] Page rotation (non-destructive view rotation and permanent undoable rotate-and-save).
- [x] Remember last position per file; recent files.
- [x] Dark mode page recolouring (lightness inverted, hue kept, mapped to the theme's paper and ink).
- [x] Fit page zoom; adjustable page gap.

### M3: Annotate: highlight and draw (in progress)
- [x] Markup tab with tool modes **Select · Highlight · Pen · Eraser** (keys `V`, `H`, `P`, `E`), colours, pen widths, annotation list
- [x] Highlight via MuPDF text selection with live preview; ink strokes simplified with RDP; erase/select by hit-testing
- [x] Undo/redo via MuPDF's journal; incremental save (full rewrite for damaged files); unsaved-changes prompts on close/quit
- [ ] Underline/strikeout, recolouring existing marks, moving them; text selection & copy (M2)
- Tool modes: **Select · Highlight · Pen · Eraser** (keys `V`, `H`, `P`, `E`).
- Highlight: build quads from `TextPage` character boxes under the drag, then `add_highlight_annotation`. Also underline and strikeout.
- Pen: collect pointer samples in page space, simplify (Ramer–Douglas–Peucker), then `add_ink_annotation`, with colour, width and opacity.
- Select, move, delete and recolour existing annotations; undo/redo using MuPDF operations (`begin_operation`/`end_operation`).
- Re-render only the touched page after an edit. Dirty indicator; save (incremental) and save as.

### M4: Forms (in progress)
- [x] List fields (text, multi-line, checkbox, radio group, dropdown/list) with on-states, options, text size
- [x] Fill in place: text editor over the field, toggles, dropdown list; Tab / Shift+Tab order; Space / Enter
- [x] Undoable, saved incrementally; reset form; radio groups kept exclusive (MuPDF only updates the clicked widget)
- [ ] Flatten on save (bake); list boxes with multi-select; password fields shown masked
- Enumerate widgets per page (`PdfPage::widgets`) and draw hit areas over them.
- Text fields: an egui `TextEdit` overlaid at the widget rect while editing, committed with `set_value`. Checkboxes and radio buttons toggle on click. Combo and list boxes get a dropdown.
- Tab order between fields, a reset-form command, and an optional "flatten on save" (`bake`).
- JavaScript (calculations/validation) stays **off** by default; behind a feature flag if ever needed.

### Settings and theming ✅
- [x] Plain TOML config (`settings.toml`, `keys.toml`, `themes/*.toml`), written comment-preserving with `toml_edit`, watched for hand edits, errors reported without losing the last good config
- [x] Themes: light/dark files with derived colours (three colours make a theme), six built-ins, editor with colour picker, duplicate/delete
- [x] Fonts by family (fontdb scan in the background, resolved families cached), text size, roundness, accent override, reduced motion
- [x] Rebindable keymap: one command table, chords and prefix sequences, custom prefixes, conflict detection, recording in Preferences
- [x] Preferences window; default zoom, page gap, line scroll, startup panes, markup defaults and author name, session restore, recent-file limit

### M5: Signature (image placement)
- Load PNG/JPEG (transparency preserved). Keep a small signature library in the config directory.
- Place mode: ghost preview follows the cursor, then click and drag to size (aspect ratio locked).
- Save as a **stamp annotation with an image appearance** (movable and removable later) or **flatten into page content** (`insert_image`). Default: stamp; flatten on export.
- Explicitly *not* a cryptographic signature.

### M6: Packaging
- macOS `.app` bundle + file association for `.pdf` and a Linux build (done), then Windows (supported by MuPDF and eframe).
- CI: `cargo test`, clippy, and a `bm bench` run against a fixed corpus with memory/speed budgets that fail the build on regression.
- Upstream a store-limit API to `mupdf-rs` and drop the `transmute` in `bookmark-core/src/cache.rs`.

## Principles
1. **Nothing runs unless something changed.** No polling, no idle animation. (One exception: the config watcher `stat`s a handful of files once a second on its own thread; it never wakes the UI unless a file changed.)
2. **Memory follows the viewport.** Any cache must be bounded and justified by a `bm bench` number.
3. **Feature additions must pay rent.** If it's not in the six features above, it doesn't ship by default.
