//! Filling in forms on the page (with the Select tool).
//!
//! Fields carry a soft tint so they're easy to spot. Clicking a text field or
//! dropdown (or tabbing onto any field) puts it in a spotlight: the page dims
//! slightly, except for a rounded box laid symmetrically over the field, and
//! the field is edited inside that box. Tab and Shift+Tab glide the box to the
//! next or previous field in reading order, scrolling it into view if needed.
//! Click outside or press Esc to leave.
//!
//! Every change goes to the worker as an [`Edit::SetField`], like annotations,
//! so it's undoable and saved with the file.

use bookmark_core::{Field, FieldKind};
use eframe::egui::{
    self, Align2, Color32, CursorIcon, Id, Key, Mesh, Modifiers, Order, Pos2, Rect, RichText, Sense, Shadow, Stroke,
    StrokeKind, TextEdit, Ui, pos2, vec2,
};

use crate::markup::{PageGeom, Request};
use crate::theme::{self, Palette, RADIUS_CTRL};
use crate::worker::{DocId, Edit};

/// Space between the field and the spotlight box, the same on all four sides.
const PAD: f32 = 5.0;
/// Corner radius of the spotlight box (and its cut-out in the dimmed page).
/// Box glide between fields, and the dim fading in or out. Quick, but not instant.
const GLIDE_SECS: f64 = 0.14;
const DIM_SECS: f32 = 0.12;
/// Ink for typed text: dark on the (always light) page, whatever the theme.
const PAGE_INK: Color32 = Color32::from_rgb(0x1d, 0x1d, 0x1f);

/// Text typed into the focused text field, before it's committed.
struct Editing {
    page: usize,
    id: i32,
    rect: [f32; 4],
    text: String,
    original: String,
    multiline: bool,
    /// Ask egui for keyboard focus on the next frame.
    grab: bool,
}

#[derive(Default)]
pub struct Fill {
    /// The spotlighted field.
    focus: Option<(DocId, i32)>,
    editing: Option<Editing>,
    /// The focused dropdown's list is open.
    choosing: bool,
    /// The box is gliding from this rect, starting at this time.
    glide: Option<(Rect, f64)>,
    /// Where the box was drawn last frame, and for which field.
    drawn: Option<(Rect, i32)>,
    /// Screen area of the open dropdown list (clicks there aren't "outside").
    list_rect: Option<Rect>,
    /// Tab presses taken from egui before it saw them (see `Viewer::raw_input_hook`):
    /// +1 for Tab, -1 for Shift+Tab.
    tabs: Vec<isize>,
}

fn editable(f: &Field) -> bool {
    !f.read_only && f.kind != FieldKind::Other
}

/// Fields in reading order: page, then top to bottom, then left to right.
fn reading_order(fields: &[Field]) -> Vec<&Field> {
    let mut order: Vec<&Field> = fields.iter().filter(|f| editable(f)).collect();
    let key = |f: &Field| (f.page, f.rect[1].round() as i64, f.rect[0].round() as i64);
    order.sort_by_key(|f| key(f));
    order
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    Rect::from_min_max(a.min.lerp(b.min, t), a.max.lerp(b.max, t))
}

impl Fill {
    /// Take plain Tab / Shift+Tab presses out of raw input for the form navigation, so
    /// egui never sees them and its own keyboard focus doesn't wander onto other
    /// widgets. Tabs with Ctrl/⌘/Alt (switching document tabs) are left alone.
    pub fn take_tabs(&mut self, events: &mut Vec<egui::Event>) {
        events.retain(|e| match e {
            egui::Event::Key { key: Key::Tab, pressed, modifiers, .. } if !modifiers.ctrl && !modifiers.command && !modifiers.alt => {
                if *pressed {
                    self.tabs.push(if modifiers.shift { -1 } else { 1 });
                }
                false
            }
            _ => true,
        });
    }

    /// Drop Tab presses nobody used this frame (another tool was active, or there's no form).
    pub fn end_frame(&mut self) {
        self.tabs.clear();
    }

