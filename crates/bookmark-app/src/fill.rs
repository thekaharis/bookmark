//! Interactive PDF form filling on the page canvas (active with the Select tool).
//!
//! Editable fields get a subtle tint so they are easy to spot. Clicking a text
//! field or dropdown (or pressing Tab) puts it into a spotlight: the pages dim
//! slightly outside a rounded box laid symmetrically over the field, and the
//! field is edited inside that box. Tab and Shift+Tab glide the box smoothly
//! between fields in reading order, scrolling off-screen fields into view.
//!
//! Every change is dispatched to the render worker as [`Edit::SetField`], so
//! form edits are undoable and saved alongside annotations.

use bookmark_core::{Field, FieldKind};
use eframe::egui::{
    self, Align2, Color32, CursorIcon, Id, Key, Mesh, Modifiers, Order, Pos2, Rect, RichText, Sense, Shadow, Stroke,
    StrokeKind, TextEdit, Ui, pos2, vec2,
};

use crate::markup::{PageGeom, Request};
use crate::theme::{self, Palette, RADIUS_CTRL};
use crate::worker::{DocId, Edit};

/// Symmetrical padding between the PDF field bounds and the spotlight box.
const SPOTLIGHT_PAD: f32 = 5.0;
/// Animation durations for spotlight gliding and scrim fade-in/out.
const GLIDE_SECS: f64 = 0.14;
const DIM_SECS: f32 = 0.12;
/// Dark ink for typed text over the (always light) PDF page surface.
const PAGE_INK: Color32 = Color32::from_rgb(0x1d, 0x1d, 0x1f);

/// In-progress text editing buffer for the spotlighted text field.
struct EditingBuffer {
    page: usize,
    id: i32,
    rect: [f32; 4],
    text: String,
    original: String,
    multiline: bool,
    /// Request egui keyboard focus on the next frame.
    needs_focus: bool,
}

#[derive(Default)]
pub struct Fill {
    /// Currently spotlighted field `(doc_id, widget_xref_id)`.
    focus: Option<(DocId, i32)>,
    editing: Option<EditingBuffer>,
    /// True while the focused choice field's dropdown menu is open.
    dropdown_open: bool,
    /// Active box-glide animation: `(start_rect, started_at)`.
    glide: Option<(Rect, f64)>,
    /// Last rendered spotlight box `(rect, field_id)` — used to start glides and hit-test clicks.
    last_box: Option<(Rect, i32)>,
    /// Screen rectangle of the open dropdown list (so clicks inside it don't dismiss the spotlight).
    dropdown_rect: Option<Rect>,
    /// Raw Tab presses intercepted before egui sees them: `+1` for Tab, `-1` for Shift+Tab.
    pending_tabs: Vec<isize>,
}

fn is_editable(field: &Field) -> bool {
    !field.read_only && field.kind != FieldKind::Other
}

/// Sort editable fields in reading order: page, then top-to-bottom, then left-to-right.
fn fields_in_reading_order(fields: &[Field]) -> Vec<&Field> {
    let mut ordered: Vec<&Field> = fields.iter().filter(|f| is_editable(f)).collect();
    ordered.sort_by_key(|f| (f.page, f.rect[1].round() as i64, f.rect[0].round() as i64));
    ordered
}

fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    Rect::from_min_max(a.min.lerp(b.min, t), a.max.lerp(b.max, t))
}

impl Fill {
    /// Intercept plain Tab / Shift+Tab from raw input so egui's built-in focus
    /// cycling never wanders onto toolbar buttons. Tab chords with Ctrl/⌘/Alt
    /// (document tab switching) are left untouched.
    pub fn take_tabs(&mut self, events: &mut Vec<egui::Event>) {
        events.retain(|ev| match ev {
            egui::Event::Key { key: Key::Tab, pressed, modifiers, .. }
                if !modifiers.ctrl && !modifiers.command && !modifiers.alt =>
            {
                if *pressed {
                    self.pending_tabs.push(if modifiers.shift { -1 } else { 1 });
                }
                false
            }
            _ => true,
        });
    }

    /// Discard unused Tab presses at the end of a frame.
    pub fn end_frame(&mut self) {
        self.pending_tabs.clear();
    }

