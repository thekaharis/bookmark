//! Highlighting, freehand drawing, erasing, and text selection: both the Markup
//! sidebar tab and interactive page-canvas input/previews.
//!
//! Tools only collect pointer input and paint live previews. Every document
//! mutation is sent to the render worker as an [`Edit`], which replies with
//! refreshed annotations and re-renders the touched page.

use std::collections::HashSet;

use bookmark_core::{Annot, Link, Point, Quad, Snap, TextSelection};
use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, Id, Key, Layout, Modifiers, Pos2, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, Ui, pos2, vec2,
};

use crate::icons::{self, Icon};
use crate::keys::{Cmd, hint};
use crate::links::{self, LinkClick};
use crate::theme::{self, Palette, RADIUS_CTRL};
use crate::widgets::{self, icon_button};
use crate::worker::{DocId, Edit, EditState, SelectRequest};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Select,
    Highlight,
    Pen,
    Eraser,
}

/// Soft highlighter colors (multiplied over the page so text stays readable).
pub const HIGHLIGHTS: [(&str, [f32; 3]); 5] = [
    ("Yellow", [1.0, 0.86, 0.36]),
    ("Green", [0.62, 0.88, 0.56]),
    ("Blue", [0.58, 0.79, 1.0]),
    ("Pink", [1.0, 0.66, 0.78]),
    ("Violet", [0.79, 0.70, 1.0]),
];

pub const INKS: [(&str, [f32; 3]); 5] = [
    ("Ink", [0.16, 0.17, 0.20]),
    ("Red", [0.84, 0.25, 0.24]),
    ("Blue", [0.20, 0.42, 0.85]),
    ("Green", [0.18, 0.58, 0.34]),
    ("Orange", [0.94, 0.55, 0.16]),
];

/// Pen stroke widths in PDF points.
pub const WIDTHS: [f32; 3] = [1.0, 2.0, 4.0];

pub struct Markup {
    pub tool: Tool,
    pub highlight: usize,
    pub ink: usize,
    pub width: usize,
    active_drag: Option<Drag>,
    /// Live highlight quads returned by the worker during a highlight drag.
    highlight_preview: Option<(DocId, usize, Vec<Quad>)>,
    pub selected: Option<(DocId, i32)>,
    /// Current text selection (Select tool) as last returned by the worker.
    pub selected_text: Option<(SelectRequest, TextSelection)>,
    /// Most recent text-selection request (stale worker responses are ignored).
    pending_text_request: Option<SelectRequest>,
    /// Anchor `(doc, (page, point))` where an active text-selection drag started.
    text_drag_anchor: Option<(DocId, (usize, Point))>,
    /// Annotation hovered on the page canvas, or hovered in the sidebar list.
    hovered_annot: Option<i32>,
    hovered_list_annot: Option<i32>,
}

impl Default for Markup {
    fn default() -> Self {
        Self {
            tool: Tool::Select,
            highlight: 0,
            ink: 0,
            width: 1,
            active_drag: None,
            highlight_preview: None,
            selected: None,
            selected_text: None,
            pending_text_request: None,
            text_drag_anchor: None,
            hovered_annot: None,
            hovered_list_annot: None,
        }
    }
}

enum Drag {
    Highlight { doc: DocId, page: usize, from: Point },
    Pen { doc: DocId, page: usize, points: Vec<Point> },
    Erase { erased_ids: HashSet<i32> },
}

/// On-screen geometry for one visible page, converting between screen and PDF page space.
pub struct PageGeom {
    pub page: usize,
    pub rect: Rect,
    /// Top-left of the PDF page box in page space (`PageSize::x0`, `PageSize::y0`).
    pub origin: Point,
    pub zoom: f32,
    /// Unrotated PDF page size `(width, height)`, before viewer-only rotation.
    pub base_size: (f32, f32),
    /// Viewer-only clockwise rotation (`0 | 90 | 180 | 270`).
    pub view_rotation: i32,
}

