//! Highlighting and drawing: the Markup tab in the sidebar, and what the tools
//! do on the pages.
//!
//! The tools only collect input and draw previews; every change is sent to the
//! worker as an [`Edit`] (where the document lives), which answers with the
//! page's new annotation list and re-renders it.

use std::collections::HashSet;

use bookmark_core::{Annot, Link, Point, Quad, Snap, TextSelection};
use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, Id, Key, Layout, Modifiers, Pos2, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, Ui, pos2, vec2,
};

use crate::icons::{self, Icon};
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

/// Soft highlighter colours (rendered with multiply blending, so text stays readable).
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
/// Pen widths in points.
pub const WIDTHS: [f32; 3] = [1.0, 2.0, 4.0];

pub struct Markup {
    pub tool: Tool,
    pub highlight: usize,
    pub ink: usize,
    pub width: usize,
    drag: Option<Drag>,
    /// Text under the current highlight drag, as last reported by the worker.
    preview: Option<(DocId, usize, Vec<Quad>)>,
    pub selected: Option<(DocId, i32)>,
    /// Selected text (Select tool), as last reported by the worker.
    pub text: Option<(SelectRequest, TextSelection)>,
    /// The text selection last asked for (answers to older requests are dropped).
    text_want: Option<SelectRequest>,
    /// Where a text-selection drag started.
    text_anchor: Option<(DocId, (usize, Point))>,
    /// Annotation under the pointer on the page, and under the mouse in the list.
    hover: Option<i32>,
    list_hover: Option<i32>,
}

impl Default for Markup {
    fn default() -> Self {
        Self {
            tool: Tool::Select,
            highlight: 0,
            ink: 0,
            width: 1,
            drag: None,
            preview: None,
            selected: None,
            text: None,
            text_want: None,
            text_anchor: None,
            hover: None,
            list_hover: None,
        }
    }
}

enum Drag {
    Highlight { doc: DocId, page: usize, from: Point },
    Pen { doc: DocId, page: usize, points: Vec<Point> },
    Erase { erased: HashSet<i32> },
}

/// Where a page sits on screen, to convert between screen and page space.
pub struct PageGeom {
    pub page: usize,
    pub rect: Rect,
    /// Top-left of the page box in page space (`PageSize::x0/y0`).
    pub origin: Point,
    pub zoom: f32,
    /// The PDF page's unrotated size (width, height), before view rotation.
    pub base_size: (f32, f32),
    /// Viewer-only rotation, clockwise, in `0 | 90 | 180 | 270`.
    pub view_rotation: i32,
}

/// The page nearest a screen position (the one under it, or the closest
/// above or below), and the position in that page's space.
fn nearest_page(pages: &[PageGeom], pos: Pos2) -> Option<(usize, Point)> {
    let dist = |g: &PageGeom| if g.rect.y_range().contains(pos.y) { 0.0 } else { (g.rect.center().y - pos.y).abs() };
    pages.iter().min_by(|a, b| dist(a).total_cmp(&dist(b))).map(|g| (g.page, g.to_page(pos)))
}

