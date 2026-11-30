//! Themes browser, miniature preview cards, and color-slot editor in Preferences.

use eframe::egui::{self, Align, Align2, Color32, CursorIcon, Frame, Id, Layout, Margin, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::config::{Appearance, Config, Mode};
use crate::icons::Icon;
use crate::theme::{self, Palette, SLOTS, ThemeSpec};
use crate::widgets;

use super::layout::{RADIUS_ROW, separator, text_field};
use super::{Change, Prefs, Target};

impl Prefs {
    pub(super) fn themes_page(&mut self, ui: &mut Ui, p: &Palette, cfg: &mut Config, changes: &mut Vec<Change>, now: f64) {
        self.selected_theme = self.selected_theme.min(cfg.themes.len() - 1);
        ui.label(
            RichText::new("A theme is a small file in the themes folder. Built-in themes can't be changed: duplicate one to make it yours.")
                .font(theme::mono(11.5))
                .color(p.muted),
        );
        ui.add_space(10.0);

        let height = ui.available_height().max(360.0);
        ui.horizontal_top(|ui| {
            // Left column: theme list + actions.
            ui.allocate_ui_with_layout(vec2(200.0, height), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for dark in [false, true] {
                    if dark {
                        ui.add_space(10.0);
                    }
                    widgets::section_heading(ui, p, if dark { "Dark" } else { "Light" });
                    ui.add_space(2.0);
                    for (idx, spec) in cfg.themes.iter().enumerate().filter(|(_, t)| t.dark == dark) {
                        if theme_row(ui, p, spec, self.selected_theme == idx).clicked() {
                            self.selected_theme = idx;
                        }
                    }
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if widgets::small_button(ui, "Duplicate", false).clicked() {
                        self.duplicate_selected_theme(cfg, changes, now);
                    }
                    if !cfg.themes[self.selected_theme].is_builtin()
                        && self.confirm_button(ui, "delete-theme", "Delete", "Really delete?", now)
                    {
                        self.delete_selected_theme(cfg, changes, now);
                    }
                });
                ui.add_space(6.0);
                if widgets::small_button(ui, "Open themes folder", false).clicked() {
                    changes.push(Change::Edit(Target::Themes));
                }
            });
            ui.add_space(18.0);

            // Right column: color-by-color editor for the selected theme.
            ui.vertical(|ui| self.draw_theme_editor(ui, p, cfg, changes, now));
        });
    }

    fn duplicate_selected_theme(&mut self, cfg: &mut Config, changes: &mut Vec<Change>, now: f64) {
        let src = &cfg.themes[self.selected_theme];
        let copy = ThemeSpec {
            name: unique_theme_name(cfg, &format!("{} copy", src.name)),
            file: None,
            ..src.clone()
        };
        cfg.themes.push(copy);
        let new_idx = cfg.themes.len() - 1;
        match cfg.save_theme(new_idx) {
            Ok(()) => {
                self.selected_theme = new_idx;
                changes.push(Change::Themes);
            }
            Err(err) => {
                cfg.themes.pop();
                self.note = Some((format!("Couldn't create the theme: {err:#}"), true, now));
            }
        }
    }

    fn delete_selected_theme(&mut self, cfg: &mut Config, changes: &mut Vec<Change>, now: f64) {
        let removed_name = cfg.themes[self.selected_theme].name.clone();
        match cfg.delete_theme(self.selected_theme) {
            Ok(()) => {
                let defaults = Appearance::default();
                let appearance = &mut cfg.settings.appearance;
                if appearance.light_theme == removed_name && !cfg.themes.iter().any(|t| t.name == removed_name) {
                    appearance.light_theme = defaults.light_theme;
                }
                if appearance.dark_theme == removed_name && !cfg.themes.iter().any(|t| t.name == removed_name) {
                    appearance.dark_theme = defaults.dark_theme;
                }
                self.selected_theme = self.selected_theme.min(cfg.themes.len() - 1);
                changes.push(Change::Themes);
                changes.push(Change::Settings);
            }
            Err(err) => self.note = Some((format!("{err:#}"), true, now)),
        }
    }

    fn draw_theme_editor(&mut self, ui: &mut Ui, p: &Palette, cfg: &mut Config, changes: &mut Vec<Change>, now: f64) {
        let idx = self.selected_theme;
        let editable = !cfg.themes[idx].is_builtin();
        let (name, dark) = (cfg.themes[idx].name.clone(), cfg.themes[idx].dark);
        let appearance = &cfg.settings.appearance;
        let in_use = if dark {
            cfg.theme(&appearance.dark_theme, true).0.name == name
        } else {
            cfg.theme(&appearance.light_theme, false).0.name == name
        };

        ui.horizontal(|ui| {
            if editable {
                let id = Id::unique(("theme-name", idx));
                let mut draft = ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_else(|| name.clone());
                let field = text_field(ui, p, &mut draft, "Name", 180.0);
                if !field.has_focus() {
                    draft = name.clone();
                }
                ui.data_mut(|d| d.insert_temp(id, draft.clone()));
                let trimmed = draft.trim();
                if field.changed() && !trimmed.is_empty() && trimmed != name {
                    if cfg.themes.iter().any(|t| t.name == trimmed) {
                        self.note = Some((format!("There's already a theme called \"{trimmed}\""), true, now));
                    } else {
                        let appearance = &mut cfg.settings.appearance;
                        for active_slot in [&mut appearance.light_theme, &mut appearance.dark_theme] {
                            if *active_slot == name {
                                *active_slot = trimmed.to_owned();
                                changes.push(Change::Settings);
                            }
                        }
                        cfg.themes[idx].name = trimmed.to_owned();
                        changes.push(Change::Theme(idx));
                    }
                }
            } else {
                ui.label(RichText::new(&name).font(theme::medium(13.0)).color(p.text));
                ui.label(RichText::new("built-in").font(theme::mono(11.0)).color(p.faint));
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if in_use {
                    let badge = if dark { "Your dark theme" } else { "Your light theme" };
                    ui.label(RichText::new(badge).font(theme::mono(11.5)).color(p.muted));
                } else {
                    let btn_label = if dark { "Use as dark theme" } else { "Use as light theme" };
                    if widgets::small_button(ui, btn_label, true).clicked() {
                        let appearance = &mut cfg.settings.appearance;
                        *(if dark { &mut appearance.dark_theme } else { &mut appearance.light_theme }) = name.clone();
                        if appearance.mode != Mode::System && (appearance.mode == Mode::Dark) != dark {
                            appearance.mode = if dark { Mode::Dark } else { Mode::Light };
                        }
                        changes.push(Change::Settings);
                    }
                }
                if editable && widgets::small_button(ui, "Open file", false).clicked() {
                    changes.push(Change::Edit(Target::Theme(idx)));
                }
            });
        });
        ui.add_space(10.0);

        let resolved_palette = cfg.themes[idx].palette();
        let mut card = Frame::new()
            .fill(p.canvas)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(p.radius(10))
            .inner_margin(Margin::symmetric(14, 6));
        card.inner_margin.bottom = 8;

        card.show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (slot_idx, slot) in SLOTS.iter().enumerate() {
                if slot_idx > 0 {
                    separator(ui, p);
                }
                let is_explicit = cfg.themes[idx].colors[slot_idx].is_some();
                ui.horizontal(|ui| {
                    ui.set_min_height(30.0);
                    ui.label(RichText::new(slot.label).color(p.text));
                    ui.label(RichText::new(slot.key).font(theme::mono(10.5)).color(p.faint));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut color = slot.get(&resolved_palette);
                        if editable
                            && is_explicit
                            && widgets::icon_button(ui, Icon::Reset, "Derive it from the theme's other colours").clicked()
                        {
                            cfg.themes[idx].colors[slot_idx] = None;
                            changes.push(Change::Theme(idx));
                        }
                        if editable {
                            let id = Id::unique(("hex", idx, slot_idx));
                            let mut buf = ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_default();
                            let field = text_field(ui, p, &mut buf, "", 92.0);
                            if !field.has_focus() {
                                buf = theme::to_hex(color);
                            } else if field.changed()
                                && let Some(parsed) = theme::parse_hex(&buf)
                            {
                                cfg.themes[idx].colors[slot_idx] = Some(parsed);
                                changes.push(Change::Theme(idx));
                            }
                            ui.data_mut(|d| d.insert_temp(id, buf));
                        } else {
                            ui.label(RichText::new(theme::to_hex(color)).font(theme::mono(11.5)).color(p.muted));
                        }
                        if !is_explicit {
                            ui.label(RichText::new("derived").font(theme::mono(10.5)).color(p.faint));
                        }
                        let chip = color_chip(ui, p, color, editable);
                        if editable {
                            egui::Popup::menu(&chip)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    if egui::color_picker::color_picker_color32(ui, &mut color, egui::color_picker::Alpha::OnlyBlend) {
                                        cfg.themes[idx].colors[slot_idx] = Some(color);
                                        changes.push(Change::Theme(idx));
                                    }
                                });
                        }
                    });
                });
            }
        });
    }
}

