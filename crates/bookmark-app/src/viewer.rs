//! The main window.
//!
//! Layout (all surfaces are soft, rounded panes on the window background):
//!
//! ```text
//!  ● ● ●  [▤]  file.pdf › Chapter › Section              [open][merge][split][◐]
//!  ╭ sidebar ───────╮ ╭ canvas ─────────────────────────────────────────────╮
//!  │ Contents│Info  │ │                    pages                            │
//!  │ ⌕ Filter       │ │                                                     │
//!  │ tree…          │ │            ╭ ‹ 20 / 1198 › │ − 100% + ↔ ╮           │
//!  ╰────────────────╯ ╰─────────────────────────────────────────────────────╯
//! ```
//!
//! Memory model: only pages inside (or just around) the viewport have a
//! texture. Everything else is a size in a `Vec`, so memory scales with window
//! size and zoom, not with document length.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use bookmark_core::{Metadata, OutlineItem, PageSize};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Id, Key, Layout, Margin, Modifiers, Order, Rect, RichText,
    Sense, Shadow, Stroke, TextEdit, TextureHandle, TextureOptions, Theme, Vec2, epaint::RectShape, pos2, vec2,
};

use eframe::egui::emath::GuiRounding;

use crate::devshot::DevShot;
use crate::icons::{self, Icon};
use crate::theme::{self, GUTTER, Palette, RADIUS_PAGE, RADIUS_PANE, TITLEBAR_H, TRAFFIC_LIGHTS_W};
use crate::tools::{MergeDialog, SplitDialog};
use crate::widgets::{self, TREE_ROW_H, TreeRow, icon_button, icon_toggle};
use crate::worker::{Event, Job, Worker};

const GAP: f32 = 16.0;
const MARGIN: f32 = 28.0;
/// Horizontal room left around the page in fit-width mode.
const SIDE_MARGIN: f32 = 44.0;
/// Fit-width never zooms past this; wide windows get a centred column instead of giant text.
const MAX_FIT_ZOOM: f32 = 1.5;
/// Pages rendered ahead/behind the viewport so scrolling doesn't flash blanks.
const PREFETCH: usize = 1;
/// Largest texture side we render. Beyond this, deep zoom needs tiling (roadmap M2).
const MAX_TEX_SIDE: f32 = 8192.0;
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 8.0;
const TOAST_SECS: f64 = 4.5;

struct OpenDoc {
    doc_gen: u64,
    path: PathBuf,
    sizes: Vec<PageSize>,
    outline: Vec<OutlineItem>,
    /// Parent index of each outline item, and whether it has children.
    parent: Vec<Option<usize>>,
    has_children: Vec<bool>,
    meta: Metadata,
    /// Top of each page in content coordinates at `layout_zoom`.
    tops: Vec<f32>,
    content: Vec2,
    layout_zoom: f32,
}

impl OpenDoc {
    fn new(doc_gen: u64, path: PathBuf, sizes: Vec<PageSize>, outline: Vec<OutlineItem>, meta: Metadata) -> Self {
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
        Self { doc_gen, path, sizes, outline, parent, has_children, meta, tops: Vec::new(), content: Vec2::ZERO, layout_zoom: 0.0 }
    }

    fn relayout(&mut self, zoom: f32) {
        self.tops.clear();
        let mut y = MARGIN;
        let mut w: f32 = 0.0;
        for s in &self.sizes {
            self.tops.push(y);
            y += s.height * zoom + GAP;
            w = w.max(s.width * zoom);
        }
        self.content = vec2(w + 2.0 * MARGIN, y - GAP + MARGIN + 56.0); // room for the floating pill
        self.layout_zoom = zoom;
    }

    fn max_page_width(&self) -> f32 {
        self.sizes.iter().map(|s| s.width).fold(0.0, f32::max)
    }

    /// Index of the page under content-space y.
    fn page_at(&self, y: f32) -> usize {
        self.tops.partition_point(|&t| t <= y).saturating_sub(1)
    }

