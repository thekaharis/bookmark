//! Tabs: one per open document, each with its own view state, plus the
//! vertical tab strip drawn in the right-hand pane.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use bookmark_core::{Annot, Field, Link, Metadata, OutlineItem, PageSize};
use eframe::egui::{self, Align2, Color32, CursorIcon, Id, Rect, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2};

use crate::icons::{self, Icon};
use crate::recent::{Markers, Pos};
use crate::theme::{self, Palette};
use crate::keys::{Cmd, hint};
use crate::widgets::cmd_button;
use crate::config::Zoom;
use crate::worker::{DocId, EditState};

/// How the zoom follows the window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fit {
    None,
    Width,
    /// The whole (largest) page in view.
    Page,
}

/// Space around the whole stack of pages (the gap between pages is a setting).
const MARGIN: f32 = 28.0;
/// A jump puts the target this far below the top of the view, so it isn't flush.
const JUMP_INSET: f32 = MARGIN - 8.0;
/// Horizontal room left around the page when fitting it to the window.
const SIDE_MARGIN: f32 = 44.0;
/// Vertical room left in fit-page mode (above and below, and the floating page controls).
const FIT_PAGE_MARGIN: f32 = 92.0;
/// Fit-width never zooms past this; wide windows get a centred column instead of giant text.
const MAX_FIT_ZOOM: f32 = 1.5;
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 8.0;

/// A loaded document's static data plus its page layout.
pub struct OpenDoc {
    /// The PDF's own page sizes (rotation applied).
    pub base_sizes: Vec<PageSize>,
    /// Viewer-only rotation per page, clockwise, in `0 | 90 | 180 | 270`.
    pub view_rotations: Vec<i32>,
    /// Effective displayed sizes: `base_sizes` with each page's view rotation
    /// applied (quarter turns swap width and height).
    pub sizes: Vec<PageSize>,
    pub outline: Vec<OutlineItem>,
    /// Parent index of each outline item, and whether it has children.
    pub parent: Vec<Option<usize>>,
    pub has_children: Vec<bool>,
    /// Lowercased titles, so filtering the outline doesn't allocate per keystroke and row.
    pub titles_lower: Vec<String>,
    pub max_width: f32,
    pub max_height: f32,
    pub meta: Metadata,
    /// Top of each page in content coordinates at `layout_zoom`.
    pub tops: Vec<f32>,
    pub content: Vec2,
    pub layout_zoom: f32,
    pub layout_gap: f32,
}

impl OpenDoc {
    pub fn new(sizes: Vec<PageSize>, outline: Vec<OutlineItem>, meta: Metadata) -> Self {
        let mut parent = vec![None; outline.len()];
        let mut has_children = vec![false; outline.len()];
        let mut stack: Vec<usize> = Vec::new();
        for (i, item) in outline.iter().enumerate() {
            while stack.last().is_some_and(|&s| outline[s].depth >= item.depth) {
                stack.pop();
            }
            if let Some(&p) = stack.last() {
                parent[i] = Some(p);
                has_children[p] = true;
            }
            stack.push(i);
        }
        let titles_lower = outline.iter().map(|o| o.title.to_lowercase()).collect();
        let max_width = sizes.iter().map(|s| s.width).fold(0.0, f32::max);
        let max_height = sizes.iter().map(|s| s.height).fold(0.0, f32::max);
        Self {
            base_sizes: sizes.clone(),
            view_rotations: vec![0; sizes.len()],
            sizes,
            outline,
            parent,
            has_children,
            titles_lower,
            max_width,
            max_height,
            meta,
            tops: Vec::new(),
            content: Vec2::ZERO,
            layout_zoom: 0.0,
            layout_gap: 0.0,
        }
    }

    /// Viewer-only rotation of `page`, clockwise.
    pub fn view_rotation(&self, page: usize) -> i32 {
        self.view_rotations.get(page).copied().unwrap_or(0)
    }

