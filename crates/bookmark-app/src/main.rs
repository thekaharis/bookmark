#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod devshot;
mod icons;
mod theme;
mod tools;
mod viewer;
mod widgets;
mod worker;

use eframe::egui;

fn main() -> eframe::Result {
    let initial = std::env::args_os().nth(1).map(std::path::PathBuf::from);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Bookmark")
        .with_inner_size([1100.0, 760.0])
        .with_min_inner_size([560.0, 400.0])
        .with_drag_and_drop(true);
    // Shown in the Dock when run outside the .app bundle (the bundle uses Bookmark.icns).
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/brand/icon-256.png")) {
        viewport = viewport.with_icon(icon);
    }
    if cfg!(target_os = "macos") {
        // Draw our own title bar; the traffic lights float over it.
        viewport = viewport.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false);
    }

    let options = eframe::NativeOptions {
        viewport,
        // No multisampling or depth buffer: we only draw flat textured quads.
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        ..Default::default()
    };

    eframe::run_native(
        "Bookmark",
        options,
        Box::new(move |cc| Ok(Box::new(viewer::Viewer::new(cc, initial)))),
    )
}
