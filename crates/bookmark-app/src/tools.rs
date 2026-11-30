//! Merge and split dialogs. Heavy PDF work runs on a short-lived background
//! thread so the viewer stays responsive while large files are written.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use eframe::egui::{self, Align, CornerRadius, Frame, Layout, Margin, RichText, Sense, TextEdit, vec2};

use crate::icons::{self, Icon};
use crate::tabs::file_name;
use crate::theme;
use crate::widgets::{self, icon_button};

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

enum FileListAction {
    MoveUp(usize),
    MoveDown(usize),
    Remove(usize),
}

fn pdf_file_dialog() -> rfd::FileDialog {
    rfd::FileDialog::new().add_filter("PDF", &["pdf"])
}

fn spawn_background_op(
    ctx: &egui::Context,
    status_tx: &Sender<String>,
    op: impl FnOnce() -> anyhow::Result<String> + Send + 'static,
) {
    let (ctx, status_tx) = (ctx.clone(), status_tx.clone());
    std::thread::spawn(move || {
        let message = op().unwrap_or_else(|err| format!("Error: {err:#}"));
        let _ = status_tx.send(message);
        ctx.request_repaint();
    });
}

impl MergeDialog {
    pub fn show(&mut self, ctx: &egui::Context, status_tx: &Sender<String>, open_paths: &[&Path]) {
        if !self.open {
            return;
        }
        let files = &mut self.files;
        let should_close = widgets::titled_modal(ctx, "merge", "Merge PDFs", "Pages are combined top to bottom.", 440.0, 18, |ui, p| {
            let mut list_action = None;
            widgets::inset_well(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().max_height(240.0).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if files.is_empty() {
                        ui.add_space(24.0);
                        ui.vertical_centered(|ui| ui.label(RichText::new("Add two or more PDFs").color(p.faint)));
                        ui.add_space(24.0);
                    }
                    let count = files.len();
                    for (idx, path) in files.iter().enumerate() {
                        let (row_rect, row_resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
                        let hovered = row_resp.contains_pointer();
                        if hovered {
                            ui.painter().rect_filled(row_rect, p.radius(6), p.hover);
                        }
                        let row_ui = &mut ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(row_rect.shrink2(vec2(10.0, 0.0)))
                                .layout(Layout::left_to_right(Align::Center)),
                        );
                        row_ui.label(RichText::new(format!("{:>2}", idx + 1)).color(p.faint));
                        row_ui.add_space(6.0);
                        let (icon_rect, _) = row_ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                        icons::paint(row_ui.painter(), Icon::Document, icon_rect, p.muted);
                        let display_name = file_name(path);

                        row_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            if hovered {
                                if icon_button(ui, Icon::Close, "Remove").clicked() {
                                    list_action = Some(FileListAction::Remove(idx));
                                }
                                if ui.add_enabled_ui(idx + 1 < count, |ui| icon_button(ui, Icon::ChevronDown, "Move down")).inner.clicked() {
                                    list_action = Some(FileListAction::MoveDown(idx));
                                }
                                if ui.add_enabled_ui(idx > 0, |ui| icon_button(ui, Icon::ChevronUp, "Move up")).inner.clicked() {
                                    list_action = Some(FileListAction::MoveUp(idx));
                                }
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(display_name).color(p.text)).truncate())
                                    .on_hover_text(path.display().to_string());
                            });
                        });
                    }
                });
            });

            match list_action {
                Some(FileListAction::Remove(idx)) => {
                    files.remove(idx);
                }
                Some(FileListAction::MoveUp(idx)) => files.swap(idx, idx - 1),
                Some(FileListAction::MoveDown(idx)) => files.swap(idx, idx + 1),
                None => {}
            }

            ui.add_space(16.0);
            let mut close = false;
            ui.horizontal(|ui| {
                if widgets::button(ui, "Add files…", false).clicked()
                    && let Some(mut picked) = pdf_file_dialog().pick_files()
                {
                    files.append(&mut picked);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can_merge = files.len() >= 2;
                    if ui.add_enabled_ui(can_merge, |ui| widgets::button(ui, "Merge and save…", true)).inner.clicked()
                        && let Some(out_path) = pdf_file_dialog().set_file_name("merged.pdf").save_file()
                    {
                        if open_paths.iter().any(|open_path| bookmark_core::same_file(open_path, &out_path)) {
                            let _ = status_tx.send("Error: cannot overwrite an open document; close it or choose a different file".into());
                        } else {
                            let inputs = files.clone();
                            spawn_background_op(ui.ctx(), status_tx, move || {
                                let page_count = bookmark_core::merge(&inputs, &out_path)?;
                                Ok(format!("Merged {} files · {page_count} pages → {}", inputs.len(), file_name(&out_path)))
                            });
                            close = true;
                        }
                    }
                    if widgets::button(ui, "Cancel", false).clicked() {
                        close = true;
                    }
                });
            });
            close
        });

        if should_close {
            self.open = false;
        }
    }
}

