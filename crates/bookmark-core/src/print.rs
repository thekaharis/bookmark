//! Printing: exporting a print-ready copy of the document with every unsaved edit.
//!
//! The exported PDF is unencrypted, compressed, and contains only the requested
//! pages, so a print spooler never has to care about passwords or unused pages.
//! Annotations, filled-in form fields, and page rotations are written by MuPDF
//! when it saves, so they appear in the print copy without touching the file on disk.

use std::path::Path;

use anyhow::{Context, Result, bail};
use mupdf::pdf::{Encryption, PageSelection, PdfDocument, PdfWriteOptions};

use crate::doc::{Doc, validate_page_index};
use crate::fs_util::{TempFile, atomic_write, path_to_str, same_file};
use crate::rotate::{normalize_rotation, validate_rotation_degrees};

/// Print copies are self-contained: no encryption, compressed, light cleanup
/// (deduplicates shared resources without dropping annotations).
fn print_write_options() -> PdfWriteOptions {
    let mut opts = PdfWriteOptions::default();
    opts.set_encryption(Encryption::None).set_compress(true).set_garbage_level(1);
    opts
}

impl Doc {
    /// Write a print-ready, unencrypted PDF containing `pages` (zero-based;
    /// `None` = all pages) to `dst`, including any unsaved edits (annotations,
    /// filled form fields, rotations). Returns the number of exported pages.
    pub fn export_for_print(&self, pages: Option<&[usize]>, dst: &Path) -> Result<usize> {
        self.export_for_print_with_rotations(pages, &[], dst)
    }

    /// Like [`Doc::export_for_print`], additionally applying non-destructive
    /// viewer-only clockwise rotations `(page, degrees)` on the exported copy
    /// without modifying or dirtying the open document.
    pub fn export_for_print_with_rotations(
        &self,
        pages: Option<&[usize]>,
        extra_rotations: &[(usize, i32)],
        dst: &Path,
    ) -> Result<usize> {
        if same_file(&self.path, dst) {
            bail!("cannot export a print copy over the open document");
        }
        let total_pages = self.page_count()?;
        let effective_rotations = validate_extra_rotations(extra_rotations, total_pages)?;

        // Fast path: whole document with no viewer-only rotations.
        if pages.is_none() && effective_rotations.is_empty() {
            atomic_write(dst, |tmp| {
                self.inner
                    .save_with_options(path_to_str(tmp)?, print_write_options())
                    .with_context(|| format!("writing print copy to {}", dst.display()))
            })?;
            return Ok(total_pages);
        }

        if let Some(indices) = pages {
            if indices.is_empty() {
                bail!("no pages selected for printing");
            }
            for &page in indices {
                validate_page_index(page, total_pages)?;
            }
        }

        // Grafting pages between documents can drop annotations in MuPDF, so we
        // subset and rotate a full saved copy instead:
        // 1. Save the edited document (flushing the undo journal: unsaved highlights,
        //    form widget appearances, and permanent rotations).
        // 2. Apply any viewer-only rotations on that copy.
        // 3. Filter and reorder pages to match the print request.
        let staged = TempFile::create_next_to(dst)?;
        let staged_path = path_to_str(staged.path())?;
        self.inner.save_with_options(staged_path, print_write_options()).context("writing print source")?;
        let mut copy = PdfDocument::open(staged_path).context("reopening print source")?;

        for (page, delta) in effective_rotations {
            let mut pdf_page = copy.load_pdf_page(page as i32)?;
            let current = pdf_page.rotation()?;
            pdf_page.set_rotation(normalize_rotation(current + delta))?;
        }

        let exported_count = match pages {
            Some(indices) => select_and_order_pages(&mut copy, indices)?,
            None => total_pages,
        };

        atomic_write(dst, |tmp| {
            copy.save_with_options(path_to_str(tmp)?, print_write_options())
                .with_context(|| format!("writing print copy to {}", dst.display()))
        })?;
        Ok(exported_count)
    }
}

/// Validate extra rotation deltas and drop full-turn no-ops.
fn validate_extra_rotations(rotations: &[(usize, i32)], total_pages: usize) -> Result<Vec<(usize, i32)>> {
    let mut effective = Vec::new();
    for &(page, delta) in rotations {
        validate_page_index(page, total_pages)?;
        validate_rotation_degrees(delta)?;
        let normalized = normalize_rotation(delta);
        if normalized != 0 {
            effective.push((page, normalized));
        }
    }
    Ok(effective)
}

/// Keep only the deduplicated `indices` in `doc`, then reorder them to match `indices`.
fn select_and_order_pages(doc: &mut PdfDocument, indices: &[usize]) -> Result<usize> {
    // Printing the same page twice counts as one copy: PDFs cannot reference one page twice.
    let mut wanted: Vec<usize> = Vec::with_capacity(indices.len());
    for &page in indices {
        if !wanted.contains(&page) {
            wanted.push(page);
        }
    }
    doc.select_pages(PageSelection::Pages(wanted.clone())).context("selecting pages for printing")?;

    // `select_pages` preserves ascending source order; move each page into its requested slot.
    let mut current_order = wanted.clone();
    current_order.sort_unstable();
    for (target_pos, &page) in wanted.iter().enumerate() {
        let from_pos = current_order.iter().position(|&p| p == page).expect("selected page is present");
        if from_pos != target_pos {
            doc.move_page(from_pos, target_pos).context("ordering pages for printing")?;
            current_order.remove(from_pos);
            current_order.insert(target_pos, page);
        }
    }
    Ok(wanted.len())
}