impl PageGeom {
    pub fn to_page(&self, p: Pos2) -> Point {
        let p = self.rect.clamp(p); // drags that leave the page stay on its edge
        let (sx, sy) = ((p.x - self.rect.min.x) / self.zoom, (p.y - self.rect.min.y) / self.zoom);
        let (w, h) = self.base_size;
        // Screen space is the base page rotated clockwise by `view_rotation`.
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

    pub fn rect_to_screen(&self, r: [f32; 4]) -> Rect {
        // View rotation keeps the two points opposite corners, so one
        // `from_two_pos` gives the right normalised rectangle.
        Rect::from_two_pos(self.to_screen((r[0], r[1])), self.to_screen((r[2], r[3])))
    }
}

/// What the canvas asks the worker to do.
pub enum Request {
    Select(SelectRequest),
    Edit(DocId, Edit),
    /// Scroll so this spot (page space `top`) is comfortably in view.
    Reveal { page: usize, top: f32 },
    /// Scroll by this many points (a selection dragged past the edge).
    Scroll(f32),
    /// Open a link that was clicked on the page.
    Link(LinkClick),
}

pub enum SidebarAction {
    Jump { page: usize, top: f32 },
    Edit(Edit),
}

pub fn color32([r, g, b]: [f32; 3]) -> Color32 {
    Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

/// The annotation under `pt` on `page`: the smallest one, so small marks inside big ones stay reachable.
fn hit(annots: &[Annot], page: usize, (x, y): Point, slack: f32) -> Option<&Annot> {
    annots
        .iter()
        .filter(|a| a.page == page && x >= a.rect[0] - slack && x <= a.rect[2] + slack && y >= a.rect[1] - slack && y <= a.rect[3] + slack)
        .min_by(|a, b| area(a.rect).total_cmp(&area(b.rect)))
}

/// A quad's bounding box `[x0, y0, x1, y1]`.
pub fn bbox(q: &Quad) -> [f32; 4] {
    let xs = q.map(|p| p.0);
    let ys = q.map(|p| p.1);
    [xs.into_iter().fold(f32::MAX, f32::min), ys.into_iter().fold(f32::MAX, f32::min), xs.into_iter().fold(f32::MIN, f32::max), ys.into_iter().fold(f32::MIN, f32::max)]
}

fn area(r: [f32; 4]) -> f32 {
    (r[2] - r[0]) * (r[3] - r[1])
}

/// Ramer–Douglas–Peucker: drop points that don't change the stroke's shape by more than `eps`.
fn simplify(points: &[Point], eps: f32) -> Vec<Point> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let (a, b) = (points[0], points[points.len() - 1]);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
    let dist = |p: &Point| ((p.0 - a.0) * dy - (p.1 - a.1) * dx).abs() / len;
    let (i, d) = points.iter().enumerate().skip(1).take(points.len() - 2).map(|(i, p)| (i, dist(p))).fold((0, 0.0), |m, x| if x.1 > m.1 { x } else { m });
    if d > eps {
        let mut left = simplify(&points[..=i], eps);
        left.pop();
        left.extend(simplify(&points[i..], eps));
        left
    } else {
        vec![a, b]
    }
}

impl Markup {
    /// The worker's answer to a selection request.
    pub fn selection_arrived(&mut self, request: SelectRequest, selection: TextSelection) {
        let (doc, page) = (request.doc, request.from.0);
        if matches!(self.drag, Some(Drag::Highlight { doc: d, page: p, .. }) if d == doc && p == page) {
            let quads = selection.pages.into_iter().next().map(|(_, q)| q).unwrap_or_default();
            self.preview = Some((doc, page, quads));
        } else if self.text_want == Some(request) {
            self.text = Some((request, selection));
        }
    }

    /// The selected text in `doc`, if any.
    pub fn selected_text(&self, doc: DocId) -> Option<&str> {
        self.text.as_ref().filter(|(r, s)| r.doc == doc && !s.text.is_empty()).map(|(_, s)| s.text.as_str())
    }

    pub fn clear_text(&mut self) {
        self.text = None;
        self.text_want = None;
        self.text_anchor = None;
    }

    /// Expect the answer to `request` as the text selection (screenshot harness).
    pub fn expect_text(&mut self, request: SelectRequest) {
        self.text_want = Some(request);
    }

    /// Ask for the text between two points; the answer arrives as `selection_arrived`.
    fn want_text(&mut self, request: SelectRequest, out: &mut Vec<Request>) {
        if self.text_want != Some(request) {
            self.text_want = Some(request);
            out.push(Request::Select(request));
        }
    }