impl PageGeom {
    pub fn to_page(&self, screen_pos: Pos2) -> Point {
        let clamped = self.rect.clamp(screen_pos); // keep drags that leave the page on its edge
        let (sx, sy) = ((clamped.x - self.rect.min.x) / self.zoom, (clamped.y - self.rect.min.y) / self.zoom);
        let (w, h) = self.base_size;
        // Invert the clockwise viewer rotation from screen space back into PDF page space.
        let (u, v) = match self.view_rotation.rem_euclid(360) {
            90 => (sy, h - sx),
            180 => (w - sx, h - sy),
            270 => (w - sy, sx),
            _ => (sx, sy),
        };
        (self.origin.0 + u, self.origin.1 + v)
    }

    fn to_screen(&self, (x, y): Point) -> Pos2 {
        let (u, v) = (x - self.origin.0, y - self.origin.1);
        let (w, h) = self.base_size;
        let (sx, sy) = match self.view_rotation.rem_euclid(360) {
            90 => (h - v, u),
            180 => (w - u, h - v),
            270 => (v, w - u),
            _ => (u, v),
        };
        pos2(self.rect.min.x + sx * self.zoom, self.rect.min.y + sy * self.zoom)
    }

    pub fn rect_to_screen(&self, rect: [f32; 4]) -> Rect {
        // Rotating opposite corners preserves diagonal opposition, so `from_two_pos` normalizes it.
        Rect::from_two_pos(self.to_screen((rect[0], rect[1])), self.to_screen((rect[2], rect[3])))
    }
}

/// Find the page under `pos` (or the nearest page vertically) and convert `pos` into its page space.
fn nearest_page_point(pages: &[PageGeom], pos: Pos2) -> Option<(usize, Point)> {
    let vertical_dist = |g: &PageGeom| if g.rect.y_range().contains(pos.y) { 0.0 } else { (g.rect.center().y - pos.y).abs() };
    pages.iter().min_by(|a, b| vertical_dist(a).total_cmp(&vertical_dist(b))).map(|g| (g.page, g.to_page(pos)))
}

/// Requests emitted by canvas interactions for the viewer to dispatch.
pub enum Request {
    Select(SelectRequest),
    Edit(DocId, Edit),
    /// Scroll so `top` (page space) on `page` is comfortably visible.
    Reveal { page: usize, top: f32 },
    /// Auto-scroll vertically while dragging a selection past the canvas edge.
    Scroll(f32),
    /// Follow a clicked page link.
    Link(LinkClick),
}

pub enum SidebarAction {
    Jump { page: usize, top: f32 },
    Edit(Edit),
}

pub fn color32([r, g, b]: [f32; 3]) -> Color32 {
    Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

/// Find the smallest annotation on `page` within `slack` points of `(x, y)`.
fn hit_annot(annots: &[Annot], page: usize, (x, y): Point, slack: f32) -> Option<&Annot> {
    annots
        .iter()
        .filter(|a| a.page == page && x >= a.rect[0] - slack && x <= a.rect[2] + slack && y >= a.rect[1] - slack && y <= a.rect[3] + slack)
        .min_by(|a, b| rect_area(a.rect).total_cmp(&rect_area(b.rect)))
}

fn rect_area(r: [f32; 4]) -> f32 {
    (r[2] - r[0]) * (r[3] - r[1])
}

/// Ramer–Douglas–Peucker polyline simplification: drop points within `epsilon` of the chord.
fn simplify_stroke_rdp(points: &[Point], epsilon: f32) -> Vec<Point> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let (start, end) = (points[0], points[points.len() - 1]);
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    let chord_len = (dx * dx + dy * dy).sqrt().max(1e-6);
    let perp_dist = |pt: &Point| ((pt.0 - start.0) * dy - (pt.1 - start.1) * dx).abs() / chord_len;

    let (farthest_idx, max_dist) = points
        .iter()
        .enumerate()
        .skip(1)
        .take(points.len() - 2)
        .map(|(idx, pt)| (idx, perp_dist(pt)))
        .fold((0, 0.0), |best, cur| if cur.1 > best.1 { cur } else { best });

    if max_dist > epsilon {
        let mut left = simplify_stroke_rdp(&points[..=farthest_idx], epsilon);
        left.pop();
        left.extend(simplify_stroke_rdp(&points[farthest_idx..], epsilon));
        left
    } else {
        vec![start, end]
    }
}

