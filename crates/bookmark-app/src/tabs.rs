//! Open-document tabs: per-tab layout, scroll/zoom/history state, and the
//! vertical tab strip drawn in the right-hand pane.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use bookmark_core::{Annot, Field, Link, Metadata, OutlineItem, PageSize};
use eframe::egui::{self, Align2, Color32, CursorIcon, Id, Rect, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2};

use crate::config::Zoom;
use crate::icons::{self, Icon};
use crate::keys::{Cmd, hint};
use crate::recent::{Markers, Pos};
use crate::theme::{self, Palette};
use crate::widgets::cmd_button;
use crate::worker::{DocId, EditState};

/// How zoom adapts to the viewport size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fit {
    None,
    Width,
    /// Fit the entire (tallest) page inside the viewport.
    Page,
}

/// Outer padding around the page stack.
const STACK_MARGIN: f32 = 28.0;
/// Offset below the top of the viewport where jumps land so pages aren't flush.
const JUMP_INSET: f32 = STACK_MARGIN - 8.0;
/// Horizontal room around pages in fit-width mode: the stack margin on each side,
/// so a fitted page spans the canvas without needing a horizontal scroll.
const SIDE_MARGIN: f32 = STACK_MARGIN;
/// Vertical room reserved in fit-page mode (margins + floating page pill).
const FIT_PAGE_MARGIN: f32 = 92.0;
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 8.0;

/// Static document metadata, outline tree, and computed vertical page layout.
pub struct OpenDoc {
    /// The PDF's own page sizes (PDF `/Rotate` already applied).
    pub base_sizes: Vec<PageSize>,
    /// Viewer-only clockwise rotation per page (`0 | 90 | 180 | 270`).
    pub view_rotations: Vec<i32>,
    /// Effective displayed page sizes (`base_sizes` with `view_rotations` applied).
    pub sizes: Vec<PageSize>,
    pub outline: Vec<OutlineItem>,
    /// Parent index for each outline item, and whether it has child items.
    pub parent: Vec<Option<usize>>,
    pub has_children: Vec<bool>,
    /// Pre-lowercased outline titles so outline filtering avoids per-frame allocations.
    pub titles_lower: Vec<String>,
    pub max_width: f32,
    pub max_height: f32,
    /// The most common page width, which fit-width sizes to the canvas.
    pub typical_width: f32,
    /// Per-page multiplier on the tab zoom. All 1.0, except in fit-width mode, where
    /// each page is scaled so it spans the same width (spreads, odd-sized and
    /// rotated pages included).
    pub page_scale: Vec<f32>,
    /// Whether `page_scale` currently holds the fit-width scales.
    pub scaled_to_width: bool,
    pub meta: Metadata,
    /// Content-space Y coordinate of each page's top edge at `layout_zoom`.
    pub page_tops: Vec<f32>,
    pub content_size: Vec2,
    pub layout_zoom: f32,
    pub layout_gap: f32,
}

