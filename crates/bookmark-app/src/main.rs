#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod devshot;
mod fill;
mod finder;
mod fonts;
mod fuzzy;
mod icons;
mod keys;
mod links;
mod markup;
mod mem;
mod open_docs;
mod prefs;
mod print;
mod recent;
mod search;
mod tabs;
mod theme;
mod tools;
mod updater;
mod viewer;
mod widgets;
mod worker;

use eframe::egui;

/// Same as the macOS bundle ID and the Linux `.desktop` file name (see `xtask`).
const APP_ID: &str = "io.github.thekaharis.bookmark";

#[global_allocator]
static ALLOC: bookmark_core::bigalloc::PoolAllocator = bookmark_core::bigalloc::PoolAllocator;

fn main() -> eframe::Result {
    bookmark_core::bigalloc::install_for_mupdf();
    // One capped MuPDF store for the render worker and its raster threads, which share pages' resources.
    bookmark_core::set_shared_cache_limit(bookmark_core::DEFAULT_CACHE_BYTES);
    // Every command-line argument opens as a tab.
    let initial: Vec<std::path::PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();

    // BOOKMARK_SIZE=WxH overrides the window size (used with BOOKMARK_SHOT, see devshot.rs).
    let size = std::env::var("BOOKMARK_SIZE")
        .ok()
        .and_then(|s| s.split_once('x').and_then(|(w, h)| Some([w.parse().ok()?, h.parse().ok()?])))
        .unwrap_or([1280.0, 820.0]);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Bookmark")
        // Wayland and X11 desktops match this to the .desktop file for the icon and name.
        .with_app_id(APP_ID)
        .with_inner_size(size)
        .with_min_inner_size([560.0, 400.0])
        .with_drag_and_drop(true);
    // Shown in the Dock when run outside the .app bundle (the bundle uses Bookmark.icns).
    // Kept inside the bundle too: without it AppKit loads the full .icns
    // representation instead (measured ~8 MB vs ~2 MB for this PNG).
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/brand/icon-256.png")) {
        viewport = viewport.with_icon(icon);
    }
    if cfg!(target_os = "macos") {
        // Draw our own title bar; the traffic lights float over it.
        viewport = viewport.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false);
    }

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        // No multisampling, depth or stencil buffers: we only draw flat textured quads.
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        // Low-latency surface (AutoVsync, one queued frame) so steady state holds
        // exactly two drawables; LowPower keeps dual-GPU Macs off the discrete GPU.
        wgpu_options: {
            let mut wgpu_options = eframe::WgpuConfiguration::default()
                .with_surface_config(eframe::SurfaceConfig {
                    present_mode: eframe::wgpu::PresentMode::AutoVsync,
                    desired_maximum_frame_latency: Some(1),
                });
            if let eframe::egui_wgpu::WgpuSetup::CreateNew(ref mut setup) = wgpu_options.wgpu_setup {
                setup.power_preference = eframe::wgpu::PowerPreference::LowPower;
            }
            wgpu_options
        },
        ..Default::default()
    };

    // Our own event loop rather than eframe::run_native, so the documents macOS
    // asks us to open (Finder double-click, Open With) can be caught first.
    let event_loop = winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event().build()?;
    open_docs::install();
    let mut app = eframe::create_native(
        "Bookmark",
        options,
        Box::new(move |cc| Ok(Box::new(viewer::Viewer::new(cc, initial)))),
        &event_loop,
    );
    event_loop.run_app(&mut app)?;
    Ok(())
}
