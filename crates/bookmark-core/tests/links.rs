//! Link extraction from a generated three-page PDF: direct /GoTo, named
//! destination and external /URI links.

use std::path::{Path, PathBuf};

use bookmark_core::{Doc, LinkTarget};

/// Three Letter pages. Page 1 has three links: a /GoTo to page 2 (0-based 1)
/// with an XYZ top of 500 in PDF space (292 pt from the page top), a /GoTo to
/// the named destination "chapter2" on page 3 with a FitH top of 400 (392 pt
/// from the top), and a URI link to https://example.com. A fourth, empty-wide
/// link must be skipped.
fn links_pdf(path: &Path) {
    let content = "BT /F1 12 Tf 72 700 Td (Links) Tj ET";
    let objects = [
        /* 1 */ "<< /Type /Catalog /Pages 2 0 R /Dests 9 0 R >>".to_owned(),
        /* 2 */ "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_owned(),
        /* 3 */ "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 10 0 R /Resources << /Font << /F1 11 0 R >> >> /Annots [6 0 R 7 0 R 8 0 R 12 0 R] >>".to_owned(),
        /* 4 */ "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 10 0 R /Resources << /Font << /F1 11 0 R >> >> >>".to_owned(),
        /* 5 */ "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 10 0 R /Resources << /Font << /F1 11 0 R >> >> >>".to_owned(),
        /* 6 */ "<< /Type /Annot /Subtype /Link /Rect [72 600 272 620] /Border [0 0 0] /A << /S /GoTo /D [4 0 R /XYZ 0 500 0] >> >>".to_owned(),
        /* 7 */ "<< /Type /Annot /Subtype /Link /Rect [72 500 272 520] /Border [0 0 0] /A << /S /GoTo /D (chapter2) >> >>".to_owned(),
        /* 8 */ "<< /Type /Annot /Subtype /Link /Rect [72 400 272 420] /Border [0 0 0] /A << /S /URI /URI (https://example.com) >> >>".to_owned(),
        /* 9 */ "<< /chapter2 [5 0 R /FitH 400] >>".to_owned(),
        /* 10 */ format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        /* 11 */ "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        /* 12 */ "<< /Type /Annot /Subtype /Link /Rect [100 100 100 130] /Border [0 0 0] /A << /S /GoTo /D [4 0 R /Fit] >> >>".to_owned(),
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
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("bookmark-links-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1.0
}

#[test]
fn extracts_internal_named_and_external_links() {
    let path = temp("links.pdf");
    links_pdf(&path);
    let doc = Doc::open(&path).unwrap();
    let links = doc.links(0).unwrap();
    assert_eq!(links.len(), 3, "the empty-wide link is skipped: {links:#?}");
    assert!(links.iter().all(|l| l.page == 0));

    // Direct /GoTo to page 2 with an XYZ top: 792 - 500 = 292 pt from the top,
    // and PDF rect [72 600 272 620] becomes [72 172 272 192] top-down.
    let goto = links.iter().find(|l| matches!(l.target, LinkTarget::Internal { page: 1, .. })).expect("direct GoTo link");
    let LinkTarget::Internal { page, top } = goto.target else { unreachable!() };
    assert_eq!(page, 1);
    assert!(top.is_some_and(|t| near(t, 292.0)), "XYZ top: {top:?}");
    let r = goto.rect;
    assert!(near(r[0], 72.0) && near(r[1], 172.0) && near(r[2], 272.0) && near(r[3], 192.0), "rect: {r:?}");

    // Named destination "chapter2" resolved to page 3 with a FitH top.
    let named = links.iter().find(|l| matches!(l.target, LinkTarget::Internal { page: 2, .. })).expect("named destination link");
    let LinkTarget::Internal { page, top } = named.target else { unreachable!() };
    assert_eq!(page, 2);
    assert!(top.is_some_and(|t| near(t, 392.0)), "FitH top: {top:?}");

    // External URI.
    let uri = links.iter().find(|l| matches!(l.target, LinkTarget::External(_))).expect("URI link");
    assert_eq!(uri.target, LinkTarget::External("https://example.com".into()));

    // Pages without links are empty.
    assert!(doc.links(1).unwrap().is_empty());
    assert!(doc.links(2).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn page_info_carries_links() {
    let path = temp("info.pdf");
    links_pdf(&path);
    let doc = Doc::open(&path).unwrap();
    let info = doc.page_info().unwrap();
    assert_eq!(info.sizes.len(), 3);
    assert!(info.annots.is_empty(), "links are not user annotations");
    assert_eq!(info.links.len(), doc.links(0).unwrap().len());
    assert!(info.links.iter().all(|l| l.page == 0));
    assert_eq!(info.links, doc.links(0).unwrap());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
