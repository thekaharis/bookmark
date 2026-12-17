//! Page rotation: pixel-accurate view rotation, permanent PDF rotation,
//! undo/redo, text-cache invalidation and saving.

use std::path::{Path, PathBuf};

use bookmark_core::{normalize_rotation, ops, Doc, RenderedPage};

/// A one-page Letter PDF with a black square in the top-left corner (page
/// space 0..40 × 0..40) and a line of Helvetica text lower down.
fn sample_pdf(path: &Path) {
    let content = "0 0 0 rg 0 752 40 40 re f\nBT /F1 24 Tf 72 700 Td (Rotate me) Tj ET";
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
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("bookmark-rotate-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn pixel(r: &RenderedPage, x: u32, y: u32) -> [u8; 4] {
    r.rgba[(y * r.width + x) as usize].to_ne_bytes()
}

fn is_dark(r: &RenderedPage, x: u32, y: u32) -> bool {
    let [red, green, blue, _] = pixel(r, x, y);
    red < 64 && green < 64 && blue < 64
}

fn is_paper(r: &RenderedPage, x: u32, y: u32) -> bool {
    let [red, green, blue, _] = pixel(r, x, y);
    red > 240 && green > 240 && blue > 240
}

#[test]
fn render_rotated_turns_clockwise_and_swaps_dimensions() {
    let path = temp("pixels.pdf");
    sample_pdf(&path);
    let doc = Doc::open(&path).unwrap();

    // Where the black mark sits: the top-left corner of the page.
    let upright = doc.render_rotated(0, 1.0, 0).unwrap();
    assert_eq!((upright.width, upright.height), (612, 792));
    assert!(is_dark(&upright, 20, 20), "upright: the mark is top-left");

    let cw = doc.render_rotated(0, 1.0, 90).unwrap();
    assert_eq!((cw.width, cw.height), (792, 612), "a quarter turn swaps width and height");
    assert!(is_dark(&cw, cw.width - 20, 20), "90° clockwise moves the top-left mark to the top-right");
    assert!(is_paper(&cw, 20, 20), "the old top-left is now paper");

    let twice = doc.render_rotated(0, 1.0, 180).unwrap();
    assert_eq!((twice.width, twice.height), (612, 792));
    assert!(is_dark(&twice, twice.width - 20, twice.height - 20), "180° puts the mark bottom-right");
    assert!(is_paper(&twice, 20, 20));

    let ccw = doc.render_rotated(0, 1.0, 270).unwrap();
    assert_eq!((ccw.width, ccw.height), (792, 612));
    assert!(is_dark(&ccw, 20, ccw.height - 20), "270° puts the mark bottom-left");
    assert!(is_paper(&ccw, 20, 20));

    // Negative angles normalise just like positive ones.
    let left = doc.render_rotated(0, 1.0, -90).unwrap();
    assert!(is_dark(&left, 20, left.height - 20), "-90° is the same as 270°");

    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn rotate_pages_is_undoable_and_persists() {
    let path = temp("persist.pdf");
    sample_pdf(&path);
    let mut doc = Doc::open(&path).unwrap();

    assert_eq!(doc.page_rotation(0).unwrap(), 0);
    let (w, h) = (doc.page_size(0).unwrap().width, doc.page_size(0).unwrap().height);
    assert_eq!((w, h), (612.0, 792.0));

    // A no-op is not an edit.
    assert_eq!(doc.rotate_pages(&[(0, 0)]).unwrap(), Vec::<usize>::new());
    assert!(!doc.is_dirty(), "rotating by a full turn doesn't dirty the document");
    assert!(doc.rotate_pages(&[(0, 45)]).is_err(), "non-quarter turns are rejected");
    assert!(doc.rotate_pages(&[(1, 90)]).is_err(), "missing pages are rejected");

    // Select text first, so the structured-text cache is warm.
    let (_, before) = doc.select(0, (70.0, 85.0), (400.0, 85.0)).unwrap();
    assert!(before.contains("Rotate me"), "upright selection: {before:?}");

    assert_eq!(doc.rotate_pages(&[(0, 90)]).unwrap(), vec![0]);
    assert!(doc.is_dirty());
    assert_eq!(doc.page_rotation(0).unwrap(), 90);
    let size = doc.page_size(0).unwrap();
    assert_eq!((size.width, size.height), (792.0, 612.0), "page space turns clockwise too");

    // The text now runs vertically near the right edge. Asking in the rotated
    // coordinates only works if the cached upright text page was evicted.
    let (quads, rotated) = doc.select(0, (700.0, 200.0), (740.0, 260.0)).unwrap();
    assert!(!quads.is_empty(), "selection on the rotated page");
    assert!(rotated.contains("Rotate"), "rotated selection: {rotated:?}");

    // Undo restores the unrotated page and clears the text cache again.
    assert!(doc.undo());
    assert_eq!(doc.page_rotation(0).unwrap(), 0);
    assert_eq!((doc.page_size(0).unwrap().width, doc.page_size(0).unwrap().height), (612.0, 792.0));
    assert!(doc.select(0, (700.0, 200.0), (740.0, 260.0)).unwrap().0.is_empty(), "no stale rotated coordinates");
    let (_, upright) = doc.select(0, (70.0, 85.0), (400.0, 85.0)).unwrap();
    assert!(upright.contains("Rotate me"));

    // Redo puts it back, and saving writes the /Rotate entry into the file.
    assert!(doc.redo());
    assert_eq!(doc.page_rotation(0).unwrap(), 90);
    doc.save().unwrap();
    assert!(!doc.is_dirty());
    drop(doc);

    let reopened = Doc::open(&path).unwrap();
    assert_eq!(reopened.page_rotation(0).unwrap(), 90);
    let size = reopened.page_size(0).unwrap();
    assert_eq!((size.width, size.height), (792.0, 612.0));
    assert_eq!(normalize_rotation(90), 90);

    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn ops_rotate_in_place_and_to_a_copy() {
    let src = temp("ops-src.pdf");
    let copy = src.with_file_name("ops-copy.pdf");
    sample_pdf(&src);

    assert_eq!(ops::rotate(&src, Some(&[0]), 90, None).unwrap(), 1);
    assert_eq!(Doc::open(&src).unwrap().page_rotation(0).unwrap(), 90);

    // `None` means every page; a copy leaves the source untouched.
    let other = temp("ops-other.pdf");
    sample_pdf(&other);
    assert_eq!(ops::rotate(&other, None, 270, Some(&copy)).unwrap(), 1);
    assert_eq!(Doc::open(&copy).unwrap().page_rotation(0).unwrap(), 270);
    assert_eq!(Doc::open(&other).unwrap().page_rotation(0).unwrap(), 0);

    assert!(ops::rotate(&other, Some(&[3]), 90, None).is_err(), "out of range");
    assert!(ops::rotate(&other, None, 30, None).is_err(), "not a quarter turn");

    // A full turn is a no-op: the source is left byte-for-byte alone, but an
    // explicit copy target is still written.
    let before = std::fs::read(&other).unwrap();
    assert_eq!(ops::rotate(&other, None, 0, None).unwrap(), 0);
    assert_eq!(std::fs::read(&other).unwrap(), before);
    let zero_copy = other.with_file_name("ops-zero.pdf");
    assert_eq!(ops::rotate(&other, None, 360, Some(&zero_copy)).unwrap(), 0);
    assert!(zero_copy.exists());

    let _ = std::fs::remove_dir_all(other.parent().unwrap());
    let _ = std::fs::remove_dir_all(src.parent().unwrap());
}


#[test]
fn render_plans_match_direct_rendering_on_other_threads() {
    let path = temp("plan.pdf");
    sample_pdf(&path);
    let mut doc = Doc::open(&path).unwrap();
    // Highlight so annotations are part of the comparison too.
    doc.add_highlight(0, &[[(70.0, 70.0), (300.0, 70.0), (70.0, 100.0), (300.0, 100.0)]], [1.0, 0.86, 0.36])
        .unwrap();
    for rotation in [0, 90, 180, 270] {
        let direct = doc.render_rotated(0, 1.5, rotation).unwrap();
        let plan = doc.render_plan(0, 1.5, rotation).unwrap();
        // Render on another thread, as the viewer's render pool does.
        let planned = std::thread::spawn(move || plan.render(&bookmark_core::RenderCancel::new().unwrap()).unwrap())
            .join()
            .unwrap();
        assert_eq!((planned.width, planned.height), (direct.width, direct.height), "rotation {rotation}");
        assert!(planned.rgba == direct.rgba, "rotation {rotation}: pixels differ");
    }
}

#[test]
fn a_cancelled_render_plan_reports_cancellation() {
    let path = temp("cancel.pdf");
    sample_pdf(&path);
    let doc = Doc::open(&path).unwrap();
    let plan = doc.render_plan(0, 1.0, 0).unwrap();
    let cancel = bookmark_core::RenderCancel::new().unwrap();
    assert!(!cancel.is_cancelled());
    cancel.cancel();
    assert!(cancel.is_cancelled());
    assert!(plan.render(&cancel).is_err());
    assert!(doc.render_plan(5, 1.0, 0).is_err(), "out-of-range page");
}
