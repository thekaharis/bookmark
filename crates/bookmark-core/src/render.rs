//! Rendering pages on threads other than the one that owns the document.
//!
//! A `Doc` is bound to its thread, but MuPDF display lists are not: the
//! document's thread records a page into a [`RenderPlan`] (cheap: it parses the
//! content stream and references the page's images without decoding them), and
//! any thread can then rasterize the plan. Image decoding, by far the most
//! expensive part for scanned and image-heavy PDFs, happens during that replay,
//! so several pages can decode at once while the document's thread stays free
//! for edits and further plans.

use std::sync::atomic::{AtomicI32, Ordering};

use anyhow::{Result, bail};
use mupdf::{Colorspace, Cookie, Device, DisplayList, IRect, Matrix, Pixmap, Rect};
use mupdf_sys::{fz_cookie, fz_device, fz_drop_device};

use crate::ffi;

use crate::doc::{Doc, RenderedPage, rendered_page_from_pixmap, validate_page_index};
use crate::rotate::view_transform;

/// One page recorded for rendering on any thread.
pub struct RenderPlan {
    list: DisplayList,
    transform: Matrix,
    bounds: IRect,
}

impl Doc {
    /// Record `page` for rendering at `scale` pixels per point, rotated clockwise
    /// by `extra_rotation` degrees, exactly as [`Doc::render_rotated`] would draw it
    /// (annotations and form widgets included).
    pub fn render_plan(&self, page: usize, scale: f32, extra_rotation: i32) -> Result<RenderPlan> {
        validate_page_index(page, self.page_count()?)?;
        let transform = view_transform(scale, extra_rotation)?;
        let page = self.inner.load_page(page as i32)?;
        let bounds = page.bounds()?.transform(&transform).round();
        let list = page.to_display_list(true)?;
        Ok(RenderPlan { list, transform, bounds })
    }
}

impl RenderPlan {
    /// Rasterize the page on white into an opaque RGBA buffer. Returns an error
    /// (see [`RenderCancel::is_cancelled`]) when cancelled part-way.
    pub fn render(&self, cancel: &RenderCancel) -> Result<RenderedPage> {
        let mut pixmap = Pixmap::new_with_rect(&Colorspace::device_rgb(), self.bounds, true)?;
        pixmap.clear_with(255)?;
        draw_into(&pixmap, |device| {
            self.list.run_with_cookie(device, &self.transform, Rect::INF, &cancel.cookie)?;
            // An aborted run returns normally but stops part-way through the page.
            if cancel.is_cancelled() {
                bail!("render cancelled");
            }
            Ok(())
        })?;
        Ok(rendered_page_from_pixmap(&pixmap))
    }
}

/// Draw into `pixmap` with a fresh draw device, closing the device only if
/// `draw` succeeded.
///
/// Closing a draw device that stopped part-way (an error, or a cancelled render
/// inside a clip or mask) throws "items left on stack", and the `mupdf` crate
/// closes devices in `Drop` outside any MuPDF `try`, where an uncaught throw
/// exits the process. A device that didn't finish is therefore dropped without
/// closing, which MuPDF permits (it only warns).
pub(crate) fn draw_into(pixmap: &Pixmap, draw: impl FnOnce(&Device) -> Result<()>) -> Result<()> {
    let device = Device::from_pixmap(pixmap)?;
    let result = draw(&device);
    if result.is_ok() {
        drop(device); // closes, then drops
    } else {
        discard_unclosed(device);
    }
    result
}

/// Drop a pixmap draw device without closing it.
fn discard_unclosed(device: Device) {
    const _: () = assert!(size_of::<Device>() == 2 * size_of::<*mut u8>());
    // SAFETY: `Device` is `{ dev: *mut fz_device, list: *mut fz_display_list }`
    // (size checked above) and a pixmap device has a null `list`. Field order isn't
    // guaranteed, so take whichever pointer is set; if that isn't exactly one,
    // fall back to the normal drop rather than guess.
    let words: [*mut u8; 2] = unsafe { std::mem::transmute_copy(&device) };
    let [dev] = words.map(|w| w.cast::<fz_device>()).into_iter().filter(|p| !p.is_null()).collect::<Vec<_>>()[..]
    else {
        return drop(device);
    };
    std::mem::forget(device);
    // SAFETY: `dev` is the live draw device we own; dropping it frees its stacks
    // and pixmap references without running `close_device`.
    unsafe { fz_drop_device(ffi::context(), dev) };
}

/// A cancellation flag for one [`RenderPlan::render`], settable from any thread.
/// MuPDF checks it between drawing operations, so a cancelled render stops at
/// the next image or path rather than finishing the page.
pub struct RenderCancel {
    cookie: Cookie,
}

// SAFETY: the cookie is a heap `fz_cookie` that MuPDF reads without locking by
// design ("intended for multi-threaded applications"); we only ever write its
// `abort` field, atomically. Freeing it on another thread is fine: the store
// and allocator are shared by all contexts.
unsafe impl Send for RenderCancel {}
// SAFETY: see `Send`; shared access only reads or atomically sets `abort`.
unsafe impl Sync for RenderCancel {}

impl RenderCancel {
    pub fn new() -> Result<Self> {
        Ok(Self { cookie: Cookie::new()? })
    }

    /// Ask the render using this flag to stop as soon as it can.
    pub fn cancel(&self) {
        self.abort_flag().store(1, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.abort_flag().load(Ordering::Relaxed) != 0
    }

    fn abort_flag(&self) -> &AtomicI32 {
        const _: () = assert!(size_of::<Cookie>() == size_of::<*mut fz_cookie>());
        // SAFETY: `Cookie` is `struct { inner: *mut fz_cookie }` (size checked above),
        // allocated by `Cookie::new` and alive as long as `self`. `abort` is an aligned
        // C `int`, so viewing it as an `AtomicI32` is sound.
        unsafe {
            let raw = *(&self.cookie as *const Cookie as *const *mut fz_cookie);
            AtomicI32::from_ptr(std::ptr::addr_of_mut!((*raw).abort))
        }
    }
}
