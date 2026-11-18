use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use mupdf::pdf::PdfDocument;
use mupdf::{Colorspace, DestinationKind, Matrix, MetadataName};

/// Page dimensions in PDF points (1/72 inch), rotation already applied.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSize {
    pub width: f32,
    pub height: f32,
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

/// A rendered page as tightly packed RGB bytes (3 bytes per pixel, no row padding).
/// RGB rather than RGBA keeps the CPU-side buffer 25% smaller; it only lives
/// until it is uploaded to the GPU.
pub struct RenderedPage {
    pub page: usize,
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

pub struct Doc {
    inner: PdfDocument,
    path: PathBuf,
}

impl Doc {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let s = path.to_str().context("path is not valid UTF-8")?;
        let inner = PdfDocument::open(s).with_context(|| format!("opening {}", path.display()))?;
        Ok(Self { inner, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn page_count(&self) -> Result<usize> {
        Ok(self.inner.page_count()? as usize)
    }

    /// Sizes of all pages. Loading a page only parses its dictionary, not its
    /// content stream, so this stays cheap even for long documents.
    pub fn page_sizes(&self) -> Result<Vec<PageSize>> {
        let n = self.inner.page_count()?;
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let b = self.inner.load_page(i)?.bounds()?;
            out.push(PageSize { width: b.width(), height: b.height() });
        }
        Ok(out)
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
            has_form: self.inner.has_acro_form().unwrap_or(false),
        })
    }

    pub fn outline(&self) -> Result<Vec<OutlineItem>> {
        fn walk(items: &[mupdf::Outline], depth: usize, out: &mut Vec<OutlineItem>) {
            for o in items {
                let (page, top) = match &o.dest {
                    Some(d) => {
                        let top = match d.kind {
                            DestinationKind::XYZ { top, .. } | DestinationKind::FitH { top } => top,
                            _ => None,
                        };
                        (Some(d.loc.page_number as usize), top)
                    }
                    None => (None, None),
                };
                out.push(OutlineItem {
                    title: o.title.trim().to_owned(),
                    depth,
                    page,
                    top,
                    uri: o.uri.clone().filter(|_| page.is_none()),
                });
                walk(&o.down, depth + 1, out);
            }
        }
        let mut out = Vec::new();
        walk(&self.inner.outlines()?, 0, &mut out);
        Ok(out)
    }

    /// Render one page at `scale` pixels per PDF point (1.0 = 72 dpi).
    /// Annotations and form widgets are included.
    pub fn render(&self, page: usize, scale: f32) -> Result<RenderedPage> {
        let p = self.inner.load_page(page as i32)?;
        let ctm = Matrix::new_scale(scale, scale);
        let pix = p.to_pixmap(&ctm, &Colorspace::device_rgb(), false, true)?;

        let (w, h) = (pix.width(), pix.height());
        let n = pix.n() as usize; // 3 for RGB without alpha
        let stride = pix.stride() as usize;
        let row = w as usize * n;
        let samples = pix.samples();

        // Copy out (dropping any row padding) so the MuPDF pixmap can be freed now.
        let rgb = if stride == row {
            samples[..row * h as usize].to_vec()
        } else {
            let mut v = Vec::with_capacity(row * h as usize);
            for y in 0..h as usize {
                v.extend_from_slice(&samples[y * stride..y * stride + row]);
            }
            v
        };
        Ok(RenderedPage { page, width: w, height: h, rgb })
    }
}