    /// True while a form field has the spotlight (plain keys belong to form editing).
    pub fn active(&self) -> bool {
        self.focus.is_some()
    }

    /// True if `doc` has typed text in the spotlighted field that hasn't been sent to the worker yet.
    pub fn has_uncommitted(&self, doc: DocId) -> bool {
        self.focus.is_some_and(|(d, _)| d == doc) && self.editing.as_ref().is_some_and(|e| e.text != e.original)
    }

    /// Flush uncommitted text without leaving the spotlight (e.g. pressing `⌘S` while typing).
    pub fn flush(&mut self) -> Option<(DocId, Edit)> {
        let (doc, _) = self.focus?;
        let edit = self.editing.as_mut()?;
        if edit.text == edit.original {
            return None;
        }
        edit.original = edit.text.clone();
        Some((doc, Edit::SetField { page: edit.page, id: edit.id, value: edit.text.clone() }))
    }

    /// Flush uncommitted text if the spotlight belongs to `doc`, keeping focus.
    pub fn flush_for(&mut self, doc: DocId) -> Option<Edit> {
        if self.focus.is_some_and(|(d, _)| d == doc) {
            self.flush().map(|(_, edit)| edit)
        } else {
            None
        }
    }

    /// Immediately exit the spotlight, optionally returning an edit for uncommitted text.
    pub fn leave_now(&mut self, commit: bool) -> Option<(DocId, Edit)> {
        let edit = if commit { self.flush() } else { None };
        self.editing = None;
        self.focus = None;
        self.dropdown_open = false;
        self.glide = None;
        self.last_box = None;
        self.dropdown_rect = None;
        edit
    }

    /// Exit the spotlight if it belongs to `doc`, optionally returning any uncommitted text edit.
    pub fn leave_for(&mut self, doc: DocId, commit: bool) -> Option<Edit> {
        if self.focus.is_some_and(|(d, _)| d == doc) {
            self.leave_now(commit).map(|(_, edit)| edit)
        } else {
            None
        }
    }

    /// Re-bind an active focus after a full-rewrite save assigns new PDF xref IDs.
    pub fn rebind_after_reload(&mut self, doc: DocId, fields: &[Field]) {
        let Some((focused_doc, id)) = self.focus else { return };
        if focused_doc != doc {
            return;
        }
        if let Some(edit) = &mut self.editing {
            if fields.iter().any(|f| f.id == id && f.page == edit.page && f.rect == edit.rect) {
                return;
            }
            if let Some(rebound) = fields.iter().find(|f| f.page == edit.page && f.rect == edit.rect) {
                edit.id = rebound.id;
                self.focus = Some((doc, rebound.id));
                return;
            }
            self.leave_now(false);
        } else if !fields.iter().any(|f| f.id == id) {
            self.leave_now(false);
        }
    }

    /// Draw field tints, handle clicks/keyboard navigation, and paint the spotlight overlay.
    pub fn canvas(&mut self, ui: &mut Ui, area: Rect, pages: &[PageGeom], doc: DocId, fields: &[Field], p: &Palette) -> Vec<Request> {
        let mut out = Vec::new();
        if self.focus.is_some_and(|(d, _)| d != doc) {
            self.leave(&mut out, true); // switched tabs
        }
        if fields.is_empty() {
            return out;
        }

        let mut pointer_over_field = false;
        let pointer = ui.input(|i| i.pointer.interact_pos());
        for field in fields.iter().filter(|f| is_editable(f)) {
            let Some(geom) = pages.iter().find(|g| g.page == field.page) else { continue };
            let rect = geom.rect_to_screen(field.rect);
            pointer_over_field |= pointer.is_some_and(|pos| rect.contains(pos));

            let resp = ui.interact(rect, Id::unique(("field", doc, field.id)), Sense::CLICK);
            let is_text = matches!(field.kind, FieldKind::Text { .. });
            let resp = resp.on_hover_cursor(if is_text { CursorIcon::Text } else { CursorIcon::PointingHand });
            let resp = if !field.label.is_empty() && resp.hovered() && self.focus.is_none() {
                resp.on_hover_text(&field.label)
            } else {
                resp
            };

            // Paint a soft tint on every unfocused editable field.
            if self.focus.is_none_or(|(_, id)| id != field.id) {
                let alpha = if resp.hovered() { 0.16 } else { 0.08 };
                ui.painter().rect_filled(rect, 2, p.accent.gamma_multiply(alpha));
            }
            if resp.clicked() {
                self.handle_click(field, doc, &mut out);
            }
        }

        // Clicking outside all fields, the spotlight box, and any open dropdown dismisses the spotlight.
        let in_overlay = |pos: Pos2| {
            self.last_box.is_some_and(|(box_rect, _)| box_rect.contains(pos))
                || self.dropdown_rect.is_some_and(|list_rect| list_rect.contains(pos))
        };
        if self.focus.is_some()
            && ui.input(|i| i.pointer.primary_pressed())
            && pointer.is_some_and(|pos| !pointer_over_field && !in_overlay(pos))
        {
            self.leave(&mut out, true);
        }

        self.handle_keyboard(ui, area, doc, fields, pages, &mut out);
        self.draw_spotlight(ui, area, fields, pages, p, &mut out);
        out
    }