impl Markup {
    /// Receive a worker response to a text-selection query.
    pub fn selection_arrived(&mut self, request: SelectRequest, selection: TextSelection) {
        let (doc, page) = (request.doc, request.from.0);
        if matches!(self.active_drag, Some(Drag::Highlight { doc: d, page: p, .. }) if d == doc && p == page) {
            let quads = selection.pages.into_iter().next().map(|(_, quads)| quads).unwrap_or_default();
            self.highlight_preview = Some((doc, page, quads));
        } else if self.pending_text_request == Some(request) {
            self.selected_text = Some((request, selection));
        }
    }

    pub fn selected_text(&self, doc: DocId) -> Option<&str> {
        self.selected_text
            .as_ref()
            .filter(|(req, sel)| req.doc == doc && !sel.text.is_empty())
            .map(|(_, sel)| sel.text.as_str())
    }

    pub fn clear_text(&mut self) {
        self.selected_text = None;
        self.pending_text_request = None;
        self.text_drag_anchor = None;
    }

    /// Expect a worker response for `request` (used by the screenshot harness).
    pub fn expect_text(&mut self, request: SelectRequest) {
        self.pending_text_request = Some(request);
    }

    fn request_text_selection(&mut self, request: SelectRequest, out: &mut Vec<Request>) {
        if self.pending_text_request != Some(request) {
            self.pending_text_request = Some(request);
            out.push(Request::Select(request));
        }
    }

    // ------------------------------------------------------------------ canvas

    /// Process pointer/keyboard input and draw annotation overlays on the visible pages.
    /// `links_enabled` is false while a form field is focused so typing never triggers links.
    #[allow(clippy::too_many_arguments)]
    pub fn canvas(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        pages: &[PageGeom],
        doc: DocId,
        annots: &[Annot],
        links: &[Link],
        links_enabled: bool,
        p: &Palette,
    ) -> Vec<Request> {
        let mut out = Vec::new();
        let resp = ui.interact(area, Id::unique(("markup-canvas", doc)), Sense::CLICK | Sense::DRAG);
        let geom_at = |pos: Pos2| pages.iter().find(|g| g.rect.contains(pos));

        self.hovered_annot = resp
            .hover_pos()
            .and_then(|pos| geom_at(pos).map(|g| (g, pos)))
            .and_then(|(g, pos)| hit_annot(annots, g.page, g.to_page(pos), 3.0 / g.zoom))
            .map(|a| a.id);

        let over_page = resp.hover_pos().is_some_and(|pos| geom_at(pos).is_some());
        let cursor = match self.tool {
            Tool::Select if self.hovered_annot.is_some() => CursorIcon::PointingHand,
            Tool::Select if over_page || self.text_drag_anchor.is_some() => CursorIcon::Text,
            Tool::Select => CursorIcon::Default,
            Tool::Highlight => CursorIcon::Text,
            Tool::Pen | Tool::Eraser => CursorIcon::Crosshair,
        };
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(cursor);
        }

        let press_origin = ui.input(|i| i.pointer.press_origin());
        let pointer_pos = resp.interact_pointer_pos();
        match self.tool {
            Tool::Select => {
                if resp.clicked() {
                    self.selected = self.hovered_annot.map(|id| (doc, id));
                }
                self.handle_text_selection(ui, &resp, area, pages, doc, &mut out);
            }
            Tool::Highlight => self.handle_highlight_drag(&resp, pages, doc, press_origin, pointer_pos, &mut out),
            Tool::Pen => self.handle_pen_drag(&resp, pages, doc, press_origin, pointer_pos, &mut out),
            Tool::Eraser => self.handle_eraser_drag(&resp, doc, annots, &mut out),
        }

        self.handle_keys(ui, doc, annots, &mut out);
        self.paint_overlays(ui, pages, doc, annots, p);