impl OpenDoc {
    pub fn new(sizes: Vec<PageSize>, outline: Vec<OutlineItem>, meta: Metadata) -> Self {
        let mut parent = vec![None; outline.len()];
        let mut has_children = vec![false; outline.len()];
        let mut ancestor_stack: Vec<usize> = Vec::new();
        for (idx, item) in outline.iter().enumerate() {
            while ancestor_stack.last().is_some_and(|&top| outline[top].depth >= item.depth) {
                ancestor_stack.pop();
            }
            if let Some(&parent_idx) = ancestor_stack.last() {
                parent[idx] = Some(parent_idx);
                has_children[parent_idx] = true;
            }
            ancestor_stack.push(idx);
        }

        let titles_lower = outline.iter().map(|item| item.title.to_lowercase()).collect();
        let max_width = sizes.iter().map(|s| s.width).fold(0.0, f32::max);
        let max_height = sizes.iter().map(|s| s.height).fold(0.0, f32::max);
        let typical_width = typical_width(&sizes);
        let page_scale = vec![1.0; sizes.len()];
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
            typical_width,
            page_scale,
            scaled_to_width: false,
            meta,
            page_tops: Vec::new(),
            content_size: Vec2::ZERO,
            layout_zoom: 0.0,
            layout_gap: 0.0,
        }
    }

    pub fn view_rotation(&self, page: usize) -> i32 {
        self.view_rotations.get(page).copied().unwrap_or(0)
    }

    pub fn has_view_rotation(&self) -> bool {
        self.view_rotations.iter().any(|&deg| deg.rem_euclid(360) != 0)
    }

    /// All `(page, degrees)` pairs with non-zero viewer-only rotation.
    pub fn pending_rotations(&self) -> Vec<(usize, i32)> {
        self.view_rotations
            .iter()
            .copied()
            .enumerate()
            .filter(|&(_, deg)| deg.rem_euclid(360) != 0)
            .collect()
    }

    pub fn rotate_view_page(&mut self, page: usize, delta: i32) {
        if page >= self.view_rotations.len() {
            return;
        }
        self.view_rotations[page] = (self.view_rotations[page] + delta).rem_euclid(360);
        self.sizes[page] = rotated_size(self.base_sizes[page], self.view_rotations[page]);
        self.recompute_max_bounds();
        self.layout_zoom = 0.0; // triggers re-anchor & relayout in `Tab::layout`
    }

    pub fn rotate_view_all(&mut self, delta: i32) {
        for (idx, rot) in self.view_rotations.iter_mut().enumerate() {
            *rot = (*rot + delta).rem_euclid(360);
            self.sizes[idx] = rotated_size(self.base_sizes[idx], *rot);
        }
        self.recompute_max_bounds();
        self.layout_zoom = 0.0;
    }

    pub fn reset_view_rotation(&mut self) {
        self.view_rotations.fill(0);
        self.sizes.clone_from(&self.base_sizes);
        self.recompute_max_bounds();
        self.layout_zoom = 0.0;
    }

    /// Update one page's base size after a permanent PDF rotation.
    pub fn set_base_size(&mut self, page: usize, size: PageSize) {
        if page >= self.base_sizes.len() || self.base_sizes[page] == size {
            return;
        }
        self.base_sizes[page] = size;
        self.sizes[page] = rotated_size(size, self.view_rotations[page]);
        self.recompute_max_bounds();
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
                .map(|(&size, &rot)| rotated_size(size, rot))
                .collect();
        } else {
            for (page, size) in sizes.into_iter().enumerate() {
                self.set_base_size(page, size);
            }
        }
        self.recompute_max_bounds();
        self.layout_zoom = 0.0;
    }

    fn recompute_max_bounds(&mut self) {
        self.max_width = self.sizes.iter().map(|s| s.width).fold(0.0, f32::max);
        self.max_height = self.sizes.iter().map(|s| s.height).fold(0.0, f32::max);
        self.typical_width = typical_width(&self.sizes);
    }

    /// Zoom for `page`: the tab zoom times that page's fit-width scale.
    pub fn page_zoom(&self, page: usize, zoom: f32) -> f32 {
        zoom * self.page_scale.get(page).copied().unwrap_or(1.0)
    }

    /// Scale every page to `typical_width` (fit width) or back to a uniform zoom.
    fn set_page_scales(&mut self, to_width: bool) {
        self.page_scale.resize(self.sizes.len(), 1.0);
        for (scale, size) in self.page_scale.iter_mut().zip(&self.sizes) {
            *scale = if to_width && size.width > 0.0 { self.typical_width / size.width } else { 1.0 };
        }
        self.scaled_to_width = to_width;
    }

    pub fn relayout(&mut self, zoom: f32, gap: f32) {
        self.page_tops.clear();
        let mut y = STACK_MARGIN;
        let mut widest: f32 = 0.0;
        for (page, size) in self.sizes.iter().enumerate() {
            let page_zoom = self.page_zoom(page, zoom);
            self.page_tops.push(y);
            y += size.height * page_zoom + gap;
            widest = widest.max(size.width * page_zoom);
        }
        // Extra 56 pt at the bottom leaves room below the last page for the floating page pill.
        self.content_size = vec2(widest + 2.0 * STACK_MARGIN, y - gap + STACK_MARGIN + 56.0);
        self.layout_zoom = zoom;
        self.layout_gap = gap;
    }

    /// Zero-based page index containing content-space vertical coordinate `y`.
    pub fn page_at(&self, y: f32) -> usize {
        self.page_tops.partition_point(|&top| top <= y).saturating_sub(1)
    }

    pub fn ancestors(&self, mut idx: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::from_fn(move || {
            let parent_idx = self.parent[idx]?;
            idx = parent_idx;
            Some(parent_idx)
        })
    }
}

/// Effective displayed size after `rotation` degrees (quarter turns swap width and height).
fn rotated_size(size: PageSize, rotation: i32) -> PageSize {
    if rotation.rem_euclid(180) != 0 {
        PageSize { width: size.height, height: size.width, ..size }
    } else {
        size
    }
}