    /// Click on a field: text fields and dropdowns open in the spotlight; checkboxes
    /// and radios toggle directly (taking spotlight only if spotlight is already open).
    fn handle_click(&mut self, field: &Field, doc: DocId, out: &mut Vec<Request>) {
        match field.kind {
            FieldKind::Checkbox | FieldKind::Radio => {
                if self.focus.is_some() {
                    self.focus(field, doc, out);
                }
                toggle_field(field, doc, out);
            }
            _ => {
                self.focus(field, doc, out);
                self.dropdown_open = matches!(field.kind, FieldKind::Choice { .. });
            }
        }
    }

    /// Move the spotlight to `field`, committing any typing in the previous field.
    pub fn focus(&mut self, field: &Field, doc: DocId, out: &mut Vec<Request>) {
        self.commit_editing(out);
        self.dropdown_open = false;
        self.focus = Some((doc, field.id));
        if let FieldKind::Text { multiline, .. } = field.kind {
            self.editing = Some(EditingBuffer {
                page: field.page,
                id: field.id,
                rect: field.rect,
                text: field.value.clone(),
                original: field.value.clone(),
                multiline,
                needs_focus: true,
            });
        }
    }

    /// Append text into the focused text field (used by the screenshot harness).
    pub fn type_text(&mut self, text: &str) {
        if let Some(edit) = &mut self.editing {
            edit.text.push_str(text);
        }
    }

    /// Open the focused choice dropdown (used by the screenshot harness).
    pub fn open_choices(&mut self) {
        self.dropdown_open = true;
    }

    fn leave(&mut self, out: &mut Vec<Request>, commit: bool) {
        if commit {
            self.commit_editing(out);
        }
        self.editing = None;
        self.focus = None;
        self.dropdown_open = false;
        self.glide = None;
    }

    fn commit_editing(&mut self, out: &mut Vec<Request>) {
        if let (Some(edit), Some((doc, _))) = (self.editing.take(), self.focus)
            && edit.text != edit.original
        {
            out.push(Request::Edit(doc, Edit::SetField { page: edit.page, id: edit.id, value: edit.text }));
        }
    }