    /// Whether any page has a viewer-only rotation.
    pub fn has_view_rotation(&self) -> bool {
        self.view_rotations.iter().any(|&r| r.rem_euclid(360) != 0)
    }

    /// Every page with a viewer-only rotation, for turning them into a real edit.
    pub fn pending_rotations(&self) -> Vec<(usize, i32)> {
        self.view_rotations.iter().copied().enumerate().filter(|&(_, deg)| deg.rem_euclid(360) != 0).collect()
    }

    /// Rotate one page's view clockwise by `delta` degrees.
    pub fn rotate_view_page(&mut self, page: usize, delta: i32) {
        if page >= self.view_rotations.len() {
            return;
        }
        self.view_rotations[page] = (self.view_rotations[page] + delta).rem_euclid(360);
        self.sizes[page] = effective_size(self.base_sizes[page], self.view_rotations[page]);
        self.recompute_max();
        self.layout_zoom = 0.0; // Tab::layout re-anchors and lays out again
    }

    /// Rotate every page's view clockwise by `delta` degrees.
    pub fn rotate_view_all(&mut self, delta: i32) {
        for (i, rot) in self.view_rotations.iter_mut().enumerate() {
            *rot = (*rot + delta).rem_euclid(360);
            self.sizes[i] = effective_size(self.base_sizes[i], *rot);
        }
        self.recompute_max();
        self.layout_zoom = 0.0;
    }

    /// Drop every viewer-only rotation, showing the PDF's own pages again.
    pub fn reset_view_rotation(&mut self) {
        self.view_rotations.iter_mut().for_each(|r| *r = 0);
        self.sizes.clone_from(&self.base_sizes);
        self.recompute_max();
        self.layout_zoom = 0.0;
    }

    /// A page changed in the PDF (e.g. it was rotated for real): update its base
    /// size, and with it the effective displayed size and the layout.
    pub fn set_base_size(&mut self, page: usize, size: PageSize) {
        if page >= self.base_sizes.len() || self.base_sizes[page] == size {
            return;
        }
        self.base_sizes[page] = size;
        self.sizes[page] = effective_size(size, self.view_rotations[page]);
        self.recompute_max();
        self.layout_zoom = 0.0;
    }

    /// Replace all base sizes (after a full rewrite and reopen).
    pub fn set_base_sizes(&mut self, sizes: Vec<PageSize>) {
        if sizes.len() != self.base_sizes.len() {
            self.base_sizes = sizes;
            self.view_rotations.resize(self.base_sizes.len(), 0);
            self.sizes = self
                .base_sizes
                .iter()
                .zip(&self.view_rotations)
                .map(|(&size, &rotation)| effective_size(size, rotation))
                .collect();
        } else {
            for (page, size) in sizes.into_iter().enumerate() {
                self.set_base_size(page, size);
            }
        }
        self.recompute_max();
        self.layout_zoom = 0.0;
    }

    fn recompute_max(&mut self) {
        self.max_width = self.sizes.iter().map(|s| s.width).fold(0.0, f32::max);
        self.max_height = self.sizes.iter().map(|s| s.height).fold(0.0, f32::max);
    }

    pub fn relayout(&mut self, zoom: f32, gap: f32) {
        self.tops.clear();
        let mut y = MARGIN;
        let mut w: f32 = 0.0;
        for s in &self.sizes {
            self.tops.push(y);
            y += s.height * zoom + gap;
            w = w.max(s.width * zoom);
        }
        self.content = vec2(w + 2.0 * MARGIN, y - gap + MARGIN + 56.0); // room for the floating pill
        self.layout_zoom = zoom;
        self.layout_gap = gap;
    }

    /// Index of the page under content-space y.
    pub fn page_at(&self, y: f32) -> usize {
        self.tops.partition_point(|&t| t <= y).saturating_sub(1)
    }

    pub fn ancestors(&self, mut i: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::from_fn(move || {
            let p = self.parent[i]?;
            i = p;
            Some(p)
        })
    }
}

