//! Left sidebar: Contents (outline tree), Info (document metadata, form/rotation
//! controls, markers, memory stats), and Markup (annotation tools and list).

use bookmark_core::FieldKind;
use eframe::egui::{self, Key, RichText};

use crate::icons::Icon;
use crate::keys::{self, Cmd};
use crate::links;
use crate::markup::SidebarAction;
use crate::tabs::Tab;
use crate::theme::{self, Palette};
use crate::widgets::{self, TREE_ROW_H, TreeRow};
use crate::worker::Edit;

use super::{SideTab, Viewer};

/// Actions requested by the Info sidebar pane.
#[derive(Clone, Copy)]
enum InfoAction {
    ResetForm,
    /// Rotate the current page's view by these clockwise degrees.
    Rotate(i32),
    /// Rotate every page's view by these clockwise degrees.
    RotateAll(i32),
    ResetRotation,
    /// Convert pending view rotations into an undoable PDF edit without saving yet.
    ApplyRotation,
    /// Convert pending view rotations into a PDF edit and save immediately.
    SaveRotation,
}

impl Viewer {
    pub(super) fn sidebar_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let mut side = self.side_tab;
        widgets::segmented(
            ui,
            &mut side,
            &[(SideTab::Contents, "Contents"), (SideTab::Info, "Info"), (SideTab::Markup, "Markup")],
        );
        self.side_tab = side;
        ui.add_space(6.0);

        let tex_bytes: usize = self.textures.values().map(|t| t.bytes).sum();
        let (cached_pages, open_tabs) = (self.textures.len(), self.tabs.len());
        let Some(index) = self.active_idx() else {
            ui.add_space(12.0);
            ui.label(RichText::new("No document").color(p.faint));
            return;
        };
        if self.tabs[index].doc().is_none() {
            return;
        }

        let mut external_url = None;
        let mut info_actions = Vec::new();
        {
            let Viewer { tabs, markup, fill, worker, focus_filter, .. } = self;
            let tab = &mut tabs[index];
            match side {
                SideTab::Markup => {
                    let mut edit_state = tab.edit;
                    edit_state.dirty |= fill.has_uncommitted(tab.id);
                    match markup.sidebar(ui, p, tab.id, &tab.annots, edit_state) {
                        Some(SidebarAction::Jump { page, top }) => {
                            let y0 = tab.doc().and_then(|d| d.sizes.get(page)).map_or(0.0, |s| s.y0);
                            tab.leap_to(page, Some((top - y0 - 24.0).max(0.0)));
                        }
                        Some(SidebarAction::Edit(edit)) => {
                            if matches!(edit, Edit::Save)
                                && let Some(fill_edit) = fill.flush_for(tab.id)
                            {
                                worker.edit(tab.id, fill_edit);
                            }
                            worker.edit(tab.id, edit);
                        }
                        None => {}
                    }
                }
                SideTab::Contents => external_url = contents_ui(ui, p, tab, focus_filter),
                SideTab::Info => info_actions = info_ui(ui, p, tab, cached_pages, tex_bytes, open_tabs),
            }
        }

        for action in info_actions {
            match action {
                InfoAction::ResetForm => {
                    let id = self.tabs[index].id;
                    self.worker.edit(id, Edit::ResetForm);
                }
                InfoAction::Rotate(delta) => {
                    let page = self.tabs[index].current_page;
                    if let Some(doc) = self.tabs[index].doc_mut() {
                        doc.rotate_view_page(page, delta);
                    }
                }
                InfoAction::RotateAll(delta) => {
                    if let Some(doc) = self.tabs[index].doc_mut() {
                        doc.rotate_view_all(delta);
                    }
                }
                InfoAction::ResetRotation => {
                    if let Some(doc) = self.tabs[index].doc_mut() {
                        doc.reset_view_rotation();
                    }
                }
                InfoAction::ApplyRotation => {
                    self.commit_view_rotation(index, false);
                }
                InfoAction::SaveRotation => {
                    self.commit_view_rotation(index, true);
                }
            }
        }

        if let Some(url) = external_url
            && let Err(err) = links::open_external(&url)
        {
            self.toast(ui.ctx(), format!("Error: {err}"));
        }
    }
}

