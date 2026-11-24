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
    crate::fs_util::atomic_write(output.as_ref(), |tmp| {
        out.save_with_options(path_str(tmp)?, write_options())
            .context("saving merged PDF")
    })?;
    Ok(count)
}

/// Split `input` into one file per page group, written to `out_dir` as
/// `<stem>-<n>.pdf`. Returns the written paths.
pub fn split(
    input: impl AsRef<Path>,
    groups: &PageRanges,
    out_dir: impl AsRef<Path>,
) -> Result<Vec<PathBuf>> {
    split_with_password(input, groups, out_dir, None)
}

/// Like [`split`], unlocking an encrypted input with `password`.
pub fn split_with_password(
    input: impl AsRef<Path>,
    groups: &PageRanges,
    out_dir: impl AsRef<Path>,
    password: Option<&str>,
) -> Result<Vec<PathBuf>> {
    let input = input.as_ref();
    let mut src = PdfDocument::open(path_str(input)?)
        .with_context(|| format!("opening {}", input.display()))?;
    if src.needs_password()? {
        match password {
            None => return Err(crate::doc::PasswordRequired.into()),
            Some(pw) => {
                if !src.authenticate(pw)? {
                    return Err(crate::doc::WrongPassword.into());
                }
            }
        }
    }
    let total = src.page_count()? as usize;
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("split");

    // Validate every group before writing any file to disk.
    for pages in groups {
        if pages.is_empty() {
            bail!("empty page group");
        }
        if let Some(&bad) = pages.iter().find(|&&p| p >= total) {
            bail!("page {} is out of range (document has {total} pages)", bad + 1);
        }
    }

    let mut written = Vec::with_capacity(groups.len());
    for (i, pages) in groups.iter().enumerate() {
        let mut out = PdfDocument::new();
        out.insert_pdf(
            &src,
            InsertPdfOptions { source_pages: PageSelection::Pages(pages.clone()), ..Default::default() },
        )?;
        let path = out_dir.as_ref().join(format!("{stem}-{}.pdf", i + 1));
        crate::fs_util::atomic_write(&path, |tmp| {
            out.save_with_options(path_str(tmp)?, write_options())
                .with_context(|| format!("saving {}", path.display()))
        })?;
        written.push(path);
    }
    Ok(written)
}

/// Rotate pages of `input` clockwise by `delta_deg` (a multiple of 90).
///
/// `pages` is zero-based; `None` means every page. With no `output` the file is
/// saved in place, otherwise a copy is written atomically and `input` is left
/// untouched. Returns how many pages actually changed.
pub fn rotate(input: impl AsRef<Path>, pages: Option<&[usize]>, delta_deg: i32, output: Option<&Path>) -> Result<usize> {
    rotate_with_password(input, pages, delta_deg, output, None)
}

/// Like [`rotate`], unlocking an encrypted input with `password`.
pub fn rotate_with_password(
    input: impl AsRef<Path>,
    pages: Option<&[usize]>,
    delta_deg: i32,
    output: Option<&Path>,
    password: Option<&str>,
) -> Result<usize> {
    if delta_deg % 90 != 0 {
        bail!("rotation must be a multiple of 90 degrees (got {delta_deg})");
    }
    let input = input.as_ref();
    let mut doc = crate::Doc::open_with_password(input, password)?;
    let count = doc.page_count()?;
    let pages: Vec<usize> = match pages {
        Some(pages) => pages.to_vec(),
        None => (0..count).collect(),
    };
    if let Some(&bad) = pages.iter().find(|&&page| page >= count) {
        bail!("page {} is out of range (document has {count} pages)", bad + 1);
    }
    let changes: Vec<(usize, i32)> = pages.into_iter().map(|page| (page, delta_deg)).collect();
    let changed = doc.rotate_pages(&changes)?.len();
    if changed == 0 {
        // A full turn: never rewrite the source, but still honour an explicit copy target.
        if let Some(dst) = output.filter(|dst| !crate::fs_util::same_file(input, dst)) {
            doc.save_copy(dst)?;
        }
        return Ok(0);
    }
    match output {
        Some(dst) if crate::fs_util::same_file(input, dst) => doc.save()?,
        Some(dst) => doc.save_copy(dst)?,
        None => doc.save()?,
    }
    Ok(changed)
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
        if !pages.is_empty() {
            groups.push(pages);
        }
    }
    if groups.is_empty() {
        bail!("empty page range");
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::{merge, parse_ranges, split};

    fn one_page_pdf(path: &std::path::Path) {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for o in offsets {
            out.extend(format!("{o:010} 00000 n \n").bytes());
        }
        out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_ranges("1-3;4", 10).unwrap(), vec![vec![0, 1, 2], vec![3]]);
        assert_eq!(parse_ranges("1-2,5", 10).unwrap(), vec![vec![0, 1, 4]]);
        assert_eq!(parse_ranges("8-end", 10).unwrap(), vec![vec![7, 8, 9]]);
        assert_eq!(parse_ranges("3-1", 10).unwrap(), vec![vec![2, 1, 0]]);
        assert_eq!(parse_ranges("each", 3).unwrap(), vec![vec![0], vec![1], vec![2]]);
        assert_eq!(parse_ranges(", ; 1", 10).unwrap(), vec![vec![0]]);
        assert!(parse_ranges(",", 10).is_err());
        assert!(parse_ranges("0", 10).is_err());
        assert!(parse_ranges("11", 10).is_err());
        assert!(parse_ranges("", 10).is_err());
    }

    #[test]
    fn split_validates_all_groups_before_writing() {
        let dir = std::env::temp_dir().join(format!("bookmark-ops-split-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("doc.pdf");
        one_page_pdf(&src);
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();

        let err = split(&src, &vec![vec![0], vec![5]], &out_dir);
        assert!(err.is_err());
        assert!(std::fs::read_dir(&out_dir).unwrap().next().is_none(), "no partial files written on error");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_overwriting_input_is_atomic() {
        let dir = std::env::temp_dir().join(format!("bookmark-ops-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.pdf");
        let b = dir.join("b.pdf");
        one_page_pdf(&a);
        one_page_pdf(&b);

        assert_eq!(merge(&[&a, &b], &a).unwrap(), 2);
        assert_eq!(crate::Doc::open(&a).unwrap().page_count().unwrap(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