/// Miniature window preview card showing a theme's surfaces, text, page, and accent.
pub(super) fn theme_card(ui: &mut Ui, p: &Palette, spec: &ThemeSpec, selected: bool, accent_override: &str) -> egui::Response {
    let mut pal = spec.palette();
    if let Some(accent) = theme::parse_hex(accent_override) {
        pal.accent = accent;
    }

    let (rect, resp) = ui.allocate_exact_size(vec2(124.0, 100.0), Sense::CLICK);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let card = Rect::from_min_size(rect.min + vec2(2.0, 2.0), vec2(120.0, 72.0));
    let painter = ui.painter();

    if selected {
        painter.rect_stroke(card.expand(2.5), p.radius(10), Stroke::new(2.0, p.accent), StrokeKind::Middle);
    } else if resp.hovered() {
        painter.rect_stroke(card.expand(2.0), p.radius(10), Stroke::new(1.0, p.faint), StrokeKind::Middle);
    }
    painter.rect(card, p.radius(8), pal.base, Stroke::new(1.0, pal.border), StrokeKind::Inside);

    // Miniature sidebar pane with four outline lines (second one selected).
    let side = Rect::from_min_max(card.min + vec2(5.0, 9.0), pos2(card.min.x + 40.0, card.max.y - 5.0));
    painter.rect(side, p.radius(4), pal.pane, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    for (row_idx, (bar_w, color)) in [(22.0, pal.text), (18.0, pal.muted), (24.0, pal.muted), (14.0, pal.faint)].into_iter().enumerate() {
        let y = side.min.y + 7.0 + row_idx as f32 * 9.0;
        if row_idx == 1 {
            painter.rect_filled(Rect::from_min_size(pos2(side.min.x + 3.0, y - 3.0), vec2(side.width() - 6.0, 7.0)), 2.0, pal.selected);
        }
        painter.rect_filled(Rect::from_min_size(pos2(side.min.x + 6.0, y - 1.0), vec2(bar_w, 2.5)), 1.0, color);
    }

    // Miniature canvas + white/tinted page with four lines of ink.
    let canvas = Rect::from_min_max(pos2(side.max.x + 4.0, side.min.y), pos2(card.max.x - 5.0, side.max.y));
    painter.rect(canvas, p.radius(4), pal.canvas, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let page = Rect::from_center_size(canvas.center() + vec2(0.0, 3.0), vec2(42.0, canvas.height() - 6.0));
    painter.rect_filled(page, 1.5, pal.page_tint);
    let ink = theme::mix(Color32::from_gray(40), pal.page_tint, 0.15);
    for line_idx in 0..4 {
        let y = page.min.y + 8.0 + line_idx as f32 * 7.0;
        let line_w = if line_idx == 3 { 20.0 } else { 32.0 };
        painter.rect_filled(Rect::from_min_size(pos2(page.min.x + 5.0, y), vec2(line_w, 2.0)), 1.0, ink.gamma_multiply(0.7));
    }

    // Miniature title-bar traffic light dots and accent pill.
    for dot_idx in 0..3 {
        painter.circle_filled(pos2(card.min.x + 7.0 + dot_idx as f32 * 5.0, card.min.y + 5.0), 1.4, pal.faint);
    }
    painter.rect_filled(Rect::from_min_size(pos2(card.max.x - 22.0, card.min.y + 3.5), vec2(14.0, 3.0)), 1.5, pal.accent);

    // Theme name below the card.
    let font = if selected { theme::medium(11.5) } else { theme::mono(11.5) };
    let fg = if selected || resp.hovered() { p.text } else { p.muted };
    painter.text(pos2(card.center().x, card.max.y + 13.0), Align2::CENTER_CENTER, &spec.name, font, fg);
    resp
}

fn theme_row(ui: &mut Ui, p: &Palette, spec: &ThemeSpec, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::CLICK);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let bg = if selected { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
    ui.painter().rect_filled(rect, p.radius(RADIUS_ROW), bg);

    let pal = spec.palette();
    let dot_center = pos2(rect.min.x + 16.0, rect.center().y);
    ui.painter().circle(dot_center, 7.0, pal.base, Stroke::new(1.0, p.border));
    ui.painter().circle_filled(dot_center + vec2(2.5, 2.5), 3.0, pal.accent);

    let fg = if selected || resp.hovered() { p.text } else { p.muted };
    ui.painter().text(pos2(rect.min.x + 32.0, rect.center().y), Align2::LEFT_CENTER, &spec.name, theme::mono(12.0), fg);
    if spec.is_builtin() {
        ui.painter().text(pos2(rect.max.x - 8.0, rect.center().y), Align2::RIGHT_CENTER, "built-in", theme::mono(10.0), p.faint);
    }
    resp
}

/// Color preview chip with a checkerboard backing for translucent colors.
fn color_chip(ui: &mut Ui, p: &Palette, color: Color32, editable: bool) -> egui::Response {
    let sense = if editable { Sense::CLICK } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 20.0), sense);
    let resp = if editable {
        resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Pick a colour")
    } else {
        resp
    };
    if color.a() < 255 {
        let half = Rect::from_min_size(rect.min, rect.size() / 2.0);
        ui.painter().rect_filled(rect, p.radius(4), Color32::from_gray(200));
        ui.painter().rect_filled(half, 0.0, Color32::from_gray(150));
        ui.painter().rect_filled(half.translate(rect.size() / 2.0), 0.0, Color32::from_gray(150));
    }
    let border = if resp.hovered() { p.muted } else { p.border };
    ui.painter().rect(rect, p.radius(4), color, Stroke::new(1.0, border), StrokeKind::Inside);
    resp
}

fn unique_theme_name(cfg: &Config, base: &str) -> String {
    let mut name = base.to_owned();
    let mut suffix = 2;
    while cfg.themes.iter().any(|t| t.name == name) {
        name = format!("{base} {suffix}");
        suffix += 1;
    }
    name
}