    /// While a field has the spotlight, plain keys (Space, arrows, letters) belong to it.
    pub fn active(&self) -> bool {
        self.focus.is_some()
    }

    /// True if `doc` has typed text in the focused field that hasn't been sent
    /// to the worker yet.
    pub fn has_uncommitted(&self, doc: DocId) -> bool {
        self.focus.is_some_and(|(d, _)| d == doc) && self.editing.as_ref().is_some_and(|e| e.text != e.original)
    }

    /// Commit any typed text without leaving the spotlight (e.g. for ⌘S while typing).
    pub fn flush(&mut self) -> Option<(DocId, Edit)> {
        let (doc, _) = self.focus?;
        let e = self.editing.as_mut()?;
        if e.text == e.original {
            return None;
        }
        e.original = e.text.clone();
        Some((doc, Edit::SetField { page: e.page, id: e.id, value: e.text.clone() }))
    }

    /// Commit any typed text if the focused field belongs to `doc`, keeping focus.
    pub fn flush_for(&mut self, doc: DocId) -> Option<Edit> {
        if self.focus.is_some_and(|(d, _)| d == doc) {
            self.flush().map(|(_, e)| e)
        } else {
            None
        }
    }

    /// Leave the spotlight immediately, optionally returning an edit for any
    /// uncommitted text.
    pub fn leave_now(&mut self, keep: bool) -> Option<(DocId, Edit)> {
        let edit = if keep { self.flush() } else { None };
        self.editing = None;
        self.focus = None;
        self.choosing = false;
        self.glide = None;
        self.drawn = None;
        self.list_rect = None;
        edit
    }

    /// Leave the spotlight if it belongs to `doc`, optionally returning any
    /// uncommitted text edit.
    pub fn leave_for(&mut self, doc: DocId, keep: bool) -> Option<Edit> {
        if self.focus.is_some_and(|(d, _)| d == doc) {
            self.leave_now(keep).map(|(_, e)| e)
        } else {
            None
        }
    }

    /// After a full-rewrite save reopens `doc`, field xref IDs may have changed.
    /// Re-bind an active focus to the matching field, or clear it if gone.
    pub fn rebind_after_reload(&mut self, doc: DocId, fields: &[Field]) {
        let Some((d, id)) = self.focus else { return };
        if d != doc {
            return;
        }
        if let Some(e) = &mut self.editing {
            if fields.iter().any(|f| f.id == id && f.page == e.page && f.rect == e.rect) {
                return;
            }
            if let Some(f) = fields.iter().find(|f| f.page == e.page && f.rect == e.rect) {
                e.id = f.id;
                self.focus = Some((doc, f.id));
                return;
            }
            self.leave_now(false);
        } else if !fields.iter().any(|f| f.id == id) {
            self.leave_now(false);
        }
    }

    /// Tints, clicks, the spotlight and its editor, and keyboard navigation.
    /// `area` is the visible canvas.
    pub fn canvas(&mut self, ui: &mut Ui, area: Rect, pages: &[PageGeom], doc: DocId, fields: &[Field], p: &Palette) -> Vec<Request> {
        let mut out = Vec::new();
        if self.focus.is_some_and(|(d, _)| d != doc) {
            self.leave(&mut out, true); // switched tabs
        }
        if fields.is_empty() {
            return out;
        }
        let screen = |f: &Field| pages.iter().find(|g| g.page == f.page).map(|g| (g, g.rect_to_screen(f.rect)));

        // Tints and clicks.
        let mut over_field = false;
        let pointer = ui.input(|i| i.pointer.interact_pos());
        for f in fields.iter().filter(|f| editable(f)) {
            let Some((_, r)) = screen(f) else { continue };
            over_field |= pointer.is_some_and(|pos| r.contains(pos));
            let resp = ui.interact(r, Id::unique(("field", doc, f.id)), Sense::CLICK);
            let is_text = matches!(f.kind, FieldKind::Text { .. });
            let resp = resp.on_hover_cursor(if is_text { CursorIcon::Text } else { CursorIcon::PointingHand });
            let resp = if !f.label.is_empty() && resp.hovered() && self.focus.is_none() { resp.on_hover_text(&f.label) } else { resp };
            // The focused field sits in the spotlight box instead.
            if self.focus.is_none_or(|(_, id)| id != f.id) {
                let tint = if resp.hovered() { 0.16 } else { 0.08 };
                ui.painter().rect_filled(r, 2, p.accent.gamma_multiply(tint));
            }
            if resp.clicked() {
                self.click(f, doc, &mut out);
            }
        }

        // A click anywhere else leaves the spotlight.
        let in_box = |pos: Pos2| self.drawn.is_some_and(|(b, _)| b.contains(pos)) || self.list_rect.is_some_and(|l| l.contains(pos));
        if self.focus.is_some() && ui.input(|i| i.pointer.primary_pressed()) && pointer.is_some_and(|pos| !over_field && !in_box(pos)) {
            self.leave(&mut out, true);
        }

        self.keys(ui, area, doc, fields, pages, &mut out);
        self.spotlight(ui, area, fields, pages, p, &mut out);
        out
    }