    /// Handle Tab/Shift+Tab navigation, Space/Enter activation, and Esc dismissal.
    fn handle_keyboard(&mut self, ui: &mut Ui, area: Rect, doc: DocId, fields: &[Field], pages: &[PageGeom], out: &mut Vec<Request>) {
        // Leave other text inputs (outline filter, page jump) alone when we aren't editing a field.
        if self.editing.is_none() && ui.ctx().text_edit_focused() {
            return;
        }
        let order = fields_in_reading_order(fields);
        if order.is_empty() {
            return;
        }
        let current_idx = self.focus.and_then(|(_, id)| order.iter().position(|f| f.id == id));
        let is_typing = self.editing.is_some();

        let mut step = self.pending_tabs.drain(..).sum::<isize>().signum();
        let mut activate = false;
        let mut escape = false;
        ui.input_mut(|input| {
            if step == 0 && input.consume_key(Modifiers::SHIFT, Key::Tab) {
                step = -1;
            } else if step == 0 && input.consume_key(Modifiers::NONE, Key::Tab) {
                step = 1;
            }
            if current_idx.is_some() && !is_typing && !self.dropdown_open {
                activate = input.consume_key(Modifiers::NONE, Key::Space) || input.consume_key(Modifiers::NONE, Key::Enter);
            }
            if current_idx.is_some() {
                escape = input.consume_key(Modifiers::NONE, Key::Escape);
            }
        });

        if escape {
            if self.dropdown_open {
                self.dropdown_open = false;
            } else {
                self.leave(out, false);
            }
            return;
        }

        let target_field = match (current_idx, step) {
            (Some(idx), dir) if dir != 0 => Some(order[(idx as isize + dir).rem_euclid(order.len() as isize) as usize]),
            (None, dir) if dir != 0 => {
                // Start at the first fully visible field, else the first on/after the top visible page.
                let is_on_screen = |f: &Field| pages.iter().any(|g| g.page == f.page && area.contains_rect(g.rect_to_screen(f.rect)));
                let first_page = pages.first().map_or(0, |g| g.page);
                order
                    .iter()
                    .copied()
                    .find(|f| is_on_screen(f))
                    .or_else(|| order.iter().copied().find(|f| f.page >= first_page))
                    .or(order.first().copied())
            }
            _ => None,
        };

        if let Some(field) = target_field {
            self.focus(field, doc, out);
            let comfortable_area = area.shrink(SPOTLIGHT_PAD * 2.0);
            let is_visible = pages.iter().any(|g| g.page == field.page && comfortable_area.contains_rect(g.rect_to_screen(field.rect)));
            if !is_visible {
                out.push(Request::Reveal { page: field.page, top: field.rect[1] });
            }
        } else if activate
            && let Some(field) = current_idx.map(|idx| order[idx])
        {
            match field.kind {
                FieldKind::Checkbox | FieldKind::Radio => toggle_field(field, doc, out),
                FieldKind::Choice { .. } => self.dropdown_open = true,
                _ => {}
            }
        }
    }

    /// Dim pages outside the spotlight cutout and draw the spotlight box, inline editor, and dropdown.
    fn draw_spotlight(&mut self, ui: &mut Ui, area: Rect, fields: &[Field], pages: &[PageGeom], p: &Palette, out: &mut Vec<Request>) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        let focused_field = self.focus.and_then(|(_, id)| fields.iter().find(|f| f.id == id));
        let target = focused_field.and_then(|field| {
            pages
                .iter()
                .find(|g| g.page == field.page)
                .map(|geom| (field, geom, geom.rect_to_screen(field.rect).expand(SPOTLIGHT_PAD)))
        });

        let animated_box = self.advance_glide(&ctx, target, now);

        // Fade the dimming scrim in and out; while fading out, keep the previous cutout shape.
        let dim_opacity = ctx.animate_bool_with_time(Id::unique("fill-dim"), animated_box.is_some(), DIM_SECS);
        let cutout = animated_box.map(|(_, _, rect)| rect).or(self.last_box.map(|(rect, _)| rect));
        if dim_opacity > 0.0
            && let Some(cutout_rect) = cutout
        {
            let page_rects: Vec<Rect> = pages.iter().map(|g| g.rect.intersect(area)).collect();
            ui.painter().add(build_scrim_mesh(&page_rects, cutout_rect, p.radius(RADIUS_CTRL + 1) as f32, p.scrim.gamma_multiply(dim_opacity)));
        }

        self.last_box = animated_box.map(|(f, _, r)| (r, f.id)).or(if dim_opacity > 0.0 { self.last_box } else { None });
        self.dropdown_rect = None;
        let Some((field, geom, box_rect)) = animated_box else { return };

