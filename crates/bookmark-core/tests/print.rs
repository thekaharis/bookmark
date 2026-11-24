//! `Doc::export_for_print`: print-ready copies with all unsaved edits.

use std::path::{Path, PathBuf};

use bookmark_core::{AnnotKind, Doc};

/// Write a PDF with one text page per entry: `(text, /Rotate degrees)`.
fn write_pdf(path: &Path, pages: &[(&str, i32)]) {
    let n = pages.len();
    let font_obj = 3 + 2 * n;
    let mut objects: Vec<String> = Vec::new();
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + 2 * i)).collect();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
    objects.push(format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")));
    for (i, (text, rotate)) in pages.iter().enumerate() {
        let content = format!("BT /F1 24 Tf 72 700 Td ({text}) Tj ET");
        let rot = if *rotate == 0 { String::new() } else { format!(" /Rotate {rotate}") };
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792]{rot} /Contents {} 0 R /Resources << /Font << /F1 {font_obj} 0 R >> >> >>",
            4 + 2 * i
        ));
        objects.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
    }
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());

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

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bookmark-print-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A quad over a line of text 92 pt from the top of the page.
fn text_quad() -> [(f32, f32); 4] {
    [(70.0, 84.0), (320.0, 84.0), (70.0, 106.0), (320.0, 106.0)]
}