    /// Mouse click on a field. Text fields and dropdowns open in the spotlight;
    /// checkboxes and radios toggle (and take the spotlight only if it's already on).
    fn click(&mut self, f: &Field, doc: DocId, out: &mut Vec<Request>) {
        match f.kind {
            FieldKind::Checkbox | FieldKind::Radio => {
                if self.focus.is_some() {
                    self.focus(f, doc, out);
                }
                toggle(f, doc, out);
            }
            _ => {
                self.focus(f, doc, out);
                self.choosing = matches!(f.kind, FieldKind::Choice { .. });
            }
        }
    }

    /// Move the spotlight to `f` (committing any typing in the previous field).
    pub fn focus(&mut self, f: &Field, doc: DocId, out: &mut Vec<Request>) {
        self.commit(out);
        self.choosing = false;
        self.focus = Some((doc, f.id));
        if let FieldKind::Text { multiline, .. } = f.kind {
            self.editing = Some(Editing { page: f.page, id: f.id, rect: f.rect, text: f.value.clone(), original: f.value.clone(), multiline, grab: true });
        }
    }

    /// Type into the focused text field (screenshots).
    pub fn type_text(&mut self, text: &str) {
        if let Some(e) = &mut self.editing {
            e.text.push_str(text);
        }
    }

    /// Open the focused dropdown's list (screenshots).
    pub fn open_choices(&mut self) {
        self.choosing = true;
    }

    /// Leave the spotlight. `keep`: commit typed text (Esc throws it away).
    fn leave(&mut self, out: &mut Vec<Request>, keep: bool) {
        if keep {
            self.commit(out);
        }
        self.editing = None;
        self.focus = None;
        self.choosing = false;
        self.glide = None;
    }

    /// Send typed text to the document, if it changed.
    fn commit(&mut self, out: &mut Vec<Request>) {
        if let (Some(e), Some((doc, _))) = (self.editing.take(), self.focus)
            && e.text != e.original
        {
            out.push(Request::Edit(doc, Edit::SetField { page: e.page, id: e.id, value: e.text }));
        }
    }

