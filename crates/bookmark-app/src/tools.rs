//! Merge and split dialogs. The actual work runs on a short-lived background
//! thread so the viewer stays responsive while large files are written.

use std::path::PathBuf;
use std::sync::mpsc::Sender;

use eframe::egui::{self, Align, CornerRadius, Frame, Id, Layout, Margin, RichText, Sense, Stroke, TextEdit, vec2};

use crate::icons::{self, Icon};
use crate::theme::{self, Palette};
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

/// Shared modal chrome: soft backdrop, rounded card, title + subtitle, close button.
/// Returns true if the dialog should close.
fn modal(ctx: &egui::Context, id: &str, title: &str, subtitle: &str, width: f32, body: impl FnOnce(&mut egui::Ui, &Palette) -> bool) -> bool {
    let p = theme::palette(ctx);
    let modal = egui::Modal::new(Id::unique(id)).frame(widgets::modal_frame(&p, 18)).backdrop_color(widgets::backdrop(&p));
    let resp = modal.show(ctx, |ui| {
        ui.set_width(width);
        let mut close = false;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(title).font(theme::medium(14.0)).color(p.text));
                ui.add_space(2.0);
                ui.label(RichText::new(subtitle).color(p.muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                close |= icon_button(ui, Icon::Close, "Close  esc").clicked();
            });
        });
        ui.add_space(14.0);
        close |= body(ui, &p);
        close
    });
    resp.inner || resp.should_close()
}

/// An inset well for lists and inputs.
fn well(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.canvas)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(p.r(8)))
        .inner_margin(Margin::same(4))
}