    /// Text selection with the Select tool: drag to select (across pages), double-click
    /// a word, triple-click a line, Shift+click to extend.
    fn select_text(&mut self, ui: &Ui, resp: &egui::Response, area: Rect, pages: &[PageGeom], doc: DocId, out: &mut Vec<Request>) {
        let press = ui.input(|i| i.pointer.press_origin());
        let shift = ui.input(|i| i.modifiers.shift);
        if resp.drag_started()
            && self.hover.is_none()
            && let Some(at) = press.and_then(|p| nearest_page(pages, p))
        {
            // Shift+drag extends the current selection.
            let anchor = match &self.text {
                Some((r, _)) if shift && r.doc == doc => r.from,
                _ => at,
            };
            self.text_anchor = Some((doc, anchor));
        }
        if let (Some((d, anchor)), Some(pos)) = (self.text_anchor, resp.interact_pointer_pos())
            && d == doc
            && resp.dragged()
        {
            if let Some(to) = nearest_page(pages, pos) {
                self.want_text(SelectRequest { doc, from: anchor, to, snap: Snap::Chars }, out);
            }
            // Past the top or bottom edge: scroll, faster the further out.
            let edge = 28.0;
            let dy = if pos.y > area.max.y - edge { pos.y - (area.max.y - edge) } else if pos.y < area.min.y + edge { pos.y - (area.min.y + edge) } else { 0.0 };
            if dy != 0.0 {
                out.push(Request::Scroll(dy.clamp(-60.0, 60.0) * 0.5));
                ui.ctx().request_repaint();
            }
        }
        if resp.drag_stopped() {
            self.text_anchor = None;
        }
        let at = resp.interact_pointer_pos().and_then(|p| nearest_page(pages, p)).filter(|_| self.hover.is_none());
        if resp.triple_clicked() && let Some(at) = at {
            self.want_text(SelectRequest { doc, from: at, to: at, snap: Snap::Lines }, out);
        } else if resp.double_clicked() && let Some(at) = at {
            self.want_text(SelectRequest { doc, from: at, to: at, snap: Snap::Words }, out);
        } else if resp.clicked() {
            match (&self.text, at) {
                (Some((r, _)), Some(at)) if shift && r.doc == doc => {
                    let from = r.from;
                    self.want_text(SelectRequest { doc, from, to: at, snap: Snap::Chars }, out);
                }
                _ => self.clear_text(),
            }
        }
    }

    /// Input and previews on the visible pages. `area` is the visible canvas.
    /// `links_enabled` is false while a form field has the spotlight, so typing
    /// never triggers a link.
    #[allow(clippy::too_many_arguments)] // one canvas entry point, all state explicit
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

        // What's under the pointer.
        self.hover = resp
            .hover_pos()
            .and_then(|pos| geom_at(pos).map(|g| (g, pos)))
            .and_then(|(g, pos)| hit(annots, g.page, g.to_page(pos), 3.0 / g.zoom))
            .map(|a| a.id);

        let over_page = resp.hover_pos().is_some_and(|pos| geom_at(pos).is_some());
        let cursor = match self.tool {
            Tool::Select if self.hover.is_some() => CursorIcon::PointingHand,
            Tool::Select if over_page || self.text_anchor.is_some() => CursorIcon::Text,
            Tool::Select => CursorIcon::Default,
            Tool::Highlight => CursorIcon::Text,
            Tool::Pen | Tool::Eraser => CursorIcon::Crosshair,
        };
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(cursor);
        }