#[test]
fn all_pages_keep_unsaved_highlights() {
    let dir = scratch("all");
    let src = dir.join("src.pdf");
    write_pdf(&src, &[("Page one", 0), ("Page two", 0), ("Page three", 0)]);
    let before = std::fs::read(&src).unwrap();

    let mut doc = Doc::open(&src).unwrap();
    doc.add_highlight(1, &[text_quad()], [1.0, 0.86, 0.36]).unwrap();
    assert!(doc.is_dirty());

    let dst = dir.join("out.pdf");
    assert_eq!(doc.export_for_print(None, &dst).unwrap(), 3, "all pages exported");
    assert!(doc.is_dirty(), "exporting must not save the open document");
    assert_eq!(std::fs::read(&src).unwrap(), before, "the original file is untouched");

    let out = Doc::open(&dst).unwrap();
    assert_eq!(out.page_count().unwrap(), 3);
    let info = out.page_info().unwrap();
    assert_eq!(info.annots.len(), 1, "the unsaved highlight is in the print copy");
    assert_eq!(info.annots[0].page, 1);
    assert_eq!(info.annots[0].kind, AnnotKind::Highlight);
    assert!(out.search_page(2, "Page three").unwrap().len() == 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn page_subset_keeps_order_and_annotations() {
    let dir = scratch("subset");
    let src = dir.join("src.pdf");
    write_pdf(&src, &[("Page one", 0), ("Page two", 0), ("Page three", 0)]);

    let mut doc = Doc::open(&src).unwrap();
    doc.add_highlight(0, &[text_quad()], [1.0, 0.86, 0.36]).unwrap();
    doc.add_highlight(2, &[text_quad()], [0.4, 0.8, 1.0]).unwrap();

    // Out of order, to prove the selection is honoured as given.
    let dst = dir.join("subset.pdf");
    assert_eq!(doc.export_for_print(Some(&[2, 0]), &dst).unwrap(), 2);
    let out = Doc::open(&dst).unwrap();
    assert_eq!(out.page_count().unwrap(), 2);
    assert_eq!(out.search_page(0, "Page three").unwrap().len(), 1, "first exported page is the third source page");
    assert!(out.search_page(0, "Page one").unwrap().is_empty());
    assert_eq!(out.search_page(1, "Page one").unwrap().len(), 1, "second exported page is the first source page");
    let info = out.page_info().unwrap();
    assert_eq!(info.annots.len(), 2, "highlights on both selected pages survive the graft");
    assert_eq!(info.annots.iter().filter(|a| a.page == 0).count(), 1);
    assert_eq!(info.annots.iter().filter(|a| a.page == 1).count(), 1);

    // A highlight on a page that isn't printed stays out.
    let dst = dir.join("only-last.pdf");
    assert_eq!(doc.export_for_print(Some(&[2]), &dst).unwrap(), 1);
    let out = Doc::open(&dst).unwrap();
    let info = out.page_info().unwrap();
    assert_eq!((info.annots.len(), info.annots[0].page), (1, 0));

    assert!(doc.export_for_print(Some(&[3]), &dir.join("bad.pdf")).is_err(), "out of range");
    assert!(doc.export_for_print(Some(&[]), &dir.join("empty.pdf")).is_err(), "nothing selected");
    assert!(!dir.join("bad.pdf").exists());
    assert!(!dir.join("empty.pdf").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rotation_survives_export() {
    let dir = scratch("rotate");
    let src = dir.join("src.pdf");
    write_pdf(&src, &[("Landscape page", 90), ("Portrait page", 0)]);

    let original = Doc::open(&src).unwrap().page_sizes().unwrap();
    let doc = Doc::open(&src).unwrap();
    assert_eq!((original[0].width, original[0].height), (792.0, 612.0), "the page is stored rotated");

    let all = dir.join("all.pdf");
    doc.export_for_print(None, &all).unwrap();
    assert_eq!(Doc::open(&all).unwrap().page_sizes().unwrap()[0], original[0]);

    let subset = dir.join("subset.pdf");
    doc.export_for_print(Some(&[0]), &subset).unwrap();
    assert_eq!(Doc::open(&subset).unwrap().page_sizes().unwrap()[0], original[0]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn view_rotations_apply_to_print_copy_without_dirtying_doc() {
    let dir = scratch("view-rotate");
    let src = dir.join("src.pdf");
    write_pdf(&src, &[("Page one", 0), ("Page two", 90)]);

    let doc = Doc::open(&src).unwrap();
    let dst_all = dir.join("all.pdf");
    assert_eq!(doc.export_for_print_with_rotations(None, &[(0, 90), (1, 90)], &dst_all).unwrap(), 2);
    assert!(!doc.is_dirty(), "view-rotated print must not dirty the open document");
    assert_eq!(doc.page_rotation(0).unwrap(), 0, "open document rotation untouched");

    let printed = Doc::open(&dst_all).unwrap();
    assert_eq!(printed.page_rotation(0).unwrap(), 90);
    assert_eq!(printed.page_rotation(1).unwrap(), 180);

    // Subset export honours view rotations too (indexed by original page number).
    let dst_sub = dir.join("sub.pdf");
    assert_eq!(doc.export_for_print_with_rotations(Some(&[1]), &[(1, 270)], &dst_sub).unwrap(), 1);
    assert_eq!(Doc::open(&dst_sub).unwrap().page_rotation(0).unwrap(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn encrypted_doc_exports_unencrypted_for_printing() {
    let dir = scratch("encrypted");
    let plain = dir.join("plain.pdf");
    let locked = dir.join("locked.pdf");
    write_pdf(&plain, &[("Secret page one", 0), ("Secret page two", 0)]);

    let pdf = mupdf::pdf::PdfDocument::open(plain.to_str().unwrap()).unwrap();
    let mut opts = mupdf::pdf::PdfWriteOptions::default();
    opts.set_encryption(mupdf::pdf::Encryption::Aes256)
        .set_user_password("secret")
        .set_owner_password("owner");
    pdf.save_with_options(locked.to_str().unwrap(), opts).unwrap();

    let doc = Doc::open_with_password(&locked, Some("secret")).unwrap();
    let dst = dir.join("print.pdf");
    assert_eq!(doc.export_for_print(Some(&[1]), &dst).unwrap(), 1);

    // The print copy opens without a password so spoolers can print it directly.
    let printed = Doc::open(&dst).unwrap();
    assert_eq!(printed.page_count().unwrap(), 1);
    assert_eq!(printed.search_page(0, "Secret page two").unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