impl SplitDialog {
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        status_tx: &Sender<String>,
        doc: Option<(&PathBuf, usize)>,
        password: Option<&str>,
    ) {
        let Some((path, page_count)) = doc else {
            self.open = false;
            return;
        };
        if !self.open {
            return;
        }
        let password = password.map(str::to_owned);
        let subtitle = format!("{} · {page_count} pages", file_name(path));
        let ranges = &mut self.ranges;

        let should_close = widgets::titled_modal(ctx, "split", "Split PDF", &subtitle, 440.0, 18, |ui, p| {
            widgets::inset_well(p).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
                ui.add(
                    TextEdit::singleline(ranges)
                        .hint_text(RichText::new("1-3; 4; 5-end   or   each").color(p.faint))
                        .frame(Frame::NONE)
                        .desired_width(f32::INFINITY),
                );
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new("Each ; group becomes one file. Commas join pages: 1-2, 7")
                    .font(theme::mono(11.0))
                    .color(p.muted),
            );

            let parsed = bookmark_core::parse_ranges(ranges, page_count);
            ui.add_space(12.0);
            match &parsed {
                Ok(groups) => {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        for (idx, group) in groups.iter().take(12).enumerate() {
                            let label = match (group.first(), group.last()) {
                                (Some(first), Some(last)) if group.len() > 1 => format!("{} · p.{}–{}", idx + 1, first + 1, last + 1),
                                (Some(first), _) => format!("{} · p.{}", idx + 1, first + 1),
                                _ => continue,
                            };
                            Frame::new()
                                .fill(p.hover)
                                .corner_radius(CornerRadius::same(p.radius(6)))
                                .inner_margin(Margin::symmetric(8, 3))
                                .show(ui, |ui| ui.label(RichText::new(label).font(theme::mono(11.0)).color(p.text)));
                        }
                        if groups.len() > 12 {
                            ui.label(RichText::new(format!("+{} more", groups.len() - 12)).font(theme::mono(11.0)).color(p.muted));
                        }
                    });
                }
                Err(err) if !ranges.trim().is_empty() => {
                    ui.label(RichText::new(err.to_string()).font(theme::mono(11.0)).color(p.danger));
                }
                Err(_) => {
                    ui.label(RichText::new("Enter page ranges to preview the files.").font(theme::mono(11.0)).color(p.faint));
                }
            }

            ui.add_space(16.0);
            let mut close = false;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let button_label = match &parsed {
                    Ok(groups) if groups.len() == 1 => "Save 1 file…".to_owned(),
                    Ok(groups) => format!("Save {} files…", groups.len()),
                    Err(_) => "Split…".to_owned(),
                };
                if ui.add_enabled_ui(parsed.is_ok(), |ui| widgets::button(ui, &button_label, true)).inner.clicked()
                    && let (Ok(groups), Some(out_dir)) = (parsed, rfd::FileDialog::new().pick_folder())
                {
                    let src_path = path.clone();
                    spawn_background_op(ui.ctx(), status_tx, move || {
                        let written = bookmark_core::split_with_password(&src_path, &groups, &out_dir, password.as_deref())?;
                        Ok(format!("Wrote {} file(s) to {}", written.len(), out_dir.display()))
                    });
                    close = true;
                }
                if widgets::button(ui, "Cancel", false).clicked() {
                    close = true;
                }
            });
            close
        });

        if should_close {
            self.open = false;
        }
    }
}