/// The most common page width (to the nearest point), preferring the narrower width on
/// ties. Fit width sizes this to the canvas, so occasional spreads don't shrink every page.
fn typical_width(sizes: &[PageSize]) -> f32 {
    let mut widths: Vec<i64> = sizes.iter().map(|s| s.width.round() as i64).collect();
    widths.sort_unstable();
    let mut best = (0usize, 0i64);
    for run in widths.chunk_by(|a, b| a == b) {
        if run.len() > best.0 {
            best = (run.len(), run[0]);
        }
    }
    // Use an actual page width from that group so its scale is exactly 1.
    sizes
        .iter()
        .map(|s| s.width)
        .find(|w| w.round() as i64 == best.1)
        .unwrap_or(1.0)
}

/// Convert a vertical scroll offset into `(page, offset_pt)` at `zoom`.
fn position_at(doc: &OpenDoc, scroll_y: f32, zoom: f32) -> Option<Pos> {
    if doc.page_tops.is_empty() {
        return None;
    }
    let content_y = scroll_y + JUMP_INSET;
    let page = doc.page_at(content_y);
    let offset_pt = ((content_y - doc.page_tops[page]) / doc.page_zoom(page, zoom).max(1e-6)).max(0.0);
    Some((page, offset_pt))
}

#[allow(clippy::large_enum_variant)] // one per tab; boxing buys nothing
pub enum DocState {
    Loading,
    Ready(OpenDoc),
    Failed(String),
    /// Encrypted PDF waiting for its password.
    Locked { wrong: bool, input: String, focus: bool, reveal: bool },
}

/// Complete view and editing state for one open document tab.
pub struct Tab {
    pub id: DocId,
    pub path: PathBuf,
    pub state: DocState,

    pub zoom: f32,
    pub fit: Fit,
    pub scroll: Vec2,
    pub pending_scroll: Option<Vec2>,
    /// Maximum valid scroll offset from the previous frame (`content_size - viewport_size`).
    pub max_scroll: Vec2,
    pub current_page: usize,
    pub page_input: String,
    /// Pages that failed to render; skipped on future frames to prevent retry loops.
    pub failed_pages: HashSet<usize>,

    pub filter: String,
    pub expanded: HashSet<usize>,
    pub last_active_outline: Option<usize>,
    pub scroll_outline_to_active: bool,

    /// WordStar place markers 0–9 (`^K n` sets, `^Q n` jumps).
    pub markers: Markers,
    /// Reading positions saved before leaps, popped by `^Q P` (Back).
    pub jump_history: Vec<Pos>,
    /// Deferred jump resolved once layout exists for the current zoom.
    pub pending_jump: Option<(usize, Option<f32>)>,

    pub annots: Vec<Annot>,
    pub fields: Vec<Field>,
    pub links: Vec<Link>,
    pub edit: EditState,
    /// Password that unlocked this PDF (kept so Split can reopen it; cleared on close).
    pub password: Option<String>,
}

impl Tab {
    pub fn new(id: DocId, path: PathBuf, initial_zoom: Zoom) -> Self {
        let (zoom, fit) = match initial_zoom {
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
            last_active_outline: None,
            scroll_outline_to_active: false,
            markers: [None; 10],
            jump_history: Vec::new(),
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
            DocState::Ready(doc) => Some(doc),
            _ => None,
        }
    }

    pub fn doc_mut(&mut self) -> Option<&mut OpenDoc> {
        match &mut self.state {
            DocState::Ready(doc) => Some(doc),
            _ => None,
        }
    }

    pub fn name(&self) -> String {
        file_name(&self.path)
    }

    pub fn page_count(&self) -> Option<usize> {
        self.doc().map(|doc| doc.sizes.len())
    }

    /// Schedule a jump to `page` (plus optional `top_pt` points down the page).
    pub fn jump_to(&mut self, page: usize, top_pt: Option<f32>) {
        self.pending_jump = Some((page, top_pt));
    }