/// A page's displayed size: quarter turns swap width and height.
fn effective_size(size: PageSize, rotation: i32) -> PageSize {
    if rotation.rem_euclid(180) != 0 { PageSize { width: size.height, height: size.width, ..size } } else { size }
}

/// The page at the top of a view scrolled to `scroll_y`, and the offset into it in points.
fn position_in(doc: &OpenDoc, scroll_y: f32) -> Option<Pos> {
    position_at(doc, scroll_y, doc.layout_zoom)
}

/// As [`position_in`], but with an explicit zoom: for re-anchoring after a
/// rotation invalidated `layout_zoom` while the page tops are still valid.
fn position_at(doc: &OpenDoc, scroll_y: f32, zoom: f32) -> Option<Pos> {
    if doc.tops.is_empty() {
        return None;
    }
    let y = scroll_y + JUMP_INSET;
    let page = doc.page_at(y);
    Some((page, ((y - doc.tops[page]) / zoom.max(1e-6)).max(0.0)))
}

#[allow(clippy::large_enum_variant)] // one per tab; boxing buys nothing
pub enum DocState {
    Loading,
    Ready(OpenDoc),
    Failed(String),
    /// An encrypted PDF waiting for its password.
    Locked { wrong: bool, input: String, focus: bool, reveal: bool },
}

/// Everything that belongs to one open document.
pub struct Tab {
    pub id: DocId,
    pub path: PathBuf,
    pub state: DocState,

    pub zoom: f32,
    pub fit: Fit,
    pub scroll: Vec2,
    pub pending_scroll: Option<Vec2>,
    /// Largest valid scroll offset, as of last frame (content minus viewport).
    pub max_scroll: Vec2,
    pub current_page: usize,
    pub page_input: String,
    /// Pages MuPDF failed to render; not retried, so one bad page can't loop.
    pub failed_pages: HashSet<usize>,

    pub filter: String,
    pub expanded: HashSet<usize>,
    pub last_active: Option<usize>,
    pub tree_scroll_to: bool,

    /// WordStar place markers 0–9 (^K n sets, ^Q n jumps).
    pub markers: Markers,
    /// Positions before big jumps, for ^Q P.
    pub back: Vec<Pos>,
    /// A jump waiting for the page layout (resolved by the canvas before scrolling).
    pub pending_jump: Option<(usize, Option<f32>)>,

    /// Highlights, drawings and other annotations, as last reported by the worker.
    pub annots: Vec<Annot>,
    /// Form fields, as last reported by the worker.
    pub fields: Vec<Field>,
    /// Clickable links, as last reported by the worker.
    pub links: Vec<Link>,
    /// Unsaved changes and undo/redo availability.
    pub edit: EditState,
    /// The password that unlocked this document, kept so a split can reopen it.
    /// Cleared after a wrong entry, and with the tab when it closes.
    pub password: Option<String>,
}

impl Tab {
    pub fn new(id: DocId, path: PathBuf, zoom: Zoom) -> Self {
        let (zoom, fit) = match zoom {
            Zoom::FitWidth => (1.0, Fit::Width),
            Zoom::FitPage => (1.0, Fit::Page),
            Zoom::Scale(z) => (z.clamp(MIN_ZOOM, MAX_ZOOM), Fit::None),
        };
        Self {
            id,
            path,
            state: DocState::Loading,
            zoom,
            fit,
            scroll: Vec2::ZERO,
            pending_scroll: None,
            max_scroll: Vec2::ZERO,
            current_page: 0,
            page_input: String::new(),
            failed_pages: HashSet::new(),
            filter: String::new(),
            expanded: HashSet::new(),
            last_active: None,
            tree_scroll_to: false,
            markers: [None; 10],
            back: Vec::new(),
            pending_jump: None,
            annots: Vec::new(),
            fields: Vec::new(),
            links: Vec::new(),
            edit: EditState::default(),
            password: None,
        }
    }

    pub fn doc(&self) -> Option<&OpenDoc> {
        match &self.state {
            DocState::Ready(d) => Some(d),
            _ => None,
        }
    }

