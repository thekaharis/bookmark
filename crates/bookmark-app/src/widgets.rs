//! Reusable UI controls and chrome primitives for Bookmark.
//!
//! All buttons sense clicks without taking keyboard focus (`Sense::CLICK`, not
//! `Sense::click()`): Bookmark has its own keyboard system, and a focused button
//! would otherwise be re-triggered by a later Enter or Space press.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, Frame, Id, Layout, Margin, Response, RichText, Sense,
    Stroke, StrokeKind, TextEdit, Ui, vec2,
};

use crate::icons::{self, Icon};
use crate::keys::{Cmd, hint};
use crate::theme::{self, Palette, RADIUS_CTRL};

/// A square, flat icon button: muted at rest, soft fill on hover.
pub fn icon_button(ui: &mut Ui, icon: Icon, tip: &str) -> Response {
    icon_button_inner(ui, icon, false, || tip.to_owned())
}

/// Icon button bound to a command; its tooltip lists the command's shortcuts.
/// `active` draws it toggled on (e.g. fit width).
pub fn cmd_button(ui: &mut Ui, icon: Icon, label: &str, cmd: Cmd, active: bool) -> Response {
    icon_button_inner(ui, icon, active, || format!("{label}  {}", hint(cmd)))
}

/// Shared implementation for icon buttons; `build_tip` runs only when hovered.
fn icon_button_inner(ui: &mut Ui, icon: Icon, active: bool, build_tip: impl FnOnce() -> String) -> Response {
    let p = theme::palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::CLICK);
    let resp = if resp.hovered() { resp.on_hover_text(build_tip()) } else { resp };
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let bg = if resp.is_pointer_button_down_on() || active {
            p.selected
        } else if resp.hovered() {
            p.hover
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, p.radius(RADIUS_CTRL), bg);
        let fg = if !enabled {
            p.faint
        } else if resp.hovered() || active {
            p.text
        } else {
            p.muted
        };
        icons::paint(ui.painter(), icon, icons::square(rect.center(), 15.0), fg);
    }
    resp
}

/// Standard text button. `primary` uses the accent fill; otherwise it is a ghost button.
pub fn button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    button_sized(ui, label, primary, 28.0, 12.0)
}

/// Compact text button, matching the 26 px height of icon buttons in toolbars and strips.
pub fn small_button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    button_sized(ui, label, primary, 26.0, 10.0)
}

/// Accent-tinted pill button for the title bar's update indicator.
pub fn update_button(ui: &mut Ui, label: &str, spinning: bool, tip: &str) -> Response {
    let p = theme::palette(ui.ctx());
    let galley = ui.painter().layout_no_wrap(label.to_owned(), theme::medium(11.5), Color32::PLACEHOLDER);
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
        ui.painter().rect(rect, p.radius(RADIUS_CTRL), bg, stroke, StrokeKind::Inside);

        let icon_center = egui::pos2(rect.min.x + pad + icon_w / 2.0, rect.center().y);
        if spinning {
            let now = ui.input(|i| i.time);
            icons::spinner(ui.painter(), icon_center, 5.2, now, p.accent);
            ui.ctx().request_repaint();
        } else {
            icons::paint(ui.painter(), Icon::Update, icons::square(icon_center, icon_w), p.accent);
        }
        let text_pos = egui::pos2(rect.min.x + pad + icon_w + gap, rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(text_pos, galley, p.text);
    }
    resp
}

/// `pad_x`: horizontal padding on each side. Label text is always 12 pt monospace.
fn button_sized(ui: &mut Ui, label: &str, primary: bool, height: f32, pad_x: f32) -> Response {
    let p = theme::palette(ui.ctx());
    let galley = ui.painter().layout_no_wrap(label.to_owned(), theme::mono(12.0), Color32::PLACEHOLDER);
    let size = vec2(galley.size().x + 2.0 * pad_x, height);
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
        ui.painter().rect(rect, p.radius(RADIUS_CTRL), bg, stroke, StrokeKind::Inside);
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, fg);
    }
    resp
}

/// A multi-option segmented control, like the tabs at the top of the sidebar.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) {
    let p = theme::palette(ui.ctx());
    let width = ui.available_width();
    let (outer, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
    ui.painter().rect_filled(outer, p.radius(RADIUS_CTRL + 1), p.hover);

    let seg_w = (outer.width() - 4.0) / options.len() as f32;
    for (idx, (option, label)) in options.iter().enumerate() {
        let seg_rect = egui::Rect::from_min_size(
            outer.min + vec2(2.0 + idx as f32 * seg_w, 2.0),
            vec2(seg_w, outer.height() - 4.0),
        );
        let resp = ui
            .interact(seg_rect, ui.scope_id().with(("seg", idx)), Sense::CLICK)
            .on_hover_cursor(CursorIcon::PointingHand);
        let selected = *value == *option;
        if resp.clicked() {
            *value = *option;
        }
        if selected {
            ui.painter().rect(seg_rect, p.radius(RADIUS_CTRL), p.pane, Stroke::new(1.0, p.border), StrokeKind::Inside);
        }
        let fg = if selected || resp.hovered() { p.text } else { p.muted };
        let font = if selected { theme::medium(11.5) } else { theme::mono(11.5) };
        ui.painter().text(seg_rect.center(), Align2::CENTER_CENTER, *label, font, fg);
    }
}

