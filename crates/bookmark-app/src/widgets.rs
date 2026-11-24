//! Small custom controls that make up Bookmark's chrome.
//!
//! They sense clicks but are never keyboard-focusable (`Sense::CLICK`, not
//! `Sense::click()`): Bookmark has its own keyboard system, and a focused
//! button would otherwise be "clicked" again by a later Enter or Space.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, Frame, Margin, Response, Sense, Stroke, StrokeKind, TextEdit, Ui,
    vec2,
};

use crate::icons::{self, Icon};
use crate::keys::{Cmd, hint};
use crate::theme::{self, Palette, RADIUS_CTRL};

/// A square, flat icon button: muted at rest, soft fill on hover.
pub fn icon_button(ui: &mut Ui, icon: Icon, tip: &str) -> Response {
    icon_impl(ui, icon, false, || tip.to_owned())
}

/// Icon button for a command; its tooltip lists the command's shortcuts.
/// `on` draws it pressed (for toggles such as fit width).
pub fn cmd_button(ui: &mut Ui, icon: Icon, label: &str, cmd: Cmd, on: bool) -> Response {
    icon_impl(ui, icon, on, || format!("{label}  {}", hint(cmd)))
}

/// `tip` is only built when the button is hovered, not every frame.
fn icon_impl(ui: &mut Ui, icon: Icon, on: bool, tip: impl FnOnce() -> String) -> Response {
    let p = theme::palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::CLICK);
    let resp = if resp.hovered() { resp.on_hover_text(tip()) } else { resp };
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let bg = if resp.is_pointer_button_down_on() || on {
            p.selected
        } else if resp.hovered() {
            p.hover
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, p.r(RADIUS_CTRL), bg);
        let fg = if !enabled {
            p.faint
        } else if resp.hovered() || on {
            p.text
        } else {
            p.muted
        };
        icons::paint(ui.painter(), icon, icons::square(rect.center(), 15.0), fg);
    }
    resp
}

/// Text button. `primary` gets the accent fill; otherwise it is a ghost button.
pub fn button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    button_sized(ui, label, primary, 28.0, 12.0)
}

/// Compact text button, as tall as an icon button, for toolbars and strips.
pub fn small_button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    button_sized(ui, label, primary, 26.0, 10.0)
}

/// Accent-tinted pill button for the title bar's update indicator.
/// Never takes keyboard focus (`Sense::CLICK`), matching Bookmark's other chrome.
pub fn update_button(ui: &mut Ui, label: &str, spinning: bool, tip: &str) -> Response {
    let p = theme::palette(ui.ctx());
    let font = theme::medium(11.5);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
    let icon_w = 13.0;
    let gap = 6.0;
    let pad = 9.0;
    let size = vec2(pad + icon_w + gap + galley.size().x + pad, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::CLICK);
    let resp = if resp.hovered() && !tip.is_empty() { resp.on_hover_text(tip) } else { resp };
    let enabled = ui.is_enabled();
    let resp = resp.on_hover_cursor(if enabled && !spinning { CursorIcon::PointingHand } else { CursorIcon::Default });
    if ui.is_rect_visible(rect) {
        let bg = if spinning {
            p.accent.gamma_multiply(0.14)
        } else if resp.is_pointer_button_down_on() && enabled {
            p.accent.gamma_multiply(0.32)
        } else if resp.hovered() && enabled {
            p.accent.gamma_multiply(0.24)
        } else {
            p.accent.gamma_multiply(0.16)
        };
        let stroke = Stroke::new(1.0, p.accent.gamma_multiply(if resp.hovered() && enabled { 0.65 } else { 0.42 }));
        ui.painter().rect(rect, p.r(RADIUS_CTRL), bg, stroke, StrokeKind::Inside);
        let icon_center = egui::pos2(rect.min.x + pad + icon_w / 2.0, rect.center().y);
        if spinning {
            let t = ui.input(|i| i.time);
            icons::spinner(ui.painter(), icon_center, 5.2, t, p.accent);
            ui.ctx().request_repaint();
        } else {
            icons::paint(ui.painter(), Icon::Update, icons::square(icon_center, icon_w), p.accent);
        }
        let text_pos = egui::pos2(rect.min.x + pad + icon_w + gap, rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(text_pos, galley, p.text);
    }
    resp
}

/// `pad`: horizontal padding on each side. Text is always 12 pt.
fn button_sized(ui: &mut Ui, label: &str, primary: bool, height: f32, pad: f32) -> Response {
    let p = theme::palette(ui.ctx());
    let font = theme::mono(12.0);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
    let size = vec2(galley.size().x + 2.0 * pad, height);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::CLICK);
    let resp = resp.on_hover_cursor(if ui.is_enabled() { CursorIcon::PointingHand } else { CursorIcon::NotAllowed });
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let (bg, fg, stroke) = if primary {
            let bg = if !enabled {
                p.accent.gamma_multiply(0.4)
            } else if resp.hovered() {
                p.accent.gamma_multiply(1.1)
            } else {
                p.accent
            };
            (bg, p.accent_text, Stroke::NONE)
        } else {
            let bg = if resp.hovered() && enabled { p.hover } else { Color32::TRANSPARENT };
            (bg, if enabled { p.text } else { p.faint }, Stroke::new(1.0, p.border))
        };
        ui.painter().rect(rect, p.r(RADIUS_CTRL), bg, stroke, StrokeKind::Inside);
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, fg);
    }
    resp
}