    /// Tab / Shift+Tab move between fields (Tab with nothing focused starts at the first
    /// visible one); Space toggles and Enter opens the focused field; Esc leaves.
    fn keys(&mut self, ui: &mut Ui, area: Rect, doc: DocId, fields: &[Field], pages: &[PageGeom], out: &mut Vec<Request>) {
        // Another text box (sidebar filter, page number) has the keyboard: leave it alone.
        if self.editing.is_none() && ui.ctx().text_edit_focused() {
            return;
        }
        let order = reading_order(fields);
        if order.is_empty() {
            return;
        }
        let at = self.focus.and_then(|(_, id)| order.iter().position(|f| f.id == id));
        let typing = self.editing.is_some();
        // Tab presses arrive from the input hook in the app, or as plain key events (tests).
        let (mut step, mut activate, mut esc) = (self.tabs.drain(..).sum::<isize>().signum(), false, false);
        ui.input_mut(|i| {
            if step == 0 && i.consume_key(Modifiers::SHIFT, Key::Tab) {
                step = -1;
            } else if step == 0 && i.consume_key(Modifiers::NONE, Key::Tab) {
                step = 1;
            }
            if at.is_some() && !typing && !self.choosing {
                activate = i.consume_key(Modifiers::NONE, Key::Space) || i.consume_key(Modifiers::NONE, Key::Enter);
            }
            if at.is_some() {
                esc = i.consume_key(Modifiers::NONE, Key::Escape);
            }
        });
        if esc {
            if self.choosing {
                self.choosing = false;
            } else {
                self.leave(out, false);
            }
            return;
        }
        let next = match (at, step) {
            (Some(at), s) if s != 0 => Some(order[(at as isize + s).rem_euclid(order.len() as isize) as usize]),
            (None, s) if s != 0 => {
                // Start at the first field on screen, else the first one after the view.
                let on_screen = |f: &Field| pages.iter().any(|g| g.page == f.page && area.contains_rect(g.rect_to_screen(f.rect)));
                let first_page = pages.first().map_or(0, |g| g.page);
                order.iter().copied().find(|f| on_screen(f)).or_else(|| order.iter().copied().find(|f| f.page >= first_page)).or(order.first().copied())
            }
            _ => None,
        };
        if let Some(f) = next {
            self.focus(f, doc, out);
            let visible = pages.iter().any(|g| g.page == f.page && area.shrink(PAD * 2.0).contains_rect(g.rect_to_screen(f.rect)));
            if !visible {
                out.push(Request::Reveal { page: f.page, top: f.rect[1] });
            }
        } else if activate && let Some(f) = at.map(|i| order[i]) {
            match f.kind {
                FieldKind::Checkbox | FieldKind::Radio => toggle(f, doc, out),
                FieldKind::Choice { .. } => self.choosing = true,
                _ => {}
            }
        }
    }

    /// Dim the page around the focused field, and draw the box (and editor) over it.
    fn spotlight(&mut self, ui: &mut Ui, area: Rect, fields: &[Field], pages: &[PageGeom], p: &Palette, out: &mut Vec<Request>) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        let field = self.focus.and_then(|(_, id)| fields.iter().find(|f| f.id == id));
        let target = field.and_then(|f| pages.iter().find(|g| g.page == f.page).map(|g| (f, g, g.rect_to_screen(f.rect).expand(PAD))));

        // A new field: glide from where the box was (or grow in place the first time).
        if let Some((f, _, to)) = target
            && self.drawn.is_none_or(|(_, id)| id != f.id)
        {
            let from = self.drawn.filter(|_| self.focus.is_some()).map_or(to.shrink(4.0), |(r, _)| r);
            self.glide = Some((from, now));
        }
        let boxed = target.map(|(f, g, to)| {
            let r = match self.glide {
                Some((from, t0)) => {
                    let t = ((now - t0) / GLIDE_SECS) as f32;
                    if t < 1.0 {
                        ctx.request_repaint();
                    } else {
                        self.glide = None;
                    }
                    lerp_rect(from, to, ease_out(t))
                }
                None => to,
            };
            (f, g, r)
        });

        // The dim fades in and out; while fading out it keeps the last box's shape.
        let dim = ctx.animate_bool_with_time(Id::unique("fill-dim"), boxed.is_some(), DIM_SECS);
        let hole = boxed.map(|(_, _, r)| r).or(self.drawn.map(|(r, _)| r));
        if dim > 0.0
            && let Some(hole) = hole
        {
            // Only the pages darken; the canvas around them stays as it is.
            let page_rects: Vec<Rect> = pages.iter().map(|g| g.rect.intersect(area)).collect();
            ui.painter().add(scrim(&page_rects, hole, p.r(RADIUS_CTRL + 1) as f32, p.scrim.gamma_multiply(dim)));
        }
        self.drawn = boxed.map(|(f, _, r)| (r, f.id)).or(if dim > 0.0 { self.drawn } else { None });
        self.list_rect = None;
        let Some((f, g, r)) = boxed else { return };