        let press = ui.input(|i| i.pointer.press_origin());
        let now = resp.interact_pointer_pos();
        match self.tool {
            Tool::Select => {
                if resp.clicked() {
                    self.selected = self.hover.map(|id| (doc, id));
                }
                self.select_text(ui, &resp, area, pages, doc, &mut out);
            }
            Tool::Highlight => {
                if resp.drag_started()
                    && let Some(g) = press.and_then(geom_at)
                {
                    self.drag = Some(Drag::Highlight { doc, page: g.page, from: g.to_page(press.unwrap()) });
                    self.preview = None;
                }
                if let (Some(Drag::Highlight { doc, page, from }), Some(pos)) = (&self.drag, now)
                    && let Some(g) = pages.iter().find(|g| g.page == *page)
                    && resp.dragged()
                {
                    out.push(Request::Select(SelectRequest { doc: *doc, from: (*page, *from), to: (*page, g.to_page(pos)), snap: Snap::Chars }));
                }
                if resp.drag_stopped()
                    && let (Some(Drag::Highlight { doc, page, .. }), Some((pdoc, ppage, quads))) = (self.drag.take(), self.preview.take())
                        && doc == pdoc
                        && page == ppage
                        && !quads.is_empty()
                    {
                        out.push(Request::Edit(doc, Edit::Highlight { page, quads, color: HIGHLIGHTS[self.highlight].1 }));
                    }
            }
            Tool::Pen => {
                if resp.drag_started()
                    && let Some(g) = press.and_then(geom_at)
                {
                    self.drag = Some(Drag::Pen { doc, page: g.page, points: vec![g.to_page(press.unwrap())] });
                }
                if let (Some(Drag::Pen { page, points, .. }), Some(pos)) = (&mut self.drag, now)
                    && let Some(g) = pages.iter().find(|g| g.page == *page)
                {
                    let pt = g.to_page(pos);
                    let last = *points.last().unwrap();
                    if (pt.0 - last.0).hypot(pt.1 - last.1) * g.zoom > 1.5 {
                        points.push(pt);
                    }
                }
                if resp.drag_stopped()
                    && let Some(Drag::Pen { doc, page, points }) = self.drag.take()
                {
                    let mut stroke = simplify(&points, 0.35);
                    if stroke.len() == 1 {
                        stroke.push((stroke[0].0 + 0.1, stroke[0].1)); // a tap leaves a dot
                    }
                    let (color, width) = (INKS[self.ink].1, WIDTHS[self.width]);
                    out.push(Request::Edit(doc, Edit::Ink { page, strokes: vec![stroke], color, width }));
                }
            }
            Tool::Eraser => {
                if resp.is_pointer_button_down_on() {
                    if !matches!(self.drag, Some(Drag::Erase { .. })) {
                        self.drag = Some(Drag::Erase { erased: HashSet::new() });
                    }
                    if let (Some(Drag::Erase { erased }), Some(id)) = (&mut self.drag, self.hover)
                        && erased.insert(id)
                        && let Some(a) = annots.iter().find(|a| a.id == id)
                    {
                        out.push(Request::Edit(doc, Edit::Delete { page: a.page, id }));
                    }
                } else if matches!(self.drag, Some(Drag::Erase { .. })) {
                    self.drag = None;
                }
            }
        }

