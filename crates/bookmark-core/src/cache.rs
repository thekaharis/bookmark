//! Control over MuPDF's resource cache ("store").
//!
//! MuPDF caches decoded images, fonts and parsed objects in a store that
//! defaults to 256 MB. That is the single biggest memory consumer for large
//! documents, so Bookmark caps it: the viewer shares one small store between
//! its render worker and raster threads, and the CLI gives its thread a private one.

use mupdf_sys::{fz_drop_store_context, fz_new_store_context};

use crate::ffi;

/// Default cache for interactive viewing. Measured to keep large manuals
/// fast while keeping resident memory low (4351-page, 183 MB manual:
/// 480 MB peak at the 256 MB default → ~130 MB at 16–32 MB, same speed).
pub const DEFAULT_CACHE_BYTES: usize = 32 << 20;

/// Give the calling thread a private MuPDF store capped at `bytes`.
///
/// Call this once per thread **before** opening any document on it. Documents
/// opened afterwards on this thread cache at most `bytes` of decoded resources.
pub fn set_thread_cache_limit(bytes: usize) {
    let ctx = ffi::context();
    // SAFETY: the context is valid for this thread. Dropping our reference to the
    // shared store only decrements its refcount (other threads keep it alive);
    // then we attach a fresh store owned by this context alone, which
    // fz_drop_context frees when the thread exits.
    unsafe {
        fz_drop_store_context(ctx);
        fz_new_store_context(ctx, bytes);
    }
}

/// Cap the MuPDF store shared by every thread that starts using MuPDF from now on.
///
/// Call it once at startup, before other threads touch MuPDF: it replaces the
/// master context's store, which later per-thread contexts share. Threads that
/// render the same documents in parallel must share one store, so a resource
/// cached by one is never dropped through another's. Returns `false` (leaving
/// MuPDF's default store) if the context layout isn't recognized.
pub fn set_shared_cache_limit(bytes: usize) -> bool {
    let Some(master) = ffi::master_context() else { return false };
    // SAFETY: `master` is the live master context (validated by `master_context`).
    // Contexts already cloned keep their reference to the old store; new clones
    // pick up the new one.
    unsafe {
        fz_drop_store_context(master);
        fz_new_store_context(master, bytes);
    }
    true
}
