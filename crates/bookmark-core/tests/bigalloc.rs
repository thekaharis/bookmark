//! Integration tests for the large-block pool: MuPDF callbacks, the global
//! allocator, and concurrent stress.

use std::alloc::{GlobalAlloc, Layout};
use std::path::{Path, PathBuf};

use bookmark_core::bigalloc::PoolAllocator;
use bookmark_core::{Doc, merge, split};

#[global_allocator]
static ALLOC: PoolAllocator = PoolAllocator;

const MIB: usize = 1024 * 1024;

/// A one-page Letter PDF with a line of Helvetica text at (72, 700) in PDF
/// space, i.e. 92 pt from the top. Offsets in the xref are computed, so the
/// file is valid, can be saved incrementally and merged/split.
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

fn temp_dir(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("bookmark-bigalloc-{}-{name}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn has_ink(rendered: &bookmark_core::RenderedPage) -> bool {
    rendered.rgba.iter().any(|px| {
        let [r, g, b, _] = px.to_ne_bytes();
        r != 255 || g != 255 || b != 255
    })
}

fn edit_save_reopen(path: &Path) {
    let mut doc = Doc::open(path).unwrap();
    let (quads, text) = doc.select(0, (70.0, 85.0), (420.0, 85.0)).unwrap();
    assert!(text.contains("Highlight me"), "selected text: {text:?}");
    assert!(!quads.is_empty(), "selection produced quads");
    doc.add_highlight(0, &quads, [1.0, 0.85, 0.3]).unwrap();
    doc.add_ink(0, &[vec![(100.0, 300.0), (150.0, 320.0), (200.0, 300.0)]], [0.2, 0.2, 0.25], 2.0).unwrap();
    assert!(doc.is_dirty());
    doc.save().unwrap();
    assert!(!doc.is_dirty());
    drop(doc);

    let reopened = Doc::open(path).unwrap();
    let annots = reopened.page_info().unwrap().annots;
    assert_eq!(annots.len(), 2, "highlight and ink were saved");
    let rendered = reopened.render(0, 3.0).unwrap();
    assert_eq!((rendered.width, rendered.height), (1836, 2376));
    assert!(has_ink(&rendered), "edited page renders with ink");
}

/// MuPDF integration must run as one test function so `install_for_mupdf()`
/// is the first MuPDF use in this process (before any context is cloned).
#[test]
fn mupdf_integration_under_pool_allocator() {
    let installed = bookmark_core::bigalloc::install_for_mupdf();
    if !cfg!(unix) {
        assert!(!installed, "non-unix is a pass-through");
        return;
    }
    assert!(installed, "layout guard accepted the default allocator layout");
    // Idempotent: a second call reports the same state.
    assert!(bookmark_core::bigalloc::install_for_mupdf());

    let dir = temp_dir("mupdf");
    let a_path = dir.join("a.pdf");
    let b_path = dir.join("b.pdf");
    sample_pdf(&a_path);
    sample_pdf(&b_path);

    // Render large (scale 3 -> ~17 MB pixmap and RGBA buffer), edit, save.
    let doc = Doc::open(&a_path).unwrap();
    let rendered = doc.render(0, 3.0).unwrap();
    assert_eq!((rendered.width, rendered.height), (1836, 2376));
    assert!(has_ink(&rendered), "rendered page has ink");
    drop(rendered);
    drop(doc);
    edit_save_reopen(&a_path);

    // Merge and split on the main thread.
    let merged = dir.join("merged.pdf");
    assert_eq!(merge(&[&a_path, &b_path], &merged).unwrap(), 2);
    let merged_doc = Doc::open(&merged).unwrap();
    assert_eq!(merged_doc.page_count().unwrap(), 2);
    for page in 0..2 {
        let r = merged_doc.render(page, 2.0).unwrap();
        assert_eq!((r.width, r.height), (1224, 1584));
        assert!(has_ink(&r));
    }
    drop(merged_doc);
    let out_dir = dir.join("split");
    std::fs::create_dir_all(&out_dir).unwrap();
    let written = split(&merged, &vec![vec![0], vec![1]], &out_dir).unwrap();
    assert_eq!(written.len(), 2);
    for path in &written {
        let d = Doc::open(path).unwrap();
        assert_eq!(d.page_count().unwrap(), 1);
        let r = d.render(0, 2.0).unwrap();
        assert_eq!((r.width, r.height), (1224, 1584));
        assert!(has_ink(&r));
    }

    // Two threads at once, each exercising render, edit/save, merge and split.
    let handles: Vec<_> = (0..2usize)
        .map(|t| {
            let dir = dir.clone();
            let a_path = a_path.clone();
            let b_path = b_path.clone();
            let merged = merged.clone();
            std::thread::spawn(move || {
                for iter in 0..3usize {
                    let tag = format!("t{t}-{iter}");

                    let doc = Doc::open(&a_path).unwrap();
                    let r = doc.render(0, 3.0).unwrap();
                    assert_eq!((r.width, r.height), (1836, 2376));
                    assert!(has_ink(&r));
                    drop(r);
                    drop(doc);

                    let copy = dir.join(format!("edit-{tag}.pdf"));
                    std::fs::copy(&b_path, &copy).unwrap();
                    edit_save_reopen(&copy);

                    let m = Doc::open(&merged).unwrap();
                    assert_eq!(m.page_count().unwrap(), 2);
                    let r1 = m.render(1, 2.0).unwrap();
                    assert_eq!((r1.width, r1.height), (1224, 1584));
                    assert!(has_ink(&r1));
                    drop(r1);
                    drop(m);

                    let local_merge = dir.join(format!("merge-{tag}.pdf"));
                    assert_eq!(merge(&[&a_path, &b_path], &local_merge).unwrap(), 2);
                    let local_out = dir.join(format!("out-{tag}"));
                    std::fs::create_dir_all(&local_out).unwrap();
                    let files = split(&local_merge, &vec![vec![0], vec![1]], &local_out).unwrap();
                    assert_eq!(files.len(), 2);
                    let split_doc = Doc::open(&files[1]).unwrap();
                    assert_eq!(split_doc.page_count().unwrap(), 1);
                    let rs = split_doc.render(0, 2.0).unwrap();
                    assert_eq!((rs.width, rs.height), (1224, 1584));
                    assert!(has_ink(&rs));
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("worker thread finished without panic");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

fn stress_pattern(i: usize, seed: u8) -> u8 {
    let x = (i as u32) ^ ((i as u32) >> 8) ^ ((i as u32) >> 16);
    (x as u8).wrapping_mul(31) ^ seed
}

fn stress_fill(ptr: *mut u8, len: usize, seed: u8) {
    // SAFETY: caller guarantees `ptr` is valid for `len` writable bytes.
    unsafe {
        for i in 0..len {
            *ptr.add(i) = stress_pattern(i, seed);
        }
    }
}

fn stress_fill_range(ptr: *mut u8, start: usize, len: usize, seed: u8) {
    // SAFETY: caller guarantees `ptr` is valid for `len` writable bytes at `start`.
    unsafe {
        for i in start..len {
            *ptr.add(i) = stress_pattern(i, seed);
        }
    }
}

fn stress_verify(ptr: *const u8, len: usize, seed: u8) {
    // SAFETY: caller guarantees `ptr` is valid for `len` readable bytes.
    unsafe {
        for i in 0..len {
            assert_eq!(*ptr.add(i), stress_pattern(i, seed), "content mismatch at byte {i} of {len}");
        }
    }
}

struct StressBlock {
    ptr: *mut u8,
    layout: Layout,
    len: usize,
    seed: u8,
}

/// Four threads doing random large/small alloc/realloc/free directly through
/// `PoolAllocator`, verifying alignment and contents throughout.
#[test]
fn stress_four_threads_random_alloc_realloc_free() {
    let handles: Vec<_> = (0..4u8)
        .map(|tid| {
            std::thread::spawn(move || {
                let alloc = PoolAllocator;
                let mut rng = 0x9e37_79b9_7f4a_7c15u64 ^ ((tid as u64 + 1).wrapping_mul(0xbf58_476d_1ce4_e5b9));
                let mut next = move || {
                    rng ^= rng << 13;
                    rng ^= rng >> 7;
                    rng ^= rng << 17;
                    rng
                };
                let aligns = [1usize, 8, 16, 64, 4096, 16384];
                let mut live: Vec<StressBlock> = Vec::new();

                let random_size = |next: &mut dyn FnMut() -> u64, large_pct: u64| -> usize {
                    if next() % 100 < large_pct {
                        let mib = (next() as usize % 3) + 1;
                        mib * MIB + (next() as usize % 4096)
                    } else {
                        ((next() as usize) % (256 * 1024)) + 1
                    }
                };

                for _step in 0..1200u32 {
                    let action = next() % 100;
                    if (live.is_empty() || action < 40) && live.len() < 12 {
                        let align = aligns[(next() as usize) % aligns.len()];
                        let size = random_size(&mut next, 45);
                        let layout = Layout::from_size_align(size, align).unwrap();
                        // SAFETY: layout has non-zero size; alloc returns null or valid block.
                        let ptr = unsafe { alloc.alloc(layout) };
                        assert!(!ptr.is_null(), "allocation failed for size {size} align {align}");
                        assert_eq!(ptr as usize % align, 0, "alignment for size {size} align {align}");
                        let seed = (next() as u8) | 1;
                        stress_fill(ptr, size, seed);
                        live.push(StressBlock { ptr, layout, len: size, seed });
                    } else if action < 70 {
                        let idx = (next() as usize) % live.len();
                        let new_size = random_size(&mut next, 45);
                        let align = live[idx].layout.align();
                        let old_len = live[idx].len;
                        let old_ptr = live[idx].ptr;
                        let old_layout = live[idx].layout;
                        let seed = live[idx].seed;
                        // SAFETY: old_ptr came from alloc with old_layout; new_size > 0.
                        let new_ptr = unsafe { alloc.realloc(old_ptr, old_layout, new_size) };
                        assert!(!new_ptr.is_null(), "realloc failed for new size {new_size}");
                        assert_eq!(new_ptr as usize % align, 0, "alignment after realloc");
                        let preserved = old_len.min(new_size);
                        stress_verify(new_ptr, preserved, seed);
                        stress_fill_range(new_ptr, preserved, new_size, seed);
                        let new_layout = Layout::from_size_align(new_size, align).unwrap();
                        live[idx] = StressBlock { ptr: new_ptr, layout: new_layout, len: new_size, seed };
                    } else {
                        let idx = (next() as usize) % live.len();
                        let rec = live.swap_remove(idx);
                        stress_verify(rec.ptr, rec.len, rec.seed);
                        // SAFETY: rec.ptr came from alloc with rec.layout.
                        unsafe { alloc.dealloc(rec.ptr, rec.layout) };
                    }
                }
                for rec in live {
                    stress_verify(rec.ptr, rec.len, rec.seed);
                    // SAFETY: rec.ptr came from alloc with rec.layout.
                    unsafe { alloc.dealloc(rec.ptr, rec.layout) };
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("stress thread finished without panic");
    }
}
