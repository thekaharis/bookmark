//! Returning freed heap pages to the operating system.
//!
//! A full-page RGBA buffer is several megabytes, and the render worker and UI
//! thread churn through them while navigating or switching pages. System
//! allocators keep such freed large blocks mapped for reuse: on macOS they sit
//! in the malloc zones as "Malloc Large (empty)" (hundreds of MB with
//! image-heavy PDFs) and still count as dirty physical footprint even though
//! nothing uses them. Bookmark's large blocks are served by the
//! `bookmark_core::bigalloc` pool instead, and the worker calls
//! `bigalloc::trim()` once rendering goes idle to `munmap` those cached blocks.
//! `release_free_memory()` below is still called after that for anything the
//! system allocator holds: glibc's `malloc_trim(0)` on Linux helps, while on
//! macOS `malloc_zone_pressure_relief()` is currently a no-op for large
//! blocks, so it is harmless there.

/// Ask the system allocator to release free pages back to the OS.
///
/// On macOS this calls `malloc_zone_pressure_relief(nullptr, 0)`, which scans
/// and purges every malloc zone (a no-op for large-block caches on current
/// macOS; the bigalloc pool's `trim()` is what releases those). On glibc Linux
/// it calls `malloc_trim(0)`. Elsewhere it is a no-op.
pub fn release_free_memory() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: a null zone covers every malloc zone in the process and
        // calling the libc function with valid arguments has no preconditions.
        // Goal 0 requests reclaiming as much free memory as possible.
        unsafe {
            let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: calling libc `malloc_trim` with pad 0 has no preconditions;
        // 0 asks to trim as much as possible.
        unsafe {
            let _ = malloc_trim(0);
        }
    }

    #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    {
        // Other allocators return free memory on their own or expose no API.
    }
}
