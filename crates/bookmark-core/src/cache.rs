//! Control over MuPDF's resource cache ("store").
//!
//! MuPDF caches decoded images, fonts and parsed objects in a store that
//! defaults to 256 MB. That is the single biggest memory consumer for large
//! documents, so Bookmark gives each worker thread its own, much smaller store.

use mupdf_sys::{fz_context, fz_drop_store_context, fz_new_store_context};

/// Default cache for interactive viewing. Measured to keep large manuals
/// fast while keeping resident memory low (4351-page, 183 MB manual:
/// 480 MB peak at the 256 MB default → ~130 MB at 16–32 MB, same speed).
pub const DEFAULT_CACHE_BYTES: usize = 32 << 20;

/// The `mupdf` crate keeps a thread-local `fz_context` but does not expose
/// the raw pointer. `Context` is a single-field wrapper around it.
// TODO: upstream a `Context::set_store_limit` to mupdf-rs and drop this.
fn raw_context() -> *mut fz_context {
    const _: () = assert!(size_of::<mupdf::context::Context>() == size_of::<*mut fz_context>());
    let ctx = mupdf::context::Context::get();
    // SAFETY: `Context` is `struct { inner: *mut fz_context }` with no Drop impl;
    // the size check above guards against layout changes.
    unsafe { std::mem::transmute::<mupdf::context::Context, *mut fz_context>(ctx) }
}

/// Give the calling thread a private MuPDF store capped at `bytes`.
///
/// Call this once per thread **before** opening any document on it. Documents
/// opened afterwards on this thread cache at most `bytes` of decoded resources.
pub fn set_thread_cache_limit(bytes: usize) {
    let ctx = raw_context();
    // SAFETY: the context is valid for this thread. Dropping our reference to the
    // shared store only decrements its refcount (other threads keep it alive);
    // then we attach a fresh store owned by this context alone, which
    // fz_drop_context frees when the thread exits.
    unsafe {
        fz_drop_store_context(ctx);
        fz_new_store_context(ctx, bytes);
    }
}