        self.draw_spotlight_editor(&ctx, field, geom, box_rect, p, out);
        if self.dropdown_open
            && let FieldKind::Choice { options, .. } = &field.kind
        {
            self.draw_choice_dropdown(&ctx, field, options, box_rect, p, out);
        }
    }

    fn advance_glide<'a>(
        &mut self,
        ctx: &egui::Context,
        target: Option<(&'a Field, &'a PageGeom, Rect)>,
        now: f64,
    ) -> Option<(&'a Field, &'a PageGeom, Rect)> {
        if let Some((field, _, dest)) = target
            && self.last_box.is_none_or(|(_, prev_id)| prev_id != field.id)
        {
            let start = self.last_box.filter(|_| self.focus.is_some()).map_or(dest.shrink(4.0), |(r, _)| r);
            self.glide = Some((start, now));
        }

        target.map(|(field, geom, dest)| {
            let rect = match self.glide {
                Some((start, started_at)) => {
                    let progress = ((now - started_at) / GLIDE_SECS) as f32;
                    if progress < 1.0 {
                        ctx.request_repaint();
                    } else {
                        self.glide = None;
                    }
                    lerp_rect(start, dest, ease_out_cubic(progress))
                }
                None => dest,
            };
            (field, geom, rect)
        })
    }

    fn draw_spotlight_editor(
        &mut self,
        ctx: &egui::Context,
        field: &Field,
        geom: &PageGeom,
        box_rect: Rect,
        p: &Palette,
        out: &mut Vec<Request>,
    ) {
        let glow = Shadow { offset: [0, 2], blur: 14, spread: 1, color: p.accent.gamma_multiply(0.35) };
        let is_text = matches!(field.kind, FieldKind::Text { .. });

        egui::Area::new(Id::unique("fill-box"))
            .order(Order::Foreground)
            .fixed_pos(box_rect.min)
            .interactable(is_text)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(box_rect.size(), Sense::hover());
                ui.painter().add(glow.as_shape(rect, p.radius(RADIUS_CTRL + 1)));
                let fill = if is_text { p.page_tint } else { Color32::TRANSPARENT };
                ui.painter().rect(rect, p.radius(RADIUS_CTRL + 1), fill, Stroke::new(1.5, p.accent), StrokeKind::Inside);

                if let Some(edit) = &mut self.editing {
                    // Align typed text with the PDF's own 2 pt inner left/right margin.
                    let inner = rect.shrink(SPOTLIGHT_PAD).shrink2(vec2(2.0 * geom.zoom, 0.0));
                    let size_pt = if field.font_size > 0.0 {
                        field.font_size
                    } else if edit.multiline {
                        11.0
                    } else {
                        (inner.height() / geom.zoom * 0.62).clamp(8.0, 14.0)
                    };
                    let font = egui::FontId::proportional((size_pt * geom.zoom).clamp(8.0, 40.0));
                    let (widget, align) = if edit.multiline {
                        (TextEdit::multiline(&mut edit.text), Align2::LEFT_TOP)
                    } else {
                        (TextEdit::singleline(&mut edit.text), Align2::LEFT_CENTER)
                    };
                    // Compensate for descender space so single-line capitals sit optically centered.
                    let baseline_lift = if edit.multiline { 0.0 } else { 0.16 * font.size };
                    let resp = ui.put(
                        inner.translate(vec2(0.0, -baseline_lift)),
                        widget
                            .font(font)
                            .text_color(PAGE_INK)
                            .frame(egui::Frame::NONE)
                            .lock_focus(true)
                            .desired_width(inner.width())
                            .margin(0.0)
                            .align(align),
                    );
                    if std::mem::take(&mut edit.needs_focus) {
                        resp.request_focus();
                    }
                    if !edit.multiline && ui.input(|i| i.key_pressed(Key::Enter)) {
                        self.leave(out, true);
                    }
                }
            });
    }

    fn draw_choice_dropdown(
        &mut self,
        ctx: &egui::Context,
        field: &Field,
        options: &[String],
        box_rect: Rect,
        p: &Palette,
        out: &mut Vec<Request>,
    ) {
        let mut picked = None;
        let area = egui::Area::new(Id::unique("fill-choices"))
            .order(Order::Foreground)
            .fixed_pos(box_rect.left_bottom() + vec2(0.0, 6.0));
        let resp = area.show(ctx, |ui| {
            crate::widgets::floating_frame(p).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                ui.set_width(box_rect.width().max(150.0) - 8.0);
                for option in options {
                    let (row, row_resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::CLICK);
                    let row_resp = row_resp.on_hover_cursor(CursorIcon::PointingHand);
                    let bg = if *option == field.value {
                        p.selected
                    } else if row_resp.hovered() {
                        p.hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    ui.painter().rect_filled(row, p.radius(RADIUS_CTRL), bg);
                    ui.painter().text(row.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, option, theme::mono(12.0), p.text);
                    if row_resp.clicked() {
                        picked = Some(option.clone());
                    }
                }
                if options.is_empty() {
                    ui.label(RichText::new("No options").color(p.faint));
                }
            });
        });

        self.dropdown_rect = Some(resp.response.rect);
        if let Some(value) = picked {
            self.dropdown_open = false;
            if value != field.value
                && let Some((doc, _)) = self.focus
            {
                out.push(Request::Edit(doc, Edit::SetField { page: field.page, id: field.id, value }));
            }
        }
    }
}

