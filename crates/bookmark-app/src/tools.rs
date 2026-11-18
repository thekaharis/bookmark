//! Merge and split dialogs. The actual work runs on a short-lived background
//! thread so the viewer stays responsive while large files are written.

use std::path::PathBuf;
use std::sync::mpsc::Sender;

use eframe::egui;

#[derive(Default)]
pub struct MergeDialog {
    pub open: bool,
    pub files: Vec<PathBuf>,
}

#[derive(Default)]
pub struct SplitDialog {
    pub open: bool,
    pub ranges: String,
}

fn pdf_dialog() -> rfd::FileDialog {
    rfd::FileDialog::new().add_filter("PDF", &["pdf"])
}

fn spawn_op(ctx: &egui::Context, tx: &Sender<String>, f: impl FnOnce() -> anyhow::Result<String> + Send + 'static) {
    let (ctx, tx) = (ctx.clone(), tx.clone());
    std::thread::spawn(move || {
        let msg = f().unwrap_or_else(|e| format!("Error: {e:#}"));
        let _ = tx.send(msg);
        ctx.request_repaint();
    });
}

impl MergeDialog {
    pub fn show(&mut self, ctx: &egui::Context, status: &Sender<String>) {
        let mut open = self.open;
        egui::Window::new("Merge PDFs")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(420.0)
            .show(ctx, |ui| {
                ui.label("Pages are combined in this order:");
                ui.separator();

                let mut action: Option<(usize, i32)> = None; // (index, -1 up / +1 down / 0 remove)
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for (i, f) in self.files.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.small_button("✕").on_hover_text("Remove").clicked() {
                                action = Some((i, 0));
                            }
                            if ui.add_enabled(i > 0, egui::Button::new("⏶").small()).clicked() {
                                action = Some((i, -1));
                            }
                            if ui.add_enabled(i + 1 < self.files.len(), egui::Button::new("⏷").small()).clicked() {
                                action = Some((i, 1));
                            }
                            let name = f.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
                            ui.label(name).on_hover_text(f.display().to_string());
                        });
                    }
                    if self.files.is_empty() {
                        ui.weak("No files yet.");
                    }
                });
                match action {
                    Some((i, 0)) => {
                        self.files.remove(i);
                    }
                    Some((i, d)) => self.files.swap(i, (i as i32 + d) as usize),
                    None => {}
                }

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Add files…").clicked()
                        && let Some(mut picked) = pdf_dialog().pick_files() {
                            self.files.append(&mut picked);
                        }
                    let can_merge = self.files.len() >= 2;
                    if ui.add_enabled(can_merge, egui::Button::new("Merge and save…")).clicked()
                        && let Some(out) = pdf_dialog().set_file_name("merged.pdf").save_file() {
                            let files = self.files.clone();
                            spawn_op(ctx, status, move || {
                                let n = bookmark_core::merge(&files, &out)?;
                                Ok(format!("Merged {} files ({n} pages) into {}", files.len(), out.display()))
                            });
                            self.open = false;
                        }
                });
            });
        self.open &= open;
    }
}

impl SplitDialog {
    pub fn show(&mut self, ctx: &egui::Context, status: &Sender<String>, doc: Option<(&PathBuf, usize)>) {
        let Some((path, page_count)) = doc else {
            self.open = false;
            return;
        };
        let mut open = self.open;
        egui::Window::new("Split PDF")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!("{} pages", page_count));
                ui.add(
                    egui::TextEdit::singleline(&mut self.ranges)
                        .hint_text("e.g. 1-3; 4; 5-end   or   each")
                        .desired_width(280.0),
                );
                ui.weak("Each ;-separated group becomes one file. Use commas inside a group: 1-2, 7");

                let parsed = bookmark_core::parse_ranges(&self.ranges, page_count);
                match &parsed {
                    Ok(groups) => ui.label(format!("→ {} file(s)", groups.len())),
                    Err(e) if !self.ranges.trim().is_empty() => ui.colored_label(ui.visuals().error_fg_color, e.to_string()),
                    Err(_) => ui.label(""),
                };

                if ui.add_enabled(parsed.is_ok(), egui::Button::new("Split into folder…")).clicked()
                    && let (Ok(groups), Some(dir)) = (parsed, rfd::FileDialog::new().pick_folder()) {
                        let path = path.clone();
                        spawn_op(ctx, status, move || {
                            let written = bookmark_core::split(&path, &groups, &dir)?;
                            Ok(format!("Wrote {} file(s) to {}", written.len(), dir.display()))
                        });
                        self.open = false;
                    }
            });
        self.open &= open;
    }
}