/// A two-or-more segment switch, like the tabs at the top of the sidebar.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) {
    let p = theme::palette(ui.ctx());
    let width = ui.available_width();
    let (outer, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
    ui.painter().rect_filled(outer, p.r(RADIUS_CTRL + 1), p.hover);
    let seg_w = (outer.width() - 4.0) / options.len() as f32;
    for (i, (opt, label)) in options.iter().enumerate() {
        let r = egui::Rect::from_min_size(outer.min + vec2(2.0 + i as f32 * seg_w, 2.0), vec2(seg_w, outer.height() - 4.0));
        let resp = ui.interact(r, ui.scope_id().with(("seg", i)), Sense::CLICK).on_hover_cursor(CursorIcon::PointingHand);
        let on = *value == *opt;
        if resp.clicked() {
            *value = *opt;
        }
        if on {
            ui.painter().rect(r, p.r(RADIUS_CTRL), p.pane, Stroke::new(1.0, p.border), StrokeKind::Inside);
        }
        let fg = if on || resp.hovered() { p.text } else { p.muted };
        let font = if on { theme::medium(11.5) } else { theme::mono(11.5) };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, *label, font, fg);
    }
}

/// Search box with a leading magnifier, borderless until focused.
pub fn search_field(ui: &mut Ui, text: &mut String, hint: &str) -> Response {
    let p = theme::palette(ui.ctx());
    // The row is as tall as the text box (egui's 26 pt), so icon and text share one centre line.
    let frame = Frame::new().fill(Color32::TRANSPARENT).corner_radius(p.r(RADIUS_CTRL)).inner_margin(Margin::symmetric(8, 1));
    frame
        .show(ui, |ui| {
            let row = vec2(ui.available_width(), 26.0);
            ui.allocate_ui_with_layout(row, egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Search, r, p.muted);
                ui.add(
                    TextEdit::singleline(text)
                        .hint_text(egui::RichText::new(hint).color(p.muted))
                        .frame(Frame::NONE)
                        .align(egui::Align2::LEFT_CENTER)
                        .desired_width(f32::INFINITY),
                )
            })
            .inner
        })
        .inner
}

/// One row of the outline tree. Returns (row response, chevron response).
pub struct TreeRow<'a> {
    pub title: &'a str,
    pub depth: usize,
    pub page: Option<usize>,
    pub has_children: bool,
    pub expanded: bool,
    pub active: bool,
}

pub const TREE_ROW_H: f32 = 26.0;