    pub fn doc_mut(&mut self) -> Option<&mut OpenDoc> {
        match &mut self.state {
            DocState::Ready(d) => Some(d),
            _ => None,
        }
    }

    pub fn name(&self) -> String {
        file_name(&self.path)
    }

    pub fn page_count(&self) -> Option<usize> {
        self.doc().map(|d| d.sizes.len())
    }

    /// Scroll so `page` (plus `top_pt` points into it) is at the top of the view.
    /// Applied by the canvas once the layout for the current zoom exists.
    pub fn jump_to(&mut self, page: usize, top_pt: Option<f32>) {
        self.pending_jump = Some((page, top_pt));
    }

    /// Prepare for drawing on a canvas of `size` points: apply the fit zoom,
    /// lay out the pages `gap` points apart, and turn a pending jump into a
    /// scroll offset.
    pub fn layout(&mut self, size: Vec2, gap: f32) {
        let DocState::Ready(doc) = &mut self.state else { return };
        let fit_w = (size.x - 2.0 * SIDE_MARGIN) / doc.max_width;
        let z = match self.fit {
            Fit::None => None,
            Fit::Width => Some(fit_w),
            Fit::Page => Some(fit_w.min((size.y - FIT_PAGE_MARGIN) / doc.max_height)),
        };
        let mut fit_zoom_changed = false;
        if let Some(z) = z.map(|z| z.clamp(MIN_ZOOM, MAX_FIT_ZOOM))
            && (z - self.zoom).abs() > 1e-3
        {
            self.pending_scroll.get_or_insert(vec2(0.0, self.scroll.y * z / self.zoom));
            self.zoom = z;
            fit_zoom_changed = true;
        }
        if doc.layout_zoom != self.zoom || doc.layout_gap != gap {
            // A new gap (same zoom) moves every page: stay on the same spot of the same page.
            // Zoom changes keep their place through `pending_scroll`.
            // `layout_zoom == 0` means a page size changed under us (rotation); the
            // tops are still from the last layout at this zoom, so use them to
            // re-anchor rather than letting the viewport jump.
            let anchor = if self.pending_jump.is_none() && !fit_zoom_changed && (doc.layout_zoom == self.zoom || doc.layout_zoom == 0.0) {
                if doc.layout_zoom == 0.0 { position_at(doc, self.scroll.y, self.zoom) } else { position_in(doc, self.scroll.y) }
            } else {
                None
            };
            doc.relayout(self.zoom, gap);
            if let Some((page, off)) = anchor {
                self.pending_jump = Some((page, Some(off)));
            }
        }
        if let Some((page, top)) = self.pending_jump.take()
            && let Some(last) = doc.sizes.len().checked_sub(1)
        {
            let page = page.min(last);
            let y = doc.tops[page] + top.unwrap_or(0.0) * self.zoom - JUMP_INSET;
            // Clamp only once the content size is known (max_scroll is zero before the first frame).
            let y = if self.max_scroll.y > 0.0 { y.clamp(0.0, self.max_scroll.y) } else { y.max(0.0) };
            self.pending_scroll = Some(vec2(self.scroll.x, y));
        }
    }

    pub fn zoom_by(&mut self, factor: f32, viewport_h: f32) {
        self.set_zoom(self.zoom * factor, viewport_h);
    }

    pub fn set_zoom(&mut self, z: f32, viewport_h: f32) {
        self.fit = Fit::None;
        let z = z.clamp(MIN_ZOOM, MAX_ZOOM);
        if (z - self.zoom).abs() < f32::EPSILON {
            return;
        }
        // Keep the point at the viewport centre fixed while zooming.
        let ratio = z / self.zoom;
        let centre = self.scroll.y + viewport_h / 2.0;
        self.pending_scroll = Some(vec2(self.scroll.x * ratio, (centre * ratio - viewport_h / 2.0).max(0.0)));
        self.zoom = z;
    }

    /// Current position: the page at the top of the viewport and the offset into it, in points.
    pub fn position(&self) -> Option<Pos> {
        position_in(self.doc()?, self.scroll.y)
    }