    fn ancestors(&self, mut i: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::from_fn(move || {
            let p = self.parent[i]?;
            i = p;
            Some(p)
        })
    }

    fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

struct PageTex {
    tex: TextureHandle,
    scale: f32,
    bytes: usize,
}

#[derive(PartialEq, Clone, Copy)]
pub enum SideTab {
    Contents,
    Info,
}

struct Toast {
    text: String,
    error: bool,
    born: f64,
}

pub struct Viewer {
    worker: Worker,
    doc: Option<OpenDoc>,
    textures: HashMap<usize, PageTex>,

    zoom: f32,
    fit_width: bool,
    scroll: Vec2,
    pending_scroll: Option<Vec2>,
    current_page: usize,
    page_input: String,
    /// True when every visible page has a sharp texture.
    idle: bool,

    sidebar_open: bool,
    side_tab: SideTab,
    filter: String,
    expanded: HashSet<usize>,
    last_active: Option<usize>,
    tree_scroll_to: Option<f32>,

    merge: MergeDialog,
    split: SplitDialog,
    toasts: Vec<Toast>,
    status_tx: Sender<String>,
    status_rx: Receiver<String>,

    shot: Option<DevShot>,
}

impl Viewer {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> Self {
        theme::install(&cc.egui_ctx);
        let shot = DevShot::from_env();
        if let Some(t) = shot.as_ref().and_then(|s| s.theme) {
            cc.egui_ctx.set_theme(t);
        }
        let worker = Worker::spawn(cc.egui_ctx.clone());
        if let Some(p) = initial {
            worker.open(p);
        }
        let (status_tx, status_rx) = mpsc::channel();
        let mut v = Self {
            worker,
            doc: None,
            textures: HashMap::new(),
            zoom: 1.0,
            fit_width: true,
            scroll: Vec2::ZERO,
            pending_scroll: None,
            current_page: 0,
            page_input: String::new(),
            idle: true,
            sidebar_open: true,
            side_tab: SideTab::Contents,
            filter: String::new(),
            expanded: HashSet::new(),
            last_active: None,
            tree_scroll_to: None,
            merge: MergeDialog::default(),
            split: SplitDialog::default(),
            toasts: Vec::new(),
            status_tx,
            status_rx,
            shot,
        };
        if let Some(tab) = v.shot.as_ref().and_then(|s| s.tab) {
            v.side_tab = tab;
        }
        v
    }

    fn open_dialog(&self) {
        if let Some(p) = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).pick_file() {
            self.worker.open(p);
        }
    }

    fn toast(&mut self, ctx: &egui::Context, text: String) {
        let error = text.starts_with("Error");
        self.toasts.push(Toast { text, error, born: ctx.input(|i| i.time) });
    }

    fn jump_to(&mut self, page: usize, top_pt: Option<f32>) {
        if let Some(doc) = &self.doc {
            let page = page.min(doc.sizes.len().saturating_sub(1));
            if doc.layout_zoom != self.zoom || doc.tops.is_empty() {
                // Layout not ready yet; approximate. Corrected next frame by the user scrolling.
                return;
            }
            let y = doc.tops[page] + top_pt.unwrap_or(0.0) * self.zoom - MARGIN + 8.0;
            self.pending_scroll = Some(vec2(self.scroll.x, y.max(0.0)));
        }
    }