/// Filterable document outline tree. Returns an external URL if the user clicked one.
fn contents_ui(ui: &mut egui::Ui, p: &Palette, tab: &mut Tab, focus_filter: &mut bool) -> Option<String> {
    let active = tab.active_outline();
    let doc = tab.doc()?;
    if doc.outline.is_empty() {
        ui.add_space(12.0);
        ui.label(RichText::new("This document has no outline.").color(p.faint));
        return None;
    }

    // Automatically expand and scroll to reveal the active section when reading moves into a new one.
    if active != tab.last_active_outline {
        let ancestors: Vec<usize> = active.map(|a| doc.ancestors(a).collect()).unwrap_or_default();
        tab.last_active_outline = active;
        tab.expanded.extend(ancestors);
        tab.scroll_outline_to_active = true;
    }

    let field = widgets::search_field(ui, &mut tab.filter, "Filter contents");
    if std::mem::take(focus_filter) {
        field.request_focus();
    }
    let enter_pressed = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
    ui.add_space(4.0);

    let scroll_to_active = std::mem::take(&mut tab.scroll_outline_to_active);
    let doc = tab.doc()?;
    let filter = tab.filter.trim().to_lowercase();
    let visible: Vec<usize> = if filter.is_empty() {
        (0..doc.outline.len()).filter(|&i| doc.ancestors(i).all(|a| tab.expanded.contains(&a))).collect()
    } else {
        (0..doc.outline.len()).filter(|&i| doc.titles_lower[i].contains(&filter)).collect()
    };

    let mut area = egui::ScrollArea::vertical().auto_shrink(false).id_salt(("tree", tab.id));
    if scroll_to_active
        && filter.is_empty()
        && let Some(row) = active.and_then(|a| visible.iter().position(|&i| i == a))
    {
        let target_y = row as f32 * TREE_ROW_H - ui.available_height() * 0.35;
        area = area.vertical_scroll_offset(target_y.max(0.0));
    }

    let mut jump_target = None;
    let mut external_url = None;
    let mut toggle_node = None;

    // Pressing Enter in the filter jumps directly to the first matching outline item.
    if enter_pressed
        && !filter.is_empty()
        && let Some(item) = visible.first().map(|&i| &doc.outline[i])
    {
        if let Some(page) = item.page {
            jump_target = Some((page, item.top));
        } else if let Some(uri) = &item.uri {
            external_url = Some(uri.clone());
        }
    }

    area.show_rows(ui, TREE_ROW_H, visible.len(), |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for &item_idx in &visible[range] {
            let item = &doc.outline[item_idx];
            let (row, chevron) = TreeRow {
                title: &item.title,
                depth: if filter.is_empty() { item.depth } else { 0 },
                page: item.page,
                has_children: filter.is_empty() && doc.has_children[item_idx],
                expanded: tab.expanded.contains(&item_idx),
                active: active == Some(item_idx),
            }
            .show(ui);

            if chevron.is_some_and(|c| c.clicked()) {
                toggle_node = Some(item_idx);
            } else if row.clicked() {
                if let Some(page) = item.page {
                    jump_target = Some((page, item.top));
                } else if let Some(uri) = &item.uri {
                    external_url = Some(uri.clone());
                }
                if doc.has_children[item_idx] && !tab.expanded.contains(&item_idx) {
                    toggle_node = Some(item_idx);
                }
            }
        }
    });

    if let Some(item_idx) = toggle_node
        && !tab.expanded.remove(&item_idx)
    {
        tab.expanded.insert(item_idx);
    }
    if let Some((page, top)) = jump_target {
        tab.leap_to(page, top);
    }
    external_url
}

