//! Shared form-layout helpers and small controls used across Preferences pages.

use eframe::egui::{self, Align, Align2, Color32, CursorIcon, Frame, Key, Layout, Margin, RichText, Sense, Stroke, StrokeKind, TextEdit, Ui, pos2, vec2};

use crate::fonts;
use crate::icons::{self, Icon};
use crate::theme::{self, Palette};
use crate::widgets;

pub(super) const RADIUS_ROW: u8 = 6;
const LABEL_WIDTH_FRACTION: f32 = 0.46;

/// A titled rounded card containing separated preference rows.
pub(super) fn group(ui: &mut Ui, p: &Palette, title: &str, body: impl FnOnce(&mut Rows)) {
    ui.add_space(14.0);
    widgets::section_heading(ui, p, title);
    ui.add_space(6.0);
    Frame::new()
        .fill(p.canvas)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(p.radius(10))
        .inner_margin(Margin::symmetric(14, 2))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            body(&mut Rows { ui, palette: *p, count: 0 });
        });
}

pub(super) struct Rows<'a> {
    ui: &'a mut Ui,
    palette: Palette,
    count: usize,
}

impl Rows<'_> {
    fn add_separator_if_needed(&mut self) {
        if self.count > 0 {
            separator(self.ui, &self.palette);
        }
        self.count += 1;
    }

    /// Standard settings row: label (with optional hint below) on the left, controls
    /// right-aligned on the right. Measures text first so the row height is exact.
    pub(super) fn row(&mut self, label: &str, hint: Option<&str>, controls: impl FnOnce(&mut Ui)) {
        self.add_separator_if_needed();
        let p = self.palette;
        let ui = &mut *self.ui;
        let width = ui.available_width();
        let wrap_w = width * LABEL_WIDTH_FRACTION;
        let label_galley = ui.painter().layout(label.to_owned(), theme::mono(12.5), p.text, wrap_w);
        let hint_galley = hint.map(|h| ui.painter().layout(h.to_owned(), theme::mono(11.0), p.faint, wrap_w));
        let text_h = label_galley.size().y + hint_galley.as_ref().map_or(0.0, |h| 2.0 + h.size().y);
        let (rect, _) = ui.allocate_exact_size(vec2(width, text_h.max(28.0) + 18.0), Sense::hover());

        let mut y = rect.center().y - text_h / 2.0;
        ui.painter().galley(pos2(rect.min.x, y), label_galley.clone(), p.text);
        y += label_galley.size().y + 2.0;
        if let Some(galley) = hint_galley {
            ui.painter().galley(pos2(rect.min.x, y), galley, p.faint);
        }

        let mut right_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)));
        right_ui.spacing_mut().item_spacing.x = 6.0;
        controls(&mut right_ui);
    }

    /// Compact single-line row with right-aligned controls (used for shortcut bindings).
    pub(super) fn row_wide(&mut self, label: &str, controls: impl FnOnce(&mut Ui)) {
        self.add_separator_if_needed();
        let p = self.palette;
        let ui = &mut *self.ui;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
        ui.painter().text(pos2(rect.min.x, rect.center().y), Align2::LEFT_CENTER, label, theme::mono(12.5), p.text);
        let mut right_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)));
        right_ui.spacing_mut().item_spacing.x = 6.0;
        controls(&mut right_ui);
    }

    /// Full-width padded block inside a group card (used for theme cards and the font list).
    pub(super) fn block(&mut self, body: impl FnOnce(&mut Ui)) {
        self.add_separator_if_needed();
        self.ui.add_space(12.0);
        body(self.ui);
        self.ui.add_space(12.0);
    }
}

pub(super) fn separator(ui: &mut Ui, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.border));
}

/// Fixed-width wrapper around [`widgets::segmented`].
pub(super) fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)], width: f32) {
    ui.allocate_ui_with_layout(vec2(width, 28.0), Layout::top_down(Align::Min), |ui| {
        widgets::segmented(ui, value, options);
    });
}