    fn set_zoom(&mut self, z: f32, viewport_h: f32) {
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

    fn active_outline(&self) -> Option<usize> {
        let doc = self.doc.as_ref()?;
        doc.outline.iter().rposition(|o| o.page.is_some_and(|p| p <= self.current_page))
    }

    // ------------------------------------------------------------------ events

    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.worker.events.try_recv() {
            match ev {
                Event::Opened { doc_gen, path, sizes, outline, meta } => {
                    let doc = OpenDoc::new(doc_gen, path, sizes, outline, meta);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("{} — Bookmark", doc.file_name())));
                    self.textures.clear();
                    self.doc = Some(doc);
                    self.fit_width = true;
                    self.scroll = Vec2::ZERO;
                    self.pending_scroll = Some(Vec2::ZERO);
                    self.current_page = 0;
                    self.expanded.clear();
                    self.last_active = None;
                    self.filter.clear();
                    self.split.ranges.clear();
                }
                Event::Rendered { job, page } => {
                    let Some(doc) = &self.doc else { continue };
                    if job.doc_gen != doc.doc_gen {
                        continue;
                    }
                    let image = egui::ColorImage::from_rgb([page.width as usize, page.height as usize], &page.rgb);
                    let bytes = page.width as usize * page.height as usize * 4;
                    drop(page);
                    match self.textures.get_mut(&job.page) {
                        Some(t) => {
                            t.tex.set(image, TextureOptions::LINEAR);
                            t.scale = job.scale;
                            t.bytes = bytes;
                        }
                        None => {
                            let tex = ctx.load_texture(format!("page-{}", job.page), image, TextureOptions::LINEAR);
                            self.textures.insert(job.page, PageTex { tex, scale: job.scale, bytes });
                        }
                    }
                }
                Event::Failed(msg) => self.toast(ctx, format!("Error: {msg}")),
            }
        }
        while let Ok(msg) = self.status_rx.try_recv() {
            self.toast(ctx, msg);
        }
    }

    fn handle_input(&mut self, ctx: &egui::Context, viewport: Vec2) {
        let mut zoom_to: Option<f32> = None;
        let mut scroll_by = 0.0;
        let mut go_page: Option<usize> = None;
        let mut open = false;
        let n: usize = self.doc.as_ref().map_or(0, |d| d.sizes.len());
        let typing = ctx.text_edit_focused();

        ctx.input_mut(|i| {
            if let Some(path) = i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| !p.as_os_str().is_empty()) {
                self.worker.open(path);
            }
            open = i.consume_key(Modifiers::COMMAND, Key::O);
            if i.consume_key(Modifiers::COMMAND, Key::Equals) || i.consume_key(Modifiers::COMMAND, Key::Plus) {
                zoom_to = Some(self.zoom * 1.25);
            }
            if i.consume_key(Modifiers::COMMAND, Key::Minus) {
                zoom_to = Some(self.zoom / 1.25);
            }
            if i.consume_key(Modifiers::COMMAND, Key::Num0) {
                self.fit_width = true;
            }
            if i.consume_key(Modifiers::COMMAND, Key::B) {
                self.sidebar_open = !self.sidebar_open;
            }
            let dz = i.zoom_delta();
            if (dz - 1.0).abs() > 1e-4 {
                zoom_to = Some(self.zoom * dz);
            }
            if typing {
                return;
            }
            if i.consume_key(Modifiers::NONE, Key::PageDown) || i.consume_key(Modifiers::NONE, Key::Space) {
                scroll_by = viewport.y * 0.85;
            }
            if i.consume_key(Modifiers::NONE, Key::PageUp) || i.consume_key(Modifiers::SHIFT, Key::Space) {
                scroll_by = -viewport.y * 0.85;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowRight) {
                go_page = Some((self.current_page + 1).min(n.saturating_sub(1)));
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                go_page = Some(self.current_page.saturating_sub(1));
            }
            if i.consume_key(Modifiers::NONE, Key::Home) {
                go_page = Some(0);
            }
            if i.consume_key(Modifiers::NONE, Key::End) {
                go_page = Some(n.saturating_sub(1));
            }
        });

        if open {
            self.open_dialog();
        }
        if let Some(z) = zoom_to {
            self.fit_width = false;
            self.set_zoom(z, viewport.y);
        }
        if scroll_by != 0.0 {
            self.pending_scroll = Some(vec2(self.scroll.x, (self.scroll.y + scroll_by).max(0.0)));
        }
        if let Some(p) = go_page {
            self.jump_to(p, None);
        }
    }

    // --------------------------------------------------------------- title bar

    fn titlebar(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let ctx = ui.ctx().clone();
        let bar = ui.max_rect();
        let drag = ui.interact(bar, Id::unique("titlebar-drag"), Sense::click_and_drag());
        if drag.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if drag.double_clicked() {
            let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
        }

        ui.horizontal_centered(|ui| {
            ui.add_space(if cfg!(target_os = "macos") { TRAFFIC_LIGHTS_W } else { 8.0 });
            if icon_toggle(ui, Icon::Sidebar, "Toggle sidebar  ⌘B", false).clicked() {
                self.sidebar_open = !self.sidebar_open;
            }
            ui.add_space(6.0);

            // Right-side actions first so the breadcrumb can take what's left.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                let dark = p.dark;
                if icon_button(ui, Icon::Theme, if dark { "Light theme" } else { "Dark theme" }).clicked() {
                    ctx.set_theme(if dark { Theme::Light } else { Theme::Dark });
                }
                let has_doc = self.doc.is_some();
                if ui.add_enabled_ui(has_doc, |ui| icon_button(ui, Icon::Split, "Split…")).inner.clicked() {
                    self.split.open = true;
                }
                if icon_button(ui, Icon::Merge, "Merge…").clicked() {
                    self.merge.open = true;
                    if self.merge.files.is_empty()
                        && let Some(d) = &self.doc
                    {
                        self.merge.files.push(d.path.clone());
                    }
                }
                if icon_button(ui, Icon::Open, "Open…  ⌘O").clicked() {
                    self.open_dialog();
                }

                ui.with_layout(Layout::left_to_right(Align::Center), |ui| self.breadcrumb(ui, p));
            });
        });
    }

    fn breadcrumb(&self, ui: &mut egui::Ui, p: &Palette) {
        ui.spacing_mut().item_spacing.x = 4.0;
        let Some(doc) = &self.doc else {
            ui.label(RichText::new("Bookmark").font(theme::medium(12.5)).color(p.muted));
            return;
        };
        let sep = |ui: &mut egui::Ui| {
            let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
            icons::paint(ui.painter(), Icon::ChevronRight, r, p.faint);
        };
        ui.add(egui::Label::new(RichText::new(doc.file_name()).font(theme::medium(12.5)).color(p.text)).truncate().selectable(false));
        if let Some(a) = self.active_outline() {
            let chapter = doc.ancestors(a).last();
            if let Some(c) = chapter {
                sep(ui);
                ui.add(egui::Label::new(RichText::new(&doc.outline[c].title).color(p.muted)).truncate().selectable(false));
            }
            sep(ui);
            ui.add(egui::Label::new(RichText::new(&doc.outline[a].title).color(p.muted)).truncate().selectable(false));
        }
    }

    // ----------------------------------------------------------------- sidebar

    fn sidebar_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let mut tab = self.side_tab;
        widgets::segmented(ui, &mut tab, &[(SideTab::Contents, "Contents"), (SideTab::Info, "Info")]);
        self.side_tab = tab;
        ui.add_space(6.0);

        let Some(doc) = &self.doc else {
            ui.add_space(12.0);
            ui.label(RichText::new("No document").color(p.faint));
            return;
        };

        match tab {
            SideTab::Contents => self.contents_ui(ui, p),
            SideTab::Info => {
                let doc_tex: usize = self.textures.values().map(|t| t.bytes).sum();
                info_ui(ui, p, doc, self.textures.len(), doc_tex);
            }
        }
    }

    fn contents_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let Some(doc) = &self.doc else { return };
        if doc.outline.is_empty() {
            ui.add_space(12.0);
            ui.label(RichText::new("This document has no outline.").color(p.faint));
            return;
        }

        widgets::search_field(ui, &mut self.filter, "Filter contents");
        ui.add_space(4.0);

        let active = self.active_outline();
        let filter = self.filter.trim().to_lowercase();

        // Reveal the section being read when it changes.
        if active != self.last_active {
            self.last_active = active;
            if let Some(a) = active {
                self.expanded.extend(doc.ancestors(a));
            }
            self.tree_scroll_to = Some(-1.0); // resolved below once the visible list is known
        }

        let visible: Vec<usize> = if filter.is_empty() {
            (0..doc.outline.len())
                .filter(|&i| doc.ancestors(i).all(|a| self.expanded.contains(&a)))
                .collect()
        } else {
            (0..doc.outline.len()).filter(|&i| doc.outline[i].title.to_lowercase().contains(&filter)).collect()
        };

        let mut area = egui::ScrollArea::vertical().auto_shrink(false).id_salt("tree");
        if self.tree_scroll_to.take().is_some()
            && filter.is_empty()
            && let Some(row) = active.and_then(|a| visible.iter().position(|&i| i == a))
        {
            let row_h = TREE_ROW_H + ui.spacing().item_spacing.y;
            let target = row as f32 * row_h - ui.available_height() * 0.35;
            area = area.vertical_scroll_offset(target.max(0.0));
        }

        let mut jump = None;
        let mut toggle = None;
        let row_h = TREE_ROW_H;
        area.show_rows(ui, row_h, visible.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for &i in &visible[range] {
                let item = &doc.outline[i];
                let (row, chevron) = TreeRow {
                    title: &item.title,
                    depth: if filter.is_empty() { item.depth } else { 0 },
                    page: item.page,
                    has_children: filter.is_empty() && doc.has_children[i],
                    expanded: self.expanded.contains(&i),
                    active: active == Some(i),
                }
                .show(ui);
                if chevron.is_some_and(|c| c.clicked()) {
                    toggle = Some(i);
                } else if row.clicked() {
                    if let Some(pg) = item.page {
                        jump = Some((pg, item.top));
                    }
                    if doc.has_children[i] && !self.expanded.contains(&i) {
                        toggle = Some(i);
                    }
                }
            }
        });
        if let Some(i) = toggle
            && !self.expanded.remove(&i)
        {
            self.expanded.insert(i);
        }
        if let Some((pg, top)) = jump {
            self.jump_to(pg, top);
        }
    }

    // ------------------------------------------------------------------ canvas

    fn canvas_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let canvas = ui.max_rect();
        if self.doc.is_none() {
            self.empty_state(ui, p);
            return;
        }
        self.pages_ui(ui, p);
        self.page_pill(ui, p, canvas);
    }

    fn empty_state(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let r = ui.max_rect();
        let c = r.center() - vec2(0.0, 30.0);
        icons::paint(ui.painter(), Icon::Document, icons::square(c - vec2(0.0, 44.0), 44.0), p.faint);
        ui.painter().text(c + vec2(0.0, 6.0), Align2::CENTER_CENTER, "No document open", theme::medium(14.0), p.text);
        ui.painter().text(c + vec2(0.0, 28.0), Align2::CENTER_CENTER, "⌘O to open, or drop a PDF anywhere", theme::mono(12.0), p.muted);
        let btn = Rect::from_center_size(c + vec2(0.0, 70.0), vec2(120.0, 30.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(btn).layout(Layout::top_down(Align::Center)), |ui| {
            if widgets::button(ui, "Open file", true).clicked() {
                self.open_dialog();
            }
        });
    }

    fn pages_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let ppp = ui.ctx().pixels_per_point();
        let avail = ui.available_size();
        let Some(doc) = self.doc.as_mut() else { return };

        if self.fit_width {
            let z = ((avail.x - 2.0 * SIDE_MARGIN) / doc.max_page_width()).clamp(MIN_ZOOM, MAX_FIT_ZOOM);
            if (z - self.zoom).abs() > 1e-3 {
                let ratio = z / self.zoom;
                self.pending_scroll.get_or_insert(vec2(0.0, self.scroll.y * ratio));
                self.zoom = z;
            }
        }
        if doc.layout_zoom != self.zoom {
            doc.relayout(self.zoom);
        }

        let mut area = egui::ScrollArea::both().auto_shrink(false).id_salt("pages");
        if let Some(s) = self.pending_scroll.take() {
            area = area.scroll_offset(s);
        }

        let zoom = self.zoom;
        let textures = &self.textures;
        let shadow = Shadow { offset: [0, 2], blur: 14, spread: 0, color: p.shadow };
        let out = area.show_viewport(ui, |ui, vp| {
            let content = vec2(doc.content.x.max(vp.width()), doc.content.y);
            ui.set_min_size(content);
            let origin = ui.max_rect().min;
            let painter = ui.painter();

            let first = doc.page_at(vp.min.y);
            let last = doc.page_at(vp.max.y);
            for i in first..=last {
                let s = doc.sizes[i];
                let size = vec2(s.width * zoom, s.height * zoom);
                let rect = Rect::from_min_size(origin + vec2((content.x - size.x) / 2.0, doc.tops[i]), size).round_to_pixels(ppp);
                painter.add(shadow.as_shape(rect, RADIUS_PAGE));
                let paper = RectShape::filled(rect, RADIUS_PAGE, p.page_tint);
                match textures.get(&i) {
                    // A stale-resolution texture is stretched until the sharp one arrives.
                    Some(t) => painter.add(paper.with_texture(t.tex.id(), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)))),
                    None => painter.add(paper),
                };
            }
            (first, last, vp)
        });

        let (first, last, vp) = out.inner;
        self.scroll = out.state.clamped_offset();
        self.current_page = doc.page_at(vp.min.y + vp.height() * 0.3);

        // Decide what to render: nearest-to-centre first, then prefetch.
        let n = doc.sizes.len();
        let centre = doc.page_at(vp.center().y);
        let mut order: Vec<usize> = (first..=last).collect();
        order.sort_by_key(|&pg| pg.abs_diff(centre));
        for d in 1..=PREFETCH {
            if last + d < n {
                order.push(last + d);
            }
            if first >= d {
                order.push(first - d);
            }
        }
        let jobs: Vec<Job> = order
            .iter()
            .filter_map(|&pg| {
                let s = doc.sizes[pg];
                let mut scale = zoom * ppp;
                let side = s.width.max(s.height) * scale;
                if side > MAX_TEX_SIDE {
                    scale *= MAX_TEX_SIDE / side;
                }
                let scale = (scale * 100.0).round() / 100.0;
                match self.textures.get(&pg) {
                    Some(t) if (t.scale - scale).abs() < 0.01 => None,
                    _ => Some(Job { doc_gen: doc.doc_gen, page: pg, scale }),
                }
            })
            .collect();
        self.idle = jobs.is_empty();
        self.worker.want(jobs);

        // Evict textures that are no longer near the viewport.
        let keep_lo = first.saturating_sub(PREFETCH + 1);
        let keep_hi = last + PREFETCH + 1;
        self.textures.retain(|&pg, _| pg >= keep_lo && pg <= keep_hi);
    }

    /// Floating page / zoom controls, bottom-centre of the canvas.
    fn page_pill(&mut self, ui: &mut egui::Ui, p: &Palette, canvas: Rect) {
        let Some(n) = self.doc.as_ref().map(|d| d.sizes.len()) else { return };
        let viewport_h = canvas.height();
        egui::Area::new(Id::unique("page-pill"))
            .order(Order::Middle) // below modal dialogs, above the pages
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(pos2(canvas.center().x, canvas.max.y - 14.0))
            .show(ui.ctx(), |ui| {
                widgets::floating_frame(p).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if icon_button(ui, Icon::ChevronLeft, "Previous page  ←").clicked() {
                            self.jump_to(self.current_page.saturating_sub(1), None);
                        }
                        let digits = n.to_string().len().max(2) as f32;
                        let field = ui.add(
                            TextEdit::singleline(&mut self.page_input)
                                .font(theme::medium(12.5))
                                .text_color(p.text)
                                .frame(Frame::NONE)
                                .align(Align2::RIGHT_CENTER)
                                .desired_width(digits * 7.8),
                        );
                        if field.lost_focus()
                            && ui.input(|i| i.key_pressed(Key::Enter))
                            && let Ok(pg) = self.page_input.trim().parse::<usize>()
                        {
                            self.jump_to(pg.saturating_sub(1), None);
                        }
                        if !field.has_focus() {
                            self.page_input = (self.current_page + 1).to_string();
                        }
                        ui.label(RichText::new(format!(" / {n}")).color(p.muted));
                        if icon_button(ui, Icon::ChevronRight, "Next page  →").clicked() {
                            self.jump_to(self.current_page + 1, None);
                        }
                        widgets::vsep(ui);
                        if icon_button(ui, Icon::Minus, "Zoom out  ⌘−").clicked() {
                            self.fit_width = false;
                            self.set_zoom(self.zoom / 1.25, viewport_h);
                        }
                        ui.add_sized(
                            vec2(44.0, 24.0),
                            egui::Label::new(RichText::new(format!("{:.0}%", self.zoom * 100.0)).color(p.text)).selectable(false),
                        );
                        if icon_button(ui, Icon::Plus, "Zoom in  ⌘+").clicked() {
                            self.fit_width = false;
                            self.set_zoom(self.zoom * 1.25, viewport_h);
                        }
                        if icon_toggle(ui, Icon::FitWidth, "Fit width  ⌘0", self.fit_width).clicked() {
                            self.fit_width = !self.fit_width;
                        }
                    });
                });
            });
    }

    fn toasts_ui(&mut self, ctx: &egui::Context, p: &Palette, canvas: Rect) {
        let now = ctx.input(|i| i.time);
        self.toasts.retain(|t| now - t.born < TOAST_SECS);
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(Id::unique("toasts"))
            .order(Order::Foreground)
            .pivot(Align2::RIGHT_TOP)
            .fixed_pos(canvas.right_top() + vec2(-12.0, 12.0))
            .show(ctx, |ui| {
                for t in &self.toasts {
                    let age = now - t.born;
                    let alpha = ((TOAST_SECS - age) / 0.4).clamp(0.0, 1.0) as f32;
                    widgets::floating_frame(p).inner_margin(Margin::symmetric(12, 8)).multiply_with_opacity(alpha).show(ui, |ui| {
                        ui.set_max_width(360.0);
                        let color = if t.error { p.danger } else { p.text };
                        ui.add(egui::Label::new(RichText::new(&t.text).color(color.gamma_multiply(alpha))).wrap());
                    });
                    ui.add_space(6.0);
                }
            });
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

fn info_ui(ui: &mut egui::Ui, p: &Palette, doc: &OpenDoc, cached: usize, tex_bytes: usize) {
    let m = &doc.meta;
    let file_size = std::fs::metadata(&doc.path).map(|m| m.len()).unwrap_or(0);
    let size = doc.sizes.first().map(|s| {
        format!("{:.0} × {:.0} pt  ·  {:.0} × {:.0} mm", s.width, s.height, s.width / 72.0 * 25.4, s.height / 72.0 * 25.4)
    });

    let section = |ui: &mut egui::Ui, title: &str| {
        ui.add_space(14.0);
        ui.label(RichText::new(title.to_uppercase()).font(theme::medium(10.5)).color(p.faint));
        ui.add_space(2.0);
    };
    let field = |ui: &mut egui::Ui, key: &str, value: &str| {
        if value.is_empty() {
            return;
        }
        ui.add_space(6.0);
        ui.label(RichText::new(key).font(theme::mono(11.0)).color(p.muted));
        ui.add(egui::Label::new(RichText::new(value).color(p.text)).wrap());
    };

    egui::ScrollArea::vertical().auto_shrink(false).id_salt("info").show(ui, |ui| {
        ui.add_space(-8.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        section(ui, "Document");
        field(ui, "Title", &m.title);
        field(ui, "Author", &m.author);
        field(ui, "Subject", &m.subject);
        field(ui, "Keywords", &m.keywords);

        section(ui, "File");
        field(ui, "Name", &doc.file_name());
        field(ui, "Size", &format!("{:.1} MB", file_size as f64 / 1e6));
        field(ui, "Pages", &m.page_count.to_string());
        field(ui, "Page size", size.as_deref().unwrap_or(""));
        field(ui, "Format", &m.format);
        field(ui, "Encryption", &m.encryption);
        field(ui, "Form fields", if m.has_form { "Yes" } else { "None" });

        section(ui, "History");
        field(ui, "Created", &pretty_date(&m.creation_date));
        field(ui, "Modified", &pretty_date(&m.mod_date));
        field(ui, "Creator", &m.creator);
        field(ui, "Producer", &m.producer);

        section(ui, "Memory");
        field(ui, "Rendered pages held", &format!("{cached}  ·  {:.1} MB", tex_bytes as f64 / 1e6));
        ui.add_space(12.0);
    });
}

impl eframe::App for Viewer {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let p = theme::palette(&ctx);
        self.handle_events(&ctx);
        let viewport = ctx.content_rect().size();
        self.handle_input(&ctx, viewport);

        egui::Panel::top("titlebar")
            .exact_size(TITLEBAR_H)
            .frame(Frame::NONE.fill(p.base))
            .show_separator_line(false)
            .show(ui, |ui| self.titlebar(ui, &p));

        let pane = |fill: Color32| {
            Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(RADIUS_PANE))
        };

        if self.sidebar_open {
            egui::Panel::left("sidebar")
                .resizable(true)
                .default_size(280.0)
                .size_range(200.0..=480.0)
                .show_separator_line(false)
                .frame(pane(p.pane).inner_margin(Margin::same(8)).outer_margin(Margin { left: GUTTER, right: 0, top: 0, bottom: GUTTER }))
                .show(ui, |ui| self.sidebar_ui(ui, &p));
        }

        let mut canvas = Rect::NOTHING;
        egui::CentralPanel::no_frame()
            .frame(pane(p.canvas).outer_margin(Margin { left: GUTTER, right: GUTTER, top: 0, bottom: GUTTER }))
            .show(ui, |ui| {
                canvas = ui.max_rect();
                // Keep page content inside the pane's rounded corners.
                ui.set_clip_rect(canvas.shrink(1.0));
                self.canvas_ui(ui, &p);
            });

        self.toasts_ui(&ctx, &p, canvas);

        let doc_info = self.doc.as_ref().map(|d| (&d.path, d.sizes.len()));
        self.split.show(&ctx, &self.status_tx, doc_info);
        self.merge.show(&ctx, &self.status_tx);

        if let Some(mut shot) = self.shot.take() {
            let ready = self.doc.as_ref().is_some_and(|d| d.layout_zoom == self.zoom);
            if ready && let Some(pg) = shot.page.take() {
                self.jump_to(pg.saturating_sub(1), None);
            } else if shot.page.is_none() {
                if ready && let Some(d) = shot.dialog.take() {
                    match d.as_str() {
                        "merge" => {
                            self.merge.open = true;
                            if let Some(doc) = &self.doc {
                                self.merge.files = vec![doc.path.clone(), "/Users/me/Documents/Appendix A.pdf".into(), "/Users/me/Documents/Release notes.pdf".into()];
                            }
                        }
                        "split" => {
                            self.split.open = true;
                            self.split.ranges = "1-18; 19-120; 121-end".into();
                        }
                        _ => {}
                    }
                }
                let expecting_doc = std::env::args_os().nth(1).is_some();
                shot.tick(&ctx, self.idle && (self.doc.is_some() || !expecting_doc));
            }
            self.shot = Some(shot);
        }
    }
}

/// PDF dates look like `D:20251017084740Z`; show `2025-10-17 08:47`.
fn pretty_date(s: &str) -> String {
    let d = s.trim_start_matches("D:");
    if d.len() >= 12 && d[..12].bytes().all(|b| b.is_ascii_digit()) {
        format!("{}-{}-{} {}:{}", &d[0..4], &d[4..6], &d[6..8], &d[8..10], &d[10..12])
    } else {
        s.to_owned()
    }
}