    /// Switch between fitting `fit` and the current zoom.
    pub fn toggle_fit(&mut self, fit: Fit) {
        self.fit = if self.fit == fit { Fit::None } else { fit };
    }

    /// Record the current position so ^Q P can return to it.
    pub fn remember(&mut self) {
        if let Some(pos) = self.position()
            && self.back.last().is_none_or(|&(p, o)| p != pos.0 || (o - pos.1).abs() > 2.0)
        {
            self.back.push(pos);
            if self.back.len() > 64 {
                self.back.remove(0);
            }
        }
    }

    /// Jump that the user would want to undo with ^Q P.
    pub fn leap_to(&mut self, page: usize, top_pt: Option<f32>) {
        self.remember();
        self.jump_to(page, top_pt);
    }

    pub fn go_back(&mut self) -> bool {
        match self.back.pop() {
            Some((page, off)) => {
                self.jump_to(page, Some(off));
                true
            }
            None => false,
        }
    }

    /// Scroll relative to the current position, staying inside the content.
    /// A request that wouldn't move anything (e.g. scrolling sideways when the
    /// page already fits the window) does nothing at all.
    pub fn scroll_by(&mut self, dx: f32, dy: f32) {
        let base = self.pending_scroll.unwrap_or(self.scroll);
        let target = self.clamp_scroll(base + vec2(dx, dy));
        if target != base {
            self.pending_scroll = Some(target);
        }
    }

    pub fn clamp_scroll(&self, v: Vec2) -> Vec2 {
        vec2(v.x.clamp(0.0, self.max_scroll.x), v.y.clamp(0.0, self.max_scroll.y))
    }

    /// Next/previous outline entry relative to the reading position.
    /// `chapters`: only top-level entries.
    pub fn section_target(&self, forward: bool, chapters: bool) -> Option<(usize, Option<f32>)> {
        let doc = self.doc()?;
        let (page, off) = self.position()?;
        // Order positions as page + fraction of a (huge) page, so one number compares both.
        let key = |p: usize, top: f32| p as f64 * 100_000.0 + top as f64;
        let here = key(page, off);
        let targets = doc
            .outline
            .iter()
            .filter(|o| !chapters || o.depth == 0)
            .filter_map(|o| Some((key(o.page?, o.top.unwrap_or(0.0)), (o.page?, o.top))));
        let best = if forward {
            targets.filter(|(k, _)| *k > here + 4.0).min_by(|a, b| a.0.total_cmp(&b.0))
        } else {
            targets.filter(|(k, _)| *k < here - 4.0).max_by(|a, b| a.0.total_cmp(&b.0))
        };
        best.map(|(_, target)| target)
    }

    /// The outline entry for the section being read.
    pub fn active_outline(&self) -> Option<usize> {
        let doc = self.doc()?;
        doc.outline.iter().rposition(|o| o.page.is_some_and(|p| p <= self.current_page))
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

// ------------------------------------------------------------------ the strip

pub enum TabAction {
    Activate(DocId),
    Close(DocId),
    /// Live reorder while dragging: move tab `from` to index `to`.
    Move { from: usize, to: usize },
    Open,
}

pub const TAB_H: f32 = 44.0;

pub fn strip(ui: &mut Ui, p: &Palette, tabs: &[Tab], active: Option<DocId>) -> Option<TabAction> {
    let mut action = None;

    // Header, aligned with the sidebar's segmented control.
    let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    ui.painter().text(head.left_center() + vec2(6.0, 0.0), Align2::LEFT_CENTER, "OPEN", theme::medium(10.5), p.faint);
    if !tabs.is_empty() {
        let w = ui.painter().layout_no_wrap("OPEN".into(), theme::medium(10.5), p.faint).size().x;
        ui.painter().text(head.left_center() + vec2(14.0 + w, 0.0), Align2::LEFT_CENTER, tabs.len().to_string(), theme::mono(10.5), p.faint);
    }
    let plus = Rect::from_center_size(head.right_center() - vec2(13.0, 0.0), vec2(26.0, 26.0));
    if ui.scope_builder(egui::UiBuilder::new().max_rect(plus), |ui| cmd_button(ui, Icon::Plus, "Open…", Cmd::Open, false)).inner.clicked() {
        action = Some(TabAction::Open);
    }
    ui.add_space(6.0);

    if tabs.is_empty() {
        ui.add_space(10.0);
        ui.label(RichText::new("  No open files").color(p.faint));
        return action;
    }

    let pointer = ui.ctx().pointer_interact_pos();
    let mut rows: Vec<Rect> = Vec::with_capacity(tabs.len());
    let mut dragging: Option<usize> = None;

    egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("tab-strip").show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for (i, tab) in tabs.iter().enumerate() {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), TAB_H), Sense::hover());
            rows.push(rect);
            let id = Id::unique(("tab", tab.id));
            let resp = ui.interact(rect, id, Sense::CLICK | Sense::DRAG).on_hover_cursor(CursorIcon::PointingHand);
            let is_active = active == Some(tab.id);
            if resp.dragged() {
                dragging = Some(i);
            }