    /// Recompute fit zoom, lay out pages `gap` points apart, and resolve any pending jump.
    pub fn layout(&mut self, viewport: Vec2, gap: f32) {
        let DocState::Ready(doc) = &mut self.state else { return };
        let fit_width_px = viewport.x - 2.0 * SIDE_MARGIN;
        let fit_zoom = match self.fit {
            Fit::None => None,
            // Every page is scaled to `typical_width` (see `page_scale`), so this fills the canvas.
            Fit::Width => Some(fit_width_px / doc.typical_width),
            Fit::Page => Some((fit_width_px / doc.max_width).min((viewport.y - FIT_PAGE_MARGIN) / doc.max_height)),
        };

        if let Some(target_zoom) = fit_zoom.map(|z| z.clamp(MIN_ZOOM, MAX_ZOOM))
            && (target_zoom - self.zoom).abs() > 1e-3
        {
            self.zoom = target_zoom;
        }

        let to_width = self.fit == Fit::Width;
        if doc.layout_zoom != self.zoom || doc.layout_gap != gap || doc.scaled_to_width != to_width {
            let prev_zoom = doc.layout_zoom;
            // Entering or leaving fit width rescales pages even when the tab zoom is unchanged.
            let zoom_changed = prev_zoom > 0.0 && (prev_zoom != self.zoom || doc.scaled_to_width != to_width);
            // Keep the exact document point at viewport center fixed across zoom changes
            // (page gaps don't scale with zoom, so multiplying scroll.y by zoom ratio drifts).
            let zoom_anchor = if self.pending_jump.is_none() && zoom_changed && !doc.page_tops.is_empty() {
                let center_y = self.scroll.y + viewport.y / 2.0;
                let page = doc.page_at(center_y);
                let prev_page_zoom = doc.page_zoom(page, prev_zoom);
                let offset_pt = (center_y - doc.page_tops[page]) / prev_page_zoom;
                let old_content_w = doc.content_size.x.max(viewport.x);
                let dx_from_center = (self.scroll.x + viewport.x / 2.0) - old_content_w / 2.0;
                Some((page, offset_pt, dx_from_center, prev_page_zoom))
            } else {
                None
            };
            // Re-anchor to the same top spot when page gap or page rotation invalidates layout
            // without a zoom change. (`layout_zoom == 0.0` signals a rotation changed page sizes.)
            let layout_anchor = if self.pending_jump.is_none() && !zoom_changed && !doc.page_tops.is_empty() {
                let anchor_zoom = if prev_zoom == 0.0 { self.zoom } else { prev_zoom };
                position_at(doc, self.scroll.y, anchor_zoom)
            } else {
                None
            };

            doc.set_page_scales(to_width);
            doc.relayout(self.zoom, gap);

            if let Some((page, offset_pt, dx_from_center, prev_page_zoom)) = zoom_anchor {
                let page_zoom = doc.page_zoom(page, self.zoom);
                let ratio = page_zoom / prev_page_zoom;
                let new_y = (doc.page_tops[page] + offset_pt * page_zoom - viewport.y / 2.0).max(0.0);
                let new_content_w = doc.content_size.x.max(viewport.x);
                let new_x = (new_content_w / 2.0 + dx_from_center * ratio - viewport.x / 2.0).max(0.0);
                self.pending_scroll = Some(vec2(new_x, new_y));
            } else if let Some((page, offset_pt)) = layout_anchor {
                self.pending_jump = Some((page, Some(offset_pt)));
            }
        }

        if let Some((page, top_pt)) = self.pending_jump.take()
            && let Some(last_page) = doc.sizes.len().checked_sub(1)
        {
            let page = page.min(last_page);
            let target_y = doc.page_tops[page] + top_pt.unwrap_or(0.0) * doc.page_zoom(page, self.zoom) - JUMP_INSET;
            // Clamp only once `max_scroll` has been measured (it is zero before frame 1).
            let clamped_y = if self.max_scroll.y > 0.0 { target_y.clamp(0.0, self.max_scroll.y) } else { target_y.max(0.0) };
            self.pending_scroll = Some(vec2(self.scroll.x, clamped_y));
        }
    }

    pub fn zoom_by(&mut self, factor: f32) {
        self.set_zoom(self.zoom * factor);
    }

    pub fn set_zoom(&mut self, new_zoom: f32) {
        self.fit = Fit::None;
        let clamped = new_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if (clamped - self.zoom).abs() < f32::EPSILON {
            return;
        }
        self.zoom = clamped;
    }

    /// Current reading position: page at the top of the viewport and offset in points.
    pub fn position(&self) -> Option<Pos> {
        let doc = self.doc()?;
        position_at(doc, self.scroll.y, doc.layout_zoom)
    }

    pub fn toggle_fit(&mut self, fit: Fit) {
        self.fit = if self.fit == fit { Fit::None } else { fit };
    }

    /// Push the current reading position onto the jump history stack (for `^Q P`).
    pub fn remember_position(&mut self) {
        if let Some(pos) = self.position()
            && self.jump_history.last().is_none_or(|&(p, off)| p != pos.0 || (off - pos.1).abs() > 2.0)
        {
            self.jump_history.push(pos);
            if self.jump_history.len() > 64 {
                self.jump_history.remove(0);
            }
        }
    }

    /// Jump while recording the current position in history so `^Q P` can return here.
    pub fn leap_to(&mut self, page: usize, top_pt: Option<f32>) {
        self.remember_position();
        self.jump_to(page, top_pt);
    }

    pub fn go_back(&mut self) -> bool {
        match self.jump_history.pop() {
            Some((page, offset_pt)) => {
                self.jump_to(page, Some(offset_pt));
                true
            }
            None => false,
        }
    }

