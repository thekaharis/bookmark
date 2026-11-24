//! Encrypted PDFs: detecting the lock, authenticating, editing, saving (with
//! encryption preserved) and splitting.

use std::path::{Path, PathBuf};

use bookmark_core::{Doc, PasswordRequired, WrongPassword, split_with_password};
use mupdf::pdf::{Encryption, PdfDocument, PdfWriteOptions};

/// A two-page Letter PDF with a line of Helvetica text on each page, at
/// (72, 700) in PDF space (92 pt from the top). Offsets are computed, so the
/// file is valid and can be saved incrementally.
fn sample_pdf(path: &Path) {
    let first = "BT /F1 24 Tf 72 700 Td (Highlight me please) Tj ET";
    let second = "BT /F1 24 Tf 72 700 Td (Second page text) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{first}\nendstream", first.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 7 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{second}\nendstream", second.len()),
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

/// Write `src` as an AES-256 encrypted PDF at `dst` with user password `secret`.
fn encrypt(src: &Path, dst: &Path) {
    let doc = PdfDocument::open(src.to_str().unwrap()).unwrap();
    let mut opts = PdfWriteOptions::default();
    opts.set_encryption(Encryption::Aes256)
        .set_user_password("secret")
        .set_owner_password("owner");
    doc.save_with_options(dst.to_str().unwrap(), opts).unwrap();
}

fn temp(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("bookmark-password-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn encrypted_pdf_needs_its_password() {
    let plain = temp("plain.pdf");
    sample_pdf(&plain);
    let locked = temp("locked.pdf");
    encrypt(&plain, &locked);

    let Err(e) = Doc::open(&locked) else { panic!("opened without a password") };
    assert_eq!(e.downcast_ref::<PasswordRequired>(), Some(&PasswordRequired), "{e:#}");
    assert_eq!(e.to_string(), "password required");

    let Err(e) = Doc::open_with_password(&locked, Some("nope")) else { panic!("opened with a wrong password") };
    assert_eq!(e.downcast_ref::<WrongPassword>(), Some(&WrongPassword), "{e:#}");
    assert_eq!(e.to_string(), "incorrect password");

    let _ = std::fs::remove_dir_all(plain.parent().unwrap());
}

#[test]
fn unlocked_document_renders_edits_and_saves_with_encryption_intact() {
    let plain = temp("plain.pdf");
    sample_pdf(&plain);
    let locked = temp("locked.pdf");
    encrypt(&plain, &locked);

    let mut doc = Doc::open_with_password(&locked, Some("secret")).unwrap();
    assert_eq!(doc.page_count().unwrap(), 2);
    let page = doc.render(0, 1.0).unwrap();
    assert!(page.width > 0 && page.height > 0, "rendered {}x{}", page.width, page.height);
    let (quads, text) = doc.select(0, (70.0, 85.0), (400.0, 85.0)).unwrap();
    assert!(!quads.is_empty(), "selection found text: {text:?}");
    doc.add_highlight(0, &quads, [1.0, 0.85, 0.3]).unwrap();
    assert_eq!(doc.annotations(0).unwrap().len(), 1);

    // An incremental save keeps the appended annotation encrypted.
    doc.save().unwrap();
    assert!(!doc.is_dirty());
    drop(doc);

    let Err(e) = Doc::open(&locked) else { panic!("saved file lost its encryption") };
    assert_eq!(e.downcast_ref::<PasswordRequired>(), Some(&PasswordRequired));
    let reopened = Doc::open_with_password(&locked, Some("secret")).unwrap();
    assert_eq!(reopened.page_info().unwrap().annots.len(), 1, "highlight survived the save");

    // A full rewrite (via save a copy) also keeps encryption.
    let copy = temp("copy.pdf");
    reopened.save_copy(&copy).unwrap();
    let Err(e) = Doc::open(&copy) else { panic!("copy lost its encryption") };
    assert_eq!(e.downcast_ref::<PasswordRequired>(), Some(&PasswordRequired));
    let copy = Doc::open_with_password(&copy, Some("secret")).unwrap();
    assert_eq!(copy.page_info().unwrap().annots.len(), 1);

    let _ = std::fs::remove_dir_all(plain.parent().unwrap());
}

#[test]
fn full_rewrite_of_a_damaged_encrypted_file_reopens_with_the_password() {
    let plain = temp("plain.pdf");
    sample_pdf(&plain);
    let locked = temp("damaged.pdf");
    encrypt(&plain, &locked);
    // Break the xref pointer: MuPDF repairs on open, and repaired files must be rewritten.
    let bytes = std::fs::read(&locked).unwrap();
    let damaged = String::from_utf8_lossy(&bytes).replace("startxref\n", "startxref\n9");
    std::fs::write(&locked, damaged.as_bytes()).unwrap();

    let mut doc = Doc::open_with_password(&locked, Some("secret")).unwrap();
    // Repaired encrypted files can't always decode their (encrypted) content
    // streams, so mark the page with ink instead of selecting its text.
    doc.add_ink(0, &[vec![(100.0, 300.0), (150.0, 320.0), (200.0, 300.0)]], [0.2, 0.2, 0.25], 2.0).unwrap();
    let report = doc.save_report().unwrap();
    assert!(report.rewritten, "a repaired file is rewritten from scratch");
    assert!(!doc.is_dirty());
    // The handle stayed unlocked after the rewrite.
    assert_eq!(doc.annotations(0).unwrap().len(), 1);

    let Err(e) = Doc::open(&locked) else { panic!("rewritten file lost its encryption") };
    assert_eq!(e.downcast_ref::<PasswordRequired>(), Some(&PasswordRequired));
    let reopened = Doc::open_with_password(&locked, Some("secret")).unwrap();
    assert_eq!(reopened.page_info().unwrap().annots.len(), 1);

    let _ = std::fs::remove_dir_all(plain.parent().unwrap());
}

#[test]
fn split_with_password_unlocks_the_input() {
    let plain = temp("plain.pdf");
    sample_pdf(&plain);
    let locked = temp("locked.pdf");
    encrypt(&plain, &locked);
    let out = locked.parent().unwrap().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let groups = vec![vec![0], vec![1]];

    let Err(e) = split_with_password(&locked, &groups, &out, None) else { panic!("split without a password") };
    assert_eq!(e.downcast_ref::<PasswordRequired>(), Some(&PasswordRequired));
    let Err(e) = split_with_password(&locked, &groups, &out, Some("nope")) else { panic!("split with a wrong password") };
    assert_eq!(e.downcast_ref::<WrongPassword>(), Some(&WrongPassword));
    assert!(std::fs::read_dir(&out).unwrap().next().is_none(), "no partial files on error");

    let written = split_with_password(&locked, &groups, &out, Some("secret")).unwrap();
    assert_eq!(written.len(), 2);
    for path in &written {
        assert_eq!(Doc::open(path).unwrap().page_count().unwrap(), 1);
    }
    // `split` is the no-password convenience wrapper.
    let Err(e) = bookmark_core::split(&locked, &groups, &out) else { panic!("split without a password") };
    assert_eq!(e.downcast_ref::<PasswordRequired>(), Some(&PasswordRequired));

    let _ = std::fs::remove_dir_all(plain.parent().unwrap());
}
