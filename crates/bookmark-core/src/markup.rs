//! Annotations: listing, highlighting, ink drawing, deleting, undo/redo and saving.
//!
//! Everything is a real PDF annotation, so other readers show it too.
//! Coordinates are MuPDF page space: points, origin at the page box's top-left
//! corner (see `PageSize::x0/y0`), y pointing down, rotation applied, the same
//! space pages are rendered in.

use std::path::Path;

use anyhow::{Context, Result, bail};
use mupdf::pdf::{PdfAnnotation, PdfAnnotationType, PdfPage, PdfWriteOptions};
use mupdf::text_page::{TextBlockType, TextPageFlags};
use mupdf::TextPage;
use mupdf::color::AnnotationColor;
use mupdf_sys::{pdf_can_redo, pdf_can_undo, pdf_redo, pdf_undo};

use crate::doc::{Doc, PageSize};
use crate::ffi;

pub type Point = (f32, f32);
/// Four corners, in MuPDF's order: upper-left, upper-right, lower-left, lower-right.
pub type Quad = [Point; 4];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotKind {
    Highlight,
    Underline,
    StrikeOut,
    Squiggly,
    Ink,
    Note,
    FreeText,
    Shape,
    Stamp,
    Other,
}

impl AnnotKind {
    pub fn label(self) -> &'static str {
        match self {
            AnnotKind::Highlight => "Highlight",
            AnnotKind::Underline => "Underline",
            AnnotKind::StrikeOut => "Strikeout",
            AnnotKind::Squiggly => "Squiggly",
            AnnotKind::Ink => "Drawing",
            AnnotKind::Note => "Note",
            AnnotKind::FreeText => "Text",
            AnnotKind::Shape => "Shape",
            AnnotKind::Stamp => "Stamp",
            AnnotKind::Other => "Annotation",
        }
    }

    fn of(t: PdfAnnotationType) -> Option<Self> {
        use PdfAnnotationType as T;
        Some(match t {
            // Not user markup: links, form fields, popups belonging to other annotations.
            T::Link | T::Widget | T::Popup => return None,
            T::Highlight => AnnotKind::Highlight,
            T::Underline => AnnotKind::Underline,
            T::StrikeOut => AnnotKind::StrikeOut,
            T::Squiggly => AnnotKind::Squiggly,
            T::Ink => AnnotKind::Ink,
            T::Text => AnnotKind::Note,
            T::FreeText => AnnotKind::FreeText,
            T::Square | T::Circle | T::Line | T::Polygon | T::PolyLine => AnnotKind::Shape,
            T::Stamp => AnnotKind::Stamp,
            _ => AnnotKind::Other,
        })
    }

    fn is_text_markup(self) -> bool {
        matches!(self, AnnotKind::Highlight | AnnotKind::Underline | AnnotKind::StrikeOut | AnnotKind::Squiggly)
    }
}

/// Everything about a document's pages that the viewer needs up front.
#[derive(Debug, Default)]
pub struct PageInfo {
    pub sizes: Vec<PageSize>,
    pub annots: Vec<Annot>,
    pub fields: Vec<crate::forms::Field>,
}

#[derive(Debug, Clone)]
pub struct Annot {
    /// PDF object number: stable for the annotation's lifetime.
    pub id: i32,
    pub page: usize,
    pub kind: AnnotKind,
    pub color: Option<[f32; 3]>,
    /// `[x0, y0, x1, y1]` in page space.
    pub rect: [f32; 4],
    /// For text markup, the marked text; otherwise the annotation's comment.
    pub text: String,
}

impl Doc {
    /// Page sizes, user annotations and form fields, in one pass over the pages.
    pub fn page_info(&self) -> Result<PageInfo> {
        let n = self.inner.page_count()?;
        let mut info = PageInfo { sizes: Vec::with_capacity(n as usize), ..Default::default() };
        for i in 0..n {
            let page = self.inner.load_pdf_page(i)?;
            let b = page.bounds()?;
            info.sizes.push(PageSize { width: b.width(), height: b.height(), x0: b.x0, y0: b.y0 });
            info.annots.extend(page_annots(&page, i as usize)?);
            info.fields.extend(crate::forms::page_fields(&page, i as usize)?);
        }
        Ok(info)
    }

    pub fn annotations(&self, page: usize) -> Result<Vec<Annot>> {
        page_annots(&self.inner.load_pdf_page(page as i32)?, page)
    }

