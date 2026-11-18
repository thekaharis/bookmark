//! Document-level operations: merge and split.
//!
//! Both work by grafting page objects between documents, so page content,
//! fonts and images are copied byte-for-byte (no re-rendering, no quality loss).
//! Shared resources are deduplicated on save via garbage collection.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use mupdf::pdf::{InsertPdfOptions, PageSelection, PdfDocument, PdfWriteOptions};

/// A list of zero-based page index groups. Each group becomes one output file
/// when splitting.
pub type PageRanges = Vec<Vec<usize>>;

fn path_str(p: &Path) -> Result<&str> {
    p.to_str().with_context(|| format!("path is not valid UTF-8: {}", p.display()))
}

fn write_options() -> PdfWriteOptions {
    let mut o = PdfWriteOptions::default();
    o.set_compress(true)
        .set_compress_images(true)
        .set_compress_fonts(true)
        .set_garbage_level(3); // drop unused objects and merge duplicates
    o
}

/// Concatenate `inputs` (in order) into a new PDF at `output`.
pub fn merge(inputs: &[impl AsRef<Path>], output: impl AsRef<Path>) -> Result<usize> {
    if inputs.is_empty() {
        bail!("merge needs at least one input file");
    }
    let mut out = PdfDocument::new();
    for input in inputs {
        let input = input.as_ref();
        let src = PdfDocument::open(path_str(input)?)
            .with_context(|| format!("opening {}", input.display()))?;
        out.insert_pdf(&src, InsertPdfOptions::default())
            .with_context(|| format!("copying pages from {}", input.display()))?;
    }
    let count = out.page_count()? as usize;
    out.save_with_options(path_str(output.as_ref())?, write_options())
        .context("saving merged PDF")?;
    Ok(count)
}

/// Split `input` into one file per page group, written to `out_dir` as
/// `<stem>-<n>.pdf`. Returns the written paths.
pub fn split(
    input: impl AsRef<Path>,
    groups: &PageRanges,
    out_dir: impl AsRef<Path>,
) -> Result<Vec<PathBuf>> {
    let input = input.as_ref();
    let src = PdfDocument::open(path_str(input)?)
        .with_context(|| format!("opening {}", input.display()))?;
    let total = src.page_count()? as usize;
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("split");

    let mut written = Vec::with_capacity(groups.len());
    for (i, pages) in groups.iter().enumerate() {
        if let Some(&bad) = pages.iter().find(|&&p| p >= total) {
            bail!("page {} is out of range (document has {total} pages)", bad + 1);
        }
        let mut out = PdfDocument::new();
        out.insert_pdf(
            &src,
            InsertPdfOptions { source_pages: PageSelection::Pages(pages.clone()), ..Default::default() },
        )?;
        let path = out_dir.as_ref().join(format!("{stem}-{}.pdf", i + 1));
        out.save_with_options(path_str(&path)?, write_options())
            .with_context(|| format!("saving {}", path.display()))?;
        written.push(path);
    }
    Ok(written)
}

/// Parse a human page spec into groups of zero-based indices.
///
/// Groups are separated by `;`, items within a group by `,`. Pages are one-based.
/// `"1-3;4;5-10"` → three files. `"1-3,7"` → one file with pages 1,2,3,7.
/// `"each"` → one file per page. `"end"` may be used as the last page.
pub fn parse_ranges(spec: &str, page_count: usize) -> Result<PageRanges> {
    let spec = spec.trim();
    if spec.eq_ignore_ascii_case("each") {
        return Ok((0..page_count).map(|p| vec![p]).collect());
    }
    let page = |s: &str| -> Result<usize> {
        let s = s.trim();
        let n = if s.eq_ignore_ascii_case("end") {
            page_count
        } else {
            s.parse::<usize>().with_context(|| format!("not a page number: {s:?}"))?
        };
        if n == 0 || n > page_count {
            bail!("page {n} is out of range (document has {page_count} pages)");
        }
        Ok(n - 1)
    };

    let mut groups = Vec::new();
    for group in spec.split(';').map(str::trim).filter(|g| !g.is_empty()) {
        let mut pages = Vec::new();
        for item in group.split(',').map(str::trim).filter(|i| !i.is_empty()) {
            match item.split_once('-') {
                Some((a, b)) => {
                    let (a, b) = (page(a)?, page(b)?);
                    if a <= b {
                        pages.extend(a..=b);
                    } else {
                        pages.extend((b..=a).rev());
                    }
                }
                None => pages.push(page(item)?),
            }
        }
        groups.push(pages);
    }
    if groups.is_empty() {
        bail!("empty page range");
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::parse_ranges;

    #[test]
    fn ranges() {
        assert_eq!(parse_ranges("1-3;4", 10).unwrap(), vec![vec![0, 1, 2], vec![3]]);
        assert_eq!(parse_ranges("1-2,5", 10).unwrap(), vec![vec![0, 1, 4]]);
        assert_eq!(parse_ranges("8-end", 10).unwrap(), vec![vec![7, 8, 9]]);
        assert_eq!(parse_ranges("3-1", 10).unwrap(), vec![vec![2, 1, 0]]);
        assert_eq!(parse_ranges("each", 3).unwrap(), vec![vec![0], vec![1], vec![2]]);
        assert!(parse_ranges("0", 10).is_err());
        assert!(parse_ranges("11", 10).is_err());
        assert!(parse_ranges("", 10).is_err());
    }
}
