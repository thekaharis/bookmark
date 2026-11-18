//! The main window.
//!
//! Layout (all surfaces are soft, rounded panes on the window background):
//!
//! ```text
//!  ● ● ●  [▤]  file.pdf › Chapter › Section          [open][merge][split][◐][▥]
//!  ╭ sidebar ──────╮ ╭ canvas ─────────────────────────────╮ ╭ tabs ─────────╮
//!  │ Contents│Info │ │                pages                │ │ OPEN 3      + │
//!  │ ⌕ Filter      │ │                                     │ │ ▌▢ manual.pdf │
//!  │ tree…         │ │      ╭ ‹ 20 / 1198 › │ − 100% + ↔ ╮ │ │  ▢ notes.pdf  │
//!  ╰───────────────╯ ╰─────────────────────────────────────╯ ╰───────────────╯
//! ```
//!
//! Memory model: only the active tab has page textures, and only for pages in
//! or right around the viewport. Background tabs keep just their layout, so
//! memory scales with window size and zoom, not with document length or the
//! number of tabs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use eframe::egui::emath::GuiRounding;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Id, Key, Layout, Margin, Modifiers, Order, Rect, RichText,
    Sense, Shadow, Stroke, TextEdit, TextureHandle, TextureOptions, Theme, Vec2, epaint::RectShape, pos2, vec2,
};

use crate::devshot::DevShot;
use crate::icons::{self, Icon};
use crate::tabs::{self, DocState, MIN_ZOOM, OpenDoc, Tab, TabAction};
use crate::theme::{self, GUTTER, Palette, RADIUS_PAGE, RADIUS_PANE, TITLEBAR_H, TRAFFIC_LIGHTS_W};
use crate::tools::{MergeDialog, SplitDialog};
use crate::widgets::{self, TREE_ROW_H, TreeRow, icon_button, icon_toggle};
use crate::worker::{DocId, Event, Job, Worker};

/// Horizontal room left around the page in fit-width mode.
const SIDE_MARGIN: f32 = 44.0;
/// Fit-width never zooms past this; wide windows get a centred column instead of giant text.
const MAX_FIT_ZOOM: f32 = 1.5;
/// Pages rendered ahead/behind the viewport so scrolling doesn't flash blanks.
const PREFETCH: usize = 1;
/// Largest texture side we render. Beyond this, deep zoom needs tiling (roadmap M2).
const MAX_TEX_SIDE: f32 = 8192.0;
const TOAST_SECS: f64 = 4.5;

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
    tabs: Vec<Tab>,
    active: Option<DocId>,
    next_id: DocId,

    /// Page textures of the active tab only.
    textures: HashMap<usize, PageTex>,
    textures_for: Option<DocId>,
    /// True when every visible page has a sharp texture.
    idle: bool,
    window_title: String,

    sidebar_open: bool,
    tabs_open: bool,
    side_tab: SideTab,

    merge: MergeDialog,
    split: SplitDialog,
    toasts: Vec<Toast>,
    status_tx: Sender<String>,
    status_rx: Receiver<String>,

    shot: Option<DevShot>,
}

impl Viewer {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Vec<PathBuf>) -> Self {
        theme::install(&cc.egui_ctx);
        let shot = DevShot::from_env();
        if let Some(t) = shot.as_ref().and_then(|s| s.theme) {
            cc.egui_ctx.set_theme(t);
        }
        let (status_tx, status_rx) = mpsc::channel();
        let mut v = Self {
            worker: Worker::spawn(cc.egui_ctx.clone()),
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            textures: HashMap::new(),
            textures_for: None,
            idle: true,
            window_title: String::new(),
            sidebar_open: true,
            tabs_open: true,
            side_tab: SideTab::Contents,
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
        v.open_paths(initial);
        v
    }

    // -------------------------------------------------------------------- tabs

    fn active_idx(&self) -> Option<usize> {
        let id = self.active?;
        self.tabs.iter().position(|t| t.id == id)
    }

    fn tab(&self) -> Option<&Tab> {
        self.active_idx().map(|i| &self.tabs[i])
    }

    fn tab_mut(&mut self) -> Option<&mut Tab> {
        self.active_idx().map(|i| &mut self.tabs[i])
    }