pub(super) fn text_field(ui: &mut Ui, p: &Palette, text: &mut String, hint: &str, width: f32) -> egui::Response {
    ui.add(
        TextEdit::singleline(text)
            .hint_text(RichText::new(hint).color(p.faint))
            .font(theme::mono(12.0))
            .desired_width(width)
            .frame(
                Frame::new()
                    .fill(p.pane)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(p.radius(RADIUS_ROW))
                    .inner_margin(Margin::symmetric(8, 5)),
            ),
    )
}

/// Dropdown button showing the current value with an up/down chevron.
pub(super) fn dropdown(ui: &mut Ui, p: &Palette, label: &str, open: bool) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(label.to_owned(), theme::mono(12.0), p.text);
    let size = vec2(galley.size().x + 40.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::CLICK);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let bg = if resp.hovered() || open { p.hover } else { p.pane };
    ui.painter().rect(rect, p.radius(RADIUS_ROW), bg, Stroke::new(1.0, p.border), StrokeKind::Inside);
    ui.painter().galley(pos2(rect.min.x + 10.0, rect.center().y - galley.size().y / 2.0), galley, p.text);
    let chevron = if open { Icon::ChevronUp } else { Icon::ChevronDown };
    icons::paint(ui.painter(), chevron, icons::square(pos2(rect.max.x - 16.0, rect.center().y), 12.0), p.muted);
    resp
}

/// Filterable list of installed font families. Returns the newly chosen family or file path (`""` = default).
pub(super) fn font_list(ui: &mut Ui, p: &Palette, filter: &mut String, current: &str) -> Option<String> {
    let mut picked = None;
    let field = widgets::search_field(ui, filter, "Filter fonts, or type a path to a font file");
    let typed = filter.trim().to_owned();
    if field.lost_focus()
        && ui.input(|i| i.key_pressed(Key::Enter))
        && (typed.contains('/') || typed.ends_with(".ttf") || typed.ends_with(".otf"))
    {
        picked = Some(typed.clone());
    }
    ui.add_space(4.0);

    let Some(families) = fonts::families() else {
        ui.horizontal(|ui| {
            let (spinner_rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            icons::spinner(ui.painter(), spinner_rect.center(), 6.0, ui.input(|i| i.time), p.muted);
            ui.label(RichText::new("Looking for installed fonts…").color(p.muted));
        });
        ui.ctx().request_repaint();
        return picked;
    };

    let query = typed.to_lowercase();
    // Show monospaced families first because Bookmark's UI is built around monospace type.
    let mut matches: Vec<&fonts::Family> = families
        .iter()
        .filter(|fam| query.is_empty() || fam.name.to_lowercase().contains(&query))
        .collect();
    matches.sort_by_key(|fam| !fam.monospaced);

    let mut draw_row = |ui: &mut Ui, name: &str, tag: &str, value: &str| {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::CLICK);
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        let selected = current.eq_ignore_ascii_case(value);
        let bg = if selected { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
        ui.painter().rect_filled(rect, p.radius(RADIUS_ROW), bg);
        ui.painter().text(pos2(rect.min.x + 10.0, rect.center().y), Align2::LEFT_CENTER, name, theme::mono(12.0), p.text);
        ui.painter().text(pos2(rect.max.x - 10.0, rect.center().y), Align2::RIGHT_CENTER, tag, theme::mono(10.5), p.faint);
        if resp.clicked() {
            picked = Some(value.to_owned());
        }
    };

    egui::ScrollArea::vertical().max_height(220.0).id_salt("font-list").show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        if query.is_empty() {
            draw_row(ui, "SF Mono", "default", "");
        }
        for fam in matches.iter().take(400) {
            draw_row(ui, &fam.name, if fam.monospaced { "mono" } else { "" }, &fam.name);
        }
        if matches.is_empty() {
            ui.label(RichText::new("No installed font matches.").color(p.faint));
        }
    });
    picked
}
