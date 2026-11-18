#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod tools;
mod viewer;
mod worker;

use eframe::egui;

fn main() -> eframe::Result {
    let initial = std::env::args_os().nth(1).map(std::path::PathBuf::from);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Bookmark")
            .with_inner_size([1000.0, 800.0])
            .with_min_inner_size([480.0, 360.0])
            .with_drag_and_drop(true),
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