impl TreeRow<'_> {
    pub fn show(self, ui: &mut Ui) -> (Response, Option<Response>) {
        let p = theme::palette(ui.ctx());
        let width = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(width, TREE_ROW_H), Sense::CLICK);
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);

        let bg = if self.active {
            p.selected
        } else if resp.hovered() {
            p.hover
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, p.r(RADIUS_CTRL), bg);

        let indent = 8.0 + self.depth as f32 * 14.0;
        let chevron_rect = egui::Rect::from_center_size(egui::pos2(rect.min.x + indent + 6.0, rect.center().y), vec2(16.0, 16.0));
        let chevron = if self.has_children {
            let c = ui
                .interact(chevron_rect.expand(3.0), resp.id.with("chevron"), Sense::CLICK)
                .on_hover_cursor(CursorIcon::PointingHand);
            let icon = if self.expanded { Icon::ChevronDown } else { Icon::ChevronRight };
            icons::paint(ui.painter(), icon, icons::square(chevron_rect.center(), 12.0), if c.hovered() { p.text } else { p.faint });
            Some(c)
        } else {
            None
        };

        // Page number, right-aligned and faint.
        let mut right = rect.max.x - 8.0;
        if let Some(pg) = self.page {
            let r = ui.painter().text(
                egui::pos2(right, rect.center().y),
                Align2::RIGHT_CENTER,
                (pg + 1).to_string(),
                theme::mono(11.0),
                if self.active { p.muted } else { p.faint },
            );
            right = r.min.x - 10.0;
        }

        let text_x = rect.min.x + indent + 18.0;
        let font = if self.depth == 0 { theme::medium(12.0) } else { theme::mono(12.0) };
        let color = if self.active || resp.hovered() {
            p.text
        } else if self.depth == 0 {
            p.text.gamma_multiply(0.92)
        } else {
            p.muted
        };
        let galley = ui.painter().layout(self.title.to_owned(), font, color, f32::INFINITY);
        let clip = egui::Rect::from_min_max(egui::pos2(text_x, rect.min.y), egui::pos2(right, rect.max.y));
        ui.painter()
            .with_clip_rect(clip)
            .galley(egui::pos2(text_x, rect.center().y - galley.size().y / 2.0), galley.clone(), color);
        // Truncated: fade out instead of a hard cut, and show the full title on hover.
        let resp = if galley.size().x > clip.width() {
            let fade = egui::Rect::from_min_max(egui::pos2(right - 18.0, rect.min.y), egui::pos2(right, rect.max.y));
            fade_right(ui, fade, if bg == Color32::TRANSPARENT { p.pane } else { bg });
            resp.on_hover_text_at_pointer(self.title)
        } else {
            resp
        };
        (resp, chevron)
    }
}

/// Soft fade to `to` across `rect`, used to end truncated text gracefully.
pub fn fade_right(ui: &Ui, rect: egui::Rect, to: Color32) {
    let mut mesh = egui::Mesh::default();
    let clear = to.gamma_multiply(0.0);
    mesh.colored_vertex(rect.left_top(), clear);
    mesh.colored_vertex(rect.right_top(), to);
    mesh.colored_vertex(rect.right_bottom(), to);
    mesh.colored_vertex(rect.left_bottom(), clear);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    ui.painter().add(mesh);
}

/// Frame for floating elements: the page pill, toasts.
pub fn floating_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.pane)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(p.r(12)))
        .inner_margin(Margin::symmetric(6, 4))
        .shadow(egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: p.shadow })
}

/// The card behind modal dialogs, and the dimmed backdrop under it.
pub fn modal_frame(p: &Palette, margin: i8) -> Frame {
    Frame::new()
        .fill(p.pane)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(p.r(14)))
        .inner_margin(Margin::same(margin))
        .shadow(egui::Shadow { offset: [0, 12], blur: 40, spread: 0, color: p.shadow })
}

pub fn backdrop(p: &Palette) -> Color32 {
    Color32::from_black_alpha(if p.dark { 120 } else { 40 })
}

/// An on/off switch. Returns true when flipped.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> bool {
    let p = theme::palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 18.0), Sense::CLICK);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if resp.clicked() {
        *on = !*on;
    }
    let t = ui.ctx().animate_bool_with_time(resp.id, *on, theme::anim(0.12) as f32);
    let track = theme::mix(p.selected, p.accent, t);
    ui.painter().rect(rect, p.r(9), track, Stroke::new(1.0, theme::mix(p.border, p.accent, t)), StrokeKind::Inside);
    let x = egui::lerp(rect.min.x + 9.0..=rect.max.x - 9.0, t);
    let knob = if p.dark { theme::mix(p.muted, p.accent_text, t) } else { Color32::WHITE };
    ui.painter().circle(egui::pos2(x, rect.center().y), 6.5, knob, Stroke::new(1.0, p.border.gamma_multiply(1.0 - t)));
    resp.clicked()
}

