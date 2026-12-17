//! Page rotation: permanent (PDF `/Rotate`) and non-destructive view rotation.
//!
//! Permanent rotation updates each page's `/Rotate` entry inside an undoable
//! operation and is saved incrementally like any other edit. View rotation is
//! applied only while rendering, so the file stays untouched.

use anyhow::{Result, bail};
use mupdf::Matrix;

use crate::doc::{Doc, PageSize, RenderedPage, validate_page_index};

/// Normalize a clockwise rotation angle to `0 | 90 | 180 | 270` degrees.
///
/// Any multiple of 90 is accepted (including negative angles for counter-clockwise
/// turns); callers accepting arbitrary input should call [`validate_rotation_degrees`] first.
pub fn normalize_rotation(degrees: i32) -> i32 {
    degrees.rem_euclid(360)
}

/// Ensure `degrees` is a multiple of 90.
pub(crate) fn validate_rotation_degrees(degrees: i32) -> Result<()> {
    if degrees % 90 != 0 {
        bail!("rotation must be a multiple of 90 degrees (got {degrees})");
    }
    Ok(())
}

impl Doc {
    /// Current size of one page, with its PDF `/Rotate` applied.
    pub fn page_size(&self, page: usize) -> Result<PageSize> {
        Ok(PageSize::from_rect(self.inner.load_page(page as i32)?.bounds()?))
    }

    /// The page's current PDF `/Rotate`, normalized to `0 | 90 | 180 | 270`.
    pub fn page_rotation(&self, page: usize) -> Result<i32> {
        Ok(normalize_rotation(self.inner.load_pdf_page(page as i32)?.rotation()?))
    }

    /// Permanently rotate pages by the given clockwise deltas, grouped into one
    /// undoable operation. Returns the sorted, deduplicated pages that changed.
    ///
    /// Rotating changes page space, so affected pages' cached structured text is
    /// invalidated so later selections never reuse stale coordinates.
    pub fn rotate_pages(&mut self, changes: &[(usize, i32)]) -> Result<Vec<usize>> {
        let page_count = self.page_count()?;
        for &(page, degrees) in changes {
            validate_rotation_degrees(degrees)?;
            validate_page_index(page, page_count)?;
        }

        // Ignore full turns (multiples of 360°) so no-op rotations don't dirty the file.
        let effective: Vec<(usize, i32)> = changes.iter().copied().filter(|&(_, deg)| normalize_rotation(deg) != 0).collect();
        if effective.is_empty() {
            return Ok(Vec::new());
        }

        self.operation("Rotate", |doc| {
            for &(page, delta) in &effective {
                let mut pdf_page = doc.inner.load_pdf_page(page as i32)?;
                let current = pdf_page.rotation()?;
                pdf_page.set_rotation(normalize_rotation(current + delta))?;
            }
            Ok(())
        })?;

        let mut changed_pages: Vec<usize> = effective.iter().map(|&(page, _)| page).collect();
        changed_pages.sort_unstable();
        changed_pages.dedup();
        self.text_page_cache.borrow_mut().retain(|(page, _)| !changed_pages.contains(page));
        Ok(changed_pages)
    }

    /// Render one page like [`Doc::render`], additionally rotated clockwise by
    /// `extra_rotation` degrees (`0 | 90 | 180 | 270`).
    ///
    /// Rasterizes once at full scale in the rotated orientation so text stays
    /// crisp and width/height swap cleanly for quarter turns.
    pub fn render_rotated(&self, page: usize, scale: f32, extra_rotation: i32) -> Result<RenderedPage> {
        self.render_with_matrix(page, view_transform(scale, extra_rotation)?)
    }
}

/// Device transform for viewing a page at `scale` pixels per point, rotated
/// clockwise by `extra_rotation` degrees (`0 | 90 | 180 | 270`).
pub(crate) fn view_transform(scale: f32, extra_rotation: i32) -> Result<Matrix> {
    validate_rotation_degrees(extra_rotation)?;
    let rotation = normalize_rotation(extra_rotation);
    let mut transform = Matrix::new_scale(scale, scale);
    if rotation != 0 {
        // Rotate first, then scale: MuPDF transforms row vectors, so
        // `rotate · scale` rotates the page before scaling. In MuPDF's top-down
        // coordinate space, positive angles turn content clockwise.
        transform = Matrix::new_rotate(rotation as f32);
        transform.concat(Matrix::new_scale(scale, scale));
    }
    Ok(transform)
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