        self.keys(ui, doc, annots, &mut out);
        self.paint(ui, pages, doc, annots, p);
        // Links last: with the Select tool only, after the text tools have set
        // their cursor, so hovering a link keeps the pointing hand. Links sense
        // clicks but not drags, so dragging across linked text still selects.
        if links_enabled
            && self.tool == Tool::Select
            && let Some(click) = links::canvas(ui, pages, links, p)
        {
            out.push(Request::Link(click));
        }
        out
    }

    /// Esc steps back (cancel drag → Select tool → deselect); Delete removes the selection.
    fn keys(&mut self, ui: &mut Ui, doc: DocId, annots: &[Annot], out: &mut Vec<Request>) {
        if ui.ctx().text_edit_focused() {
            return;
        }
        let selected = self.selected.filter(|(d, _)| *d == doc).and_then(|(_, id)| annots.iter().find(|a| a.id == id));
        ui.input_mut(|i| {
            if let Some(a) = selected
                && (i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace))
            {
                out.push(Request::Edit(doc, Edit::Delete { page: a.page, id: a.id }));
                self.selected = None;
            }
            let busy = self.drag.is_some() || self.tool != Tool::Select || self.selected.is_some() || self.text.is_some();
            if busy && i.consume_key(Modifiers::NONE, Key::Escape) {
                if self.drag.take().is_some() {
                    self.preview = None;
                } else if self.tool != Tool::Select {
                    self.tool = Tool::Select;
                } else if self.text.is_some() {
                    self.clear_text();
                } else {
                    self.selected = None;
                }
            }
        });
    }

    fn paint(&self, ui: &Ui, pages: &[PageGeom], doc: DocId, annots: &[Annot], p: &Palette) {
        let painter = ui.painter();
        let on_page = |page: usize| pages.iter().find(|g| g.page == page);

        // Outlines: hovered (on the page or in the list) and selected annotations.
        let outline = |id: i32, color: Color32, width: f32| {
            if let Some(a) = annots.iter().find(|a| a.id == id)
                && let Some(g) = on_page(a.page)
            {
                painter.rect_stroke(g.rect_to_screen(a.rect).expand(3.0), 4, Stroke::new(width, color), StrokeKind::Outside);
            }
        };
        let hover_color = if self.tool == Tool::Eraser { p.danger } else { p.accent.gamma_multiply(0.7) };
        if let Some(id) = self.hover.or(self.list_hover) {
            outline(id, hover_color, 1.0);
        }
        if let Some((d, id)) = self.selected
            && d == doc
        {
            outline(id, p.accent, 1.5);
        }

        // Selected text.
        if let Some((r, sel)) = &self.text
            && r.doc == doc
        {
            let fill = p.accent.gamma_multiply(if p.dark { 0.42 } else { 0.30 });
            for (page, quads) in &sel.pages {
                let Some(g) = on_page(*page) else { continue };
                for q in quads {
                    let pts = vec![g.to_screen(q[0]), g.to_screen(q[1]), g.to_screen(q[3]), g.to_screen(q[2])];
                    painter.add(Shape::convex_polygon(pts, fill, Stroke::NONE));
                }
            }
        }

        // Live previews.
        if let Some((d, page, quads)) = &self.preview
            && *d == doc
            && let Some(g) = on_page(*page)
        {
            let fill = color32(HIGHLIGHTS[self.highlight].1).gamma_multiply(0.45);
            for q in quads {
                let pts = vec![g.to_screen(q[0]), g.to_screen(q[1]), g.to_screen(q[3]), g.to_screen(q[2])];
                painter.add(Shape::convex_polygon(pts, fill, Stroke::NONE));
            }
        }
        if let Some(Drag::Pen { page, points, .. }) = &self.drag
            && let Some(g) = on_page(*page)
        {
            let stroke = Stroke::new(WIDTHS[self.width] * g.zoom, color32(INKS[self.ink].1));
            painter.add(Shape::line(points.iter().map(|&pt| g.to_screen(pt)).collect(), stroke));
        }
    }

    // ----------------------------------------------------------------- sidebar

    pub fn sidebar(&mut self, ui: &mut Ui, p: &Palette, doc: DocId, annots: &[Annot], state: EditState) -> Option<SidebarAction> {
        let mut action = None;

        // Tools: four tiles, icon over label.
        use crate::keys::{Cmd, hint};
        let tools = [
            (Tool::Select, Icon::Pointer, "Select", Cmd::ToolSelect),
            (Tool::Highlight, Icon::Marker, "Highlight", Cmd::ToolHighlight),
            (Tool::Pen, Icon::Pen, "Draw", Cmd::ToolPen),
            (Tool::Eraser, Icon::Eraser, "Erase", Cmd::ToolEraser),
        ];
        let w = (ui.available_width() - 3.0 * 4.0) / 4.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (tool, icon, label, key) in tools {
                let (rect, resp) = ui.allocate_exact_size(vec2(w, 52.0), Sense::CLICK);
                let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(format!("{label}  {}", hint(key)));
                let on = self.tool == tool;
                let bg = if on { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
                ui.painter().rect(rect, p.r(RADIUS_CTRL + 2), bg, Stroke::new(1.0, if on { p.border } else { Color32::TRANSPARENT }), StrokeKind::Inside);
                let fg = if on || resp.hovered() { p.text } else { p.muted };
                icons::paint(ui.painter(), icon, icons::square(rect.center() - vec2(0.0, 8.0), 17.0), fg);
                let font = if on { theme::medium(11.0) } else { theme::mono(11.0) };
                ui.painter().text(rect.center() + vec2(0.0, 13.0), Align2::CENTER_CENTER, label, font, fg);
                if resp.clicked() {
                    self.tool = tool;
                }
            }
        });
        ui.add_space(10.0);

        // Options for the current tool.
        let (palette, chosen) = match self.tool {
            Tool::Highlight => (Some(&HIGHLIGHTS), &mut self.highlight),
            Tool::Pen => (Some(&INKS), &mut self.ink),
            _ => (None, &mut self.highlight),
        };
        if let Some(colors) = palette {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.add_space(4.0);
                for (i, (name, c)) in colors.iter().enumerate() {
                    let (rect, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::CLICK);
                    let resp = resp.on_hover_text(*name).on_hover_cursor(CursorIcon::PointingHand);
                    if *chosen == i {
                        ui.painter().circle_stroke(rect.center(), 11.0, Stroke::new(1.5, p.text));
                    }
                    ui.painter().circle(rect.center(), 8.0, color32(*c), Stroke::new(1.0, p.border));
                    if resp.clicked() {
                        *chosen = i;
                    }
                }
                if self.tool == Tool::Pen {
                    widgets::vsep(ui);
                    for (i, wpt) in WIDTHS.iter().enumerate() {
                        let (rect, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::CLICK);
                        let resp = resp.on_hover_text(format!("{wpt} pt")).on_hover_cursor(CursorIcon::PointingHand);
                        if self.width == i {
                            ui.painter().rect_filled(rect, p.r(RADIUS_CTRL), p.selected);
                        }
                        ui.painter().circle_filled(rect.center(), 1.5 + i as f32 * 1.8, p.text);
                        if resp.clicked() {
                            self.width = i;
                        }
                    }
                }
            });
            ui.add_space(6.0);
        }
        let hint = match self.tool {
            Tool::Select => "Click a highlight or drawing to select it. ⌫ deletes.",
            Tool::Highlight => "Drag across text to highlight it.",
            Tool::Pen => "Drag on a page to draw.",
            Tool::Eraser => "Click or drag over marks to remove them.",
        };
        ui.label(RichText::new(hint).font(theme::mono(11.0)).color(p.faint));
        ui.add_space(10.0);

        // Save and undo: one strip, every control 26 px tall, all text 12 pt.
        let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
        ui.painter().rect(strip, p.r(RADIUS_CTRL + 2), p.canvas, Stroke::new(1.0, p.border), StrokeKind::Inside);
        let inner = strip.shrink2(vec2(4.0, 4.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if ui.add_enabled_ui(state.can_undo, |ui| icon_button(ui, Icon::Undo, "Undo  ^U · ⌘Z")).inner.clicked() {
                action = Some(SidebarAction::Edit(Edit::Undo));
            }
            if ui.add_enabled_ui(state.can_redo, |ui| icon_button(ui, Icon::Redo, "Redo  ⌘⇧Z")).inner.clicked() {
                action = Some(SidebarAction::Edit(Edit::Redo));
            }
            ui.add_space(8.0);
            let (dot, text, color) = if state.dirty { (p.accent, "Unsaved", p.text) } else { (p.faint, "Saved", p.muted) };
            let (r, _) = ui.allocate_exact_size(vec2(8.0, 26.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 3.0, dot);
            ui.add_space(4.0);
            ui.label(RichText::new(text).font(theme::mono(12.0)).color(color));
            if state.dirty {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::small_button(ui, "Save", true).on_hover_text("^K S · ⌘S").clicked() {
                        action = Some(SidebarAction::Edit(Edit::Save));
                    }
                });
            }
        });
        ui.add_space(12.0);

        // Everything already marked in this document.
        let mut list: Vec<&Annot> = annots.iter().collect();
        list.sort_by(|a, b| (a.page, a.rect[1]).partial_cmp(&(b.page, b.rect[1])).unwrap_or(std::cmp::Ordering::Equal));
        ui.label(RichText::new(format!("IN THIS DOCUMENT  {}", list.len())).font(theme::medium(10.5)).color(p.faint));
        ui.add_space(4.0);
        self.list_hover = None;
        if list.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("No highlights or drawings yet.").color(p.faint));
            return action;
        }
        const ROW: f32 = 44.0;
        egui::ScrollArea::vertical().auto_shrink(false).id_salt(("markup-list", doc)).show_rows(ui, ROW, list.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for a in &list[range] {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::CLICK);
                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                let selected = self.selected == Some((doc, a.id));
                let bg = if selected { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
                ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), p.r(RADIUS_CTRL), bg);
                if resp.hovered() {
                    self.list_hover = Some(a.id);
                }
                let dot = a.color.map(color32).unwrap_or(p.faint);
                ui.painter().circle(pos2(rect.min.x + 14.0, rect.center().y - 7.0), 5.0, dot, Stroke::new(1.0, p.border));
                let x = rect.min.x + 28.0;
                ui.painter().text(pos2(x, rect.center().y - 7.0), Align2::LEFT_CENTER, a.kind.label(), theme::medium(12.0), p.text);
                ui.painter().text(pos2(rect.max.x - 8.0, rect.center().y - 7.0), Align2::RIGHT_CENTER, format!("p. {}", a.page + 1), theme::mono(11.0), p.faint);
                let snippet = if a.text.is_empty() { "—" } else { a.text.as_str() };
                let clip = Rect::from_min_max(pos2(x, rect.min.y), pos2(rect.max.x - 8.0, rect.max.y));
                ui.painter().with_clip_rect(clip).text(pos2(x, rect.center().y + 9.0), Align2::LEFT_CENTER, snippet, theme::mono(11.0), p.muted);
                if resp.clicked() {
                    self.selected = Some((doc, a.id));
                    action = Some(SidebarAction::Jump { page: a.page, top: a.rect[1] });
                }
                if resp.secondary_clicked() {
                    action = Some(SidebarAction::Edit(Edit::Delete { page: a.page, id: a.id }));
                }
                if !a.text.is_empty() && resp.hovered() {
                    resp.on_hover_text_at_pointer(format!("{}\n\nRight-click to delete", a.text));
                }
            }
        });
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simplify_keeps_corners_and_drops_noise() {
        let line: Vec<Point> = (0..=100).map(|i| (i as f32, 0.001 * (i % 2) as f32)).collect();
        assert_eq!(simplify(&line, 0.35), vec![(0.0, 0.0), (100.0, 0.0)]);
        let corner = vec![(0.0, 0.0), (5.0, 0.0), (10.0, 0.0), (10.0, 5.0), (10.0, 10.0)];
        assert_eq!(simplify(&corner, 0.35), vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)]);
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
            for p in [(0.0, 0.0), (600.0, 800.0), (123.0, 456.0), (0.0, 800.0), (600.0, 0.0)] {
                let back = g.to_page(g.to_screen(p));
                assert!((back.0 - p.0).abs() < 0.01 && (back.1 - p.1).abs() < 0.01, "rotation {rotation}: {p:?} came back as {back:?}");
            }
        }
    }

    #[test]
    fn view_rotation_maps_corners_clockwise() {
        let g = page_geom(90);
        // The page's top-left goes to the top-right of the displayed rectangle.
        assert_eq!(g.to_screen((0.0, 0.0)), pos2(10.0 + 800.0 * 2.0, 20.0));
        // A rectangle's width and height trade places.
        let r = g.rect_to_screen([0.0, 0.0, 60.0, 40.0]);
        assert!(r.min.x < r.max.x && r.min.y < r.max.y);
        assert!((r.width() - 40.0 * 2.0).abs() < 0.01, "{r:?}");
        assert!((r.height() - 60.0 * 2.0).abs() < 0.01, "{r:?}");
    }

    #[test]
    fn hit_prefers_the_smallest_mark() {
        let a = |id, rect| Annot { id, page: 0, kind: bookmark_core::AnnotKind::Highlight, color: None, rect, text: String::new() };
        let annots = vec![a(1, [0.0, 0.0, 500.0, 500.0]), a(2, [100.0, 100.0, 120.0, 110.0])];
        assert_eq!(hit(&annots, 0, (110.0, 105.0), 1.0).map(|a| a.id), Some(2));
        assert_eq!(hit(&annots, 0, (300.0, 300.0), 1.0).map(|a| a.id), Some(1));
        assert!(hit(&annots, 1, (110.0, 105.0), 1.0).is_none(), "other pages don't count");
    }
}