        // Sense links last (only with Select tool) so link hover keeps its pointing-hand cursor
        // while dragging across linked text still feeds text selection above.
        if links_enabled
            && self.tool == Tool::Select
            && let Some(click) = links::canvas(ui, pages, links, p)
        {
            out.push(Request::Link(click));
        }
        out
    }

    fn handle_text_selection(
        &mut self,
        ui: &Ui,
        resp: &egui::Response,
        area: Rect,
        pages: &[PageGeom],
        doc: DocId,
        out: &mut Vec<Request>,
    ) {
        let press_origin = ui.input(|i| i.pointer.press_origin());
        let shift = ui.input(|i| i.modifiers.shift);

        if resp.drag_started()
            && self.hovered_annot.is_none()
            && let Some(start_pos) = press_origin.and_then(|pos| nearest_page_point(pages, pos))
        {
            let anchor = match &self.selected_text {
                Some((req, _)) if shift && req.doc == doc => req.from,
                _ => start_pos,
            };
            self.text_drag_anchor = Some((doc, anchor));
        }

        if let (Some((anchor_doc, anchor)), Some(pos)) = (self.text_drag_anchor, resp.interact_pointer_pos())
            && anchor_doc == doc
            && resp.dragged()
        {
            if let Some(to) = nearest_page_point(pages, pos) {
                self.request_text_selection(SelectRequest { doc, from: anchor, to, snap: Snap::Chars }, out);
            }
            // Auto-scroll when the pointer moves past the top or bottom edge of the canvas.
            let edge_margin = 28.0;
            let dy = if pos.y > area.max.y - edge_margin {
                pos.y - (area.max.y - edge_margin)
            } else if pos.y < area.min.y + edge_margin {
                pos.y - (area.min.y + edge_margin)
            } else {
                0.0
            };
            if dy != 0.0 {
                out.push(Request::Scroll(dy.clamp(-60.0, 60.0) * 0.5));
                ui.ctx().request_repaint();
            }
        }
        if resp.drag_stopped() {
            self.text_drag_anchor = None;
        }

        let click_point = resp
            .interact_pointer_pos()
            .and_then(|pos| nearest_page_point(pages, pos))
            .filter(|_| self.hovered_annot.is_none());

        if resp.triple_clicked()
            && let Some(pt) = click_point
        {
            self.request_text_selection(SelectRequest { doc, from: pt, to: pt, snap: Snap::Lines }, out);
        } else if resp.double_clicked()
            && let Some(pt) = click_point
        {
            self.request_text_selection(SelectRequest { doc, from: pt, to: pt, snap: Snap::Words }, out);
        } else if resp.clicked() {
            match (&self.selected_text, click_point) {
                (Some((req, _)), Some(pt)) if shift && req.doc == doc => {
                    let from = req.from;
                    self.request_text_selection(SelectRequest { doc, from, to: pt, snap: Snap::Chars }, out);
                }
                _ => self.clear_text(),
            }
        }
    }

    fn handle_highlight_drag(
        &mut self,
        resp: &egui::Response,
        pages: &[PageGeom],
        doc: DocId,
        press_origin: Option<Pos2>,
        pointer_pos: Option<Pos2>,
        out: &mut Vec<Request>,
    ) {
        if resp.drag_started()
            && let Some(origin) = press_origin
            && let Some(geom) = pages.iter().find(|g| g.rect.contains(origin))
        {
            self.active_drag = Some(Drag::Highlight { doc, page: geom.page, from: geom.to_page(origin) });
            self.highlight_preview = None;
        }
        if let (Some(Drag::Highlight { doc, page, from }), Some(pos)) = (&self.active_drag, pointer_pos)
            && let Some(geom) = pages.iter().find(|g| g.page == *page)
            && resp.dragged()
        {
            out.push(Request::Select(SelectRequest { doc: *doc, from: (*page, *from), to: (*page, geom.to_page(pos)), snap: Snap::Chars }));
        }
        if resp.drag_stopped()
            && let (Some(Drag::Highlight { doc, page, .. }), Some((pdoc, ppage, quads))) = (self.active_drag.take(), self.highlight_preview.take())
            && doc == pdoc
            && page == ppage
            && !quads.is_empty()
        {
            out.push(Request::Edit(doc, Edit::Highlight { page, quads, color: HIGHLIGHTS[self.highlight].1 }));
        }
    }

    fn handle_pen_drag(
        &mut self,
        resp: &egui::Response,
        pages: &[PageGeom],
        doc: DocId,
        press_origin: Option<Pos2>,
        pointer_pos: Option<Pos2>,
        out: &mut Vec<Request>,
    ) {
        if resp.drag_started()
            && let Some(origin) = press_origin
            && let Some(geom) = pages.iter().find(|g| g.rect.contains(origin))
        {
            self.active_drag = Some(Drag::Pen { doc, page: geom.page, points: vec![geom.to_page(origin)] });
        }
        if let (Some(Drag::Pen { page, points, .. }), Some(pos)) = (&mut self.active_drag, pointer_pos)
            && let Some(geom) = pages.iter().find(|g| g.page == *page)
        {
            let pt = geom.to_page(pos);
            let last = *points.last().expect("pen stroke starts with one point");
            if (pt.0 - last.0).hypot(pt.1 - last.1) * geom.zoom > 1.5 {
                points.push(pt);
            }
        }
        if resp.drag_stopped()
            && let Some(Drag::Pen { doc, page, points }) = self.active_drag.take()
        {
            let mut stroke = simplify_stroke_rdp(&points, 0.35);
            if stroke.len() == 1 {
                stroke.push((stroke[0].0 + 0.1, stroke[0].1)); // a tap still leaves a dot
            }
            out.push(Request::Edit(doc, Edit::Ink { page, strokes: vec![stroke], color: INKS[self.ink].1, width: WIDTHS[self.width] }));
        }
    }

    fn handle_eraser_drag(&mut self, resp: &egui::Response, doc: DocId, annots: &[Annot], out: &mut Vec<Request>) {
        if resp.is_pointer_button_down_on() {
            if !matches!(self.active_drag, Some(Drag::Erase { .. })) {
                self.active_drag = Some(Drag::Erase { erased_ids: HashSet::new() });
            }
            if let (Some(Drag::Erase { erased_ids }), Some(annot_id)) = (&mut self.active_drag, self.hovered_annot)
                && erased_ids.insert(annot_id)
                && let Some(annot) = annots.iter().find(|a| a.id == annot_id)
            {
                out.push(Request::Edit(doc, Edit::Delete { page: annot.page, id: annot_id }));
            }
        } else if matches!(self.active_drag, Some(Drag::Erase { .. })) {
            self.active_drag = None;
        }
    }

    /// Esc steps back (`cancel drag → Select tool → clear text → deselect annot`);
    /// Delete/Backspace removes the selected annotation.
    fn handle_keys(&mut self, ui: &mut Ui, doc: DocId, annots: &[Annot], out: &mut Vec<Request>) {
        if ui.ctx().text_edit_focused() {
            return;
        }
        let selected_annot = self.selected.filter(|(d, _)| *d == doc).and_then(|(_, id)| annots.iter().find(|a| a.id == id));
        ui.input_mut(|input| {
            if let Some(annot) = selected_annot
                && (input.consume_key(Modifiers::NONE, Key::Delete) || input.consume_key(Modifiers::NONE, Key::Backspace))
            {
                out.push(Request::Edit(doc, Edit::Delete { page: annot.page, id: annot.id }));
                self.selected = None;
            }
            let has_state = self.active_drag.is_some() || self.tool != Tool::Select || self.selected.is_some() || self.selected_text.is_some();
            if has_state && input.consume_key(Modifiers::NONE, Key::Escape) {
                if self.active_drag.take().is_some() {
                    self.highlight_preview = None;
                } else if self.tool != Tool::Select {
                    self.tool = Tool::Select;
                } else if self.selected_text.is_some() {
                    self.clear_text();
                } else {
                    self.selected = None;
                }
            }
        });
    }

    fn paint_overlays(&self, ui: &Ui, pages: &[PageGeom], doc: DocId, annots: &[Annot], p: &Palette) {
        let painter = ui.painter();
        let find_page = |page: usize| pages.iter().find(|g| g.page == page);

        let paint_annot_outline = |id: i32, color: Color32, width: f32| {
            if let Some(annot) = annots.iter().find(|a| a.id == id)
                && let Some(geom) = find_page(annot.page)
            {
                painter.rect_stroke(geom.rect_to_screen(annot.rect).expand(3.0), 4, Stroke::new(width, color), StrokeKind::Outside);
            }
        };

        let hover_color = if self.tool == Tool::Eraser { p.danger } else { p.accent.gamma_multiply(0.7) };
        if let Some(id) = self.hovered_annot.or(self.hovered_list_annot) {
            paint_annot_outline(id, hover_color, 1.0);
        }
        if let Some((sel_doc, id)) = self.selected
            && sel_doc == doc
        {
            paint_annot_outline(id, p.accent, 1.5);
        }

        // Selected text highlight quads.
        if let Some((req, sel)) = &self.selected_text
            && req.doc == doc
        {
            let fill = p.accent.gamma_multiply(if p.dark { 0.42 } else { 0.30 });
            for (page, quads) in &sel.pages {
                let Some(geom) = find_page(*page) else { continue };
                paint_quads(painter, geom, quads, fill);
            }
        }

        // Live highlight preview.
        if let Some((pdoc, page, quads)) = &self.highlight_preview
            && *pdoc == doc
            && let Some(geom) = find_page(*page)
        {
            let fill = color32(HIGHLIGHTS[self.highlight].1).gamma_multiply(0.45);
            paint_quads(painter, geom, quads, fill);
        }

        // Live freehand pen stroke preview.
        if let Some(Drag::Pen { page, points, .. }) = &self.active_drag
            && let Some(geom) = find_page(*page)
        {
            let stroke = Stroke::new(WIDTHS[self.width] * geom.zoom, color32(INKS[self.ink].1));
            painter.add(Shape::line(points.iter().map(|&pt| geom.to_screen(pt)).collect(), stroke));
        }
    }

    // ----------------------------------------------------------------- sidebar

    pub fn sidebar(&mut self, ui: &mut Ui, p: &Palette, doc: DocId, annots: &[Annot], state: EditState) -> Option<SidebarAction> {
        let mut action = None;

        self.draw_tool_picker(ui, p);
        ui.add_space(10.0);
        self.draw_tool_options(ui, p);

        let tool_hint = match self.tool {
            Tool::Select => "Click a highlight or drawing to select it. ⌫ deletes.",
            Tool::Highlight => "Drag across text to highlight it.",
            Tool::Pen => "Drag on a page to draw.",
            Tool::Eraser => "Click or drag over marks to remove them.",
        };
        ui.label(RichText::new(tool_hint).font(theme::mono(11.0)).color(p.faint));
        ui.add_space(10.0);

        if let Some(strip_action) = draw_save_strip(ui, p, state) {
            action = Some(strip_action);
        }
        ui.add_space(12.0);

        if let Some(list_action) = self.draw_annotation_list(ui, p, doc, annots) {
            action = Some(list_action);
        }
        action
    }

    fn draw_tool_picker(&mut self, ui: &mut Ui, p: &Palette) {
        let tools = [
            (Tool::Select, Icon::Pointer, "Select", Cmd::ToolSelect),
            (Tool::Highlight, Icon::Marker, "Highlight", Cmd::ToolHighlight),
            (Tool::Pen, Icon::Pen, "Draw", Cmd::ToolPen),
            (Tool::Eraser, Icon::Eraser, "Erase", Cmd::ToolEraser),
        ];
        let tile_w = (ui.available_width() - 3.0 * 4.0) / 4.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (tool, icon, label, cmd) in tools {
                let (rect, resp) = ui.allocate_exact_size(vec2(tile_w, 52.0), Sense::CLICK);
                let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(format!("{label}  {}", hint(cmd)));
                let active = self.tool == tool;
                let bg = if active { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
                let border = if active { p.border } else { Color32::TRANSPARENT };
                ui.painter().rect(rect, p.radius(RADIUS_CTRL + 2), bg, Stroke::new(1.0, border), StrokeKind::Inside);

                let fg = if active || resp.hovered() { p.text } else { p.muted };
                icons::paint(ui.painter(), icon, icons::square(rect.center() - vec2(0.0, 8.0), 17.0), fg);
                let font = if active { theme::medium(11.0) } else { theme::mono(11.0) };
                ui.painter().text(rect.center() + vec2(0.0, 13.0), Align2::CENTER_CENTER, label, font, fg);
                if resp.clicked() {
                    self.tool = tool;
                }
            }
        });
    }

    fn draw_tool_options(&mut self, ui: &mut Ui, p: &Palette) {
        let (swatches, chosen) = match self.tool {
            Tool::Highlight => (&HIGHLIGHTS, &mut self.highlight),
            Tool::Pen => (&INKS, &mut self.ink),
            _ => return,
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add_space(4.0);
            for (idx, (name, rgb)) in swatches.iter().enumerate() {
                if widgets::swatch(ui, color32(*rgb), *chosen == idx, name).clicked() {
                    *chosen = idx;
                }
            }
            if self.tool == Tool::Pen {
                widgets::vertical_separator(ui);
                for (idx, width_pt) in WIDTHS.iter().enumerate() {
                    let (rect, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::CLICK);
                    let resp = resp.on_hover_text(format!("{width_pt} pt")).on_hover_cursor(CursorIcon::PointingHand);
                    if self.width == idx {
                        ui.painter().rect_filled(rect, p.radius(RADIUS_CTRL), p.selected);
                    }
                    ui.painter().circle_filled(rect.center(), 1.5 + idx as f32 * 1.8, p.text);
                    if resp.clicked() {
                        self.width = idx;
                    }
                }
            }
        });
        ui.add_space(6.0);
    }

    fn draw_annotation_list(&mut self, ui: &mut Ui, p: &Palette, doc: DocId, annots: &[Annot]) -> Option<SidebarAction> {
        let mut sorted: Vec<&Annot> = annots.iter().collect();
        sorted.sort_by(|a, b| (a.page, a.rect[1]).partial_cmp(&(b.page, b.rect[1])).unwrap_or(std::cmp::Ordering::Equal));
        widgets::section_heading(ui, p, &format!("In this document  {}", sorted.len()));
        ui.add_space(4.0);
        self.hovered_list_annot = None;

        if sorted.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("No highlights or drawings yet.").color(p.faint));
            return None;
        }

        const ROW_H: f32 = 44.0;
        let mut action = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .id_salt(("markup-list", doc))
            .show_rows(ui, ROW_H, sorted.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for annot in &sorted[range] {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::CLICK);
                    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    let is_selected = self.selected == Some((doc, annot.id));
                    let bg = if is_selected { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
                    ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), p.radius(RADIUS_CTRL), bg);
                    if resp.hovered() {
                        self.hovered_list_annot = Some(annot.id);
                    }

                    let dot_color = annot.color.map(color32).unwrap_or(p.faint);
                    ui.painter().circle(pos2(rect.min.x + 14.0, rect.center().y - 7.0), 5.0, dot_color, Stroke::new(1.0, p.border));

                    let text_x = rect.min.x + 28.0;
                    ui.painter().text(pos2(text_x, rect.center().y - 7.0), Align2::LEFT_CENTER, annot.kind.label(), theme::medium(12.0), p.text);
                    ui.painter().text(pos2(rect.max.x - 8.0, rect.center().y - 7.0), Align2::RIGHT_CENTER, format!("p. {}", annot.page + 1), theme::mono(11.0), p.faint);

                    let snippet = if annot.text.is_empty() { "—" } else { annot.text.as_str() };
                    let clip = Rect::from_min_max(pos2(text_x, rect.min.y), pos2(rect.max.x - 8.0, rect.max.y));
                    ui.painter().with_clip_rect(clip).text(pos2(text_x, rect.center().y + 9.0), Align2::LEFT_CENTER, snippet, theme::mono(11.0), p.muted);

                    if resp.clicked() {
                        self.selected = Some((doc, annot.id));
                        action = Some(SidebarAction::Jump { page: annot.page, top: annot.rect[1] });
                    }
                    if resp.secondary_clicked() {
                        action = Some(SidebarAction::Edit(Edit::Delete { page: annot.page, id: annot.id }));
                    }
                    if !annot.text.is_empty() && resp.hovered() {
                        resp.on_hover_text_at_pointer(format!("{}\n\nRight-click to delete", annot.text));
                    }
                }
            });
        action
    }
}