            // Close button: visible on hover and on the active tab.
            let close_rect = Rect::from_center_size(pos2(rect.max.x - 18.0, rect.center().y), vec2(22.0, 22.0));
            let close = ui.interact(close_rect, id.with("close"), Sense::CLICK);
            let close = if close.hovered() { close.on_hover_text(format!("Close  {}", hint(Cmd::CloseTab))) } else { close };
            let show_close = resp.hovered() || close.hovered() || is_active;

            if close.clicked() || resp.middle_clicked() {
                action = Some(TabAction::Close(tab.id));
            } else if resp.clicked() || resp.drag_started() {
                action = Some(TabAction::Activate(tab.id));
            }

            if !ui.is_rect_visible(rect) {
                continue;
            }
            let painter = ui.painter();
            let bg = if is_active || resp.dragged() {
                p.selected
            } else if resp.hovered() || close.hovered() {
                p.hover
            } else {
                Color32::TRANSPARENT
            };
            painter.rect_filled(rect, p.r(8), bg);
            if is_active {
                let bar = Rect::from_min_size(pos2(rect.min.x + 3.0, rect.min.y + 11.0), vec2(2.5, TAB_H - 22.0));
                painter.rect_filled(bar, 2, p.accent);
            }

            let icon_rect = icons::square(pos2(rect.min.x + 20.0, rect.center().y), 16.0);
            icons::paint(painter, Icon::Document, icon_rect, if is_active { p.text } else { p.muted });
            if tab.edit.dirty {
                // Unsaved highlights or drawings.
                painter.circle(icon_rect.right_top() + vec2(-1.0, 2.0), 3.5, p.accent, Stroke::new(1.5, if bg == Color32::TRANSPARENT { p.pane } else { bg }));
            }

            let text_x = rect.min.x + 36.0;
            let right = if show_close { close_rect.min.x - 4.0 } else { rect.max.x - 10.0 };
            let clip = Rect::from_min_max(pos2(text_x, rect.min.y), pos2(right, rect.max.y));
            let name_font = if is_active { theme::medium(12.0) } else { theme::mono(12.0) };
            let name_color = if is_active || resp.hovered() { p.text } else { p.text.gamma_multiply(0.85) };
            let name_w = painter.with_clip_rect(clip).text(pos2(text_x, rect.center().y - 7.5), Align2::LEFT_CENTER, tab.name(), name_font, name_color).width();
            if name_w > clip.width() {
                let fade = Rect::from_min_max(pos2(right - 22.0, rect.min.y), pos2(right, rect.max.y));
                crate::widgets::fade_right(ui, fade, if bg == Color32::TRANSPARENT { p.pane } else { bg });
            }