    /// Scroll relative to the current offset, clamped inside the document bounds.
    /// Does nothing if already at the boundary (e.g. horizontal scroll when page fits).
    pub fn scroll_by(&mut self, dx: f32, dy: f32) {
        let base = self.pending_scroll.unwrap_or(self.scroll);
        let target = self.clamp_scroll(base + vec2(dx, dy));
        if target != base {
            self.pending_scroll = Some(target);
        }
    }

    pub fn clamp_scroll(&self, offset: Vec2) -> Vec2 {
        vec2(offset.x.clamp(0.0, self.max_scroll.x), offset.y.clamp(0.0, self.max_scroll.y))
    }

    /// Next or previous outline entry relative to the reading position.
    /// When `chapters_only` is true, considers only depth-0 entries.
    pub fn section_target(&self, forward: bool, chapters_only: bool) -> Option<(usize, Option<f32>)> {
        let doc = self.doc()?;
        let (page, offset_pt) = self.position()?;
        // Combine page and vertical offset into a single sortable scalar.
        let pos_key = |p: usize, top: f32| p as f64 * 100_000.0 + top as f64;
        let here = pos_key(page, offset_pt);

        let candidates = doc
            .outline
            .iter()
            .filter(|item| !chapters_only || item.depth == 0)
            .filter_map(|item| Some((pos_key(item.page?, item.top.unwrap_or(0.0)), (item.page?, item.top))));

        let best = if forward {
            candidates.filter(|(key, _)| *key > here + 4.0).min_by(|a, b| a.0.total_cmp(&b.0))
        } else {
            candidates.filter(|(key, _)| *key < here - 4.0).max_by(|a, b| a.0.total_cmp(&b.0))
        };
        best.map(|(_, target)| target)
    }

    /// Index of the outline item corresponding to the current page.
    pub fn active_outline(&self) -> Option<usize> {
        let doc = self.doc()?;
        doc.outline.iter().rposition(|item| item.page.is_some_and(|p| p <= self.current_page))
    }
}

/// Extract the final filename component of `path` as UTF-8 (lossy).
pub fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

// ------------------------------------------------------------------ tab strip

pub enum TabAction {
    Activate(DocId),
    Close(DocId),
    /// Live drag-to-reorder: move tab at `from` to index `to`.
    Move { from: usize, to: usize },
    Open,
}

pub const TAB_H: f32 = 44.0;

pub fn strip(ui: &mut Ui, p: &Palette, tabs: &[Tab], active: Option<DocId>) -> Option<TabAction> {
    let mut action = None;

    // Header row aligned with the left sidebar's segmented control.
    let (header, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    ui.painter().text(header.left_center() + vec2(6.0, 0.0), Align2::LEFT_CENTER, "OPEN", theme::medium(10.5), p.faint);
    if !tabs.is_empty() {
        let label_w = ui.painter().layout_no_wrap("OPEN".into(), theme::medium(10.5), p.faint).size().x;
        ui.painter().text(header.left_center() + vec2(14.0 + label_w, 0.0), Align2::LEFT_CENTER, tabs.len().to_string(), theme::mono(10.5), p.faint);
    }
    let plus_rect = Rect::from_center_size(header.right_center() - vec2(13.0, 0.0), vec2(26.0, 26.0));
    if ui.scope_builder(egui::UiBuilder::new().max_rect(plus_rect), |ui| cmd_button(ui, Icon::Plus, "Open…", Cmd::Open, false)).inner.clicked() {
        action = Some(TabAction::Open);
    }
    ui.add_space(6.0);

    if tabs.is_empty() {
        ui.add_space(10.0);
        ui.label(RichText::new("  No open files").color(p.faint));
        return action;
    }

    let pointer = ui.ctx().pointer_interact_pos();
    let mut row_rects: Vec<Rect> = Vec::with_capacity(tabs.len());
    let mut dragging_idx: Option<usize> = None;

    egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("tab-strip").show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for (idx, tab) in tabs.iter().enumerate() {
            let (rect, dragged, row_action) = draw_tab_row(ui, p, tab, active == Some(tab.id));
            row_rects.push(rect);
            if dragged {
                dragging_idx = Some(idx);
            }
            if row_action.is_some() {
                action = row_action;
            }
        }
    });

    // Live drag reorder when the pointer moves over another row.
    if let (Some(from), Some(pos)) = (dragging_idx, pointer)
        && let Some(to) = row_rects.iter().position(|r| r.y_range().contains(pos.y))
        && to != from
    {
        action = Some(TabAction::Move { from, to });
    }
    if dragging_idx.is_some() {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        if let Some(last) = row_rects.last() {
            ui.painter().hline(last.x_range(), last.max.y + 4.0, Stroke::new(1.0, p.border));
        }
    }
    action
}