fn draw_save_strip(ui: &mut Ui, p: &Palette, state: EditState) -> Option<SidebarAction> {
    let mut action = None;
    let (strip_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    ui.painter().rect(strip_rect, p.radius(RADIUS_CTRL + 2), p.canvas, Stroke::new(1.0, p.border), StrokeKind::Inside);
    let inner = strip_rect.shrink2(vec2(4.0, 4.0));

    ui.scope_builder(egui::UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if ui.add_enabled_ui(state.can_undo, |ui| icon_button(ui, Icon::Undo, &format!("Undo  {}", hint(Cmd::Undo)))).inner.clicked() {
            action = Some(SidebarAction::Edit(Edit::Undo));
        }
        if ui.add_enabled_ui(state.can_redo, |ui| icon_button(ui, Icon::Redo, &format!("Redo  {}", hint(Cmd::Redo)))).inner.clicked() {
            action = Some(SidebarAction::Edit(Edit::Redo));
        }
        ui.add_space(8.0);
        let (dot_color, label, text_color) = if state.dirty { (p.accent, "Unsaved", p.text) } else { (p.faint, "Saved", p.muted) };
        let (dot_rect, _) = ui.allocate_exact_size(vec2(8.0, 26.0), Sense::hover());
        ui.painter().circle_filled(dot_rect.center(), 3.0, dot_color);
        ui.add_space(4.0);
        ui.label(RichText::new(label).font(theme::mono(12.0)).color(text_color));
        if state.dirty {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::small_button(ui, "Save", true).on_hover_text(hint(Cmd::Save)).clicked() {
                    action = Some(SidebarAction::Edit(Edit::Save));
                }
            });
        }
    });
    action
}