            let (sub, sub_color) = match &tab.state {
                DocState::Loading => ("Opening…".to_owned(), p.faint),
                DocState::Failed(_) => ("Couldn't open".to_owned(), p.danger),
                DocState::Locked { .. } => ("Locked".to_owned(), p.accent),
                DocState::Ready(d) => (format!("p. {} / {}", tab.current_page + 1, d.sizes.len()), p.faint),
            };
            painter.with_clip_rect(clip).text(pos2(text_x, rect.center().y + 8.5), Align2::LEFT_CENTER, sub, theme::mono(10.5), sub_color);

            if show_close {
                if close.hovered() {
                    painter.rect_filled(close_rect, p.r(6), p.selected);
                }
                let c = if close.hovered() { p.text } else { p.muted };
                icons::paint(painter, Icon::Close, icons::square(close_rect.center(), 12.0), c);
            }

            if resp.hovered() {
                let tip = match &tab.state {
                    DocState::Failed(e) => format!("{}\n\n{e}", tab.path.display()),
                    DocState::Locked { .. } => format!("{}\n\nPassword required", tab.path.display()),
                    _ if tab.edit.dirty => format!("{}\n\nUnsaved changes", tab.path.display()),
                    _ => tab.path.display().to_string(),
                };
                resp.on_hover_text_at_pointer(tip);
            }
        }
    });

    // Live reorder: when the dragged tab's pointer is over another row, move it there.
    if let (Some(from), Some(ptr)) = (dragging, pointer)
        && let Some(to) = rows.iter().position(|r| r.y_range().contains(ptr.y))
        && to != from
    {
        action = Some(TabAction::Move { from, to });
    }
    if dragging.is_some() {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        // Slight separation line under the strip while dragging, for orientation.
        if let Some(last) = rows.last() {
            ui.painter().hline(last.x_range(), last.max.y + 4.0, Stroke::new(1.0, p.border));
        }
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use bookmark_core::{Metadata, OutlineItem, PageSize};

    fn item(title: &str, depth: usize, page: usize) -> OutlineItem {
        OutlineItem { title: title.into(), depth, page: Some(page), top: None, uri: None }
    }

    /// A 20-page document: chapters on pages 0, 10; sections on 3, 6, 13.
    fn tab_at(page: usize) -> Tab {
        let sizes = vec![PageSize { width: 600.0, height: 800.0, ..Default::default() }; 20];
        let outline = vec![item("Ch 1", 0, 0), item("1.1", 1, 3), item("1.2", 1, 6), item("Ch 2", 0, 10), item("2.1", 1, 13)];
        let mut doc = OpenDoc::new(sizes, outline, Metadata::default());
        doc.relayout(1.0, 16.0);
        let mut t = Tab::new(1, "x.pdf".into(), Zoom::FitWidth);
        t.scroll = vec2(0.0, doc.tops[page] - JUMP_INSET);
        t.state = DocState::Ready(doc);
        t
    }

    #[test]
    fn position_round_trips() {
        assert_eq!(tab_at(7).position().unwrap().0, 7);
    }

    #[test]
    fn fit_page_shows_a_whole_page() {
        let mut t = tab_at(0);
        t.fit = Fit::Page;
        t.layout(vec2(1200.0, 700.0), 16.0);
        assert!((800.0 * t.zoom - (700.0 - FIT_PAGE_MARGIN)).abs() < 0.5, "the page's height fits: zoom {}", t.zoom);
        t.toggle_fit(Fit::Page);
        assert_eq!(t.fit, Fit::None);
    }

    #[test]
    fn a_new_page_gap_keeps_the_reading_position() {
        let mut t = tab_at(7);
        t.fit = Fit::None;
        t.scroll.y += 100.0; // partway down page 7
        let before = t.position().unwrap();
        t.layout(vec2(800.0, 600.0), 40.0);
        t.scroll = t.pending_scroll.take().expect("re-anchored");
        let after = t.position().unwrap();
        assert_eq!(after.0, before.0);
        assert!((after.1 - before.1).abs() < 0.01, "{after:?} vs {before:?}");
    }

    #[test]
    fn sections_and_chapters() {
        let t = tab_at(7);
        assert_eq!(t.section_target(true, false), Some((10, None)));
        assert_eq!(t.section_target(false, false), Some((6, None)));
        assert_eq!(t.section_target(true, true), Some((10, None)));
        assert_eq!(t.section_target(false, true), Some((0, None)));
        assert_eq!(tab_at(13).section_target(true, false), None, "nothing after the last section");
    }

    #[test]
    fn back_returns_to_where_you_were() {
        let mut t = tab_at(4);
        t.leap_to(15, None);
        assert_eq!(t.pending_jump, Some((15, None)));
        assert!(t.go_back());
        assert_eq!(t.pending_jump.map(|j| j.0), Some(4));
        assert!(!t.go_back());
    }

    #[test]
    fn view_rotation_swaps_dimensions_and_can_be_reset() {
        let mut t = tab_at(7);
        t.fit = Fit::None;
        let before = t.position().unwrap();
        let doc = t.doc_mut().unwrap();
        assert_eq!((doc.sizes[7].width, doc.sizes[7].height), (600.0, 800.0));

        doc.rotate_view_page(7, 90);
        assert_eq!((doc.base_sizes[7].width, doc.base_sizes[7].height), (600.0, 800.0), "the PDF's own size is untouched");
        assert_eq!((doc.sizes[7].width, doc.sizes[7].height), (800.0, 600.0), "a quarter turn swaps the displayed size");
        assert_eq!(doc.view_rotation(7), 90);
        assert!(doc.has_view_rotation());
        assert_eq!(doc.pending_rotations(), vec![(7, 90)]);

        // The layout that follows re-anchors to the page being read.
        t.layout(vec2(900.0, 700.0), 16.0);
        t.scroll = t.pending_scroll.take().expect("re-anchored after rotation");
        let after = t.position().unwrap();
        assert_eq!(after.0, before.0);
        assert!((after.1 - before.1).abs() < 0.01, "{after:?} vs {before:?}");

        t.doc_mut().unwrap().reset_view_rotation();
        let doc = t.doc().unwrap();
        assert_eq!((doc.sizes[7].width, doc.sizes[7].height), (600.0, 800.0));
        assert!(!doc.has_view_rotation());
        assert!(doc.pending_rotations().is_empty());
    }

    #[test]
    fn rotating_all_pages_and_updating_a_base_size() {
        let mut t = tab_at(0);
        let doc = t.doc_mut().unwrap();
        doc.rotate_view_all(-90);
        assert!(doc.view_rotations.iter().all(|&r| r == 270));
        assert_eq!((doc.sizes[3].width, doc.sizes[3].height), (800.0, 600.0));

        // A permanent PDF rotation updates the base size; the view rotation stacks on it.
        doc.set_base_size(3, PageSize { width: 700.0, height: 900.0, x0: 0.0, y0: 0.0 });
        assert_eq!((doc.sizes[3].width, doc.sizes[3].height), (900.0, 700.0));
        assert_eq!(doc.base_sizes[3].width, 700.0);
    }
}

#[cfg(test)]
mod scroll_tests {
    use super::*;

    #[test]
    fn sideways_scroll_is_a_no_op_when_the_page_fits() {
        let mut t = Tab::new(1, "x.pdf".into(), Zoom::FitWidth);
        t.max_scroll = vec2(0.0, 5000.0); // zoomed out: no horizontal room
        t.scroll_by(96.0, 0.0);
        assert_eq!(t.pending_scroll, None, "^D must not request any scroll");
        t.scroll_by(-96.0, 0.0);
        assert_eq!(t.pending_scroll, None, "^S at the left edge neither");
    }

    #[test]
    fn scrolling_stops_at_the_edges() {
        let mut t = Tab::new(1, "x.pdf".into(), Zoom::FitWidth);
        t.max_scroll = vec2(200.0, 1000.0);
        t.scroll = vec2(150.0, 980.0);
        t.scroll_by(96.0, 48.0);
        assert_eq!(t.pending_scroll, Some(vec2(200.0, 1000.0)));
    }
}