fn draw_tab_row(ui: &mut Ui, p: &Palette, tab: &Tab, is_active: bool) -> (Rect, bool, Option<TabAction>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), TAB_H), Sense::hover());
    let id = Id::unique(("tab", tab.id));
    let resp = ui.interact(rect, id, Sense::CLICK | Sense::DRAG).on_hover_cursor(CursorIcon::PointingHand);

    let close_rect = Rect::from_center_size(pos2(rect.max.x - 18.0, rect.center().y), vec2(22.0, 22.0));
    let close = ui.interact(close_rect, id.with("close"), Sense::CLICK);
    let close = if close.hovered() { close.on_hover_text(format!("Close  {}", hint(Cmd::CloseTab))) } else { close };
    let show_close = resp.hovered() || close.hovered() || is_active;

    let action = if close.clicked() || resp.middle_clicked() {
        Some(TabAction::Close(tab.id))
    } else if resp.clicked() || resp.drag_started() {
        Some(TabAction::Activate(tab.id))
    } else {
        None
    };

    if !ui.is_rect_visible(rect) {
        return (rect, resp.dragged(), action);
    }

    let painter = ui.painter();
    let bg = if is_active || resp.dragged() {
        p.selected
    } else if resp.hovered() || close.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    painter.rect_filled(rect, p.radius(8), bg);
    if is_active {
        let indicator = Rect::from_min_size(pos2(rect.min.x + 3.0, rect.min.y + 11.0), vec2(2.5, TAB_H - 22.0));
        painter.rect_filled(indicator, 2, p.accent);
    }

    let icon_rect = icons::square(pos2(rect.min.x + 20.0, rect.center().y), 16.0);
    icons::paint(painter, Icon::Document, icon_rect, if is_active { p.text } else { p.muted });
    if tab.edit.dirty {
        let ring_bg = if bg == Color32::TRANSPARENT { p.pane } else { bg };
        painter.circle(icon_rect.right_top() + vec2(-1.0, 2.0), 3.5, p.accent, Stroke::new(1.5, ring_bg));
    }

    let text_x = rect.min.x + 36.0;
    let text_right = if show_close { close_rect.min.x - 4.0 } else { rect.max.x - 10.0 };
    let clip = Rect::from_min_max(pos2(text_x, rect.min.y), pos2(text_right, rect.max.y));
    let name_font = if is_active { theme::medium(12.0) } else { theme::mono(12.0) };
    let name_color = if is_active || resp.hovered() { p.text } else { p.text.gamma_multiply(0.85) };
    let name_w = painter
        .with_clip_rect(clip)
        .text(pos2(text_x, rect.center().y - 7.5), Align2::LEFT_CENTER, tab.name(), name_font, name_color)
        .width();
    if name_w > clip.width() {
        let fade_rect = Rect::from_min_max(pos2(text_right - 22.0, rect.min.y), pos2(text_right, rect.max.y));
        crate::widgets::fade_right(ui, fade_rect, if bg == Color32::TRANSPARENT { p.pane } else { bg });
    }

    let (subtitle, sub_color) = match &tab.state {
        DocState::Loading => ("Opening…".to_owned(), p.faint),
        DocState::Failed(_) => ("Couldn't open".to_owned(), p.danger),
        DocState::Locked { .. } => ("Locked".to_owned(), p.accent),
        DocState::Ready(doc) => (format!("p. {} / {}", tab.current_page + 1, doc.sizes.len()), p.faint),
    };
    painter.with_clip_rect(clip).text(pos2(text_x, rect.center().y + 8.5), Align2::LEFT_CENTER, subtitle, theme::mono(10.5), sub_color);

    if show_close {
        if close.hovered() {
            painter.rect_filled(close_rect, p.radius(6), p.selected);
        }
        let close_color = if close.hovered() { p.text } else { p.muted };
        icons::paint(painter, Icon::Close, icons::square(close_rect.center(), 12.0), close_color);
    }

    let dragged = resp.dragged();
    if resp.hovered() {
        let tip = match &tab.state {
            DocState::Failed(err) => format!("{}\n\n{err}", tab.path.display()),
            DocState::Locked { .. } => format!("{}\n\nPassword required", tab.path.display()),
            _ if tab.edit.dirty => format!("{}\n\nUnsaved changes", tab.path.display()),
            _ => tab.path.display().to_string(),
        };
        resp.on_hover_text_at_pointer(tip);
    }

    (rect, dragged, action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bookmark_core::{Metadata, OutlineItem, PageSize};

    fn item(title: &str, depth: usize, page: usize) -> OutlineItem {
        OutlineItem { title: title.into(), depth, page: Some(page), top: None, uri: None }
    }

    fn tab_at(page: usize) -> Tab {
        let sizes = vec![PageSize { width: 600.0, height: 800.0, ..Default::default() }; 20];
        let outline = vec![item("Ch 1", 0, 0), item("1.1", 1, 3), item("1.2", 1, 6), item("Ch 2", 0, 10), item("2.1", 1, 13)];
        let mut doc = OpenDoc::new(sizes, outline, Metadata::default());
        doc.relayout(1.0, 16.0);
        let mut tab = Tab::new(1, "x.pdf".into(), Zoom::FitWidth);
        tab.scroll = vec2(0.0, doc.page_tops[page] - JUMP_INSET);
        tab.state = DocState::Ready(doc);
        tab
    }

    #[test]
    fn position_round_trips() {
        assert_eq!(tab_at(7).position().unwrap().0, 7);
    }

    #[test]
    fn fit_page_shows_a_whole_page() {
        let mut tab = tab_at(0);
        tab.fit = Fit::Page;
        tab.layout(vec2(1200.0, 700.0), 16.0);
        assert!((800.0 * tab.zoom - (700.0 - FIT_PAGE_MARGIN)).abs() < 0.5);
        tab.toggle_fit(Fit::Page);
        assert_eq!(tab.fit, Fit::None);
    }

    /// A comic: single pages 477 pt wide with a double-page spread every fourth page.
    fn comic_tab() -> Tab {
        let single = PageSize { width: 477.0, height: 733.0, ..Default::default() };
        let spread = PageSize { width: 954.0, height: 733.0, ..Default::default() };
        let sizes = (0..12).map(|i| if i % 4 == 3 { spread } else { single }).collect();
        let mut tab = Tab::new(1, "comic.pdf".into(), Zoom::FitWidth);
        tab.state = DocState::Ready(OpenDoc::new(sizes, Vec::new(), Metadata::default()));
        tab
    }

    #[test]
    fn fit_width_fills_the_canvas_with_every_page() {
        let mut tab = comic_tab();
        let viewport = vec2(1400.0, 800.0);
        tab.layout(viewport, 16.0);
        let doc = tab.doc().unwrap();
        assert_eq!(doc.typical_width, 477.0, "occasional spreads don't set the width");
        let fitted = viewport.x - 2.0 * SIDE_MARGIN;
        for (page, size) in doc.sizes.iter().enumerate() {
            let shown = size.width * doc.page_zoom(page, tab.zoom);
            assert!((shown - fitted).abs() < 0.01, "page {page} spans {shown}, not {fitted}");
        }
        // Wider than 150 %: fit width is no longer capped on large canvases.
        assert!(tab.zoom > 2.0);
        assert!(doc.content_size.x <= viewport.x + 0.01, "no sideways scrolling when fitted");
    }

    #[test]
    fn leaving_fit_width_restores_true_page_sizes_and_keeps_position() {
        let mut tab = comic_tab();
        let viewport = vec2(900.0, 700.0);
        tab.layout(viewport, 16.0);
        tab.scroll = vec2(0.0, tab.doc().unwrap().page_tops[5] - JUMP_INSET);
        tab.toggle_fit(Fit::Width);
        tab.layout(viewport, 16.0);
        let doc = tab.doc().unwrap();
        assert!(doc.page_scale.iter().all(|&s| s == 1.0));
        assert!((doc.sizes[3].width * doc.page_zoom(3, tab.zoom) - 2.0 * doc.sizes[0].width * tab.zoom).abs() < 0.01);
        let center = tab.pending_scroll.expect("re-anchored").y + viewport.y / 2.0;
        assert_eq!(doc.page_at(center), 5, "the page in the middle of the view stays there");
    }

    #[test]
    fn a_new_page_gap_keeps_the_reading_position() {
        let mut tab = tab_at(7);
        tab.fit = Fit::None;
        tab.scroll.y += 100.0;
        let before = tab.position().unwrap();
        tab.layout(vec2(800.0, 600.0), 40.0);
        tab.scroll = tab.pending_scroll.take().expect("re-anchored");
        let after = tab.position().unwrap();
        assert_eq!(after.0, before.0);
        assert!((after.1 - before.1).abs() < 0.01);
    }

    #[test]
    fn sections_and_chapters() {
        let tab = tab_at(7);
        assert_eq!(tab.section_target(true, false), Some((10, None)));
        assert_eq!(tab.section_target(false, false), Some((6, None)));
        assert_eq!(tab.section_target(true, true), Some((10, None)));
        assert_eq!(tab.section_target(false, true), Some((0, None)));
        assert_eq!(tab_at(13).section_target(true, false), None);
    }

    #[test]
    fn back_returns_to_where_you_were() {
        let mut tab = tab_at(4);
        tab.leap_to(15, None);
        assert_eq!(tab.pending_jump, Some((15, None)));
        assert!(tab.go_back());
        assert_eq!(tab.pending_jump.map(|j| j.0), Some(4));
        assert!(!tab.go_back());
    }

    #[test]
    fn view_rotation_swaps_dimensions_and_can_be_reset() {
        let mut tab = tab_at(7);
        tab.fit = Fit::None;
        let before = tab.position().unwrap();
        let doc = tab.doc_mut().unwrap();
        assert_eq!((doc.sizes[7].width, doc.sizes[7].height), (600.0, 800.0));

        doc.rotate_view_page(7, 90);
        assert_eq!((doc.base_sizes[7].width, doc.base_sizes[7].height), (600.0, 800.0));
        assert_eq!((doc.sizes[7].width, doc.sizes[7].height), (800.0, 600.0));
        assert_eq!(doc.view_rotation(7), 90);
        assert!(doc.has_view_rotation());
        assert_eq!(doc.pending_rotations(), vec![(7, 90)]);

        tab.layout(vec2(900.0, 700.0), 16.0);
        tab.scroll = tab.pending_scroll.take().expect("re-anchored after rotation");
        let after = tab.position().unwrap();
        assert_eq!(after.0, before.0);
        assert!((after.1 - before.1).abs() < 0.01);

        tab.doc_mut().unwrap().reset_view_rotation();
        let doc = tab.doc().unwrap();
        assert_eq!((doc.sizes[7].width, doc.sizes[7].height), (600.0, 800.0));
        assert!(!doc.has_view_rotation());
        assert!(doc.pending_rotations().is_empty());
    }

    #[test]
    fn rotating_all_pages_and_updating_a_base_size() {
        let mut tab = tab_at(0);
        let doc = tab.doc_mut().unwrap();
        doc.rotate_view_all(-90);
        assert!(doc.view_rotations.iter().all(|&r| r == 270));
        assert_eq!((doc.sizes[3].width, doc.sizes[3].height), (800.0, 600.0));

        doc.set_base_size(3, PageSize { width: 700.0, height: 900.0, x0: 0.0, y0: 0.0 });
        assert_eq!((doc.sizes[3].width, doc.sizes[3].height), (900.0, 700.0));
        assert_eq!(doc.base_sizes[3].width, 700.0);
    }

    #[test]
    fn sideways_scroll_is_a_no_op_when_the_page_fits() {
        let mut tab = Tab::new(1, "x.pdf".into(), Zoom::FitWidth);
        tab.max_scroll = vec2(0.0, 5000.0);
        tab.scroll_by(96.0, 0.0);
        assert_eq!(tab.pending_scroll, None);
        tab.scroll_by(-96.0, 0.0);
        assert_eq!(tab.pending_scroll, None);
    }

    #[test]
    fn scrolling_stops_at_the_edges() {
        let mut tab = Tab::new(1, "x.pdf".into(), Zoom::FitWidth);
        tab.max_scroll = vec2(200.0, 1000.0);
        tab.scroll = vec2(150.0, 980.0);
        tab.scroll_by(96.0, 48.0);
        assert_eq!(tab.pending_scroll, Some(vec2(200.0, 1000.0)));
    }

    #[test]
    fn zooming_keeps_viewport_center_fixed_across_many_pages() {
        let mut tab = tab_at(12);
        tab.fit = Fit::None;
        let viewport = vec2(800.0, 600.0);
        tab.layout(viewport, 16.0);
        // Place viewport center 200 pt into page 12.
        let doc = tab.doc().unwrap();
        tab.scroll = vec2(0.0, doc.page_tops[12] + 200.0 - viewport.y / 2.0);

        tab.zoom_by(2.0);
        tab.layout(viewport, 16.0);
        let new_scroll = tab.pending_scroll.take().expect("zoom re-anchors scroll");
        let doc = tab.doc().unwrap();
        let center_y = new_scroll.y + viewport.y / 2.0;
        let expected_y = doc.page_tops[12] + 200.0 * 2.0;
        assert!((center_y - expected_y).abs() < 0.01, "vertical center drifted: {center_y} vs {expected_y}");
        let expected_x = (doc.content_size.x - viewport.x) / 2.0;
        assert!((new_scroll.x - expected_x).abs() < 0.01, "horizontal center drifted: {} vs {expected_x}", new_scroll.x);
    }
}