    /// Open files as tabs (after the active one). Already-open files are just focused.
    /// The first file of the batch becomes the active tab.
    fn open_paths(&mut self, paths: Vec<PathBuf>) {
        let mut focus = None;
        let mut insert_at = self.active_idx().map_or(self.tabs.len(), |i| i + 1);
        for path in paths {
            let path = path.canonicalize().unwrap_or(path);
            if let Some(t) = self.tabs.iter().find(|t| t.path == path) {
                focus.get_or_insert(t.id);
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            self.worker.open(id, path.clone());
            self.tabs.insert(insert_at, Tab::new(id, path));
            insert_at += 1;
            focus.get_or_insert(id);
        }
        if focus.is_some() {
            self.active = focus;
        }
    }

    fn open_dialog(&mut self) {
        if let Some(paths) = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).pick_files() {
            self.open_paths(paths);
        }
    }

    fn close_tab(&mut self, id: DocId) {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else { return };
        self.worker.close(id);
        self.tabs.remove(i);
        if self.active == Some(id) {
            // Focus the tab that slid into this slot, or the one above it.
            self.active = self.tabs.get(i).or_else(|| i.checked_sub(1).and_then(|j| self.tabs.get(j))).map(|t| t.id);
        }
    }

    fn cycle_tab(&mut self, delta: isize) {
        let n = self.tabs.len() as isize;
        if let Some(i) = self.active_idx()
            && n > 1
        {
            self.active = Some(self.tabs[(i as isize + delta).rem_euclid(n) as usize].id);
        }
    }

    fn toast(&mut self, ctx: &egui::Context, text: String) {
        let error = text.starts_with("Error");
        self.toasts.push(Toast { text, error, born: ctx.input(|i| i.time) });
    }