        // The box: a soft accent glow and ring. Text fields get the page colour and an editor inside.
        let glow = Shadow { offset: [0, 2], blur: 14, spread: 1, color: p.accent.gamma_multiply(0.35) };
        let text = matches!(f.kind, FieldKind::Text { .. });
        egui::Area::new(Id::unique("fill-box"))
            .order(Order::Foreground)
            .fixed_pos(r.min)
            .interactable(text)
            .show(&ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(r.size(), Sense::hover());
                ui.painter().add(glow.as_shape(rect, p.r(RADIUS_CTRL + 1)));
                let fill = if text { p.page_tint } else { Color32::TRANSPARENT };
                ui.painter().rect(rect, p.r(RADIUS_CTRL + 1), fill, Stroke::new(1.5, p.accent), StrokeKind::Inside);
                if let Some(e) = &mut self.editing {
                    // Inside the box exactly where the field is (PAD on every side), minus the
                    // 2 pt the PDF itself leaves before text, so typed text lines up with printed text.
                    let inner = rect.shrink(PAD).shrink2(vec2(2.0 * g.zoom, 0.0));
                    let size_pt = if f.font_size > 0.0 { f.font_size } else if e.multiline { 11.0 } else { (inner.height() / g.zoom * 0.62).clamp(8.0, 14.0) };
                    let font = egui::FontId::proportional((size_pt * g.zoom).clamp(8.0, 40.0));
                    // One-line text sits in the vertical middle of the field (the same space above and
                    // below it); multi-line text starts at the top, like any text area.
                    let (edit, align) = if e.multiline {
                        (TextEdit::multiline(&mut e.text), Align2::LEFT_TOP)
                    } else {
                        (TextEdit::singleline(&mut e.text), Align2::LEFT_CENTER)
                    };
                    // A line of text reserves room for descenders below the baseline, so centring
                    // the line box leaves capitals sitting low. Nudge it up so the letters
                    // themselves are centred (measured: 0.16 of the font size for SF Mono).
                    let lift = if e.multiline { 0.0 } else { 0.16 * font.size };
                    let resp = ui.put(
                        inner.translate(vec2(0.0, -lift)),
                        edit.font(font)
                            .text_color(PAGE_INK)
                            .frame(egui::Frame::NONE)
                            .lock_focus(true)
                            .desired_width(inner.width())
                            .margin(0.0)
                            .align(align),
                    );
                    if std::mem::take(&mut e.grab) {
                        resp.request_focus();
                    }
                    if !e.multiline && ui.input(|i| i.key_pressed(Key::Enter)) {
                        self.leave(out, true);
                    }
                }
            });

        // The open dropdown list, just under the box, as wide as it.
        if self.choosing
            && let FieldKind::Choice { options, .. } = &f.kind
        {
            let mut picked = None;
            let list = egui::Area::new(Id::unique("fill-choices")).order(Order::Foreground).fixed_pos(r.left_bottom() + vec2(0.0, 6.0));
            let resp = list.show(&ctx, |ui| {
                crate::widgets::floating_frame(p).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                    ui.set_width(r.width().max(150.0) - 8.0);
                    for opt in options {
                        let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::CLICK);
                        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                        let bg = if *opt == f.value { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
                        ui.painter().rect_filled(row, p.r(RADIUS_CTRL), bg);
                        ui.painter().text(row.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, opt, theme::mono(12.0), p.text);
                        if resp.clicked() {
                            picked = Some(opt.clone());
                        }
                    }
                    if options.is_empty() {
                        ui.label(RichText::new("No options").color(p.faint));
                    }
                });
            });
            self.list_rect = Some(resp.response.rect);
            if let Some(value) = picked {
                self.choosing = false;
                if value != f.value
                    && let Some((doc, _)) = self.focus
                {
                    out.push(Request::Edit(doc, Edit::SetField { page: f.page, id: f.id, value }));
                }
            }
        }
    }
}

