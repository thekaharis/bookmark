//! Printing: a print-ready copy of the document, with every unsaved edit.
//!
//! The exported PDF is unencrypted, compressed, and contains only the pages
//! wanted, so a print spooler never has to care about passwords or unused
//! pages. Annotations, filled-in form fields and page rotations are written by
//! MuPDF when it saves, so they are all in the copy without touching the file
//! on disk.

use std::path::Path;

use anyhow::{Context, Result, bail};
use mupdf::pdf::{Encryption, PageSelection, PdfDocument, PdfWriteOptions};

use crate::doc::Doc;

/// Print copies are self-contained: no encryption, compressed, light cleanup
/// (shared resources deduplicated, but nothing that would drop annotations).
fn write_options() -> PdfWriteOptions {
    let mut opts = PdfWriteOptions::default();
    opts.set_encryption(Encryption::None).set_compress(true).set_garbage_level(1);
    opts
}

impl Doc {
    /// Write a print-ready, unencrypted PDF containing `pages` (zero-based;
    /// `None` = all pages) to `dst`, including any unsaved edits (annotations,
    /// filled form fields, rotations). Returns the number of exported pages.
    pub fn export_for_print(&self, pages: Option<&[usize]>, dst: &Path) -> Result<usize> {
        if crate::fs_util::same_file(&self.path, dst) {
            bail!("cannot export a print copy over the open document");
        }
        let total = self.page_count()?;
        let Some(indices) = pages else {
            crate::fs_util::atomic_write(dst, |tmp| {
                let tmp_str = tmp.to_str().context("temporary path is not valid UTF-8")?;
                self.inner
                    .save_with_options(tmp_str, write_options())
                    .with_context(|| format!("writing print copy to {}", dst.display()))
            })?;
            return Ok(total);
        };

        if indices.is_empty() {
            bail!("no pages selected for printing");
        }
        if let Some(&bad) = indices.iter().find(|&&p| p >= total) {
            bail!("page {} is out of range (document has {total} pages)", bad + 1);
        }

        // Grafting pages between documents drops their annotations here (verified
        // in tests/print.rs), so subset a full copy instead: save the edited
        // document (which applies the journal: unsaved highlights, widget
        // appearances, rotations), delete the pages that weren't asked for, then
        // reorder to the requested page order.
        let staged = crate::fs_util::TempFile::create_next_to(dst)?;
        let staged_str = staged.path().to_str().context("temporary path is not valid UTF-8")?;
        self.inner.save_with_options(staged_str, write_options()).context("writing print source")?;
        let mut out = PdfDocument::open(staged_str).context("reopening print source")?;

        // Printing the same page twice is one copy of it: a print job's pages
        // are a set in practice, and a PDF can't reference one page twice.
        let mut wanted: Vec<usize> = Vec::with_capacity(indices.len());
        for &page in indices {
            if !wanted.contains(&page) {
                wanted.push(page);
            }
        }
        out.select_pages(PageSelection::Pages(wanted.clone())).context("selecting pages for printing")?;

        // `select_pages` keeps source order; move pages into the requested order.
        let mut current = wanted.clone();
        current.sort_unstable();
        for (target, &page) in wanted.iter().enumerate() {
            let from = current.iter().position(|&p| p == page).expect("selected page is present");
            if from != target {
                out.move_page(from, target).context("ordering pages for printing")?;
                current.remove(from);
                current.insert(target, page);
            }
        }

        crate::fs_util::atomic_write(dst, |tmp| {
            let tmp_str = tmp.to_str().context("temporary path is not valid UTF-8")?;
            out.save_with_options(tmp_str, write_options()).with_context(|| format!("writing print copy to {}", dst.display()))
        })?;
        Ok(wanted.len())
    }
}