    /// Text selection from `a` to `b` in reading order: the quads to highlight
    /// and the selected text.
    pub fn select(&self, page: usize, a: Point, b: Point) -> Result<(Vec<Quad>, String)> {
        let mut cache = self.stext.borrow_mut();
        if cache.as_ref().is_none_or(|(p, _)| *p != page) {
            let tp = self.inner.load_page(page as i32)?.to_text_page(TextPageFlags::empty())?;
            *cache = Some((page, tp));
        }
        let (_, tp) = cache.as_mut().unwrap();
        let empty = mupdf::Quad { ul: pt((0.0, 0.0)), ur: pt((0.0, 0.0)), ll: pt((0.0, 0.0)), lr: pt((0.0, 0.0)) };
        let buf = vec![empty; 1024];
        let n = tp.highlight_selection(pt(a), pt(b), &buf)?.max(0) as usize;
        let quads: Vec<Quad> = buf[..n.min(buf.len())].iter().map(quad).collect();
        let text = text_in(tp, &quads);
        Ok((quads, text))
    }

    /// Name recorded as the author of new highlights and drawings (`None` = none).
    pub fn set_author(&mut self, author: Option<String>) {
        self.author = author.filter(|a| !a.trim().is_empty());
    }

    pub fn add_highlight(&mut self, page: usize, quads: &[Quad], color: [f32; 3]) -> Result<()> {
        if quads.is_empty() {
            bail!("nothing selected");
        }
        self.operation("Highlight", |doc| {
            let mut page = doc.inner.load_pdf_page(page as i32)?;
            let quads: Vec<mupdf::Quad> = quads.iter().map(|q| mupdf::Quad { ul: pt(q[0]), ur: pt(q[1]), ll: pt(q[2]), lr: pt(q[3]) }).collect();
            let mut annot = page.add_highlight_annotation(quads)?;
            annot.set_color(rgb(color))?;
            if let Some(a) = &doc.author {
                annot.set_author(a)?;
            }
            annot.update()?;
            Ok(())
        })
    }

    /// One freehand stroke (or several), `width` in points.
    pub fn add_ink(&mut self, page: usize, strokes: &[Vec<Point>], color: [f32; 3], width: f32) -> Result<()> {
        if strokes.iter().all(Vec::is_empty) {
            bail!("empty drawing");
        }
        self.operation("Draw", |doc| {
            let mut page = doc.inner.load_pdf_page(page as i32)?;
            let strokes = strokes.iter().filter(|s| !s.is_empty()).map(|s| s.iter().map(|&p| pt(p)).collect::<Vec<_>>());
            let mut annot = page.add_ink_annotation(strokes)?;
            annot.set_color(rgb(color))?;
            annot.set_border_width(width)?;
            if let Some(a) = &doc.author {
                annot.set_author(a)?;
            }
            annot.update()?;
            Ok(())
        })
    }

    pub fn delete_annot(&mut self, page: usize, id: i32) -> Result<()> {
        self.operation("Delete", |doc| {
            let mut pdf_page = doc.inner.load_pdf_page(page as i32)?;
            let annot = pdf_page.annotations().find(|a| a.xref().ok() == Some(id)).context("annotation not found")?;
            pdf_page.delete_annotation(annot)?;
            Ok(())
        })
    }