fn paint_quads(painter: &egui::Painter, geom: &PageGeom, quads: &[Quad], fill: Color32) {
    for quad in quads {
        // Quad corners are [UL, UR, LL, LR]; order around the perimeter [UL, UR, LR, LL].
        let polygon = vec![geom.to_screen(quad[0]), geom.to_screen(quad[1]), geom.to_screen(quad[3]), geom.to_screen(quad[2])];
        painter.add(Shape::convex_polygon(polygon, fill, Stroke::NONE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simplify_keeps_corners_and_drops_noise() {
        let line: Vec<Point> = (0..=100).map(|i| (i as f32, 0.001 * (i % 2) as f32)).collect();
        assert_eq!(simplify_stroke_rdp(&line, 0.35), vec![(0.0, 0.0), (100.0, 0.0)]);
        let corner = vec![(0.0, 0.0), (5.0, 0.0), (10.0, 0.0), (10.0, 5.0), (10.0, 10.0)];
        assert_eq!(simplify_stroke_rdp(&corner, 0.35), vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)]);
    }

    fn page_geom(view_rotation: i32) -> PageGeom {
        let base = (600.0f32, 800.0f32);
        let (w, h) = if view_rotation.rem_euclid(180) != 0 { (base.1, base.0) } else { base };
        PageGeom {
            page: 0,
            rect: Rect::from_min_size(pos2(10.0, 20.0), vec2(w * 2.0, h * 2.0)),
            origin: (0.0, 0.0),
            zoom: 2.0,
            base_size: base,
            view_rotation,
        }
    }

    #[test]
    fn page_geom_round_trips_through_every_view_rotation() {
        for rotation in [0, 90, 180, 270] {
            let g = page_geom(rotation);
            for pt in [(0.0, 0.0), (600.0, 800.0), (123.0, 456.0), (0.0, 800.0), (600.0, 0.0)] {
                let back = g.to_page(g.to_screen(pt));
                assert!((back.0 - pt.0).abs() < 0.01 && (back.1 - pt.1).abs() < 0.01);
            }
        }
    }

    #[test]
    fn view_rotation_maps_corners_clockwise() {
        let g = page_geom(90);
        assert_eq!(g.to_screen((0.0, 0.0)), pos2(10.0 + 800.0 * 2.0, 20.0));
        let r = g.rect_to_screen([0.0, 0.0, 60.0, 40.0]);
        assert!(r.min.x < r.max.x && r.min.y < r.max.y);
        assert!((r.width() - 40.0 * 2.0).abs() < 0.01);
        assert!((r.height() - 60.0 * 2.0).abs() < 0.01);
    }

    #[test]
    fn hit_prefers_the_smallest_mark() {
        let annot = |id, rect| Annot { id, page: 0, kind: bookmark_core::AnnotKind::Highlight, color: None, rect, text: String::new() };
        let annots = vec![annot(1, [0.0, 0.0, 500.0, 500.0]), annot(2, [100.0, 100.0, 120.0, 110.0])];
        assert_eq!(hit_annot(&annots, 0, (110.0, 105.0), 1.0).map(|a| a.id), Some(2));
        assert_eq!(hit_annot(&annots, 0, (300.0, 300.0), 1.0).map(|a| a.id), Some(1));
        assert!(hit_annot(&annots, 1, (110.0, 105.0), 1.0).is_none());
    }
}
