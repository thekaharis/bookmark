//! Text on the page: selecting it (across pages, by character, word or
//! line), copying it, and searching for it.
//!
//! All of it works on MuPDF's structured text, which is built per page on
//! demand. The last few pages' structured text is kept, so a selection being
//! dragged or a search being stepped through doesn't rebuild it every time.

use anyhow::Result;
use mupdf::TextPage;
use mupdf::text_page::{SearchHitResponse, TextBlockType, TextPageFlags};
use mupdf_sys::{FZ_SELECT_LINES, FZ_SELECT_WORDS, fz_point, fz_snap_selection, fz_stext_page};

use crate::doc::Doc;
use crate::ffi;
use crate::markup::{Point, Quad, pt, quad};

/// How many pages' structured text to keep.
const CACHED_PAGES: usize = 4;
/// Matches kept per page, so a search for "e" can't eat memory.
const MAX_HITS_PER_PAGE: usize = 500;

/// What a selection's ends snap to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snap {
    Chars,
    /// Whole words (a double-click).
    Words,
    /// Whole lines (a triple-click).
    Lines,
}

/// Selected text: what to draw on each page, and the text itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextSelection {
    /// Quads to highlight, per page, in page order.
    pub pages: Vec<(usize, Vec<Quad>)>,
    /// The text, one line per line of the document.
    pub text: String,
}

/// A search match: usually one quad, more when it wraps onto the next line.
pub type Hit = Vec<Quad>;

impl Doc {
    /// Run `f` on a page's structured text, building it if it isn't cached.
    pub(crate) fn with_text<R>(&self, page: usize, f: impl FnOnce(&mut TextPage) -> R) -> Result<R> {
        let mut cache = self.stext.borrow_mut();
        let i = match cache.iter().position(|(p, _)| *p == page) {
            Some(i) => i,
            None => {
                let tp = self.inner.load_page(page as i32)?.to_text_page(TextPageFlags::empty())?;
                if cache.len() >= CACHED_PAGES {
                    cache.remove(0);
                }
                cache.push((page, tp));
                cache.len() - 1
            }
        };
        // Most recently used goes last.
        let entry = cache.remove(i);
        cache.push(entry);
        Ok(f(&mut cache.last_mut().unwrap().1))
    }

    /// The text from `from` to `to` (page, point in page space), which may be
    /// on different pages and in either order.
    pub fn select_text(&self, from: (usize, Point), to: (usize, Point), snap: Snap) -> Result<TextSelection> {
        // Across pages, put them in page order (on one page MuPDF orders them itself).
        let (from, to) = if to.0 < from.0 { (to, from) } else { (from, to) };
        let (first, last) = (from.0, to.0);
        let mut sel = TextSelection::default();
        // Corners beyond any page, for "from the top" and "to the end".
        let (top, end) = ((-1e5, -1e5), (1e5, 1e5));
        for page in first..=last {
            let mut a = if page == first { from.1 } else { top };
            let mut b = if page == last { to.1 } else { end };
            let (quads, text) = self.with_text(page, |tp| {
                if snap != Snap::Chars {
                    if first == last {
                        snap_points(tp, &mut a, &mut b, snap);
                    } else if page == first {
                        let mut a2 = a;
                        snap_points(tp, &mut a, &mut a2, snap);
                    } else if page == last {
                        let mut b0 = b;
                        snap_points(tp, &mut b0, &mut b, snap);
                    }
                }
                highlight(tp, a, b).map(|q| {
                    let t = text_of(tp, &q);
                    (q, t)
                })
            })??;
            if !quads.is_empty() {
                if !sel.text.is_empty() && !text.is_empty() {
                    sel.text.push('\n');
                }
                sel.text += &text;
                sel.pages.push((page, quads));
            }
        }
        Ok(sel)
    }

    /// Every match of `needle` on a page (case-insensitive, as MuPDF searches).
    pub fn search_page(&self, page: usize, needle: &str) -> Result<Vec<Hit>> {
        if needle.trim().is_empty() {
            return Ok(Vec::new());
        }
        self.with_text(page, |tp| {
            let mut hits: Vec<Hit> = Vec::new();
            tp.search_cb(needle, &mut hits, |hits, quads| {
                hits.push(quads.iter().map(quad).collect());
                if hits.len() >= MAX_HITS_PER_PAGE { SearchHitResponse::AbortSearch } else { SearchHitResponse::ContinueSearch }
            })?;
            Ok(hits)
        })?
    }
}

/// Quads covering the text between `a` and `b`.
fn highlight(tp: &mut TextPage, a: Point, b: Point) -> Result<Vec<Quad>> {
    let empty = mupdf::Quad { ul: pt((0.0, 0.0)), ur: pt((0.0, 0.0)), ll: pt((0.0, 0.0)), lr: pt((0.0, 0.0)) };
    let buf = vec![empty; 4096];
    let n = tp.highlight_selection(pt(a), pt(b), &buf)?.max(0) as usize;
    Ok(buf[..n.min(buf.len())].iter().map(quad).collect())
}

/// Move `a` back to the start and `b` on to the end of their words or lines.
fn snap_points(tp: &mut TextPage, a: &mut Point, b: &mut Point, snap: Snap) {
    let mode = match snap {
        Snap::Chars => return,
        Snap::Words => FZ_SELECT_WORDS,
        Snap::Lines => FZ_SELECT_LINES,
    };
    let (mut pa, mut pb) = (fz_point { x: a.0, y: a.1 }, fz_point { x: b.0, y: b.1 });
    // SAFETY: the page pointer is live for the borrow of `tp`; fz_snap_selection
    // only walks the page's characters (no allocation, so it can't throw).
    unsafe { fz_snap_selection(ffi::context(), stext_ptr(tp), &mut pa, &mut pb, mode as i32) };
    (*a, *b) = ((pa.x, pa.y), (pb.x, pb.y));
}

/// The raw `fz_stext_page` behind a `TextPage`.
fn stext_ptr(tp: &mut TextPage) -> *mut fz_stext_page {
    const _: () = assert!(size_of::<TextPage>() == size_of::<*mut fz_stext_page>());
    // SAFETY: `TextPage` is `struct { inner: NonNull<fz_stext_page> }`; checked above.
    unsafe { *(tp as *mut TextPage as *const *mut fz_stext_page) }
}

/// The characters inside `quads`, line by line (as a reader would copy them).
fn text_of(tp: &TextPage, quads: &[Quad]) -> String {
    let boxes: Vec<[f32; 4]> = quads.iter().map(crate::markup::bbox).collect();
    let inside = |(x, y): Point| boxes.iter().any(|b| x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3]);
    let mut lines: Vec<String> = Vec::new();
    for block in tp.blocks().filter(|b| b.r#type() == TextBlockType::Text) {
        for line in block.lines() {
            let mut s = String::new();
            for ch in line.chars() {
                let q = quad(&ch.quad());
                let centre = ((q[0].0 + q[3].0) / 2.0, (q[0].1 + q[3].1) / 2.0);
                if inside(centre)
                    && let Some(c) = ch.char()
                {
                    s.push(c);
                }
            }
            let s = s.trim_end();
            if !s.is_empty() {
                lines.push(s.to_owned());
            }
        }
    }
    lines.join("\n")
}