    // ------------------------------------------------------------------ events

    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.worker.events.try_recv() {
            match ev {
                Event::Opened { doc, sizes, outline, meta } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == doc) {
                        t.state = DocState::Ready(OpenDoc::new(sizes, outline, meta));
                        t.pending_scroll = Some(Vec2::ZERO);
                    }
                }
                Event::OpenFailed { doc, error } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == doc) {
                        let name = t.name();
                        t.state = DocState::Failed(error.clone());
                        self.toast(ctx, format!("Error: couldn't open {name}: {error}"));
                    }
                }
                Event::Rendered { job, page } => {
                    if self.active != Some(job.doc) || self.textures_for != Some(job.doc) {
                        continue; // tab switched away while rendering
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
                Event::RenderFailed { job, error } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == job.doc) {
                        t.failed_pages.insert(job.page);
                    }
                    self.toast(ctx, format!("Error: page {}: {error}", job.page + 1));
                }
            }
        }
        while let Ok(msg) = self.status_rx.try_recv() {
            self.toast(ctx, msg);
        }

        let title = self.tab().map_or_else(|| "Bookmark".to_owned(), |t| format!("{} — Bookmark", t.name()));
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    fn handle_input(&mut self, ctx: &egui::Context, viewport: Vec2) {
        #[derive(Default)]
        struct Wants {
            open: bool,
            close: bool,
            cycle: isize,
            nth_tab: Option<usize>,
            zoom_by: Option<f32>,
            fit: bool,
            scroll_by: f32,
            go: Option<GoPage>,
        }
        enum GoPage {
            Next,
            Prev,
            First,
            Last,
        }
        let mut w = Wants::default();
        let typing = ctx.text_edit_focused();
        let mut dropped = Vec::new();

        ctx.input_mut(|i| {
            dropped = i
                .raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            w.open = i.consume_key(Modifiers::COMMAND, Key::O);
            w.close = i.consume_key(Modifiers::COMMAND, Key::W);
            // Shift variants first: egui matches ⌘B loosely, so ⌘⇧B would also fire it.
            if i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::B) {
                self.tabs_open = !self.tabs_open;
            }
            if i.consume_key(Modifiers::COMMAND, Key::B) {
                self.sidebar_open = !self.sidebar_open;
            }
            if i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab)
                || i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::OpenBracket)
            {
                w.cycle = -1;
            } else if i.consume_key(Modifiers::CTRL, Key::Tab) || i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::CloseBracket) {
                w.cycle = 1;
            }
            let digits = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
            for (n, k) in digits.into_iter().enumerate() {
                if i.consume_key(Modifiers::COMMAND, k) {
                    w.nth_tab = Some(if n == 8 { usize::MAX } else { n }); // ⌘9 = last tab
                }
            }
            if i.consume_key(Modifiers::COMMAND, Key::Equals) || i.consume_key(Modifiers::COMMAND, Key::Plus) {
                w.zoom_by = Some(1.25);
            }
            if i.consume_key(Modifiers::COMMAND, Key::Minus) {
                w.zoom_by = Some(1.0 / 1.25);
            }
            w.fit = i.consume_key(Modifiers::COMMAND, Key::Num0);
            let dz = i.zoom_delta();
            if (dz - 1.0).abs() > 1e-4 {
                w.zoom_by = Some(dz);
            }
            if typing {
                return;
            }
            if i.consume_key(Modifiers::NONE, Key::PageDown) || i.consume_key(Modifiers::NONE, Key::Space) {
                w.scroll_by = viewport.y * 0.85;
            }
            if i.consume_key(Modifiers::NONE, Key::PageUp) || i.consume_key(Modifiers::SHIFT, Key::Space) {
                w.scroll_by = -viewport.y * 0.85;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowRight) {
                w.go = Some(GoPage::Next);
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                w.go = Some(GoPage::Prev);
            }
            if i.consume_key(Modifiers::NONE, Key::Home) {
                w.go = Some(GoPage::First);
            }
            if i.consume_key(Modifiers::NONE, Key::End) {
                w.go = Some(GoPage::Last);
            }
        });

        if !dropped.is_empty() {
            self.open_paths(dropped);
        }
        if w.open {
            self.open_dialog();
        }
        if w.close
            && let Some(id) = self.active
        {
            self.close_tab(id);
        }
        if w.cycle != 0 {
            self.cycle_tab(w.cycle);
        }
        if let Some(n) = w.nth_tab
            && let Some(t) = self.tabs.get(n.min(self.tabs.len().saturating_sub(1)))
        {
            self.active = Some(t.id);
        }

        let Some(tab) = self.tab_mut() else { return };
        if let Some(z) = w.zoom_by {
            tab.fit_width = false;
            tab.set_zoom(tab.zoom * z, viewport.y);
        }
        if w.fit {
            tab.fit_width = true;
        }
        if w.scroll_by != 0.0 {
            tab.pending_scroll = Some(vec2(tab.scroll.x, (tab.scroll.y + w.scroll_by).max(0.0)));
        }
        if let Some(go) = w.go {
            let n = tab.page_count().unwrap_or(0);
            let target = match go {
                GoPage::Next => (tab.current_page + 1).min(n.saturating_sub(1)),
                GoPage::Prev => tab.current_page.saturating_sub(1),
                GoPage::First => 0,
                GoPage::Last => n.saturating_sub(1),
            };
            tab.jump_to(target, None);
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
                if icon_toggle(ui, Icon::SidebarRight, "Toggle tabs  ⌘⇧B", false).clicked() {
                    self.tabs_open = !self.tabs_open;
                }
                let dark = p.dark;
                if icon_button(ui, Icon::Theme, if dark { "Light theme" } else { "Dark theme" }).clicked() {
                    ctx.set_theme(if dark { Theme::Light } else { Theme::Dark });
                }
                let has_doc = self.tab().is_some_and(|t| t.doc().is_some());
                if ui.add_enabled_ui(has_doc, |ui| icon_button(ui, Icon::Split, "Split…")).inner.clicked() {
                    self.split.open = true;
                }
                if icon_button(ui, Icon::Merge, "Merge…").clicked() {
                    self.merge.open = true;
                    if self.merge.files.is_empty() {
                        // Start from the open tabs, in tab order.
                        self.merge.files = self.tabs.iter().filter(|t| t.doc().is_some()).map(|t| t.path.clone()).collect();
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
        let Some(tab) = self.tab() else {
            ui.label(RichText::new("Bookmark").font(theme::medium(12.5)).color(p.muted));
            return;
        };
        let sep = |ui: &mut egui::Ui| {
            let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
            icons::paint(ui.painter(), Icon::ChevronRight, r, p.faint);
        };
        ui.add(egui::Label::new(RichText::new(tab.name()).font(theme::medium(12.5)).color(p.text)).truncate().selectable(false));
        if let (Some(doc), Some(a)) = (tab.doc(), tab.active_outline()) {
            if let Some(c) = doc.ancestors(a).last() {
                sep(ui);
                ui.add(egui::Label::new(RichText::new(&doc.outline[c].title).color(p.muted)).truncate().selectable(false));
            }
            sep(ui);
            ui.add(egui::Label::new(RichText::new(&doc.outline[a].title).color(p.muted)).truncate().selectable(false));
        }
    }

    // ----------------------------------------------------------------- sidebar

    fn sidebar_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let mut side = self.side_tab;
        widgets::segmented(ui, &mut side, &[(SideTab::Contents, "Contents"), (SideTab::Info, "Info")]);
        self.side_tab = side;
        ui.add_space(6.0);

        let tex_bytes: usize = self.textures.values().map(|t| t.bytes).sum();
        let (cached, open_tabs) = (self.textures.len(), self.tabs.len());
        let Some(tab) = self.tab_mut() else {
            ui.add_space(12.0);
            ui.label(RichText::new("No document").color(p.faint));
            return;
        };
        if tab.doc().is_none() {
            return;
        }
        match side {
            SideTab::Contents => contents_ui(ui, p, tab),
            SideTab::Info => info_ui(ui, p, tab, cached, tex_bytes, open_tabs),
        }
    }

    // ------------------------------------------------------------------ canvas

    fn canvas_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let canvas = ui.max_rect();
        let Some(tab) = self.tab() else {
            self.empty_state(ui, p);
            return;
        };
        match &tab.state {
            DocState::Loading => {
                let c = canvas.center() - vec2(0.0, 20.0);
                let t = ui.input(|i| i.time);
                icons::spinner(ui.painter(), c - vec2(0.0, 22.0), 9.0, t, p.muted);
                ui.painter().text(c + vec2(0.0, 8.0), Align2::CENTER_CENTER, format!("Opening {}…", tab.name()), theme::mono(12.0), p.muted);
                ui.ctx().request_repaint(); // animate the spinner while loading
            }
            DocState::Failed(e) => {
                let c = canvas.center() - vec2(0.0, 20.0);
                ui.painter().text(c, Align2::CENTER_CENTER, format!("Couldn't open {}", tab.name()), theme::medium(13.5), p.text);
                ui.painter().text(c + vec2(0.0, 24.0), Align2::CENTER_CENTER, e, theme::mono(11.5), p.danger);
            }
            DocState::Ready(_) => {
                self.pages_ui(ui, p);
                self.page_pill(ui, p, canvas);
            }
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let r = ui.max_rect();
        let c = r.center() - vec2(0.0, 30.0);
        icons::paint(ui.painter(), Icon::Document, icons::square(c - vec2(0.0, 44.0), 44.0), p.faint);
        ui.painter().text(c + vec2(0.0, 6.0), Align2::CENTER_CENTER, "No document open", theme::medium(14.0), p.text);
        ui.painter().text(c + vec2(0.0, 28.0), Align2::CENTER_CENTER, "⌘O to open, or drop PDFs anywhere", theme::mono(12.0), p.muted);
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
        let Some(i) = self.active_idx() else { return };
        let Viewer { tabs, textures, textures_for, worker, idle, .. } = self;
        let tab = &mut tabs[i];
        if *textures_for != Some(tab.id) {
            // Switched tabs: free the previous tab's pages.
            textures.clear();
            *textures_for = Some(tab.id);
        }
        let DocState::Ready(doc) = &mut tab.state else { return };

        if tab.fit_width {
            let z = ((avail.x - 2.0 * SIDE_MARGIN) / doc.max_page_width()).clamp(MIN_ZOOM, MAX_FIT_ZOOM);
            if (z - tab.zoom).abs() > 1e-3 {
                let ratio = z / tab.zoom;
                tab.pending_scroll.get_or_insert(vec2(0.0, tab.scroll.y * ratio));
                tab.zoom = z;
            }
        }
        let zoom = tab.zoom;
        if doc.layout_zoom != zoom {
            doc.relayout(zoom);
        }

        // Per-tab scroll state: egui remembers each tab's offset under its own id.
        let mut area = egui::ScrollArea::both().auto_shrink(false).id_salt(("pages", tab.id));
        if let Some(s) = tab.pending_scroll.take() {
            area = area.scroll_offset(s);
        }

        let shadow = Shadow { offset: [0, 2], blur: 14, spread: 0, color: p.shadow };
        let tex_ref = &*textures;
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
                match tex_ref.get(&i) {
                    // A stale-resolution texture is stretched until the sharp one arrives.
                    Some(t) => painter.add(paper.with_texture(t.tex.id(), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)))),
                    None => painter.add(paper),
                };
            }
            (first, last, vp)
        });

        let (first, last, vp) = out.inner;
        tab.scroll = out.state.clamped_offset();
        tab.current_page = doc.page_at(vp.min.y + vp.height() * 0.3);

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
            .filter(|pg| !tab.failed_pages.contains(pg))
            .filter_map(|&pg| {
                let s = doc.sizes[pg];
                let mut scale = zoom * ppp;
                let side = s.width.max(s.height) * scale;
                if side > MAX_TEX_SIDE {
                    scale *= MAX_TEX_SIDE / side;
                }
                let scale = (scale * 100.0).round() / 100.0;
                match textures.get(&pg) {
                    Some(t) if (t.scale - scale).abs() < 0.01 => None,
                    _ => Some(Job { doc: tab.id, page: pg, scale }),
                }
            })
            .collect();
        *idle = jobs.is_empty();
        worker.want(jobs);

        // Evict textures that are no longer near the viewport.
        let keep_lo = first.saturating_sub(PREFETCH + 1);
        let keep_hi = last + PREFETCH + 1;
        textures.retain(|&pg, _| pg >= keep_lo && pg <= keep_hi);
    }

    /// Floating page / zoom controls, bottom-centre of the canvas.
    fn page_pill(&mut self, ui: &mut egui::Ui, p: &Palette, canvas: Rect) {
        let Some(tab) = self.tab_mut() else { return };
        let Some(n) = tab.page_count() else { return };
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
                            tab.jump_to(tab.current_page.saturating_sub(1), None);
                        }
                        let digits = n.to_string().len().max(2) as f32;
                        let field = ui.add(
                            TextEdit::singleline(&mut tab.page_input)
                                .id_salt(("page-input", tab.id))
                                .font(theme::medium(12.5))
                                .text_color(p.text)
                                .frame(Frame::NONE)
                                .align(Align2::RIGHT_CENTER)
                                .desired_width(digits * 7.8),
                        );
                        if field.lost_focus()
                            && ui.input(|i| i.key_pressed(Key::Enter))
                            && let Ok(pg) = tab.page_input.trim().parse::<usize>()
                        {
                            tab.jump_to(pg.saturating_sub(1), None);
                        }
                        if !field.has_focus() {
                            tab.page_input = (tab.current_page + 1).to_string();
                        }
                        ui.label(RichText::new(format!(" / {n}")).color(p.muted));
                        if icon_button(ui, Icon::ChevronRight, "Next page  →").clicked() {
                            tab.jump_to(tab.current_page + 1, None);
                        }
                        widgets::vsep(ui);
                        if icon_button(ui, Icon::Minus, "Zoom out  ⌘−").clicked() {
                            tab.fit_width = false;
                            tab.set_zoom(tab.zoom / 1.25, viewport_h);
                        }
                        ui.add_sized(
                            vec2(44.0, 24.0),
                            egui::Label::new(RichText::new(format!("{:.0}%", tab.zoom * 100.0)).color(p.text)).selectable(false),
                        );
                        if icon_button(ui, Icon::Plus, "Zoom in  ⌘+").clicked() {
                            tab.fit_width = false;
                            tab.set_zoom(tab.zoom * 1.25, viewport_h);
                        }
                        if icon_toggle(ui, Icon::FitWidth, "Fit width  ⌘0", tab.fit_width).clicked() {
                            tab.fit_width = !tab.fit_width;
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

    fn tab_strip_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        match tabs::strip(ui, p, &self.tabs, self.active) {
            Some(TabAction::Activate(id)) => self.active = Some(id),
            Some(TabAction::Close(id)) => self.close_tab(id),
            Some(TabAction::Move { from, to }) => {
                let t = self.tabs.remove(from);
                self.tabs.insert(to, t);
            }
            Some(TabAction::Open) => self.open_dialog(),
            None => {}
        }
    }
}

