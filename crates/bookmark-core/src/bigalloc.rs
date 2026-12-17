//! A process-wide pool for large blocks, returned to the OS when idle.
//!
//! macOS malloc keeps freed large blocks (≥ ~1 MB) cached as dirty memory
//! ("Malloc Large (empty)"), which still counts toward `phys_footprint`. For
//! image-heavy PDFs that is hundreds of MB of freed decoder buffers and
//! pixmaps. `malloc_zone_pressure_relief()` does not release them on current
//! macOS releases, and disabling the large-block cache with malloc env vars
//! makes rendering 45–65% slower because every large allocation faults in
//! fresh zero pages.
//!
//! This module splits the difference: allocations of at least [`THRESHOLD`]
//! go through a fixed-capacity pool backed directly by `mmap`. During a render
//! burst the hot blocks are reused without touching the kernel; when the worker
//! goes idle, [`trim()`] munmaps every cached block so the memory actually
//! leaves the process.
//!
//! The pool is also installed as Rust's global allocator ([`PoolAllocator`])
//! and as MuPDF's `fz_alloc_context` ([`install_for_mupdf`]), so both sides
//! share the same cache and both give their memory back on trim.

use std::alloc::{GlobalAlloc, Layout, System};

/// Requests at least this large are served by the pool.
const THRESHOLD: usize = 1024 * 1024;

/// Maximum total mapped bytes kept in the free list.
const CACHE_CAP: usize = 128 * 1024 * 1024;

/// Allocator that routes large, page-aligned blocks through the shared pool.
///
/// Falls back to [`System`] for small allocations, over-aligned allocations,
/// and whenever the pool is full or `mmap` fails.
pub struct PoolAllocator;

// SAFETY: every pointer handed out by `PoolAllocator` is either a valid pool
// block (mmap-backed, aligned to at least the page size) or comes straight
// from `System` with the caller's layout. The pool itself only manipulates raw
// addresses under a mutex and never allocates through the Rust allocator.
unsafe impl GlobalAlloc for PoolAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        #[cfg(unix)]
        {
            if let Some((ptr, _fresh)) = imp::try_alloc(layout.size(), layout.align()) {
                return ptr;
            }
        }
        // SAFETY: `layout` is valid per the GlobalAlloc contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        #[cfg(unix)]
        {
            if let Some((ptr, fresh)) = imp::try_alloc(layout.size(), layout.align()) {
                if !fresh {
                    // SAFETY: `ptr` is a pool block of at least `layout.size()` writable bytes.
                    // A reused block may contain stale bytes; a fresh mapping is already zero.
                    unsafe { std::ptr::write_bytes(ptr, 0, layout.size()) };
                }
                return ptr;
            }
        }
        // SAFETY: `layout` is valid per the GlobalAlloc contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        #[cfg(unix)]
        {
            if imp::release_live(ptr, layout.size(), layout.align()) {
                return;
            }
        }
        // SAFETY: `ptr` came from `System` with `layout` (either directly or
        // because the pool was full/failed at allocation time).
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        #[cfg(unix)]
        {
            // SAFETY: caller upholds the GlobalAlloc::realloc contract.
            unsafe { imp::global_realloc(ptr, layout, new_size) }
        }
        #[cfg(not(unix))]
        {
            // SAFETY: caller upholds the GlobalAlloc::realloc contract.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }
}

