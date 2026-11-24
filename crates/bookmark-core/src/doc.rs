use std::cell::RefCell;
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use mupdf::pdf::PdfDocument;
use mupdf::{Colorspace, DestinationKind, Device, Matrix, MetadataName, Pixmap, TextPage};

/// Opening an encrypted document without a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasswordRequired;

impl fmt::Display for PasswordRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("password required")
    }
}

impl std::error::Error for PasswordRequired {}

/// The password needed to open an encrypted document was wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrongPassword;

impl fmt::Display for WrongPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("incorrect password")
    }
}

impl std::error::Error for WrongPassword {}

/// Page dimensions in PDF points (1/72 inch), rotation already applied.
/// `x0`, `y0`: where the page box starts in page space (usually 0, 0), so
/// annotation and text coordinates can be placed on the rendered page.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PageSize {
    pub width: f32,
    pub height: f32,
    pub x0: f32,
    pub y0: f32,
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

/// One entry of the table of contents, flattened. `depth` gives the nesting
/// level so the UI can indent without walking a tree.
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
/// That is exactly what the GPU wants, so the UI uploads it without converting.
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct Doc {
    pub(crate) inner: PdfDocument,
    pub(crate) path: PathBuf,
    pub(crate) file_size: u64,
    pub(crate) stamp: Option<crate::fs_util::FileStamp>,
    /// Text layout of the page being selected, kept while a highlight is dragged.
    /// Recently used pages' structured text (see text.rs).
    pub(crate) stext: RefCell<Vec<(usize, TextPage)>>,
    /// Edited since opening or the last save. (MuPDF's own flag stays set after
    /// an incremental save, so it's tracked here.)
    pub(crate) dirty: bool,
    /// Recorded as the author of new annotations.
    pub(crate) author: Option<String>,
    /// The password that unlocked this document, kept so a full rewrite can
    /// reopen it and so encryption is preserved on save.
    pub(crate) password: Option<String>,
}

impl Doc {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_password(path, None)
    }

    /// Open a PDF, unlocking it with `password` if it is encrypted.
    /// Fails with [`PasswordRequired`] or [`WrongPassword`] when it can't.
    pub fn open_with_password(path: impl AsRef<Path>, password: Option<&str>) -> Result<Self> {
        let path = path.as_ref();
        let s = path.to_str().context("path is not valid UTF-8")?;
        let mut inner = PdfDocument::open(s).with_context(|| format!("opening {}", path.display()))?;
        let encrypted = inner.needs_password()?;
        if encrypted {
            match password {
                None => return Err(PasswordRequired.into()),
                Some(pw) => {
                    if !inner.authenticate(pw)? {
                        return Err(WrongPassword.into());
                    }
                }
            }
        }
        let stamp = crate::fs_util::FileStamp::of(path);
        let file_size = stamp.map_or(0, |s| s.len);
        // Record edits so they can be undone. Only once authenticated: the
        // journal must not see pages that are still encrypted.
        // SAFETY: valid document on this thread; enabling the journal only allocates.
        unsafe { mupdf_sys::pdf_enable_journal(crate::ffi::context(), crate::ffi::pdf(&inner)) };
        Ok(Self {
            inner,
            path: path.to_path_buf(),
            file_size,
            stamp,
            stext: RefCell::new(Vec::new()),
            dirty: false,
            author: None,
            password: if encrypted { password.map(str::to_owned) } else { None },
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
            .map(|i| {
                let b = self.inner.load_page(i)?.bounds()?;
                Ok(PageSize { width: b.width(), height: b.height(), x0: b.x0, y0: b.y0 })
            })
            .collect()
    }

    pub fn metadata(&self) -> Result<Metadata> {
        let m = |name| self.inner.metadata(name).unwrap_or_default();
        Ok(Metadata {
            title: m(MetadataName::Title),
            author: m(MetadataName::Author),
            subject: m(MetadataName::Subject),
            keywords: m(MetadataName::Keywords),
            creator: m(MetadataName::Creator),
            producer: m(MetadataName::Producer),
            creation_date: m(MetadataName::CreationDate),
            mod_date: m(MetadataName::ModDate),
            format: m(MetadataName::Format),
            encryption: m(MetadataName::Encryption),
            page_count: self.page_count()?,
            file_size: self.file_size,
            has_form: self.inner.has_acro_form().unwrap_or(false),
        })
    }

    pub fn outline(&self) -> Result<Vec<OutlineItem>> {
        fn walk(items: &[mupdf::Outline], depth: usize, out: &mut Vec<OutlineItem>) {
            for o in items {
                let page = o.dest.map(|d| d.loc.page_number as usize);
                let top = o.dest.and_then(|d| match d.kind {
                    DestinationKind::XYZ { top, .. } | DestinationKind::FitH { top } => top,
                    _ => None,
                });
                let uri = o.uri.clone().filter(|_| page.is_none());
                out.push(OutlineItem { title: o.title.trim().to_owned(), depth, page, top, uri });
                walk(&o.down, depth + 1, out);
            }
        }
        let mut out = Vec::new();
        walk(&self.inner.outlines()?, 0, &mut out);
        Ok(out)
    }

    /// Render one page at `scale` pixels per PDF point (1.0 = 72 dpi), on
    /// white, including annotations and form widgets.
    pub fn render(&self, page: usize, scale: f32) -> Result<RenderedPage> {
        let page = self.inner.load_page(page as i32)?;
        let ctm = Matrix::new_scale(scale, scale);
        // Same steps as MuPDF's own fz_new_pixmap_from_page, but into an RGBA
        // pixmap so no RGB→RGBA conversion is needed afterwards.
        let mut pix = Pixmap::new_with_rect(&Colorspace::device_rgb(), page.bounds()?.transform(&ctm).round(), true)?;
        pix.clear_with(255)?;
        page.run(&Device::from_pixmap(&pix)?, &ctm)?; // the device is closed when dropped here
        Ok(rendered_page(&pix))
    }
}

/// Copy a pixmap's tightly packed RGBA samples into a [`RenderedPage`].
pub(crate) fn rendered_page(pix: &Pixmap) -> RenderedPage {
    let (width, height) = (pix.width(), pix.height());
    let row = width as usize * 4;
    let stride = pix.stride() as usize;
    let samples = pix.samples();
    let rgba = if stride == row {
        samples[..row * height as usize].to_vec()
    } else {
        samples.chunks(stride).flat_map(|r| &r[..row]).copied().collect()
    };
    RenderedPage { width, height, rgba }
}
