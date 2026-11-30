//! Text on the page: selecting it (across pages, by character, word or line),
//! copying it, and searching for it.
//!
//! All text operations work on MuPDF's structured text (`TextPage`), built per
//! page on demand. A small LRU cache keeps the last few pages warm so dragging
//! a selection or stepping through search matches avoids rebuilding every frame.

use anyhow::Result;
use mupdf::TextPage;
use mupdf::text_page::{SearchHitResponse, TextBlockType, TextPageFlags};
use mupdf_sys::{FZ_SELECT_LINES, FZ_SELECT_WORDS, fz_point, fz_snap_selection, fz_stext_page};

use crate::doc::Doc;
use crate::ffi;
use crate::markup::{Point, Quad, from_mupdf_quad, quad_bounds, to_mupdf_point};

/// How many pages' structured text to keep cached.
const CACHED_TEXT_PAGES: usize = 4;
/// Maximum search matches kept per page, bounding memory for queries like "e".
const MAX_HITS_PER_PAGE: usize = 500;

/// What a selection's endpoints snap to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snap {
    Chars,
    /// Whole words (double-click).
    Words,
    /// Whole lines (triple-click).
    Lines,
}

/// Selected text: highlight quads per page plus the copied plain text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextSelection {
    /// Quads to highlight, per page, in page order.
    pub pages: Vec<(usize, Vec<Quad>)>,
    /// The selected text, one line per line of the document.
    pub text: String,
}

/// A search match: usually one quad, or multiple quads when a match wraps across lines.
pub type Hit = Vec<Quad>;

impl Doc {
    /// Run `f` on a page's structured text, building and caching it on demand.
    pub(crate) fn with_text_page<R>(&self, page: usize, f: impl FnOnce(&mut TextPage) -> R) -> Result<R> {
        let mut cache = self.text_page_cache.borrow_mut();
        let idx = match cache.iter().position(|(cached_page, _)| *cached_page == page) {
            Some(idx) => idx,
            None => {
                let text_page = self.inner.load_page(page as i32)?.to_text_page(TextPageFlags::empty())?;
                if cache.len() >= CACHED_TEXT_PAGES {
                    cache.remove(0);
                }
                cache.push((page, text_page));
                cache.len() - 1
            }
        };
        // Move the accessed page to the back (most recently used).
        let entry = cache.remove(idx);
        cache.push(entry);
        Ok(f(&mut cache.last_mut().unwrap().1))
    }

    /// Select text from `from` to `to` (`(page, point)` in page space).
    /// Endpoints may be on different pages and in either order.
    pub fn select_text(&self, from: (usize, Point), to: (usize, Point), snap: Snap) -> Result<TextSelection> {
        // Across pages, normalize to ascending page order (within one page MuPDF orders endpoints itself).
        let (from, to) = if to.0 < from.0 { (to, from) } else { (from, to) };
        let (first_page, last_page) = (from.0, to.0);

        let mut selection = TextSelection::default();
        // Sentinel points beyond any page box, representing "start of page" and "end of page".
        let page_start: Point = (-1e5, -1e5);
        let page_end: Point = (1e5, 1e5);

        for page in first_page..=last_page {
            let mut start = if page == first_page { from.1 } else { page_start };
            let mut end = if page == last_page { to.1 } else { page_end };

            let (quads, page_text) = self.with_text_page(page, |text_page| {
                if snap != Snap::Chars {
                    snap_page_endpoints(text_page, first_page, last_page, page, &mut start, &mut end, snap);
                }
                let quads = highlight_quads(text_page, start, end)?;
                let text = extract_text_in_quads(text_page, &quads, true);
                Ok::<_, anyhow::Error>((quads, text))
            })??;

            if !quads.is_empty() {
                if !selection.text.is_empty() && !page_text.is_empty() {
                    selection.text.push('\n');
                }
                selection.text.push_str(&page_text);
                selection.pages.push((page, quads));
            }
        }
        Ok(selection)
    }