impl MergeDialog {
    pub fn show(&mut self, ctx: &egui::Context, status: &Sender<String>, open_paths: &[&std::path::Path]) {
        if !self.open {
            return;
        }
        let files = &mut self.files;
        let close = modal(ctx, "merge", "Merge PDFs", "Pages are combined top to bottom.", 440.0, |ui, p| {
            let mut action: Option<(usize, i32)> = None; // (index, -1 up / +1 down / 0 remove)
            well(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().max_height(240.0).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if files.is_empty() {
                        ui.add_space(24.0);
                        ui.vertical_centered(|ui| ui.label(RichText::new("Add two or more PDFs").color(p.faint)));
                        ui.add_space(24.0);
                    }
                    let n = files.len();
                    for (i, f) in files.iter().enumerate() {
                        let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
                        let hovered = resp.contains_pointer();
                        if hovered {
                            ui.painter().rect_filled(row, p.r(6), p.hover);
                        }
                        let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(row.shrink2(vec2(10.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
                        ui.label(RichText::new(format!("{:>2}", i + 1)).color(p.faint));
                        ui.add_space(6.0);
                        let (ir, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                        icons::paint(ui.painter(), Icon::Document, ir, p.muted);
                        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            if hovered {
                                if icon_button(ui, Icon::Close, "Remove").clicked() {
                                    action = Some((i, 0));
                                }
                                if ui.add_enabled_ui(i + 1 < n, |ui| icon_button(ui, Icon::ChevronDown, "Move down")).inner.clicked() {
                                    action = Some((i, 1));
                                }
                                if ui.add_enabled_ui(i > 0, |ui| icon_button(ui, Icon::ChevronUp, "Move up")).inner.clicked() {
                                    action = Some((i, -1));
                                }
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(name).color(p.text)).truncate())
                                    .on_hover_text(f.display().to_string());
                            });
                        });
                    }
                });
            });
            match action {
                Some((i, 0)) => {
                    files.remove(i);
                }
                Some((i, d)) => files.swap(i, (i as i32 + d) as usize),
                None => {}
            }

            ui.add_space(16.0);
            let mut close = false;
            ui.horizontal(|ui| {
                if widgets::button(ui, "Add files…", false).clicked()
                    && let Some(mut picked) = pdf_dialog().pick_files()
                {
                    files.append(&mut picked);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can_merge = files.len() >= 2;
                    if ui.add_enabled_ui(can_merge, |ui| widgets::button(ui, "Merge and save…", true)).inner.clicked()
                        && let Some(out) = pdf_dialog().set_file_name("merged.pdf").save_file()
                    {
                        if open_paths.iter().any(|p| bookmark_core::same_file(p, &out)) {
                            let _ = status.send("Error: cannot overwrite an open document; close it or choose a different file".into());
                        } else {
                            let files = files.clone();
                            spawn_op(ui.ctx(), status, move || {
                                let n = bookmark_core::merge(&files, &out)?;
                                Ok(format!("Merged {} files · {n} pages → {}", files.len(), out.file_name().unwrap_or_default().to_string_lossy()))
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
        if close {
            self.open = false;
        }
    }
}

impl SplitDialog {
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        status: &Sender<String>,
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
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let subtitle = format!("{name} · {page_count} pages");
        let ranges = &mut self.ranges;
        let close = modal(ctx, "split", "Split PDF", &subtitle, 440.0, |ui, p| {
            well(p).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
                ui.add(
                    TextEdit::singleline(ranges)
                        .hint_text(RichText::new("1-3; 4; 5-end   or   each").color(p.faint))
                        .frame(Frame::NONE)
                        .desired_width(f32::INFINITY),
                );
            });
            ui.add_space(6.0);
            ui.label(RichText::new("Each ; group becomes one file. Commas join pages: 1-2, 7").font(theme::mono(11.0)).color(p.muted));

            let parsed = bookmark_core::parse_ranges(ranges, page_count);
            ui.add_space(12.0);
            match &parsed {
                Ok(groups) => {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        for (i, g) in groups.iter().take(12).enumerate() {
                            let label = match (g.first(), g.last()) {
                                (Some(a), Some(b)) if g.len() > 1 => format!("{} · p.{}–{}", i + 1, a + 1, b + 1),
                                (Some(a), _) => format!("{} · p.{}", i + 1, a + 1),
                                _ => continue,
                            };
                            Frame::new()
                                .fill(p.hover)
                                .corner_radius(CornerRadius::same(p.r(6)))
                                .inner_margin(Margin::symmetric(8, 3))
                                .show(ui, |ui| ui.label(RichText::new(label).font(theme::mono(11.0)).color(p.text)));
                        }
                        if groups.len() > 12 {
                            ui.label(RichText::new(format!("+{} more", groups.len() - 12)).font(theme::mono(11.0)).color(p.muted));
                        }
                    });
                }
                Err(e) if !ranges.trim().is_empty() => {
                    ui.label(RichText::new(e.to_string()).font(theme::mono(11.0)).color(p.danger));
                }
                Err(_) => {
                    ui.label(RichText::new("Enter page ranges to preview the files.").font(theme::mono(11.0)).color(p.faint));
                }
            }

            ui.add_space(16.0);
            let mut close = false;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = match &parsed {
                    Ok(g) if g.len() == 1 => "Save 1 file…".to_owned(),
                    Ok(g) => format!("Save {} files…", g.len()),
                    Err(_) => "Split…".to_owned(),
                };
                if ui.add_enabled_ui(parsed.is_ok(), |ui| widgets::button(ui, &label, true)).inner.clicked()
                    && let (Ok(groups), Some(dir)) = (parsed, rfd::FileDialog::new().pick_folder())
                {
                    let path = path.clone();
                    spawn_op(ui.ctx(), status, move || {
                        let written = bookmark_core::split_with_password(&path, &groups, &dir, password.as_deref())?;
                        Ok(format!("Wrote {} file(s) to {}", written.len(), dir.display()))
                    });
                    close = true;
                }
                if widgets::button(ui, "Cancel", false).clicked() {
                    close = true;
                }
            });
            close
        });
        if close {
            self.open = false;
        }
    }
}
