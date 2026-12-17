use std::cell::RefCell;
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use mupdf::pdf::PdfDocument;
use mupdf::{Colorspace, DestinationKind, Matrix, MetadataName, Pixmap, TextPage};

use crate::fs_util::{FileStamp, path_to_str};

/// Opening an encrypted document without supplying a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasswordRequired;

impl fmt::Display for PasswordRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("password required")
    }
}

impl std::error::Error for PasswordRequired {}

/// The password supplied for an encrypted document was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrongPassword;

impl fmt::Display for WrongPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("incorrect password")
    }
}

impl std::error::Error for WrongPassword {}

/// Page dimensions in PDF points (1/72 inch), with PDF `/Rotate` already applied.
///
/// `x0` and `y0` mark where the page box starts in page space (usually `0, 0`),
/// so annotation and text coordinates can be positioned onto the rendered page.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PageSize {
    pub width: f32,
    pub height: f32,
    pub x0: f32,
    pub y0: f32,
}

impl PageSize {
    pub(crate) fn from_rect(bounds: mupdf::Rect) -> Self {
        Self { width: bounds.width(), height: bounds.height(), x0: bounds.x0, y0: bounds.y0 }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Metadata {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    pub creator: String,
    pub producer: String,
    pub creation_date: String,
    pub mod_date: String,
    pub format: String,
    pub encryption: String,
    pub page_count: usize,
    pub file_size: u64,
    pub has_form: bool,
}

/// One entry of the table of contents, flattened into document order.
/// `depth` gives the nesting level so the UI can indent without walking a tree.
#[derive(Debug, Clone)]
pub struct OutlineItem {
    pub title: String,
    pub depth: usize,
    /// Zero-based target page, if the entry points inside this document.
    pub page: Option<usize>,
    /// Vertical offset on the target page in points from the page top, if known.
    pub top: Option<f32>,
    /// External link, if the entry points outside the document.
    pub uri: Option<String>,
}

/// A rendered page: opaque, premultiplied RGBA, tightly packed (`width * 4` bytes per row).
/// Each pixel is one native-endian `u32` whose `to_ne_bytes()` is `[r, g, b, a]`, so the UI can
/// reinterpret the buffer as `Color32` pixels without copying.
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u32>,
}

/// Unlock an encrypted MuPDF document using `password`.
/// Returns `true` if the document was encrypted (and successfully unlocked).
pub(crate) fn authenticate_pdf(pdf: &mut PdfDocument, password: Option<&str>) -> Result<bool> {
    if !pdf.needs_password()? {
        return Ok(false);
    }
    let Some(password) = password else {
        return Err(PasswordRequired.into());
    };
    if !pdf.authenticate(password)? {
        return Err(WrongPassword.into());
    }
    Ok(true)
}

/// Check that `page` is a valid zero-based page index within a `page_count`-page document.
pub(crate) fn validate_page_index(page: usize, page_count: usize) -> Result<()> {
    if page >= page_count {
        bail!("page {} is out of range (document has {page_count} pages)", page + 1);
    }
    Ok(())
}

pub struct Doc {
    pub(crate) inner: PdfDocument,
    pub(crate) path: PathBuf,
    pub(crate) file_size: u64,
    pub(crate) stamp: Option<FileStamp>,
    /// Small LRU cache of recently used pages' structured text (see `text.rs`).
    pub(crate) text_page_cache: RefCell<Vec<(usize, TextPage)>>,
    /// True when edited since opening or the last save.
    /// (MuPDF's own dirty flag remains set after an incremental save, so we track it here.)
    pub(crate) dirty: bool,
    /// Recorded as the author of new annotations.
    pub(crate) author: Option<String>,
    /// Password that unlocked this document, kept so a full rewrite can reopen
    /// it and preserve encryption on save.
    pub(crate) password: Option<String>,
}

impl Doc {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_password(path, None)
    }