/// Toggle a checkbox, or turn on an unchecked radio button.
fn toggle_field(field: &Field, doc: DocId, out: &mut Vec<Request>) {
    let next_value = match field.kind {
        FieldKind::Checkbox if field.is_on() => "Off",
        FieldKind::Checkbox | FieldKind::Radio if !field.is_on() => field.on_state.as_deref().unwrap_or("Yes"),
        _ => return,
    };
    out.push(Request::Edit(doc, Edit::SetField { page: field.page, id: field.id, value: next_value.to_owned() }));
}

/// Build a translucent scrim covering `pages` with a rounded rectangular cutout for `hole`:
/// four axis-aligned bands around `hole`, plus four corner triangle fans bridging the
/// square cutout corners to the rounded arc.
fn build_scrim_mesh(pages: &[Rect], hole: Rect, radius: f32, color: Color32) -> Mesh {
    let mut mesh = Mesh::default();
    for &page in pages {
        let bands = [
            Rect::from_min_max(page.min, pos2(page.max.x, hole.min.y)),                     // above
            Rect::from_min_max(pos2(page.min.x, hole.max.y), page.max),                     // below
            Rect::from_min_max(pos2(page.min.x, hole.min.y), pos2(hole.min.x, hole.max.y)), // left
            Rect::from_min_max(pos2(hole.max.x, hole.min.y), pos2(page.max.x, hole.max.y)), // right
        ];
        for band in bands.map(|b| b.intersect(page)).into_iter().filter(|b| b.is_positive()) {
            mesh.add_colored_rect(band, color);
        }
    }

    let r = radius.min(hole.width() / 2.0).min(hole.height() / 2.0);
    let corners = [
        (hole.left_top(), pos2(hole.min.x + r, hole.min.y + r), std::f32::consts::PI),
        (hole.right_top(), pos2(hole.max.x - r, hole.min.y + r), 1.5 * std::f32::consts::PI),
        (hole.right_bottom(), pos2(hole.max.x - r, hole.max.y - r), 0.0),
        (hole.left_bottom(), pos2(hole.min.x + r, hole.max.y - r), 0.5 * std::f32::consts::PI),
    ];
    const ARC_STEPS: u32 = 8;
    for (outer_corner, arc_center, start_angle) in corners {
        let base_idx = mesh.vertices.len() as u32;
        mesh.colored_vertex(outer_corner, color);
        for step in 0..=ARC_STEPS {
            let angle = start_angle + std::f32::consts::FRAC_PI_2 * step as f32 / ARC_STEPS as f32;
            mesh.colored_vertex(arc_center + vec2(angle.cos(), angle.sin()) * r, color);
        }
        for step in 0..ARC_STEPS {
            mesh.add_triangle(base_idx, base_idx + 1 + step, base_idx + 2 + step);
        }
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(id: i32, kind: FieldKind, value: &str, on: Option<&str>) -> Field {
        Field {
            id,
            page: 0,
            kind,
            rect: [0.0; 4],
            name: format!("f{id}"),
            label: String::new(),
            value: value.into(),
            on_state: on.map(Into::into),
            read_only: false,
            required: false,
            font_size: 0.0,
        }
    }

    fn set_values(out: &[Request]) -> Vec<String> {
        out.iter()
            .filter_map(|r| match r {
                Request::Edit(_, Edit::SetField { value, .. }) => Some(value.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn clicks_toggle_checkboxes_and_pick_radios() {
        let mut fill = Fill::default();
        let mut out = Vec::new();
        fill.handle_click(&field(1, FieldKind::Checkbox, "Off", Some("Yes")), 7, &mut out);
        fill.handle_click(&field(1, FieldKind::Checkbox, "Yes", Some("Yes")), 7, &mut out);
        fill.handle_click(&field(2, FieldKind::Radio, "Off", Some("M")), 7, &mut out);
        fill.handle_click(&field(3, FieldKind::Radio, "L", Some("L")), 7, &mut out);
        assert_eq!(set_values(&out), ["Yes", "Off", "M"]);
        assert!(!fill.active());
    }

    #[test]
    fn typed_text_is_sent_only_when_it_changed() {
        let mut fill = Fill::default();
        let mut out = Vec::new();
        let text = FieldKind::Text { multiline: false, password: false };
        fill.handle_click(&field(1, text.clone(), "Ada", None), 7, &mut out);
        assert!(fill.active());
        fill.commit_editing(&mut out);
        assert!(out.is_empty());
        fill.handle_click(&field(1, text, "Ada", None), 7, &mut out);
        fill.editing.as_mut().unwrap().text.push_str(" Lovelace");
        fill.leave(&mut out, true);
        assert_eq!(set_values(&out), ["Ada Lovelace"]);
        assert!(!fill.active());
    }

    #[test]
    fn escape_throws_typing_away() {
        let mut fill = Fill::default();
        let mut out = Vec::new();
        fill.handle_click(&field(1, FieldKind::Text { multiline: false, password: false }, "", None), 7, &mut out);
        fill.editing.as_mut().unwrap().text.push_str("oops");
        fill.leave(&mut out, false);
        assert!(out.is_empty());
    }

    #[test]
    fn keyboard_flow_through_a_form() {
        use eframe::egui::{Context, Event, RawInput};
        let text = || FieldKind::Text { multiline: false, password: false };
        let mut name = field(1, text(), "", None);
        let mut email = field(2, text(), "", None);
        let mut far = field(3, text(), "", None);
        name.rect = [100.0, 100.0, 300.0, 120.0];
        email.rect = [100.0, 140.0, 300.0, 160.0];
        far.rect = [100.0, 5000.0, 300.0, 5020.0];
        let fields = vec![name, email, far];
        let page = PageGeom {
            page: 0,
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(612.0, 6000.0)),
            origin: (0.0, 0.0),
            zoom: 1.0,
            base_size: (612.0, 6000.0),
            view_rotation: 0,
        };
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 800.0));

        let (ctx, mut fill) = (Context::default(), Fill::default());
        let frame = |fill: &mut Fill, events: Vec<Event>| {
            let mut out = Vec::new();
            let input = RawInput { events, screen_rect: Some(area), ..Default::default() };
            let mut full = ctx.run_ui(input, |ui| out = fill.canvas(ui, area, std::slice::from_ref(&page), 7, &fields, &crate::theme::LIGHT));
            full.textures_delta.clear();
            out
        };
        let key = |key, modifiers| {
            vec![
                Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers },
                Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers },
            ]
        };

        frame(&mut fill, key(Key::Tab, Modifiers::NONE));
        assert_eq!(fill.focus, Some((7, 1)));
        frame(&mut fill, vec![]);
        frame(&mut fill, vec![Event::Text("Ada".into())]);
        let out = frame(&mut fill, key(Key::Tab, Modifiers::NONE));
        assert_eq!(set_values(&out), ["Ada"]);
        assert_eq!(fill.focus, Some((7, 2)));

        let out = frame(&mut fill, key(Key::Tab, Modifiers::NONE));
        assert!(out.iter().any(|r| matches!(r, Request::Reveal { page: 0, .. })));
        assert_eq!(fill.focus, Some((7, 3)));

        frame(&mut fill, key(Key::Tab, Modifiers::SHIFT));
        assert_eq!(fill.focus, Some((7, 2)));
        frame(&mut fill, vec![]);
        frame(&mut fill, vec![Event::Text("typo".into())]);
        let out = frame(&mut fill, key(Key::Escape, Modifiers::NONE));
        assert!(set_values(&out).is_empty());
        assert!(!fill.active());
    }

    #[test]
    fn tab_presses_are_taken_but_ctrl_tab_is_not() {
        use eframe::egui::Event;
        let k = |modifiers| Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers };
        let mut events = vec![k(Modifiers::NONE), k(Modifiers::SHIFT), k(Modifiers::CTRL), Event::Text("x".into())];
        let mut fill = Fill::default();
        fill.take_tabs(&mut events);
        assert_eq!(fill.pending_tabs, [1, -1]);
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn reading_order_is_page_then_top_then_left() {
        let mut a = field(1, FieldKind::Checkbox, "Off", Some("Yes"));
        let mut b = field(2, FieldKind::Checkbox, "Off", Some("Yes"));
        let mut c = field(3, FieldKind::Checkbox, "Off", Some("Yes"));
        (a.rect, b.rect, c.rect) = ([200.0, 100.0, 0.0, 0.0], [50.0, 100.0, 0.0, 0.0], [50.0, 50.0, 0.0, 0.0]);
        c.page = 1;
        let fields = [a, b, c];
        assert_eq!(fields_in_reading_order(&fields).iter().map(|f| f.id).collect::<Vec<_>>(), [2, 1, 3]);
    }

    #[test]
    fn flush_commits_without_losing_focus_and_rebinds_after_reload() {
        let mut fill = Fill::default();
        let mut out = Vec::new();
        let mut f = field(6, FieldKind::Text { multiline: true, password: false }, "", None);
        f.rect = [10.0, 20.0, 200.0, 80.0];

        fill.handle_click(&f, 7, &mut out);
        assert!(!fill.has_uncommitted(7));
        fill.type_text("Hello");
        assert!(fill.has_uncommitted(7));

        let Some((doc, Edit::SetField { id, value, .. })) = fill.flush() else { panic!("expected flushed edit") };
        assert_eq!((doc, id, value.as_str()), (7, 6, "Hello"));
        assert!(fill.active());
        assert!(!fill.has_uncommitted(7));
        assert!(fill.flush().is_none());

        let mut reloaded = f.clone();
        reloaded.id = 42;
        fill.rebind_after_reload(7, &[reloaded]);
        fill.type_text(" world");
        assert!(fill.has_uncommitted(7));
        let Some((doc, Edit::SetField { id, value, .. })) = fill.leave_now(true) else { panic!("expected final edit") };
        assert_eq!((doc, id, value.as_str()), (7, 42, "Hello world"));
        assert!(!fill.active());
        assert!(!fill.has_uncommitted(7));
    }

    #[test]
    fn copy_cut_and_paste_in_a_text_field() {
        use eframe::egui::{Context, Event, OutputCommand, RawInput};
        let mut f = field(1, FieldKind::Text { multiline: false, password: false }, "Ada Lovelace", None);
        f.rect = [100.0, 100.0, 300.0, 120.0];
        let fields = vec![f];
        let page = PageGeom {
            page: 0,
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(612.0, 800.0)),
            origin: (0.0, 0.0),
            zoom: 1.0,
            base_size: (612.0, 800.0),
            view_rotation: 0,
        };
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 800.0));
        let (ctx, mut fill) = (Context::default(), Fill::default());
        let frame = |fill: &mut Fill, events: Vec<Event>| {
            let input = RawInput { events, screen_rect: Some(area), ..Default::default() };
            let mut full = ctx.run_ui(input, |ui| {
                fill.canvas(ui, area, std::slice::from_ref(&page), 7, &fields, &crate::theme::LIGHT);
            });
            full.textures_delta.clear();
            full.platform_output.commands
        };

        // Focus field via Tab, let TextEdit take focus, select all, and copy.
        frame(&mut fill, vec![Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        frame(&mut fill, vec![]);
        frame(&mut fill, vec![Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }]);
        let cmds = frame(&mut fill, vec![Event::Copy]);
        assert!(cmds.iter().any(|c| matches!(c, OutputCommand::CopyText(t) if t == "Ada Lovelace")), "{cmds:?}");

        // Cut removes the selected text and copies it; paste replaces it.
        let cmds = frame(&mut fill, vec![Event::Cut]);
        assert!(cmds.iter().any(|c| matches!(c, OutputCommand::CopyText(t) if t == "Ada Lovelace")), "{cmds:?}");
        assert_eq!(fill.editing.as_ref().unwrap().text, "");

        frame(&mut fill, vec![Event::Paste("Grace Hopper".into())]);
        assert_eq!(fill.editing.as_ref().unwrap().text, "Grace Hopper");
        assert!(fill.has_uncommitted(7));
    }
}