/// `−  12.5 pt  +`: a number nudged in steps. Returns true when changed.
pub fn stepper(ui: &mut Ui, value: &mut f32, step: f32, range: std::ops::RangeInclusive<f32>, text: impl Fn(f32) -> String) -> bool {
    let p = theme::palette(ui.ctx());
    let before = *value;
    let (lo, hi) = (*range.start(), *range.end());
    let galley = ui.painter().layout_no_wrap(text(*value), theme::medium(12.0), p.text);
    let mid_w = galley.size().x.max(ui.painter().layout_no_wrap(text(hi), theme::medium(12.0), p.text).size().x) + 16.0;
    // Measured up front, so the control is exactly its size in any layout.
    let (rect, _) = ui.allocate_exact_size(vec2(26.0 + mid_w + 26.0 + 2.0, 28.0), Sense::hover());
    ui.painter().rect(rect, p.r(RADIUS_CTRL), p.pane, Stroke::new(1.0, p.border), StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, p.text);
    let mut nudge = |r: egui::Rect, icon, tip, enabled: bool| {
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(r));
        c.add_enabled_ui(enabled, |ui| icon_button(ui, icon, tip).clicked()).inner
    };
    let less = nudge(egui::Rect::from_min_size(rect.min + vec2(1.0, 1.0), vec2(26.0, 26.0)), Icon::Minus, "Less", *value > lo);
    let more = nudge(egui::Rect::from_min_size(rect.right_top() + vec2(-27.0, 1.0), vec2(26.0, 26.0)), Icon::Plus, "More", *value < hi);
    // Snap to the step grid, so 12.5 + 1 = 13.5 but 12.3 + 1 = 13.
    for (hit, dir) in [(less, -1.0), (more, 1.0)] {
        if hit {
            *value = (((*value / step).round() + dir) * step).clamp(lo, hi);
        }
    }
    *value != before
}

/// A round colour swatch; `on` rings it. `fill` may be translucent.
pub fn swatch(ui: &mut Ui, fill: Color32, on: bool, tip: &str) -> Response {
    let p = theme::palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::CLICK);
    let resp = resp.on_hover_text(tip).on_hover_cursor(CursorIcon::PointingHand);
    if on {
        ui.painter().circle_stroke(rect.center(), 11.0, Stroke::new(1.5, p.text));
    }
    ui.painter().circle(rect.center(), 8.0, fill, Stroke::new(1.0, p.border));
    resp
}

pub fn vsep(ui: &mut Ui) {
    let p = theme::palette(ui.ctx());
    let (r, _) = ui.allocate_exact_size(vec2(9.0, 16.0), Sense::hover());
    ui.painter().vline(r.center().x, r.y_range(), Stroke::new(1.0, p.border));
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Context, Event, Key, Modifiers, RawInput, Rect, pos2};

    /// Bookmark's buttons must never take egui's keyboard focus. If they could, egui's
    /// own Tab navigation would focus one (say, the sidebar toggle) and the next Enter
    /// or Space would press it: Enter on a form field toggled the sidebar.
    #[test]
    fn buttons_never_take_keyboard_focus() {
        let ctx = Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
        // One frame: returns whether the button was clicked.
        let frame = |events: Vec<Event>| {
            let mut clicked = false;
            let input = RawInput { events, screen_rect: Some(screen), ..Default::default() };
            let mut full = ctx.run_ui(input, |ui| {
                clicked |= icon_button(ui, Icon::Sidebar, "Toggle sidebar").clicked();
                clicked |= update_button(ui, "Update available", false, "Bookmark 0.2.0").clicked();
            });
            full.textures_delta.clear();
            clicked
        };
        let key = |key| vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }];
        frame(vec![]);
        frame(key(Key::Tab)); // egui's focus navigation
        frame(vec![]);
        assert!(ctx.memory(|m| m.focused()).is_none(), "Tab can't land on the button");
        assert!(!frame(key(Key::Enter)) && !frame(key(Key::Space)), "so Enter and Space can't press it");
    }
}
