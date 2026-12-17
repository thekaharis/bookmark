//! The few places where Bookmark calls MuPDF's C API directly, for things the
//! `mupdf` crate doesn't expose yet (the resource-cache size, the undo journal).
//! Each call is guarded so MuPDF never throws across the Rust boundary.
// TODO: upstream `Context::set_store_limit` and undo/redo to mupdf-rs and drop this.

use mupdf::pdf::PdfDocument;
use mupdf_sys::{fz_context, fz_document, pdf_document, pdf_document_from_fz_document};

/// The thread's `fz_context`. The `mupdf` crate keeps it thread-local but does
/// not expose the pointer; `Context` is a single-field wrapper around it.
pub(crate) fn context() -> *mut fz_context {
    const _: () = assert!(size_of::<mupdf::context::Context>() == size_of::<*mut fz_context>());
    let ctx = mupdf::context::Context::get();
    // SAFETY: `Context` is `struct { inner: *mut fz_context }` with no Drop impl;
    // the size check above guards against layout changes.
    unsafe { std::mem::transmute::<mupdf::context::Context, *mut fz_context>(ctx) }
}

/// The master context every thread's context is cloned from, or `None` if its
/// layout doesn't look as expected. `fz_context` starts with `void *user;
/// fz_context *master;`, and the master's `master` points to itself, which is
/// checked before trusting the pointer.
pub(crate) fn master_context() -> Option<*mut fz_context> {
    const MASTER_OFFSET: usize = size_of::<*mut u8>();
    let read_master = |ctx: *mut fz_context| {
        // SAFETY: `ctx` is a live context; `master` is the second pointer field.
        unsafe { ctx.cast::<u8>().add(MASTER_OFFSET).cast::<*mut fz_context>().read() }
    };
    let master = read_master(context());
    (!master.is_null() && read_master(master) == master).then_some(master)
}

/// The raw `pdf_document` behind a `PdfDocument`.
pub(crate) fn pdf(doc: &PdfDocument) -> *mut pdf_document {
    const _: () = assert!(size_of::<mupdf::Document>() == size_of::<*mut fz_document>());
    let fz: &mupdf::Document = doc; // via Deref
    // SAFETY: `Document` is `struct { inner: *mut fz_document }`; checked above.
    let raw = unsafe { *(fz as *const mupdf::Document as *const *mut fz_document) };
    // Returns the same object viewed as a PDF (null if it isn't one; ours always is).
    unsafe { pdf_document_from_fz_document(context(), raw) }
}
