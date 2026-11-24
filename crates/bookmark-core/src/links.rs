//! Clickable links on pages: cross-references inside the document and URIs
//! pointing outside it.
//!
//! Links come from MuPDF's link extraction, so named destinations are already
//! resolved to concrete pages and coordinates are in the same page space as
//! annotations (points, origin at the page box's top-left corner, y down,
//! rotation applied).

use anyhow::Result;
use mupdf::DestinationKind;
use mupdf::pdf::{LinkAction, PdfAction, PdfDestination, PdfLink, PdfPage};

use crate::doc::Doc;

#[derive(Debug, Clone, PartialEq)]
pub enum LinkTarget {
    /// Zero-based target page and optional vertical offset in points from page top (Fitz space).
    Internal { page: usize, top: Option<f32> },
    /// External URI (e.g. https://..., mailto:...).
    External(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub page: usize,
    /// `[x0, y0, x1, y1]` in MuPDF page space (rotation applied).
    pub rect: [f32; 4],
    pub target: LinkTarget,
}

impl Doc {
    /// Links on one page: internal cross-references and external URIs.
    pub fn links(&self, page: usize) -> Result<Vec<Link>> {
        page_links(&self.inner.load_pdf_page(page as i32)?, page)
    }
}

pub(crate) fn page_links(page: &PdfPage, index: usize) -> Result<Vec<Link>> {
    let mut out = Vec::new();
    // `resolved_links` skips named destinations that can't be resolved; errors
    // on individual annotations must not lose the rest of the page's links.
    for link in page.resolved_links()?.flatten() {
        let PdfLink { bounds, action } = link;
        let rect = [bounds.x0, bounds.y0, bounds.x1, bounds.y1];
        if rect[2] <= rect[0] || rect[3] <= rect[1] {
            continue; // empty or inverted: nothing to click
        }
        let target = match action {
            // A direct /Dest entry or a /GoTo action, page already resolved.
            LinkAction::Action(PdfAction::GoTo(dest)) | LinkAction::Dest(dest) => internal(dest),
            LinkAction::Action(PdfAction::Uri(uri)) => {
                let uri = uri.trim();
                (!uri.is_empty()).then(|| LinkTarget::External(uri.to_owned()))
            }
            // Remote files, launches and other actions are not links we follow.
            _ => None,
        };
        if let Some(target) = target {
            out.push(Link { page: index, rect, target });
        }
    }
    Ok(out)
}

fn internal(dest: PdfDestination) -> Option<LinkTarget> {
    match dest {
        PdfDestination::Page { page, kind } => Some(LinkTarget::Internal { page: page as usize, top: top_of(&kind) }),
        // Still a name after resolution: unresolvable, so not clickable.
        PdfDestination::Named(_) => None,
    }
}

/// The vertical offset of a destination, in page space (points from the page top).
fn top_of(kind: &DestinationKind) -> Option<f32> {
    // Destination coordinates are already in MuPDF's Fitz page space: the page
    // transform puts the crop box's top-left corner at (0, 0), so `top` is a
    // distance below the page's top edge, not an absolute page-space y.
    let top = match *kind {
        DestinationKind::XYZ { top, .. } | DestinationKind::FitH { top } => top,
        DestinationKind::FitR { top, .. } => Some(top),
        _ => None,
    };
    top.filter(|t| t.is_finite())
}