fn contents_ui(ui: &mut egui::Ui, p: &Palette, tab: &mut Tab) {
    let active = tab.active_outline();
    let Some(doc) = tab.doc() else { return };
    if doc.outline.is_empty() {
        ui.add_space(12.0);
        ui.label(RichText::new("This document has no outline.").color(p.faint));
        return;
    }

    // Reveal the section being read when it changes.
    if active != tab.last_active {
        let ancestors: Vec<usize> = active.map(|a| doc.ancestors(a).collect()).unwrap_or_default();
        tab.last_active = active;
        tab.expanded.extend(ancestors);
        tab.tree_scroll_to = true;
    }

    widgets::search_field(ui, &mut tab.filter, "Filter contents");
    ui.add_space(4.0);

    let scroll_to_active = std::mem::take(&mut tab.tree_scroll_to);
    let Some(doc) = tab.doc() else { return };
    let filter = tab.filter.trim().to_lowercase();
    let visible: Vec<usize> = if filter.is_empty() {
        (0..doc.outline.len()).filter(|&i| doc.ancestors(i).all(|a| tab.expanded.contains(&a))).collect()
    } else {
        (0..doc.outline.len()).filter(|&i| doc.outline[i].title.to_lowercase().contains(&filter)).collect()
    };

    let mut area = egui::ScrollArea::vertical().auto_shrink(false).id_salt(("tree", tab.id));
    if scroll_to_active
        && filter.is_empty()
        && let Some(row) = active.and_then(|a| visible.iter().position(|&i| i == a))
    {
        let target = row as f32 * TREE_ROW_H - ui.available_height() * 0.35;
        area = area.vertical_scroll_offset(target.max(0.0));
    }

    let mut jump = None;
    let mut toggle = None;
    area.show_rows(ui, TREE_ROW_H, visible.len(), |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for &i in &visible[range] {
            let item = &doc.outline[i];
            let (row, chevron) = TreeRow {
                title: &item.title,
                depth: if filter.is_empty() { item.depth } else { 0 },
                page: item.page,
                has_children: filter.is_empty() && doc.has_children[i],
                expanded: tab.expanded.contains(&i),
                active: active == Some(i),
            }
            .show(ui);
            if chevron.is_some_and(|c| c.clicked()) {
                toggle = Some(i);
            } else if row.clicked() {
                if let Some(pg) = item.page {
                    jump = Some((pg, item.top));
                }
                if doc.has_children[i] && !tab.expanded.contains(&i) {
                    toggle = Some(i);
                }
            }
        }
    });
    if let Some(i) = toggle
        && !tab.expanded.remove(&i)
    {
        tab.expanded.insert(i);
    }
    if let Some((pg, top)) = jump {
        tab.jump_to(pg, top);
    }
}