/// Borderless search box with a leading magnifier icon.
pub fn search_field(ui: &mut Ui, text: &mut String, hint_text: &str) -> Response {
    let p = theme::palette(ui.ctx());
    // Match egui's 26 pt text box height so the icon and text share a single centerline.
    let frame = Frame::new()
        .fill(Color32::TRANSPARENT)
        .corner_radius(p.radius(RADIUS_CTRL))
        .inner_margin(Margin::symmetric(8, 1));
    frame
        .show(ui, |ui| {
            let row = vec2(ui.available_width(), 26.0);
            ui.allocate_ui_with_layout(row, Layout::left_to_right(Align::Center), |ui| {
                let (icon_rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Search, icon_rect, p.muted);
                ui.add(
                    TextEdit::singleline(text)
                        .hint_text(RichText::new(hint_text).color(p.muted))
                        .frame(Frame::NONE)
                        .align(Align2::LEFT_CENTER)
                        .desired_width(f32::INFINITY),
                )
            })
            .inner
        })
        .inner
}

/// One row of the document outline tree.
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
    /// Draw the row and return `(row_response, optional_chevron_response)`.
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
        ui.painter().rect_filled(rect, p.radius(RADIUS_CTRL), bg);

        let indent = 8.0 + self.depth as f32 * 14.0;
        let chevron_rect = egui::Rect::from_center_size(egui::pos2(rect.min.x + indent + 6.0, rect.center().y), vec2(16.0, 16.0));
        let chevron = if self.has_children {
            let chevron_resp = ui
                .interact(chevron_rect.expand(3.0), resp.id.with("chevron"), Sense::CLICK)
                .on_hover_cursor(CursorIcon::PointingHand);
            let icon = if self.expanded { Icon::ChevronDown } else { Icon::ChevronRight };
            let icon_color = if chevron_resp.hovered() { p.text } else { p.faint };
            icons::paint(ui.painter(), icon, icons::square(chevron_rect.center(), 12.0), icon_color);
            Some(chevron_resp)
        } else {
            None
        };

        // Page number, right-aligned in faint monospace.
        let mut text_right = rect.max.x - 8.0;
        if let Some(page) = self.page {
            let num_rect = ui.painter().text(
                egui::pos2(text_right, rect.center().y),
                Align2::RIGHT_CENTER,
                (page + 1).to_string(),
                theme::mono(11.0),
                if self.active { p.muted } else { p.faint },
            );
            text_right = num_rect.min.x - 10.0;
        }

        let text_left = rect.min.x + indent + 18.0;
        let font = if self.depth == 0 { theme::medium(12.0) } else { theme::mono(12.0) };
        let color = if self.active || resp.hovered() {
            p.text
        } else if self.depth == 0 {
            p.text.gamma_multiply(0.92)
        } else {
            p.muted
        };
        let galley = ui.painter().layout(self.title.to_owned(), font, color, f32::INFINITY);
        let clip = egui::Rect::from_min_max(egui::pos2(text_left, rect.min.y), egui::pos2(text_right, rect.max.y));
        ui.painter()
            .with_clip_rect(clip)
            .galley(egui::pos2(text_left, rect.center().y - galley.size().y / 2.0), galley.clone(), color);

        // Fade out truncated titles instead of hard-clipping, and show the full title on hover.
        let resp = if galley.size().x > clip.width() {
            let fade_rect = egui::Rect::from_min_max(egui::pos2(text_right - 18.0, rect.min.y), egui::pos2(text_right, rect.max.y));
            fade_right(ui, fade_rect, if bg == Color32::TRANSPARENT { p.pane } else { bg });
            resp.on_hover_text_at_pointer(self.title)
        } else {
            resp
        };
        (resp, chevron)
    }
}

/// Soft horizontal gradient to `to` across `rect`, used to fade out truncated text.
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

/// Elevated frame for floating chrome: the page pill, search bar, and toasts.
pub fn floating_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.pane)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(p.radius(12)))
        .inner_margin(Margin::symmetric(6, 4))
        .shadow(egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: p.shadow })
}

/// Card frame behind modal dialogs.
pub fn modal_frame(p: &Palette, margin: i8) -> Frame {
    Frame::new()
        .fill(p.pane)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(p.radius(14)))
        .inner_margin(Margin::same(margin))
        .shadow(egui::Shadow { offset: [0, 12], blur: 40, spread: 0, color: p.shadow })
}

/// Dimmed backdrop drawn behind modal dialogs.
pub fn backdrop(p: &Palette) -> Color32 {
    Color32::from_black_alpha(if p.dark { 120 } else { 40 })
}

