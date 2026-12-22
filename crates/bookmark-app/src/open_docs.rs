//! Documents the system asks us to open: on macOS a double-click in Finder,
//! "Open With", or a file dropped on the Dock icon.
//!
//! macOS sends these as an Apple event, not as command-line arguments, and
//! winit doesn't pass them on. So `install` teaches winit's application
//! delegate `application:openURLs:`, which queues the paths here; the viewer
//! takes them every frame (and once at startup, so a document that launched
//! the app opens instead of the last session).

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use eframe::egui;

static QUEUE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static CTX: OnceLock<egui::Context> = OnceLock::new();

/// Queue paths to open and wake the UI.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn push(paths: impl IntoIterator<Item = PathBuf>) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).extend(paths);
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

/// Paths waiting to be opened, oldest first.
pub fn take() -> Vec<PathBuf> {
    std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The context to wake when a document arrives.
pub fn set_context(ctx: &egui::Context) {
    let _ = CTX.set(ctx.clone());
}

/// Start listening. Call after the event loop exists and before it runs.
#[cfg(target_os = "macos")]
pub fn install() {
    use std::ffi::CStr;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Imp, Sel};
    use objc2::{MainThreadMarker, class, msg_send, sel};
    use objc2_foundation::{NSArray, NSURL};

    extern "C-unwind" fn open_urls(_this: &AnyObject, _sel: Sel, app: &AnyObject, urls: &NSArray<NSURL>) {
        push(urls.iter().filter_map(|u| u.to_file_path()));
        bring_to_front(app);
    }

    /// Activate the app and raise its windows, restoring a minimized one. Making a
    /// full-screen window key switches to its Space, so the document is in view.
    fn bring_to_front(app: &AnyObject) {
        // SAFETY: called on the main thread from an NSApplication delegate callback;
        // these are plain NSApplication/NSWindow messages with matching signatures.
        unsafe {
            // `activateIgnoringOtherApps:` rather than `activate`, which macOS may decline.
            let _: () = msg_send![app, activateIgnoringOtherApps: true];
            let windows: Retained<NSArray<AnyObject>> = msg_send![app, windows];
            for window in windows.iter() {
                let minimized: bool = msg_send![&window, isMiniaturized];
                let visible: bool = msg_send![&window, isVisible];
                let main_capable: bool = msg_send![&window, canBecomeMainWindow];
                if !main_capable || !(minimized || visible) {
                    continue;
                }
                if minimized {
                    let _: () = msg_send![&window, deminiaturize: Option::<&AnyObject>::None];
                }
                let _: () = msg_send![&window, makeKeyAndOrderFront: Option::<&AnyObject>::None];
            }
        }
    }

    if MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: on the main thread; NSApplication exists once winit's event loop
    // does, and winit has set its delegate by then.
    let delegate: Option<Retained<AnyObject>> = unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        msg_send![&app, delegate]
    };
    let Some(delegate) = delegate else {
        return;
    };
    let types: &CStr = c"v@:@@";
    // SAFETY: `open_urls` matches `-(void)application:(NSApplication *)app
    // openURLs:(NSArray<NSURL *> *)urls`, encoded as "v@:@@". class_addMethod
    // leaves the class alone if it already has the method.
    unsafe {
        let imp: Imp = std::mem::transmute(
            open_urls as extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &NSArray<NSURL>),
        );
        let cls = delegate.class() as *const _ as *mut _;
        objc2::ffi::class_addMethod(cls, sel!(application:openURLs:), imp, types.as_ptr());
    }
}

#[cfg(not(target_os = "macos"))]
pub fn install() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_paths_come_out_once() {
        push([PathBuf::from("/a.pdf"), PathBuf::from("/b.pdf")]);
        assert_eq!(take(), vec![PathBuf::from("/a.pdf"), PathBuf::from("/b.pdf")]);
        assert!(take().is_empty());
    }
}
