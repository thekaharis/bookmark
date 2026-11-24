//! Page rotation: permanent (PDF `/Rotate`) and non-destructive view rotation.
//!
//! Permanent rotation updates each page's `/Rotate` entry inside an undoable
//! operation and is saved incrementally like any other edit. View rotation is
//! applied only while rendering, so the file stays untouched.

use anyhow::{bail, Result};
use mupdf::{Colorspace, Device, Matrix, Pixmap};

use crate::doc::{rendered_page, Doc, PageSize, RenderedPage};

/// Normalise a rotation to `0 | 90 | 180 | 270` degrees, clockwise.
///
/// Any multiple of 90 is accepted (including negatives, as for "rotate left");
/// callers that take arbitrary user input check the multiple-of-90 rule first.
pub fn normalize_rotation(deg: i32) -> i32 {
    deg.rem_euclid(360)
}

impl Doc {
    /// Current size of one page, with its PDF rotation applied.
    pub fn page_size(&self, page: usize) -> Result<PageSize> {
        let b = self.inner.load_page(page as i32)?.bounds()?;
        Ok(PageSize { width: b.width(), height: b.height(), x0: b.x0, y0: b.y0 })
    }

    /// The page's current PDF `/Rotate`, normalised to `0 | 90 | 180 | 270`.
    pub fn page_rotation(&self, page: usize) -> Result<i32> {
        Ok(normalize_rotation(self.inner.load_pdf_page(page as i32)?.rotation()?))
    }

    /// Permanently rotate pages by the given clockwise deltas, grouped into one
    /// undoable operation. Returns the sorted, deduplicated pages that changed.
    ///
    /// Rotating changes page space, so those pages' cached structured text is
    /// dropped: a later selection must not reuse coordinates from before.
    pub fn rotate_pages(&mut self, changes: &[(usize, i32)]) -> Result<Vec<usize>> {
        if let Some(&(_, deg)) = changes.iter().find(|&&(_, deg)| deg % 90 != 0) {
            bail!("rotation must be a multiple of 90 degrees (got {deg})");
        }
        let count = self.page_count()?;
        if let Some(&(page, _)) = changes.iter().find(|&&(page, _)| page >= count) {
            bail!("page {} is out of range (document has {count} pages)", page + 1);
        }
        // A full turn (or no change at all) is not an edit.
        let effective: Vec<(usize, i32)> = changes.iter().copied().filter(|&(_, deg)| deg.rem_euclid(360) != 0).collect();
        if effective.is_empty() {
            return Ok(Vec::new());
        }

        self.operation("Rotate", |doc| {
            for &(page, delta) in &effective {
                let mut pdf_page = doc.inner.load_pdf_page(page as i32)?;
                let current = pdf_page.rotation()?;
                pdf_page.set_rotation((current + delta).rem_euclid(360))?;
            }
            Ok(())
        })?;

        let mut changed: Vec<usize> = effective.iter().map(|&(page, _)| page).collect();
        changed.sort_unstable();
        changed.dedup();
        self.stext.borrow_mut().retain(|(page, _)| !changed.contains(page));
        Ok(changed)
    }

    /// Render one page exactly like [`Doc::render`], then rotate the resulting
    /// image clockwise by `extra_rotation` degrees (`0 | 90 | 180 | 270`).
    ///
    /// The page is rasterised once at full scale in the rotated orientation, so
    /// the result is as sharp as an unrotated render and the width and height
    /// swap for quarter turns.
    pub fn render_rotated(&self, page: usize, scale: f32, extra_rotation: i32) -> Result<RenderedPage> {
        let rotation = normalize_rotation(extra_rotation);
        if rotation == 0 {
            return self.render(page, scale);
        }
        if rotation % 90 != 0 {
            bail!("rotation must be a multiple of 90 degrees (got {extra_rotation})");
        }

        let page = self.inner.load_page(page as i32)?;
        // Rotate first, then scale: `Matrix` transforms row vectors, so
        // `rotate · scale` means "rotate the page, then scale the result".
        // In MuPDF's top-down space `new_rotate(90)` turns content clockwise.
        let mut ctm = Matrix::new_rotate(rotation as f32);
        ctm.concat(Matrix::new_scale(scale, scale));

        let mut pix = Pixmap::new_with_rect(&Colorspace::device_rgb(), page.bounds()?.transform(&ctm).round(), true)?;
        pix.clear_with(255)?;
        page.run(&Device::from_pixmap(&pix)?, &ctm)?;
        Ok(rendered_page(&pix))
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_rotation;

    #[test]
    fn normalizes_quarter_turns() {
        assert_eq!(normalize_rotation(0), 0);
        assert_eq!(normalize_rotation(90), 90);
        assert_eq!(normalize_rotation(180), 180);
        assert_eq!(normalize_rotation(270), 270);
        assert_eq!(normalize_rotation(360), 0);
        assert_eq!(normalize_rotation(-90), 270);
        assert_eq!(normalize_rotation(450), 90);
    }
}
