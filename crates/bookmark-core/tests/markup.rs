//! End-to-end annotation workflow on a small generated PDF.

use std::path::{Path, PathBuf};

use bookmark_core::{AnnotKind, Doc};

/// A one-page Letter PDF with a line of Helvetica text at (72, 700) in PDF
/// space, i.e. 92 pt from the top. Offsets in the xref are computed, so the
/// file is valid and can be saved incrementally.
fn sample_pdf(path: &Path) {
    let content = "BT /F1 24 Tf 72 700 Td (Highlight me please) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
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

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bookmark-markup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn highlight_draw_undo_save_reopen() {
    let path = temp("sample.pdf");
    sample_pdf(&path);
    let mut doc = Doc::open(&path).unwrap();
    let info = doc.page_info().unwrap();
    assert_eq!(info.sizes.len(), 1);
    assert!(info.annots.is_empty());
    assert!(!doc.is_dirty());

    // Drag across the line of text (y = 792 - 700 - a bit, in top-down page space).
    let (quads, text) = doc.select(0, (70.0, 85.0), (400.0, 85.0)).unwrap();
    assert!(!quads.is_empty(), "selection found text");
    assert!(text.contains("Highlight me"), "selected text: {text:?}");

    doc.add_highlight(0, &quads, [1.0, 0.85, 0.3]).unwrap();
    let list = doc.annotations(0).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].kind, AnnotKind::Highlight);
    assert!(list[0].text.contains("Highlight me"), "highlight remembers its text: {:?}", list[0].text);
    assert!(doc.is_dirty());

    doc.add_ink(0, &[vec![(100.0, 300.0), (150.0, 320.0), (200.0, 300.0)]], [0.2, 0.2, 0.25], 2.0).unwrap();
    assert_eq!(doc.annotations(0).unwrap().len(), 2);

    // Undo the drawing, redo it, then delete it for real.
    assert!(doc.undo());
    assert_eq!(doc.annotations(0).unwrap().len(), 1);
    assert!(doc.redo());
    let ink = doc.annotations(0).unwrap().into_iter().find(|a| a.kind == AnnotKind::Ink).unwrap();
    doc.delete_annot(0, ink.id).unwrap();
    assert_eq!(doc.annotations(0).unwrap().len(), 1);

    // Save in place, then reopen: the highlight is in the file.
    doc.save().unwrap();
    assert!(!doc.is_dirty());
    drop(doc);
    let reopened = Doc::open(&path).unwrap();
    let annots = reopened.page_info().unwrap().annots;
    assert_eq!(annots.len(), 1);
    assert_eq!(annots[0].kind, AnnotKind::Highlight);

    // Save a copy leaves the original alone.
    let copy = temp("copy.pdf");
    reopened.save_copy(&copy).unwrap();
    assert_eq!(Doc::open(&copy).unwrap().page_info().unwrap().annots.len(), 1);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn refuses_to_save_inside_app_bundles() {
    let dir = temp("Thing.app");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("manual.pdf");
    sample_pdf(&path);
    let mut doc = Doc::open(&path).unwrap();
    let (quads, _) = doc.select(0, (70.0, 85.0), (400.0, 85.0)).unwrap();
    doc.add_highlight(0, &quads, [1.0, 1.0, 0.0]).unwrap();
    assert!(doc.save().is_err());
}

#[test]
fn damaged_files_are_rewritten_not_appended() {
    let path = temp("damaged.pdf");
    sample_pdf(&path);
    // Break the xref pointer: MuPDF repairs on open, and repaired files can't take an incremental update.
    let bytes = std::fs::read(&path).unwrap();
    let text = String::from_utf8_lossy(&bytes).replace("startxref\n", "startxref\n9");
    std::fs::write(&path, text.as_bytes()).unwrap();

    let mut doc = Doc::open(&path).unwrap();
    let (quads, _) = doc.select(0, (70.0, 85.0), (400.0, 85.0)).unwrap();
    doc.add_highlight(0, &quads, [1.0, 1.0, 0.0]).unwrap();
    doc.save().unwrap();
    assert!(!doc.is_dirty());
    // The reopened handle still works, and the file now holds the highlight.
    assert_eq!(doc.annotations(0).unwrap().len(), 1);
    assert_eq!(Doc::open(&path).unwrap().page_info().unwrap().annots.len(), 1);
}