/// Click on a checkbox, or on a radio that isn't on yet.
fn toggle(f: &Field, doc: DocId, out: &mut Vec<Request>) {
    let value = match f.kind {
        FieldKind::Checkbox if f.is_on() => "Off",
        FieldKind::Checkbox | FieldKind::Radio if !f.is_on() => f.on_state.as_deref().unwrap_or("Yes"),
        _ => return,
    };
    out.push(Request::Edit(doc, Edit::SetField { page: f.page, id: f.id, value: value.to_owned() }));
}

/// A translucent layer over `pages` with a rounded hole for `hole`: on each page, the four
/// bands around the hole, plus a fan in each corner between the square and the rounded corner.
fn scrim(pages: &[Rect], hole: Rect, radius: f32, color: Color32) -> Mesh {
    let mut mesh = Mesh::default();
    for &page in pages {
        let bands = [
            Rect::from_min_max(page.min, pos2(page.max.x, hole.min.y)),                         // above
            Rect::from_min_max(pos2(page.min.x, hole.max.y), page.max),                         // below
            Rect::from_min_max(pos2(page.min.x, hole.min.y), pos2(hole.min.x, hole.max.y)),     // left
            Rect::from_min_max(pos2(hole.max.x, hole.min.y), pos2(page.max.x, hole.max.y)),     // right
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
    const STEPS: u32 = 8;
    for (corner, centre, start) in corners {
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(corner, color);
        for i in 0..=STEPS {
            let a = start + std::f32::consts::FRAC_PI_2 * i as f32 / STEPS as f32;
            mesh.colored_vertex(centre + vec2(a.cos(), a.sin()) * r, color);
        }
        for i in 0..STEPS {
            mesh.add_triangle(base, base + 1 + i, base + 2 + i);
        }
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(id: i32, kind: FieldKind, value: &str, on: Option<&str>) -> Field {
        Field { id, page: 0, kind, rect: [0.0; 4], name: format!("f{id}"), label: String::new(), value: value.into(), on_state: on.map(Into::into), read_only: false, required: false, font_size: 0.0 }
    }

    fn sets(out: &[Request]) -> Vec<String> {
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
        fill.click(&field(1, FieldKind::Checkbox, "Off", Some("Yes")), 7, &mut out);
        fill.click(&field(1, FieldKind::Checkbox, "Yes", Some("Yes")), 7, &mut out);
        fill.click(&field(2, FieldKind::Radio, "Off", Some("M")), 7, &mut out);
        fill.click(&field(3, FieldKind::Radio, "L", Some("L")), 7, &mut out); // already on: no change
        assert_eq!(sets(&out), ["Yes", "Off", "M"]);
        assert!(!fill.active(), "toggling with the mouse doesn't start the spotlight");
    }

    #[test]
    fn typed_text_is_sent_only_when_it_changed() {
        let mut fill = Fill::default();
        let mut out = Vec::new();
        let text = FieldKind::Text { multiline: false, password: false };
        fill.click(&field(1, text.clone(), "Ada", None), 7, &mut out);
        assert!(fill.active());
        fill.commit(&mut out); // untouched
        assert!(out.is_empty());
        fill.click(&field(1, text, "Ada", None), 7, &mut out);
        fill.editing.as_mut().unwrap().text.push_str(" Lovelace");
        fill.leave(&mut out, true);
        assert_eq!(sets(&out), ["Ada Lovelace"]);
        assert!(!fill.active());
    }

    #[test]
    fn escape_throws_typing_away() {
        let mut fill = Fill::default();
        let mut out = Vec::new();
        fill.click(&field(1, FieldKind::Text { multiline: false, password: false }, "", None), 7, &mut out);
        fill.editing.as_mut().unwrap().text.push_str("oops");
        fill.leave(&mut out, false);
        assert!(out.is_empty());
    }

    /// Drive the real canvas with key events: Tab from nothing, typing, Tab onwards
    /// (committing), Shift+Tab back, Esc out; and a field off screen gets revealed.
    #[test]
    fn keyboard_flow_through_a_form() {
        use eframe::egui::{Context, Event, RawInput};
        let text = || FieldKind::Text { multiline: false, password: false };
        let mut name = field(1, text(), "", None);
        let mut email = field(2, text(), "", None);
        let mut far = field(3, text(), "", None);
        name.rect = [100.0, 100.0, 300.0, 120.0];
        email.rect = [100.0, 140.0, 300.0, 160.0];
        far.rect = [100.0, 5000.0, 300.0, 5020.0]; // well below the visible area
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
            vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }, Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers }]
        };

        frame(&mut fill, key(Key::Tab, Modifiers::NONE));
        assert_eq!(fill.focus, Some((7, 1)), "Tab with nothing focused starts at the first field");
        frame(&mut fill, vec![]); // the editor grabs the keyboard
        frame(&mut fill, vec![Event::Text("Ada".into())]);
        let out = frame(&mut fill, key(Key::Tab, Modifiers::NONE));
        assert_eq!(sets(&out), ["Ada"], "moving on commits what was typed");
        assert_eq!(fill.focus, Some((7, 2)));

        let out = frame(&mut fill, key(Key::Tab, Modifiers::NONE));
        assert!(out.iter().any(|r| matches!(r, Request::Reveal { page: 0, .. })), "an off-screen field is scrolled into view");
        assert_eq!(fill.focus, Some((7, 3)));

        frame(&mut fill, key(Key::Tab, Modifiers::SHIFT));
        assert_eq!(fill.focus, Some((7, 2)), "Shift+Tab goes back");
        frame(&mut fill, vec![]);
        frame(&mut fill, vec![Event::Text("typo".into())]);
        let out = frame(&mut fill, key(Key::Escape, Modifiers::NONE));
        assert!(sets(&out).is_empty(), "Esc throws the typing away");
        assert!(!fill.active());
    }

    #[test]
    fn tab_presses_are_taken_but_ctrl_tab_is_not() {
        use eframe::egui::Event;
        let k = |modifiers| Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers };
        let mut events = vec![k(Modifiers::NONE), k(Modifiers::SHIFT), k(Modifiers::CTRL), Event::Text("x".into())];
        let mut fill = Fill::default();
        fill.take_tabs(&mut events);
        assert_eq!(fill.tabs, [1, -1]);
        assert_eq!(events.len(), 2, "Ctrl+Tab (next document) and other input stay");
    }

    #[test]
    fn reading_order_is_page_then_top_then_left() {
        let mut a = field(1, FieldKind::Checkbox, "Off", Some("Yes"));
        let mut b = field(2, FieldKind::Checkbox, "Off", Some("Yes"));
        let mut c = field(3, FieldKind::Checkbox, "Off", Some("Yes"));
        (a.rect, b.rect, c.rect) = ([200.0, 100.0, 0.0, 0.0], [50.0, 100.0, 0.0, 0.0], [50.0, 50.0, 0.0, 0.0]);
        c.page = 1;
        let fields = [a, b, c];
        assert_eq!(reading_order(&fields).iter().map(|f| f.id).collect::<Vec<_>>(), [2, 1, 3]);
    }

    #[test]
    fn flush_commits_without_losing_focus_and_rebinds_after_reload() {
        let mut fill = Fill::default();
        let mut out = Vec::new();
        let mut f = field(6, FieldKind::Text { multiline: true, password: false }, "", None);
        f.rect = [10.0, 20.0, 200.0, 80.0];

        fill.click(&f, 7, &mut out);
        assert!(!fill.has_uncommitted(7));
        fill.type_text("Hello");
        assert!(fill.has_uncommitted(7));

        // ⌘S flushes the edit while keeping the field focused.
        let Some((doc, Edit::SetField { id, value, .. })) = fill.flush() else { panic!("expected flushed edit") };
        assert_eq!((doc, id, value.as_str()), (7, 6, "Hello"));
        assert!(fill.active());
        assert!(!fill.has_uncommitted(7));
        assert!(fill.flush().is_none(), "second flush without new typing is a no-op");

        // Full-rewrite save changes xref ID from 6 to 42; rebinding keeps edits targeting the new ID.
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
}