/// Trim the pool's cached blocks, unmapping them and returning the bytes
/// released to the OS. Live blocks are untouched.
///
/// Called by the render worker once it has been idle briefly; safe to call at
/// any time from any thread. On non-unix this is a no-op returning 0.
pub fn trim() -> usize {
    #[cfg(unix)]
    {
        imp::trim()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Current `(live_bytes, cached_bytes)` in the pool, for tests and diagnostics.
pub fn stats() -> (usize, usize) {
    #[cfg(unix)]
    {
        imp::stats()
    }
    #[cfg(not(unix))]
    {
        (0, 0)
    }
}

/// Install the pool as MuPDF's allocator for this process.
///
/// Must be called before any other thread creates a MuPDF context. The current
/// thread's context and its master are checked to be using MuPDF's default
/// allocator before their `fz_alloc_context` is overwritten; later clones copy
/// it. Returns whether the pool is installed (false if the layout guard
/// failed or on non-unix platforms).
pub fn install_for_mupdf() -> bool {
    #[cfg(unix)]
    {
        imp::install_for_mupdf()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(unix)]
mod imp {
    use std::alloc::{GlobalAlloc, Layout};
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, MutexGuard, OnceLock};

    use mupdf_sys::fz_alloc_context;

    use super::{CACHE_CAP, THRESHOLD};

    const LIVE_CAP: usize = 512;
    const FREE_CAP: usize = 64;

    /// Byte offset of `fz_context::alloc` (after `user`, `master`,
    /// `context_count` and `next_document_id`); checked against the C header.
    const FZ_ALLOC_OFFSET: usize = 24;
    /// Byte offset of `fz_context::master`.
    const FZ_MASTER_OFFSET: usize = 8;

    const _: () = assert!(size_of::<fz_alloc_context>() == 32);

    // The exported default allocator from MuPDF's static library. Not in the
    // bindings, so declared here to compare against the contexts' current one.
    // SAFETY: defined by MuPDF (`source/fitz/memory.c`) as `fz_alloc_context fz_alloc_default`.
    unsafe extern "C" {
        static fz_alloc_default: fz_alloc_context;
    }

    #[derive(Clone, Copy)]
    struct Block {
        ptr: *mut u8,
        len: usize,
    }

    impl Block {
        const EMPTY: Block = Block { ptr: ptr::null_mut(), len: 0 };
    }

    /// Fixed-capacity pool state: no heap allocation inside the pool, since
    /// the Rust global allocator re-enters the pool's functions.
    // SAFETY: `Pool` only holds raw addresses of mmap'd blocks (valid process-wide)
    // and plain counters; all access is serialized through the global mutex.
    unsafe impl Send for Pool {}

    struct Pool {
        live: [Block; LIVE_CAP],
        live_len: usize,
        free: [Block; FREE_CAP],
        free_len: usize,
        live_bytes: usize,
        cached_bytes: usize,
    }

    impl Pool {
        const fn new() -> Self {
            Self {
                live: [Block::EMPTY; LIVE_CAP],
                live_len: 0,
                free: [Block::EMPTY; FREE_CAP],
                free_len: 0,
                live_bytes: 0,
                cached_bytes: 0,
            }
        }

        fn find_live(&self, ptr: *mut u8) -> Option<usize> {
            self.live.iter().take(self.live_len).position(|block| block.ptr == ptr)
        }

        fn live_len_of(&self, ptr: *mut u8) -> Option<usize> {
            self.find_live(ptr).map(|i| self.live[i].len)
        }

        fn remove_live(&mut self, ptr: *mut u8) -> Option<Block> {
            let idx = self.find_live(ptr)?;
            let block = self.live[idx];
            self.live_len -= 1;
            if idx != self.live_len {
                self.live[idx] = self.live[self.live_len];
            }
            self.live[self.live_len] = Block::EMPTY;
            self.live_bytes -= block.len;
            Some(block)
        }

        fn push_live(&mut self, block: Block) {
            debug_assert!(self.live_len < LIVE_CAP);
            self.live[self.live_len] = block;
            self.live_len += 1;
        }

        /// Take the smallest free block that fits `req` with at most 25% +
        /// one page of slack (so an oversized block is not pinned for a much
        /// smaller request).
        fn take_free(&mut self, req: usize) -> Option<Block> {
            let max_len = req.saturating_add(req / 4).saturating_add(page_size());
            let mut best: Option<(usize, usize)> = None;
            for (i, block) in self.free.iter().take(self.free_len).enumerate() {
                let len = block.len;
                if len >= req && len <= max_len {
                    match best {
                        Some((_, best_len)) if best_len <= len => {}
                        _ => best = Some((i, len)),
                    }
                }
            }
            let (idx, _) = best?;
            Some(self.remove_free(idx))
        }

        /// Remove free-list entry `idx`, keeping the rest in oldest-first order.
        fn remove_free(&mut self, idx: usize) -> Block {
            let block = self.free[idx];
            self.free.copy_within(idx + 1..self.free_len, idx);
            self.free_len -= 1;
            self.free[self.free_len] = Block::EMPTY;
            self.cached_bytes -= block.len;
            block
        }

        /// Keep a freed block on the free list (newest last), first evicting the
        /// oldest cached blocks until it fits within `FREE_CAP` and `CACHE_CAP`.
        /// Evicting old blocks rather than refusing the new one keeps the cache
        /// tracking the sizes the current render burst actually uses. A block
        /// larger than `CACHE_CAP` on its own is returned for the caller to unmap.
        fn release(&mut self, block: Block) -> Option<Block> {
            if block.len > CACHE_CAP {
                return Some(block);
            }
            while self.free_len == FREE_CAP || self.cached_bytes + block.len > CACHE_CAP {
                let old = self.remove_free(0);
                unmap_raw(old.ptr, old.len);
            }
            self.free[self.free_len] = block;
            self.free_len += 1;
            self.cached_bytes += block.len;
            None
        }
    }

    static POOL: Mutex<Pool> = Mutex::new(Pool::new());
    static PAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

    fn pool() -> MutexGuard<'static, Pool> {
        POOL.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The system page size, queried from `sysconf` once and cached.
    pub(super) fn page_size() -> usize {
        let cached = PAGE_SIZE.load(Ordering::Relaxed);
        if cached != 0 {
            return cached;
        }
        // SAFETY: `sysconf` is a thread-safe libc query with no preconditions.
        let queried = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let size = if queried > 0 { queried as usize } else { 4096 };
        PAGE_SIZE.store(size, Ordering::Relaxed);
        size
    }

    fn round_up(n: usize, page: usize) -> Option<usize> {
        n.div_ceil(page).checked_mul(page)
    }

    fn is_page_aligned(ptr: *mut u8) -> bool {
        (ptr as usize) & (page_size() - 1) == 0
    }

    /// Anonymous private mapping of `len` bytes, or `None` on failure.
    fn map_raw(len: usize) -> Option<*mut u8> {
        // SAFETY: an anonymous private mapping needs no backing file; -1 is
        // the documented dummy fd. We check for MAP_FAILED before using it.
        let p = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED || p.is_null() {
            None
        } else {
            Some(p.cast())
        }
    }

    /// Unmap a block previously returned by `map_raw`.
    fn unmap_raw(ptr: *mut u8, len: usize) {
        // SAFETY: `ptr` and `len` describe a live mmap region from `map_raw`.
        unsafe {
            let _ = libc::munmap(ptr.cast(), len);
        }
    }

    /// Allocate a large block through the pool.
    ///
    /// Returns `Some((ptr, fresh))` where `fresh` is true if the memory is a
    /// new mmap (already zeroed); false when a cached block was reused.
    /// Returns `None` if the request is small, over-aligned, the live table is
    /// full, or the mapping failed — callers then fall back to `System`/libc.
    pub(super) fn try_alloc(size: usize, align: usize) -> Option<(*mut u8, bool)> {
        if size < THRESHOLD || align > page_size() {
            return None;
        }
        let req = round_up(size, page_size())?;

        {
            let mut pool = pool();
            if pool.live_len < LIVE_CAP
                && let Some(block) = pool.take_free(req)
            {
                pool.live_bytes += block.len;
                pool.push_live(block);
                return Some((block.ptr, false));
            }
        }

        let ptr = map_raw(req)?;
        let mut pool = pool();
        if pool.live_len >= LIVE_CAP {
            drop(pool);
            unmap_raw(ptr, req);
            return None;
        }
        let block = Block { ptr, len: req };
        pool.push_live(block);
        pool.live_bytes += req;
        Some((ptr, true))
    }

    /// If `ptr` is a live pool block, remove it from the live table and either
    /// cache it or unmap it. Returns whether it was a pool block.
    pub(super) fn release_if_live(ptr: *mut u8) -> bool {
        let mut pool = pool();
        let Some(block) = pool.remove_live(ptr) else {
            return false;
        };
        let unmap = pool.release(block);
        drop(pool);
        if let Some(block) = unmap {
            unmap_raw(block.ptr, block.len);
        }
        true
    }

    /// Dealloc-side entry point: decide by layout size/alignment like `alloc`,
    /// then look the pointer up in `live` (it may have been a System fallback).
    pub(super) fn release_live(ptr: *mut u8, size: usize, align: usize) -> bool {
        size >= THRESHOLD && align <= page_size() && release_if_live(ptr)
    }

    fn live_len_of(ptr: *mut u8) -> Option<usize> {
        pool().live_len_of(ptr)
    }

    fn copy_bytes(dst: *mut u8, src: *const u8, len: usize) {
        if len == 0 {
            return;
        }
        // SAFETY: caller guarantees `src` and `dst` are valid for `len` bytes
        // and do not overlap.
        unsafe {
            ptr::copy_nonoverlapping(src, dst, len);
        }
    }

    /// GlobalAlloc::realloc implementation.
    pub(super) unsafe fn global_realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let old_size = layout.size();
        let align = layout.align();
        let page = page_size();
        let old_pool = old_size >= THRESHOLD && align <= page;
        let new_pool = new_size >= THRESHOLD && align <= page;

        match (old_pool, new_pool) {
            (false, false) => {
                // SAFETY: caller upholds the GlobalAlloc::realloc contract.
                unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
            }
            (false, true) => {
                // Small System allocation growing into a pool block.
                if let Some((new_ptr, _fresh)) = try_alloc(new_size, align) {
                    let copy_len = old_size.min(new_size);
                    // SAFETY: `ptr` is valid for `old_size`, `new_ptr` for
                    // `new_size`; both allocations are distinct.
                    unsafe {
                        copy_bytes(new_ptr, ptr, copy_len);
                        std::alloc::System.dealloc(ptr, layout);
                    }
                    new_ptr
                } else {
                    // Pool full or mmap failed: let System grow it in place.
                    // SAFETY: caller upholds the GlobalAlloc::realloc contract.
                    unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
                }
            }
            (true, false) => {
                // Pool block shrinking below the threshold, or a large
                // System-fallback pointer shrinking; allocate small in System.
                let Ok(new_layout) = Layout::from_size_align(new_size, align) else {
                    return ptr::null_mut();
                };
                // SAFETY: `new_layout` has non-zero size (new_size >= 1 per
                // GlobalAlloc contract), so alloc is valid.
                let new_ptr = unsafe { std::alloc::System.alloc(new_layout) };
                if new_ptr.is_null() {
                    return ptr::null_mut();
                }
                let copy_len = old_size.min(new_size);
                // Old is valid for at least `old_size` bytes (pool block
                // mapped size >= requested old_size, or System block);
                // `new_ptr` is valid for `new_size`; distinct allocations.
                copy_bytes(new_ptr, ptr, copy_len);
                if !release_if_live(ptr) {
                    // SAFETY: not a pool block, so it was a System fallback
                    // allocated with `layout`.
                    unsafe { std::alloc::System.dealloc(ptr, layout) };
                }
                new_ptr
            }
            (true, true) => {
                if let Some(block_len) = live_len_of(ptr) {
                    if new_size <= block_len {
                        // Still fits inside the mapped block: keep it in place.
                        return ptr;
                    }
                    // Grow beyond the mapped size with a new pool block.
                    if let Some((new_ptr, _fresh)) = try_alloc(new_size, align) {
                        let copy_len = old_size.min(new_size).min(block_len);
                        // Old block is valid for `block_len` bytes, new block
                        // for `new_size > old_size`; distinct allocations.
                        copy_bytes(new_ptr, ptr, copy_len);
                        let _ = release_if_live(ptr);
                        return new_ptr;
                    }
                    // Pool exhausted: fall back to a System allocation.
                    let Ok(new_layout) = Layout::from_size_align(new_size, align) else {
                        return ptr::null_mut();
                    };
                    // SAFETY: `new_layout` has non-zero size.
                    let new_ptr = unsafe { std::alloc::System.alloc(new_layout) };
                    if new_ptr.is_null() {
                        return ptr::null_mut();
                    }
                    let copy_len = old_size.min(new_size).min(block_len);
                    // Old block is valid for `block_len`, new System
                    // allocation for `new_size`; distinct allocations.
                    copy_bytes(new_ptr, ptr, copy_len);
                    let _ = release_if_live(ptr);
                    new_ptr
                } else {
                    // A large, aligned System-fallback pointer: leave it to System.
                    // SAFETY: caller upholds the GlobalAlloc::realloc contract.
                    unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
                }
            }
        }
    }

    /// Unmap every cached block, returning the bytes released.
    pub(super) fn trim() -> usize {
        let mut pool = pool();
        let free_len = pool.free_len;
        let mut released = 0usize;
        for block in pool.free.iter_mut().take(free_len) {
            let block = std::mem::replace(block, Block::EMPTY);
            if !block.ptr.is_null() && block.len > 0 {
                unmap_raw(block.ptr, block.len);
                released += block.len;
            }
        }
        pool.free_len = 0;
        pool.cached_bytes = 0;
        released
    }

    pub(super) fn stats() -> (usize, usize) {
        let pool = pool();
        (pool.live_bytes, pool.cached_bytes)
    }

    // ---- MuPDF callbacks ----

    unsafe fn libc_usable_size(p: *mut c_void) -> usize {
        #[cfg(target_vendor = "apple")]
        {
            // SAFETY: `p` is a live malloc-zone pointer per caller.
            unsafe { libc::malloc_size(p) }
        }
        #[cfg(all(unix, not(target_vendor = "apple")))]
        {
            // SAFETY: `p` is a live malloc pointer per caller.
            unsafe { libc::malloc_usable_size(p) }
        }
    }

    pub(super) unsafe extern "C" fn mu_malloc(_user: *mut c_void, n: usize) -> *mut c_void {
        if let Some((ptr, _fresh)) = try_alloc(n, 1) {
            return ptr.cast();
        }
        // SAFETY: `libc::malloc` takes any size and returns null or a valid pointer.
        unsafe { libc::malloc(n) }
    }

    pub(super) unsafe extern "C" fn mu_free(_user: *mut c_void, p: *mut c_void) {
        if p.is_null() {
            return;
        }
        let ptr = p.cast::<u8>();
        if is_page_aligned(ptr) && release_if_live(ptr) {
            return;
        }
        // SAFETY: `p` is a live pointer from libc malloc/realloc (allocated
        // directly, as a pool fallback, or before the pool was installed).
        unsafe {
            libc::free(p);
        }
    }

    pub(super) unsafe extern "C" fn mu_realloc(_user: *mut c_void, p: *mut c_void, n: usize) -> *mut c_void {
        if p.is_null() {
            // SAFETY: forwarding a null old pointer and size to our malloc callback.
            return unsafe { mu_malloc(ptr::null_mut(), n) };
        }
        if n == 0 {
            // Match realloc(p, 0): release the old block and return null.
            // SAFETY: forwarding the live pointer to our free callback.
            unsafe { mu_free(ptr::null_mut(), p) };
            return ptr::null_mut();
        }
        let ptr = p.cast::<u8>();

        if let Some(old_len) = live_len_of(ptr) {
            // Old block is from the pool.
            if n >= THRESHOLD {
                if n <= old_len {
                    // Still fits in the mapped block: return it as is.
                    return p;
                }
                // Grow beyond the mapped block.
                if let Some((new_ptr, _fresh)) = try_alloc(n, 1) {
                    copy_bytes(new_ptr, ptr, old_len);
                    let _ = release_if_live(ptr);
                    return new_ptr.cast();
                }
                // Pool exhausted: fall back to libc malloc and copy.
                // SAFETY: libc::malloc returns null or a valid n-byte block.
                let new_ptr = unsafe { libc::malloc(n) };
                if new_ptr.is_null() {
                    return ptr::null_mut();
                }
                // new_ptr is valid for n > old_len bytes, old block is valid
                // for old_len bytes; allocations are distinct.
                copy_bytes(new_ptr.cast(), ptr, old_len);
                let _ = release_if_live(ptr);
                return new_ptr;
            }
            // Shrinking below the threshold: move to a small libc block.
            // SAFETY: libc::malloc returns null or a valid n-byte block.
            let new_ptr = unsafe { libc::malloc(n) };
            if new_ptr.is_null() {
                return ptr::null_mut();
            }
            // Old pool block is mapped for at least THRESHOLD > n bytes,
            // new_ptr is valid for n bytes; allocations are distinct.
            copy_bytes(new_ptr.cast(), ptr, n);
            let _ = release_if_live(ptr);
            return new_ptr;
        }

        // Old block is a libc pointer (direct, pool fallback, or pre-install).
        if n < THRESHOLD {
            // SAFETY: libc::realloc with a live libc pointer and n > 0.
            return unsafe { libc::realloc(p, n) };
        }
        // Growing (or staying large) from libc into the pool: allocate first
        // so a failure leaves the old block intact, then copy and free.
        // SAFETY: p is a live libc pointer; malloc_size/malloc_usable_size
        // reports its usable capacity.
        let old_len = unsafe { libc_usable_size(p) };
        // SAFETY: forwarding null old pointer and size to our malloc callback.
        let new_ptr = unsafe { mu_malloc(ptr::null_mut(), n) };
        if new_ptr.is_null() {
            return ptr::null_mut();
        }
        let copy_len = old_len.min(n);
        // SAFETY: p is valid for old_len bytes, new_ptr for n bytes, and the
        // allocations are distinct; then free the old libc block.
        unsafe {
            copy_bytes(new_ptr.cast(), ptr, copy_len);
            libc::free(p);
        }
        new_ptr
    }

    /// Compare the 32 bytes at `fz_context::alloc` with MuPDF's default allocator.
    fn alloc_matches(ctx: *const mupdf_sys::fz_context, default_ptr: *const fz_alloc_context) -> bool {
        // SAFETY: `ctx` is a live fz_context whose `alloc` field sits at
        // FZ_ALLOC_OFFSET; `default_ptr` points to the 32-byte fz_alloc_default.
        unsafe {
            let current =
                std::slice::from_raw_parts(ctx.cast::<u8>().add(FZ_ALLOC_OFFSET), size_of::<fz_alloc_context>());
            let default = std::slice::from_raw_parts(default_ptr.cast::<u8>(), size_of::<fz_alloc_context>());
            current == default
        }
    }

    pub(super) fn install_for_mupdf() -> bool {
        static INSTALLED: OnceLock<bool> = OnceLock::new();
        *INSTALLED.get_or_init(|| {
            let current = crate::ffi::context();
            if current.is_null() {
                return false;
            }
            // SAFETY: `current` is a live fz_context; its `master` field is a
            // pointer at the verified header offset.
            let master = unsafe {
                current.cast::<u8>().add(FZ_MASTER_OFFSET).cast::<*mut mupdf_sys::fz_context>().read_unaligned()
            };
            if master.is_null() {
                return false;
            }
            let default_ptr = ptr::addr_of!(fz_alloc_default);
            if !alloc_matches(current, default_ptr) || !alloc_matches(master, default_ptr) {
                return false;
            }
            let ours = fz_alloc_context {
                user: ptr::null_mut(),
                malloc: Some(mu_malloc),
                realloc: Some(mu_realloc),
                free: Some(mu_free),
            };
            for ctx in [master, current] {
                // SAFETY: the layout guard above confirmed the 32 bytes at
                // this offset hold the default allocator; overwrite in place.
                unsafe {
                    ctx.cast::<u8>().add(FZ_ALLOC_OFFSET).cast::<fz_alloc_context>().write_unaligned(ours);
                }
            }
            true
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::alloc::{GlobalAlloc, Layout};
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::{Mutex, MutexGuard};

    use super::{PoolAllocator, imp, stats, trim};

    const MIB: usize = 1024 * 1024;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn setup() -> MutexGuard<'static, ()> {
        let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = trim();
        assert_eq!(stats(), (0, 0), "pool starts empty for each test");
        guard
    }

    fn finish() {
        let _ = trim();
        assert_eq!(stats(), (0, 0), "test left pool state behind");
    }

    fn pattern(i: usize, seed: u8) -> u8 {
        let x = (i as u32) ^ ((i as u32) >> 8) ^ ((i as u32) >> 16);
        (x as u8).wrapping_mul(31) ^ seed
    }

    fn fill(ptr: *mut u8, len: usize, seed: u8) {
        // SAFETY: caller guarantees `ptr` is valid for `len` writable bytes.
        unsafe {
            for i in 0..len {
                *ptr.add(i) = pattern(i, seed);
            }
        }
    }

    fn check_prefix(ptr: *const u8, len: usize, seed: u8) -> bool {
        // SAFETY: caller guarantees `ptr` is valid for `len` readable bytes.
        unsafe { (0..len).all(|i| *ptr.add(i) == pattern(i, seed)) }
    }

    fn check_zero(ptr: *const u8, len: usize) -> bool {
        // SAFETY: caller guarantees `ptr` is valid for `len` readable bytes.
        unsafe { (0..len).all(|i| *ptr.add(i) == 0) }
    }

    fn c_malloc(n: usize) -> *mut u8 {
        // SAFETY: test helper calls libc malloc with a valid size.
        unsafe { libc::malloc(n).cast() }
    }

    fn m_malloc(n: usize) -> *mut u8 {
        // SAFETY: test helper invokes the MuPDF malloc callback with a null user pointer.
        unsafe { imp::mu_malloc(ptr::null_mut(), n).cast() }
    }

    fn m_realloc(p: *mut u8, n: usize) -> *mut u8 {
        // SAFETY: test helper invokes the MuPDF realloc callback on a live/no pointer.
        unsafe { imp::mu_realloc(ptr::null_mut(), p.cast::<c_void>(), n).cast() }
    }

    fn m_free(p: *mut u8) {
        // SAFETY: test helper invokes the MuPDF free callback on a live or null pointer.
        unsafe { imp::mu_free(ptr::null_mut(), p.cast::<c_void>()) };
    }

    #[test]
    fn large_alloc_is_page_aligned_and_reused() {
        let _guard = setup();
        let size = 2 * MIB;
        let (p, fresh) = imp::try_alloc(size, 16).expect("pool serves a 2 MiB request");
        assert!(fresh, "first allocation is freshly mapped");
        assert_eq!(p as usize % imp::page_size(), 0, "page aligned");
        let (live, cached) = stats();
        assert!(live >= size);
        assert_eq!(cached, 0);

        assert!(imp::release_if_live(p));
        let (live, cached) = stats();
        assert_eq!(live, 0);
        assert_eq!(cached, size, "rounded mapping length is cached");

        let (p2, fresh2) = imp::try_alloc(size, 16).expect("same-size request reuses cache");
        assert!(!fresh2, "second allocation reuses a cached block");
        assert_eq!(p2, p, "same size reuses the same pointer");
        assert!(imp::release_if_live(p2));
        finish();
    }

    #[test]
    fn trim_empties_cache() {
        let _guard = setup();
        let small = MIB + 1;
        let large = 2 * MIB;
        let (a, _) = imp::try_alloc(small, 1).expect("pool serves 1 MiB + 1");
        let (b, _) = imp::try_alloc(large, 1).expect("pool serves 2 MiB");
        assert!(imp::release_if_live(a));
        assert!(imp::release_if_live(b));
        let (live, cached) = stats();
        assert_eq!(live, 0);
        assert!(cached >= small + large);
        let released = trim();
        assert_eq!(released, cached, "trim reports exactly the cached bytes");
        assert_eq!(stats(), (0, 0), "cache is empty after trim");
        assert_eq!(trim(), 0, "second trim has nothing left");
        finish();
    }

    #[test]
    fn realloc_across_threshold_preserves_bytes() {
        let _guard = setup();
        // null behaves like malloc.
        let pooled_from_null = m_realloc(ptr::null_mut(), 2 * MIB);
        assert!(!pooled_from_null.is_null());
        assert_eq!(pooled_from_null as usize % imp::page_size(), 0);
        m_free(pooled_from_null);

        // small libc -> large pool
        let small = m_malloc(256);
        assert!(!small.is_null());
        fill(small, 256, 3);
        let large = m_realloc(small, 2 * MIB);
        assert!(!large.is_null());
        assert_eq!(large as usize % imp::page_size(), 0, "realloc into the pool is page aligned");
        assert!(check_prefix(large, 256, 3), "small bytes survive growth into the pool");
        assert!(stats().0 >= 2 * MIB);

        // large pool -> larger pool: grow past the mapped length
        fill(large, 2 * MIB, 9);
        let larger = m_realloc(large, 3 * MIB);
        assert!(!larger.is_null());
        assert_eq!(larger as usize % imp::page_size(), 0);
        assert!(check_prefix(larger, 2 * MIB, 9), "pool growth preserves bytes");

        // large pool -> smaller pool: still fits in the mapped block, same pointer
        fill(larger, 3 * MIB, 11);
        let shrunk_in_place = m_realloc(larger, 2_621_440); // 2.5 MiB
        assert_eq!(shrunk_in_place, larger, "pool shrink within capacity stays in place");
        assert!(check_prefix(shrunk_in_place, 2_621_440, 11));

        // large pool -> small libc: crosses the threshold downward
        let back_to_small = m_realloc(shrunk_in_place, 512 * 1024);
        assert!(!back_to_small.is_null());
        assert_eq!(stats().0, 0, "pool block is released");
        assert!(check_prefix(back_to_small, 512 * 1024, 11), "shrink across threshold preserves bytes");
        m_free(back_to_small);
        finish();
    }

    #[test]
    fn libc_pointer_realloc_into_pool_and_back() {
        let _guard = setup();
        let raw = c_malloc(100);
        assert!(!raw.is_null());
        fill(raw, 100, 5);

        let pooled = m_realloc(raw, 2 * MIB);
        assert!(!pooled.is_null());
        assert_eq!(pooled as usize % imp::page_size(), 0);
        assert!(check_prefix(pooled, 100, 5), "libc bytes survive move into the pool");
        assert!(stats().0 >= 2 * MIB);

        let back = m_realloc(pooled, 64);
        assert!(!back.is_null());
        assert_eq!(stats().0, 0, "pool block released on shrink below threshold");
        assert!(check_prefix(back, 64, 5), "bytes survive move back to libc");
        m_free(back);

        // A large libc block moved into the pool keeps its whole prefix.
        let raw_large = c_malloc(2 * MIB);
        assert!(!raw_large.is_null());
        fill(raw_large, 2 * MIB, 6);
        let pooled2 = m_realloc(raw_large, 3 * MIB);
        assert!(!pooled2.is_null());
        assert_eq!(pooled2 as usize % imp::page_size(), 0);
        assert!(check_prefix(pooled2, 2 * MIB, 6));
        assert!(stats().0 >= 3 * MIB);
        m_free(pooled2);
        finish();
    }

    #[test]
    fn free_of_libc_pointers_and_null_are_safe() {
        let _guard = setup();
        let small = c_malloc(64);
        assert!(!small.is_null());
        m_free(small);
        let large = c_malloc(2 * MIB);
        assert!(!large.is_null());
        m_free(large); // might be page-aligned; must be freed by the table-miss path
        let via_callback = m_malloc(64);
        assert!(!via_callback.is_null());
        m_free(via_callback);
        m_free(ptr::null_mut());
        assert_eq!(stats(), (0, 0), "libc frees do not touch pool counters");
        finish();
    }

    #[test]
    fn global_allocator_zeroed_and_in_place_realloc() {
        let _guard = setup();
        let alloc = PoolAllocator;
        let size = 2 * MIB;
        let layout = Layout::from_size_align(size, 16).unwrap();

        // SAFETY: layout has non-zero size; alloc_zeroed follows GlobalAlloc.
        let fresh = unsafe { alloc.alloc_zeroed(layout) };
        assert!(!fresh.is_null());
        assert_eq!(fresh as usize % imp::page_size(), 0);
        assert!(check_zero(fresh, size), "fresh zeroed allocation is zero");
        fill(fresh, size, 21);
        // SAFETY: `fresh` came from this allocator with `layout`.
        unsafe { alloc.dealloc(fresh, layout) };
        let (live, cached) = stats();
        assert_eq!(live, 0);
        assert_eq!(cached, size);

        // SAFETY: layout is valid for alloc_zeroed.
        let reused = unsafe { alloc.alloc_zeroed(layout) };
        assert_eq!(reused, fresh, "second zeroed allocation reuses the cached block");
        assert!(check_zero(reused, size), "reused block is zeroed");
        fill(reused, size, 22);

        // Shrink within mapped capacity keeps the pointer and leading bytes.
        let smaller = size * 3 / 4;
        // SAFETY: `reused` came from this allocator with `layout`; new_size > 0.
        let same = unsafe { alloc.realloc(reused, layout, smaller) };
        assert_eq!(same, reused, "pool realloc within capacity stays in place");
        assert!(check_prefix(same, smaller, 22));
        let smaller_layout = Layout::from_size_align(smaller, 16).unwrap();

        // Grow back within the same mapped block (logical layout is now `smaller`).
        // SAFETY: `same` came from this allocator with `smaller_layout`; new_size > 0.
        let grown = unsafe { alloc.realloc(same, smaller_layout, size) };
        assert_eq!(grown, reused, "logical growth inside the mapped block stays in place");
        assert!(check_prefix(grown, smaller, 22));

        // Shrink across the threshold: moves to System and releases the pool block.
        // SAFETY: `grown` is the current allocation with `layout`; new_size > 0.
        let small = unsafe { alloc.realloc(grown, layout, 64 * 1024) };
        assert!(!small.is_null());
        assert_eq!(stats().0, 0, "pool block released when shrinking below threshold");
        assert!(check_prefix(small, 64 * 1024, 22));
        let small_layout = Layout::from_size_align(64 * 1024, 16).unwrap();
        // SAFETY: `small` came from System with `small_layout`.
        unsafe { alloc.dealloc(small, small_layout) };
        finish();
    }
}
