//! Selecting, copying and searching text in a small generated PDF.

use std::path::{Path, PathBuf};

use bookmark_core::{Doc, Snap};

/// Two Letter pages, each with two lines of Helvetica text:
/// page 1 at 100 and 130 pt from the top, page 2 the same.
fn two_pages(path: &Path) {
    let page = |a: &str, b: &str| format!("BT /F1 18 Tf 72 692 Td ({a}) Tj 0 -30 Td ({b}) Tj ET");
    let contents = [page("The quick brown fox", "jumps over the lazy dog"), page("A second page of text", "ends with the fox again")];
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
    ];
    for c in 0..2 {
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R /Resources << /Font << /F1 7 0 R >> >> >>", 5 + c));
    }
    for c in &contents {
        objects.push(format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()));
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

fn sample() -> (PathBuf, Doc) {
    let dir = std::env::temp_dir().join(format!("bookmark-text-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("two.pdf");
    two_pages(&path);
    let doc = Doc::open(&path).unwrap();
    (path, doc)
}

// Text baselines are 100 and 130 pt from the top; aim at the middle of the letters.
const LINE1: f32 = 94.0;
const LINE2: f32 = 124.0;

#[test]
fn select_on_one_page_and_across_pages() {
    let (_, doc) = sample();
    let sel = doc.select_text((0, (70.0, LINE1)), (0, (600.0, LINE1)), Snap::Chars).unwrap();
    assert_eq!(sel.text, "The quick brown fox");
    assert_eq!(sel.pages.len(), 1);

    // Dragged backwards, from page 2 up to the middle of page 1.
    let sel = doc.select_text((1, (600.0, LINE1)), (0, (70.0, LINE2)), Snap::Chars).unwrap();
    assert_eq!(sel.text, "jumps over the lazy dog\nA second page of text");
    assert_eq!(sel.pages.iter().map(|(p, _)| *p).collect::<Vec<_>>(), vec![0, 1]);
}

#[test]
fn double_and_triple_click() {
    let (_, doc) = sample();
    // A point inside "quick" ("The " is about 34 pt wide at 18 pt).
    let at = (0, (125.0, LINE1));
    let word = doc.select_text(at, at, Snap::Words).unwrap();
    assert_eq!(word.text, "quick");
    let line = doc.select_text(at, at, Snap::Lines).unwrap();
    assert_eq!(line.text, "The quick brown fox");
}

#[test]
fn search_finds_every_match() {
    let (_, doc) = sample();
    assert_eq!(doc.search_page(0, "fox").unwrap().len(), 1);
    assert_eq!(doc.search_page(1, "FOX").unwrap().len(), 1, "case-insensitive");
    assert_eq!(doc.search_page(0, "the").unwrap().len(), 2);
    assert!(doc.search_page(0, "zebra").unwrap().is_empty());
    assert!(doc.search_page(0, "  ").unwrap().is_empty());
    let hit = &doc.search_page(0, "lazy").unwrap()[0];
    let y = hit[0][0].1;
    assert!((108.0..130.0).contains(&y), "the match is on the second line: {y}");
}