    /// Open a PDF, unlocking it with `password` if it is encrypted.
    /// Fails with [`PasswordRequired`] or [`WrongPassword`] when unlocking fails.
    pub fn open_with_password(path: impl AsRef<Path>, password: Option<&str>) -> Result<Self> {
        let path = path.as_ref();
        let path_str = path_to_str(path)?;
        let mut inner = PdfDocument::open(path_str).with_context(|| format!("opening {}", path.display()))?;
        let was_encrypted = authenticate_pdf(&mut inner, password)?;

        let stamp = FileStamp::of(path);
        let file_size = stamp.map_or(0, |s| s.len);

        // Enable MuPDF's undo journal only after authentication so the journal
        // never records still-encrypted pages.
        // SAFETY: valid document on this thread; enabling the journal only allocates.
        unsafe { mupdf_sys::pdf_enable_journal(crate::ffi::context(), crate::ffi::pdf(&inner)) };

        Ok(Self {
            inner,
            path: path.to_path_buf(),
            file_size,
            stamp,
            text_page_cache: RefCell::new(Vec::new()),
            dirty: false,
            author: None,
            password: if was_encrypted { password.map(str::to_owned) } else { None },
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn page_count(&self) -> Result<usize> {
        Ok(self.inner.page_count()? as usize)
    }

    /// Sizes of all pages. Loading a page only parses its dictionary, not its
    /// content stream. (Reading the boxes from the page tree by hand was
    /// measured to be slower: MuPDF's own path is ~2× faster on 4,000+ pages.)
    pub fn page_sizes(&self) -> Result<Vec<PageSize>> {
        (0..self.inner.page_count()?)
            .map(|page_idx| Ok(PageSize::from_rect(self.inner.load_page(page_idx)?.bounds()?)))
            .collect()
    }

    pub fn metadata(&self) -> Result<Metadata> {
        let read_meta = |name| self.inner.metadata(name).unwrap_or_default();
        Ok(Metadata {
            title: read_meta(MetadataName::Title),
            author: read_meta(MetadataName::Author),
            subject: read_meta(MetadataName::Subject),
            keywords: read_meta(MetadataName::Keywords),
            creator: read_meta(MetadataName::Creator),
            producer: read_meta(MetadataName::Producer),
            creation_date: read_meta(MetadataName::CreationDate),
            mod_date: read_meta(MetadataName::ModDate),
            format: read_meta(MetadataName::Format),
            encryption: read_meta(MetadataName::Encryption),
            page_count: self.page_count()?,
            file_size: self.file_size,
            has_form: self.inner.has_acro_form().unwrap_or(false),
        })
    }

    pub fn outline(&self) -> Result<Vec<OutlineItem>> {
        fn flatten_outline(items: &[mupdf::Outline], depth: usize, out: &mut Vec<OutlineItem>) {
            for item in items {
                let page = item.dest.map(|dest| dest.loc.page_number as usize);
                let top = item.dest.and_then(|dest| match dest.kind {
                    DestinationKind::XYZ { top, .. } | DestinationKind::FitH { top } => top,
                    _ => None,
                });
                let uri = item.uri.clone().filter(|_| page.is_none());
                out.push(OutlineItem { title: item.title.trim().to_owned(), depth, page, top, uri });
                flatten_outline(&item.down, depth + 1, out);
            }
        }
        let mut items = Vec::new();
        flatten_outline(&self.inner.outlines()?, 0, &mut items);
        Ok(items)
    }

    /// Render one page at `scale` pixels per PDF point (1.0 = 72 dpi), on
    /// white, including annotations and form widgets.
    pub fn render(&self, page: usize, scale: f32) -> Result<RenderedPage> {
        self.render_with_matrix(page, Matrix::new_scale(scale, scale))
    }

    /// Rasterize `page` through `transform` directly into an opaque RGBA pixmap.
    pub(crate) fn render_with_matrix(&self, page: usize, transform: Matrix) -> Result<RenderedPage> {
        let page = self.inner.load_page(page as i32)?;
        // Mirrors MuPDF's `fz_new_pixmap_from_page`, but allocates RGBA directly
        // so no RGB→RGBA conversion is needed afterwards.
        let bounds = page.bounds()?.transform(&transform).round();
        let mut pixmap = Pixmap::new_with_rect(&Colorspace::device_rgb(), bounds, true)?;
        pixmap.clear_with(255)?;
        crate::render::draw_into(&pixmap, |device| Ok(page.run(device, &transform)?))?;
        Ok(rendered_page_from_pixmap(&pixmap))
    }
}

/// Copy a pixmap's tightly packed RGBA samples into a [`RenderedPage`].
pub(crate) fn rendered_page_from_pixmap(pixmap: &Pixmap) -> RenderedPage {
    let (width, height) = (pixmap.width(), pixmap.height());
    let row_bytes = width as usize * 4;
    let stride = pixmap.stride() as usize;
    let samples = pixmap.samples();
    let mut rgba = Vec::with_capacity(width as usize * height as usize);
    if stride == row_bytes {
        rgba.extend(samples[..row_bytes * height as usize].as_chunks::<4>().0.iter().map(|px| u32::from_ne_bytes(*px)));
    } else {
        for row in samples.chunks(stride) {
            rgba.extend(row[..row_bytes].as_chunks::<4>().0.iter().map(|px| u32::from_ne_bytes(*px)));
        }
    }
    RenderedPage { width, height, rgba }
}