fn info_ui(ui: &mut egui::Ui, p: &Palette, tab: &Tab, cached: usize, tex_bytes: usize, open_tabs: usize) {
    let Some(doc) = tab.doc() else { return };
    let m = &doc.meta;
    let file_size = std::fs::metadata(&tab.path).map(|m| m.len()).unwrap_or(0);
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
        field(ui, "Name", &tab.name());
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
        field(ui, "Open tabs", &format!("{open_tabs}  (only the active one holds pages)"));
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

        if self.tabs_open {
            egui::Panel::right("tabs")
                .resizable(true)
                .default_size(224.0)
                .size_range(170.0..=380.0)
                .show_separator_line(false)
                .frame(pane(p.pane).inner_margin(Margin::same(8)).outer_margin(Margin { left: 0, right: GUTTER, top: 0, bottom: GUTTER }))
                .show(ui, |ui| self.tab_strip_ui(ui, &p));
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

        let doc_info = self.tab().and_then(|t| t.page_count().map(|n| (t.path.clone(), n)));
        self.split.show(&ctx, &self.status_tx, doc_info.as_ref().map(|(p, n)| (p, *n)));
        self.merge.show(&ctx, &self.status_tx);

        if let Some(shot) = self.shot.take() {
            self.shot = Some(self.drive_shot(&ctx, shot));
        }
    }
}

impl Viewer {
    /// Steps the dev screenshot harness (see devshot.rs).
    fn drive_shot(&mut self, ctx: &egui::Context, mut shot: DevShot) -> DevShot {
        let loading = self.tabs.iter().any(|t| matches!(t.state, DocState::Loading));
        let ready = self.tab().is_some_and(|t| t.doc().is_some_and(|d| d.layout_zoom == t.zoom));
        if let Some(n) = shot.active.take() {
            if let Some(t) = self.tabs.get(n.saturating_sub(1)) {
                self.active = Some(t.id);
            }
            return shot;
        }
        if ready && let Some(pg) = shot.page.take() {
            if let Some(t) = self.tab_mut() {
                t.jump_to(pg.saturating_sub(1), None);
            }
            return shot;
        }
        if ready && let Some(d) = shot.dialog.take() {
            match d.as_str() {
                "merge" => {
                    self.merge.open = true;
                    self.merge.files = self.tabs.iter().map(|t| t.path.clone()).collect();
                }
                "split" => {
                    self.split.open = true;
                    self.split.ranges = "1-18; 19-120; 121-end".into();
                }
                _ => {}
            }
        }
        if shot.page.is_none() {
            shot.tick(ctx, self.idle && !loading);
        }
        shot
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