/// Inset well container for lists and text inputs inside modals.
pub fn inset_well(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.canvas)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(p.radius(8)))
        .inner_margin(Margin::same(4))
}

/// Small uppercase section label used above groups of controls or metadata.
pub fn section_heading(ui: &mut Ui, p: &Palette, title: &str) {
    ui.label(RichText::new(title.to_uppercase()).font(theme::medium(10.5)).color(p.faint));
}

/// Standard modal dialog chrome: dimmed backdrop, rounded card, title + subtitle,
/// close button, and body. Returns `true` when the dialog should close.
pub fn titled_modal(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    subtitle: &str,
    width: f32,
    margin: i8,
    body: impl FnOnce(&mut Ui, &Palette) -> bool,
) -> bool {
    let p = theme::palette(ctx);
    let modal = egui::Modal::new(Id::unique(id))
        .frame(modal_frame(&p, margin))
        .backdrop_color(backdrop(&p));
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

/// An animated on/off toggle switch. Returns `true` when flipped.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> bool {
    let p = theme::palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 18.0), Sense::CLICK);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if resp.clicked() {
        *on = !*on;
    }
    let progress = ui.ctx().animate_bool_with_time(resp.id, *on, theme::animation_duration(0.12) as f32);
    let track = theme::mix(p.selected, p.accent, progress);
    ui.painter().rect(rect, p.radius(9), track, Stroke::new(1.0, theme::mix(p.border, p.accent, progress)), StrokeKind::Inside);
    let knob_x = egui::lerp(rect.min.x + 9.0..=rect.max.x - 9.0, progress);
    let knob = if p.dark { theme::mix(p.muted, p.accent_text, progress) } else { Color32::WHITE };
    ui.painter().circle(
        egui::pos2(knob_x, rect.center().y),
        6.5,
        knob,
        Stroke::new(1.0, p.border.gamma_multiply(1.0 - progress)),
    );
    resp.clicked()
}

/// `−  12.5 pt  +`: numeric stepper nudged in fixed increments. Returns `true` when changed.
pub fn stepper(
    ui: &mut Ui,
    value: &mut f32,
    step: f32,
    range: std::ops::RangeInclusive<f32>,
    format_value: impl Fn(f32) -> String,
) -> bool {
    let p = theme::palette(ui.ctx());
    let before = *value;
    let (min_val, max_val) = (*range.start(), *range.end());
    let galley = ui.painter().layout_no_wrap(format_value(*value), theme::medium(12.0), p.text);
    let max_label_w = ui.painter().layout_no_wrap(format_value(max_val), theme::medium(12.0), p.text).size().x;
    let center_w = galley.size().x.max(max_label_w) + 16.0;

    // Measure up front so the control takes its exact width in any layout.
    let (rect, _) = ui.allocate_exact_size(vec2(26.0 + center_w + 26.0 + 2.0, 28.0), Sense::hover());
    ui.painter().rect(rect, p.radius(RADIUS_CTRL), p.pane, Stroke::new(1.0, p.border), StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, p.text);

    let mut nudge_button = |btn_rect: egui::Rect, icon, tip, enabled: bool| {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(btn_rect));
        child.add_enabled_ui(enabled, |ui| icon_button(ui, icon, tip).clicked()).inner
    };
    let dec = nudge_button(egui::Rect::from_min_size(rect.min + vec2(1.0, 1.0), vec2(26.0, 26.0)), Icon::Minus, "Less", *value > min_val);
    let inc = nudge_button(egui::Rect::from_min_size(rect.right_top() + vec2(-27.0, 1.0), vec2(26.0, 26.0)), Icon::Plus, "More", *value < max_val);

    // Snap onto the step grid so stepping off-grid values lands cleanly.
    for (clicked, dir) in [(dec, -1.0), (inc, 1.0)] {
        if clicked {
            *value = (((*value / step).round() + dir) * step).clamp(min_val, max_val);
        }
    }
    *value != before
}

/// Round color swatch; `selected` draws a focus ring around it.
pub fn swatch(ui: &mut Ui, fill: Color32, selected: bool, tip: &str) -> Response {
    let p = theme::palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::CLICK);
    let resp = resp.on_hover_text(tip).on_hover_cursor(CursorIcon::PointingHand);
    if selected {
        ui.painter().circle_stroke(rect.center(), 11.0, Stroke::new(1.5, p.text));
    }
    ui.painter().circle(rect.center(), 8.0, fill, Stroke::new(1.0, p.border));
    resp
}

/// Hairline vertical divider for horizontal toolbars and floating pills.
pub fn vertical_separator(ui: &mut Ui) {
    let p = theme::palette(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, 16.0), Sense::hover());
    ui.painter().vline(rect.center().x, rect.y_range(), Stroke::new(1.0, p.border));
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
        frame(key(Key::Tab));
        frame(vec![]);
        assert!(ctx.memory(|m| m.focused()).is_none(), "Tab can't land on the button");
        assert!(!frame(key(Key::Enter)) && !frame(key(Key::Space)), "so Enter and Space can't press it");
    }
}