fn info_ui(ui: &mut egui::Ui, p: &Palette, tab: &Tab, cached_pages: usize, tex_bytes: usize, open_tabs: usize) -> Vec<InfoAction> {
    let mut actions = Vec::new();
    let Some(doc) = tab.doc() else { return actions };
    let meta = &doc.meta;
    let first_page_size = doc.sizes.first().map(|s| {
        format!(
            "{:.0} × {:.0} pt  ·  {:.0} × {:.0} mm",
            s.width,
            s.height,
            s.width / 72.0 * 25.4,
            s.height / 72.0 * 25.4,
        )
    });

    // Render a titled metadata section, omitting empty rows and entirely empty sections.
    let section = |ui: &mut egui::Ui, title: &str, rows: &[(&str, &str)]| {
        if rows.iter().all(|(_, val)| val.is_empty()) {
            return;
        }
        ui.add_space(14.0);
        widgets::section_heading(ui, p, title);
        ui.add_space(2.0);
        for (key, value) in rows.iter().filter(|(_, val)| !val.is_empty()) {
            ui.add_space(6.0);
            ui.label(RichText::new(*key).font(theme::mono(11.0)).color(p.muted));
            ui.add(egui::Label::new(RichText::new(*value).color(p.text)).wrap());
        }
    };

    egui::ScrollArea::vertical().auto_shrink(false).id_salt("info").show(ui, |ui| {
        ui.add_space(-8.0);
        ui.spacing_mut().item_spacing.y = 2.0;

        let created = format_pdf_date(&meta.creation_date);
        let modified = format_pdf_date(&meta.mod_date);
        let file_size = match meta.file_size {
            n if n < 1_000_000 => format!("{:.0} KB", (n as f64 / 1e3).max(1.0)),
            n => format!("{:.1} MB", n as f64 / 1e6),
        };
        let pages = meta.page_count.to_string();
        let name = tab.name();

        section(
            ui,
            "Document",
            &[("Title", &meta.title), ("Author", &meta.author), ("Subject", &meta.subject), ("Keywords", &meta.keywords)],
        );
        section(
            ui,
            "File",
            &[
                ("Name", &name),
                ("Size", &file_size),
                ("Pages", &pages),
                ("Page size", first_page_size.as_deref().unwrap_or("")),
                ("Format", &meta.format),
                ("Encryption", &meta.encryption),
            ],
        );

        // Form field summary and reset button.
        let fillable: Vec<_> = tab.fields.iter().filter(|f| !f.read_only && f.kind != FieldKind::Other).collect();
        if !fillable.is_empty() {
            let filled = fillable
                .iter()
                .filter(|f| if f.on_state.is_some() { f.is_on() } else { !f.value.is_empty() })
                .count();
            section(ui, "Form", &[("Fields", &format!("{} fields · {filled} filled", fillable.len()))]);
            ui.add_space(6.0);
            let undo_hint = keys::primary(Cmd::Undo).map(|k| format!(" (undo with {k})")).unwrap_or_default();
            if widgets::small_button(ui, "Reset form", false)
                .on_hover_text(format!("Clear every field{undo_hint}"))
                .clicked()
            {
                actions.push(InfoAction::ResetForm);
            }
        }

        // Rotation: viewer-only preview first, then optionally committing to the PDF.
        ui.add_space(14.0);
        widgets::section_heading(ui, p, "Rotation");
        ui.add_space(4.0);
        let rotation = doc.view_rotation(tab.current_page);
        let orientation = if rotation == 0 { "upright".to_owned() } else { format!("{rotation}° clockwise") };
        ui.label(RichText::new(format!("Page {} · {orientation}", tab.current_page + 1)).font(theme::mono(11.0)).color(p.muted));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(RichText::new("Page").font(theme::mono(11.0)).color(p.muted));
            if widgets::icon_button(ui, Icon::RotateCcw, &format!("Rotate page counter-clockwise  {}", keys::hint(Cmd::RotateCcw))).clicked() {
                actions.push(InfoAction::Rotate(-90));
            }
            if widgets::icon_button(ui, Icon::RotateCw, &format!("Rotate page clockwise  {}", keys::hint(Cmd::RotateCw))).clicked() {
                actions.push(InfoAction::Rotate(90));
            }
            ui.add_space(8.0);
            ui.label(RichText::new("All").font(theme::mono(11.0)).color(p.muted));
            if widgets::icon_button(ui, Icon::RotateCcw, &format!("Rotate all pages counter-clockwise  {}", keys::hint(Cmd::RotateAllCcw))).clicked() {
                actions.push(InfoAction::RotateAll(-90));
            }
            if widgets::icon_button(ui, Icon::RotateCw, &format!("Rotate all pages clockwise  {}", keys::hint(Cmd::RotateAllCw))).clicked() {
                actions.push(InfoAction::RotateAll(90));
            }
        });
        if doc.has_view_rotation() {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if widgets::small_button(ui, "Reset", false).on_hover_text("Show the PDF's own orientation again").clicked() {
                    actions.push(InfoAction::ResetRotation);
                }
                if widgets::small_button(ui, "Apply", false)
                    .on_hover_text("Make the rotation a real PDF edit (undoable), without saving yet")
                    .clicked()
                {
                    actions.push(InfoAction::ApplyRotation);
                }
                if widgets::small_button(ui, "Apply & save", true)
                    .on_hover_text(format!("Apply rotation & save  {}", keys::hint(Cmd::SaveRotation)))
                    .clicked()
                {
                    actions.push(InfoAction::SaveRotation);
                }
            });
        }

        section(
            ui,
            "History",
            &[("Created", &created), ("Modified", &modified), ("Creator", &meta.creator), ("Producer", &meta.producer)],
        );

        let set_markers: Vec<String> = tab
            .markers
            .iter()
            .enumerate()
            .filter_map(|(digit, slot)| slot.map(|(page, _)| format!("{digit} → p. {}", page + 1)))
            .collect();
        let markers_text = if set_markers.is_empty() { "None yet".to_owned() } else { set_markers.join("   ") };
        let markers_hint = format!(
            "{} sets · {} jumps",
            keys::primary(Cmd::SetMarker(0)).unwrap_or_else(|| "—".into()),
            keys::primary(Cmd::GotoMarker(0)).unwrap_or_else(|| "—".into()),
        );
        section(ui, "Markers", &[(&markers_hint, &markers_text)]);

        let held = format!("{cached_pages}  ·  {:.1} MB", tex_bytes as f64 / 1e6);
        let tabs_note = format!("{open_tabs}  (only the active one holds pages)");
        section(ui, "Memory", &[("Rendered pages held", &held), ("Open tabs", &tabs_note)]);
        ui.add_space(12.0);
    });

    actions
}

/// Format PDF date strings like `D:20251017084740Z` into `2025-10-17 08:47`.
fn format_pdf_date(raw: &str) -> String {
    let digits = raw.trim_start_matches("D:");
    if digits.len() >= 12 && digits[..12].bytes().all(|b| b.is_ascii_digit()) {
        format!("{}-{}-{} {}:{}", &digits[0..4], &digits[4..6], &digits[6..8], &digits[8..10], &digits[10..12])
    } else {
        raw.to_owned()
    }
}