    /// Group the edits in `f` into one undo step.
    pub(crate) fn operation(&mut self, label: &str, f: impl FnOnce(&mut Doc) -> Result<()>) -> Result<()> {
        self.inner.begin_operation(label)?;
        match f(self) {
            Ok(()) => {
                self.dirty = true;
                Ok(self.inner.end_operation()?)
            }
            Err(e) => {
                let _ = self.inner.abandon_operation();
                Err(e)
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        // SAFETY: valid document and context on this thread; only queries state.
        unsafe { pdf_can_undo(ffi::context(), ffi::pdf(&self.inner)) != 0 }
    }

    pub fn can_redo(&self) -> bool {
        // SAFETY: as above.
        unsafe { pdf_can_redo(ffi::context(), ffi::pdf(&self.inner)) != 0 }
    }

    /// Undo the last edit. Returns false if there was nothing to undo.
    pub fn undo(&mut self) -> bool {
        // pdf_undo throws (which must not cross into Rust) only when the journal
        // is off, an operation is open, or there's nothing to undo; the first two
        // can't happen here, the third is checked.
        if !self.can_undo() {
            return false;
        }
        unsafe { pdf_undo(ffi::context(), ffi::pdf(&self.inner)) };
        self.dirty = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        if !self.can_redo() {
            return false;
        }
        unsafe { pdf_redo(ffi::context(), ffi::pdf(&self.inner)) };
        self.dirty = true;
        true
    }

    /// Unsaved edits since opening or the last save.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Save edits into the file itself. Appends an incremental update when
    /// possible (fast, original bytes untouched); otherwise rewrites the file
    /// via a temporary copy and reopens it.
    pub fn save(&mut self) -> Result<()> {
        let path = self.path.clone();
        if path.components().any(|c| c.as_os_str().to_string_lossy().ends_with(".app")) {
            bail!("this file is inside an application bundle; use Save a copy");
        }
        let target = path.to_str().context("path is not valid UTF-8")?;
        if self.inner.can_be_saved_incrementally() {
            let mut opts = PdfWriteOptions::default();
            opts.set_incremental(true);
            self.inner.save_with_options(target, opts).with_context(|| format!("saving {}", path.display()))?;
            self.dirty = false;
            return Ok(());
        }
        let tmp = path.with_extension("bookmark-save.pdf");
        self.save_copy(&tmp)?;
        std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
        let author = self.author.take();
        *self = Doc::open(&path)?; // the old handle points at the replaced file (and starts clean)
        self.author = author;
        Ok(())
    }

    /// Write the document, with edits, to `dst`. The open file is untouched.
    pub fn save_copy(&self, dst: &Path) -> Result<()> {
        let mut opts = PdfWriteOptions::default();
        opts.set_compress(true).set_garbage_level(1);
        let dst_str = dst.to_str().context("path is not valid UTF-8")?;
        self.inner.save_with_options(dst_str, opts).with_context(|| format!("saving {}", dst.display()))
    }
}

fn page_annots(page: &PdfPage, index: usize) -> Result<Vec<Annot>> {
    let mut out = Vec::new();
    let mut stext: Option<TextPage> = None; // built only if the page has text markup
    for a in page.annotations() {
        let Some(kind) = a.r#type().ok().and_then(AnnotKind::of) else { continue };
        let r = a.rect()?;
        let text = if kind.is_text_markup() {
            if stext.is_none() {
                stext = page.to_text_page(TextPageFlags::empty()).ok();
            }
            let quads: Vec<Quad> = a.quad_points().unwrap_or_default().iter().map(quad).collect();
            stext.as_ref().map(|tp| text_in(tp, &quads)).unwrap_or_default()
        } else {
            a.contents().ok().flatten().unwrap_or_default().to_owned()
        };
        out.push(Annot { id: a.xref()?, page: index, kind, color: color_of(&a), rect: [r.x0, r.y0, r.x1, r.y1], text });
    }
    Ok(out)
}

/// The text whose characters lie inside any of `quads`.
fn text_in(tp: &TextPage, quads: &[Quad]) -> String {
    let boxes: Vec<[f32; 4]> = quads.iter().map(bbox).collect();
    let inside = |(x, y): Point| boxes.iter().any(|b| x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3]);
    let mut out = String::new();
    for block in tp.blocks().filter(|b| b.r#type() == TextBlockType::Text) {
        for line in block.lines() {
            let mut any = false;
            for ch in line.chars() {
                let q = quad(&ch.quad());
                let centre = ((q[0].0 + q[3].0) / 2.0, (q[0].1 + q[3].1) / 2.0);
                if inside(centre)
                    && let Some(c) = ch.char()
                {
                    out.push(c);
                    any = true;
                }
            }
            if any && !out.ends_with(' ') {
                out.push(' ');
            }
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn bbox(q: &Quad) -> [f32; 4] {
    let xs = q.map(|p| p.0);
    let ys = q.map(|p| p.1);
    let min = |v: [f32; 4]| v.into_iter().fold(f32::MAX, f32::min);
    let max = |v: [f32; 4]| v.into_iter().fold(f32::MIN, f32::max);
    [min(xs), min(ys), max(xs), max(ys)]
}

fn color_of(a: &PdfAnnotation) -> Option<[f32; 3]> {
    Some(match a.color().ok()?? {
        AnnotationColor::Gray(g) => [g, g, g],
        AnnotationColor::Rgb { red, green, blue } => [red, green, blue],
        AnnotationColor::Cmyk { cyan, magenta, yellow, key } => {
            let k = 1.0 - key;
            [(1.0 - cyan) * k, (1.0 - magenta) * k, (1.0 - yellow) * k]
        }
    })
}

fn rgb(c: [f32; 3]) -> AnnotationColor {
    AnnotationColor::Rgb { red: c[0], green: c[1], blue: c[2] }
}

fn pt((x, y): Point) -> mupdf::Point {
    mupdf::Point { x, y }
}

fn quad(q: &mupdf::Quad) -> Quad {
    [(q.ul.x, q.ul.y), (q.ur.x, q.ur.y), (q.ll.x, q.ll.y), (q.lr.x, q.lr.y)]
}