    /// Every match of `needle` on a page (case-insensitive, as MuPDF searches).
    pub fn search_page(&self, page: usize, needle: &str) -> Result<Vec<Hit>> {
        if needle.trim().is_empty() {
            return Ok(Vec::new());
        }
        self.with_text_page(page, |text_page| {
            let mut hits: Vec<Hit> = Vec::new();
            text_page.search_cb(needle, &mut hits, |hits, quads| {
                hits.push(quads.iter().map(from_mupdf_quad).collect());
                if hits.len() >= MAX_HITS_PER_PAGE {
                    SearchHitResponse::AbortSearch
                } else {
                    SearchHitResponse::ContinueSearch
                }
            })?;
            Ok(hits)
        })?
    }
}

/// Snap whichever selection endpoints actually live on `page` to word or line boundaries.
fn snap_page_endpoints(
    text_page: &mut TextPage,
    first_page: usize,
    last_page: usize,
    page: usize,
    start: &mut Point,
    end: &mut Point,
    snap: Snap,
) {
    if first_page == last_page {
        snap_points(text_page, start, end, snap);
    } else if page == first_page {
        let mut dummy_end = *start;
        snap_points(text_page, start, &mut dummy_end, snap);
    } else if page == last_page {
        let mut dummy_start = *end;
        snap_points(text_page, &mut dummy_start, end, snap);
    }
}

/// Quads covering the text between `start` and `end`.
fn highlight_quads(text_page: &mut TextPage, start: Point, end: Point) -> Result<Vec<Quad>> {
    let zero = to_mupdf_point((0.0, 0.0));
    let empty = mupdf::Quad { ul: zero, ur: zero, ll: zero, lr: zero };
    let buffer = vec![empty; 4096];
    let count = text_page.highlight_selection(to_mupdf_point(start), to_mupdf_point(end), &buffer)?.max(0) as usize;
    Ok(buffer[..count.min(buffer.len())].iter().map(from_mupdf_quad).collect())
}

/// Move `start` back to the start and `end` forward to the end of their words or lines.
fn snap_points(text_page: &mut TextPage, start: &mut Point, end: &mut Point, snap: Snap) {
    let mode = match snap {
        Snap::Chars => return,
        Snap::Words => FZ_SELECT_WORDS,
        Snap::Lines => FZ_SELECT_LINES,
    };
    let mut fz_start = fz_point { x: start.0, y: start.1 };
    let mut fz_end = fz_point { x: end.0, y: end.1 };
    // SAFETY: `text_page` is live for this borrow; `fz_snap_selection` only walks
    // characters without allocating, so it cannot throw across FFI.
    unsafe { fz_snap_selection(ffi::context(), stext_ptr(text_page), &mut fz_start, &mut fz_end, mode as i32) };
    *start = (fz_start.x, fz_start.y);
    *end = (fz_end.x, fz_end.y);
}

/// The raw `fz_stext_page` behind a `TextPage`.
fn stext_ptr(text_page: &mut TextPage) -> *mut fz_stext_page {
    const _: () = assert!(size_of::<TextPage>() == size_of::<*mut fz_stext_page>());
    // SAFETY: `TextPage` is `struct { inner: NonNull<fz_stext_page> }`; checked above.
    unsafe { *(text_page as *mut TextPage as *const *mut fz_stext_page) }
}

/// Extract the characters whose centers lie inside any of `quads`.
///
/// When `preserve_lines` is true, lines are separated by `\n` (for copying text).
/// When false, whitespace and line breaks are collapsed to single spaces (for annotation snippets).
pub(crate) fn extract_text_in_quads(text_page: &TextPage, quads: &[Quad], preserve_lines: bool) -> String {
    let boxes: Vec<[f32; 4]> = quads.iter().map(quad_bounds).collect();
    let is_inside = |(x, y): Point| boxes.iter().any(|b| x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3]);

    let mut lines: Vec<String> = Vec::new();
    for block in text_page.blocks().filter(|block| block.r#type() == TextBlockType::Text) {
        for line in block.lines() {
            let mut line_text = String::new();
            for ch in line.chars() {
                let q = from_mupdf_quad(&ch.quad());
                let center = ((q[0].0 + q[3].0) / 2.0, (q[0].1 + q[3].1) / 2.0);
                if is_inside(center)
                    && let Some(c) = ch.char()
                {
                    line_text.push(c);
                }
            }
            let trimmed = line_text.trim_end();
            if !trimmed.is_empty() {
                lines.push(trimmed.to_owned());
            }
        }
    }

    if preserve_lines {
        lines.join("\n")
    } else {
        lines.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
    }
}
