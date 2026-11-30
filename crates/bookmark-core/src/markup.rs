//! Annotations: listing, highlighting, ink drawing, deleting, undo/redo and saving.
//!
//! Everything is stored as a standard PDF annotation so other readers show it too.
//! Coordinates are in MuPDF page space: points, origin at the page box's top-left
//! corner (see [`PageSize::x0`]/[`PageSize::y0`]), y pointing down, rotation applied —
//! the same space pages are rendered in.

use std::path::Path;

use anyhow::{Context, Result, bail};
use mupdf::TextPage;
use mupdf::color::AnnotationColor;
use mupdf::pdf::{Encryption, PdfAnnotation, PdfAnnotationType, PdfPage, PdfWriteOptions};
use mupdf::text_page::TextPageFlags;
use mupdf_sys::{pdf_can_redo, pdf_can_undo, pdf_redo, pdf_undo};

use crate::doc::{Doc, PageSize};
use crate::ffi;
use crate::fs_util::{FileStamp, TempFile, atomic_write, path_to_str, resolve_target, same_file};

pub type Point = (f32, f32);
/// Four corners in MuPDF's order: upper-left, upper-right, lower-left, lower-right.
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

    fn from_pdf_type(annot_type: PdfAnnotationType) -> Option<Self> {
        use PdfAnnotationType as T;
        Some(match annot_type {
            // Not user markup: links, form fields, and popups attached to other annotations.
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

/// Details about a completed [`Doc::save_report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveReport {
    /// True if the file was rewritten from scratch and reopened (so PDF object
    /// IDs may have changed and the undo journal was reset).
    pub rewritten: bool,
    /// Size of the saved file on disk, in bytes.
    pub file_size: u64,
}

/// Everything about a document's pages that the viewer needs up front.
#[derive(Debug, Default)]
pub struct PageInfo {
    pub sizes: Vec<PageSize>,
    pub annots: Vec<Annot>,
    pub fields: Vec<crate::forms::Field>,
    /// Clickable links on every page.
    pub links: Vec<crate::links::Link>,
}

#[derive(Debug, Clone)]
pub struct Annot {
    /// PDF object number: stable for the annotation's lifetime (until a full rewrite).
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
    /// Page sizes, user annotations, form fields, and links in one pass over the pages.
    pub fn page_info(&self) -> Result<PageInfo> {
        let count = self.inner.page_count()?;
        let mut info = PageInfo { sizes: Vec::with_capacity(count as usize), ..Default::default() };
        for idx in 0..count {
            let page = self.inner.load_pdf_page(idx)?;
            let page_index = idx as usize;
            info.sizes.push(PageSize::from_rect(page.bounds()?));
            info.annots.extend(page_annots(&page, page_index)?);
            info.fields.extend(crate::forms::page_fields(&page, page_index)?);
            info.links.extend(crate::links::page_links(&page, page_index)?);
        }
        Ok(info)
    }

    pub fn annotations(&self, page: usize) -> Result<Vec<Annot>> {
        page_annots(&self.inner.load_pdf_page(page as i32)?, page)
    }

    /// Select text from `start` to `end` on a single page in reading order,
    /// returning the highlight quads and whitespace-collapsed text.
    pub fn select(&self, page: usize, start: Point, end: Point) -> Result<(Vec<Quad>, String)> {
        let selection = self.select_text((page, start), (page, end), crate::text::Snap::Chars)?;
        let quads = selection.pages.into_iter().next().map(|(_, q)| q).unwrap_or_default();
        let text = selection.text.split_whitespace().collect::<Vec<_>>().join(" ");
        Ok((quads, text))
    }

    /// Name recorded as the author of new highlights and drawings (`None` = none).
    pub fn set_author(&mut self, author: Option<String>) {
        self.author = author.filter(|name| !name.trim().is_empty());
    }

    pub fn add_highlight(&mut self, page: usize, quads: &[Quad], color: [f32; 3]) -> Result<()> {
        if quads.is_empty() {
            bail!("nothing selected");
        }
        self.operation("Highlight", |doc| {
            let mut pdf_page = doc.inner.load_pdf_page(page as i32)?;
            let mupdf_quads: Vec<mupdf::Quad> = quads
                .iter()
                .map(|q| mupdf::Quad { ul: to_mupdf_point(q[0]), ur: to_mupdf_point(q[1]), ll: to_mupdf_point(q[2]), lr: to_mupdf_point(q[3]) })
                .collect();
            let mut annot = pdf_page.add_highlight_annotation(mupdf_quads)?;
            annot.set_color(to_annot_color(color))?;
            if let Some(author) = &doc.author {
                annot.set_author(author)?;
            }
            annot.update()?;
            Ok(())
        })
    }

    /// Add one or more freehand ink strokes with `width` in PDF points.
    pub fn add_ink(&mut self, page: usize, strokes: &[Vec<Point>], color: [f32; 3], width: f32) -> Result<()> {
        if strokes.iter().all(Vec::is_empty) {
            bail!("empty drawing");
        }
        self.operation("Draw", |doc| {
            let mut pdf_page = doc.inner.load_pdf_page(page as i32)?;
            let mupdf_strokes = strokes
                .iter()
                .filter(|stroke| !stroke.is_empty())
                .map(|stroke| stroke.iter().map(|&pt| to_mupdf_point(pt)).collect::<Vec<_>>());
            let mut annot = pdf_page.add_ink_annotation(mupdf_strokes)?;
            annot.set_color(to_annot_color(color))?;
            annot.set_border_width(width)?;
            if let Some(author) = &doc.author {
                annot.set_author(author)?;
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

    /// Group the edits inside `f` into a single undoable journal step.
    pub(crate) fn operation(&mut self, label: &str, f: impl FnOnce(&mut Doc) -> Result<()>) -> Result<()> {
        self.inner.begin_operation(label)?;
        match f(self) {
            Ok(()) => {
                self.dirty = true;
                Ok(self.inner.end_operation()?)
            }
            Err(err) => {
                let _ = self.inner.abandon_operation();
                Err(err)
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        // SAFETY: valid document and context on this thread; only queries journal state.
        unsafe { pdf_can_undo(ffi::context(), ffi::pdf(&self.inner)) != 0 }
    }

    pub fn can_redo(&self) -> bool {
        // SAFETY: valid document and context on this thread; only queries journal state.
        unsafe { pdf_can_redo(ffi::context(), ffi::pdf(&self.inner)) != 0 }
    }

    /// Undo the last edit. Returns `false` if there was nothing to undo.
    pub fn undo(&mut self) -> bool {
        // `pdf_undo` throws only when the journal is off, an operation is open, or
        // nothing can be undone; the first two cannot happen here, the third is checked.
        if !self.can_undo() {
            return false;
        }
        unsafe { pdf_undo(ffi::context(), ffi::pdf(&self.inner)) };
        // Undoing a page rotation moves page space: drop cached text coordinates.
        self.text_page_cache.borrow_mut().clear();
        self.dirty = true;
        true
    }

    /// Redo the last undone edit. Returns `false` if there was nothing to redo.
    pub fn redo(&mut self) -> bool {
        if !self.can_redo() {
            return false;
        }
        unsafe { pdf_redo(ffi::context(), ffi::pdf(&self.inner)) };
        // As with undo, a rotation changes page space so cached text is stale.
        self.text_page_cache.borrow_mut().clear();
        self.dirty = true;
        true
    }

    /// True if there are unsaved edits since opening or the last save.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Save edits into the file itself. Appends an incremental update when
    /// possible (fast, original bytes untouched); otherwise rewrites the file
    /// atomically via a temporary copy and reopens it.
    pub fn save(&mut self) -> Result<()> {
        self.save_report().map(|_| ())
    }

    /// Like [`Doc::save`], returning whether the file was rewritten and its new size.
    pub fn save_report(&mut self) -> Result<SaveReport> {
        self.validate_in_place_save_target()?;
        let target = resolve_target(&self.path);
        if self.inner.can_be_saved_incrementally() {
            self.save_incremental(&target)
        } else {
            self.save_full_rewrite(&target)
        }
    }

    /// Guard against saving inside macOS `.app` bundles or overwriting external edits.
    fn validate_in_place_save_target(&self) -> Result<()> {
        if self.path.components().any(|c| Path::new(c.as_os_str()).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app"))) {
            bail!("this file is inside an application bundle; use Save a copy");
        }
        let current = FileStamp::of(&self.path);
        let display_name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| self.path.display().to_string());
        if current.is_none() {
            bail!("{display_name} was moved or deleted on disk; use Save a copy");
        }
        if self.stamp.is_some() && current != self.stamp {
            bail!("{display_name} was modified outside Bookmark since it was opened; use Save a copy");
        }
        Ok(())
    }

    /// Fast path: append a PDF incremental update to `target`.
    fn save_incremental(&mut self, target: &Path) -> Result<SaveReport> {
        let mut opts = PdfWriteOptions::default();
        opts.set_incremental(true);
        self.inner
            .save_with_options(path_to_str(target)?, opts)
            .with_context(|| format!("saving {}", self.path.display()))?;
        self.stamp = FileStamp::of(&self.path);
        self.file_size = self.stamp.map_or(self.file_size, |s| s.len);
        self.dirty = false;
        Ok(SaveReport { rewritten: false, file_size: self.file_size })
    }

    /// Fallback path when incremental save is impossible (e.g. repaired xref):
    /// atomically rewrite the PDF and reopen it cleanly.
    fn save_full_rewrite(&mut self, target: &Path) -> Result<SaveReport> {
        let path = self.path.clone();
        let temp_file = TempFile::create_next_to(target)?;
        self.write_copy(temp_file.path())?;

        #[cfg(windows)]
        {
            // Release MuPDF's handle on `path` before replacing it on Windows.
            let old_doc = std::mem::replace(&mut self.inner, mupdf::pdf::PdfDocument::new());
            drop(old_doc);
            if let Err(err) = temp_file.persist(target) {
                if let Ok(mut restored) = Doc::open_with_password(&path, self.password.as_deref()) {
                    restored.author = self.author.take();
                    *self = restored;
                }
                return Err(err);
            }
        }
        #[cfg(not(windows))]
        temp_file.persist(target)?;

        let author = self.author.clone();
        match Doc::open_with_password(&path, self.password.as_deref()) {
            Ok(mut reopened) => {
                reopened.author = author;
                *self = reopened;
                Ok(SaveReport { rewritten: true, file_size: self.file_size })
            }
            Err(err) => {
                self.stamp = FileStamp::of(&path);
                Err(err)
            }
        }
    }

    /// Write the document, with edits, to `dst`. The open file is untouched.
    /// Refuses to overwrite the currently open file (use [`Doc::save`] instead).
    pub fn save_copy(&self, dst: &Path) -> Result<()> {
        if same_file(&self.path, dst) {
            bail!("cannot save a copy over the currently open file; use Save instead");
        }
        atomic_write(dst, |tmp| self.write_copy(tmp))
    }

    fn write_copy(&self, dst: &Path) -> Result<()> {
        let mut opts = PdfWriteOptions::default();
        opts.set_compress(true).set_garbage_level(1);
        if self.password.is_some() {
            // Preserve the original encryption when doing a full rewrite.
            opts.set_encryption(Encryption::Keep);
        }
        self.inner.save_with_options(path_to_str(dst)?, opts).with_context(|| format!("saving {}", dst.display()))
    }
}

fn page_annots(page: &PdfPage, page_index: usize) -> Result<Vec<Annot>> {
    let mut annots = Vec::new();
    let mut text_page: Option<TextPage> = None; // built lazily only if the page has text markup

    for annot in page.annotations() {
        let Some(kind) = annot.r#type().ok().and_then(AnnotKind::from_pdf_type) else {
            continue;
        };
        let rect = annot.rect()?;
        let text = if kind.is_text_markup() {
            if text_page.is_none() {
                text_page = page.to_text_page(TextPageFlags::empty()).ok();
            }
            let quads: Vec<Quad> = annot.quad_points().unwrap_or_default().iter().map(from_mupdf_quad).collect();
            text_page
                .as_ref()
                .map(|tp| crate::text::extract_text_in_quads(tp, &quads, false))
                .unwrap_or_default()
        } else {
            annot.contents().ok().flatten().unwrap_or_default().to_owned()
        };
        annots.push(Annot {
            id: annot.xref()?,
            page: page_index,
            kind,
            color: extract_annot_color(&annot),
            rect: [rect.x0, rect.y0, rect.x1, rect.y1],
            text,
        });
    }
    Ok(annots)
}

/// Axis-aligned bounding box `[x0, y0, x1, y1]` of a quad.
pub fn quad_bounds(q: &Quad) -> [f32; 4] {
    let xs = q.map(|pt| pt.0);
    let ys = q.map(|pt| pt.1);
    let min = |vals: [f32; 4]| vals.into_iter().fold(f32::MAX, f32::min);
    let max = |vals: [f32; 4]| vals.into_iter().fold(f32::MIN, f32::max);
    [min(xs), min(ys), max(xs), max(ys)]
}

fn extract_annot_color(annot: &PdfAnnotation) -> Option<[f32; 3]> {
    Some(match annot.color().ok()?? {
        AnnotationColor::Gray(g) => [g, g, g],
        AnnotationColor::Rgb { red, green, blue } => [red, green, blue],
        AnnotationColor::Cmyk { cyan, magenta, yellow, key } => {
            let k = 1.0 - key;
            [(1.0 - cyan) * k, (1.0 - magenta) * k, (1.0 - yellow) * k]
        }
    })
}

fn to_annot_color(rgb: [f32; 3]) -> AnnotationColor {
    AnnotationColor::Rgb { red: rgb[0], green: rgb[1], blue: rgb[2] }
}

pub(crate) fn to_mupdf_point((x, y): Point) -> mupdf::Point {
    mupdf::Point { x, y }
}

pub(crate) fn from_mupdf_quad(q: &mupdf::Quad) -> Quad {
    [(q.ul.x, q.ul.y), (q.ur.x, q.ur.y), (q.ll.x, q.ll.y), (q.lr.x, q.lr.y)]
}
