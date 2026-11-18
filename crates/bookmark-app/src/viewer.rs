//! The main window: continuous-scroll page view, outline/info sidebar, toolbar.
//!
//! Memory model: only pages inside (or just around) the viewport have a
//! texture. Everything else is a size in a `Vec`. Memory therefore scales
//! with window size and zoom, not with document length.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use bookmark_core::{Metadata, OutlineItem, PageSize};
use eframe::egui::{self, Color32, Key, Modifiers, Rect, TextureHandle, TextureOptions, Vec2, pos2, vec2};

use crate::tools::{MergeDialog, SplitDialog};
use crate::worker::{Event, Job, Worker};

const GAP: f32 = 12.0;
const MARGIN: f32 = 16.0;
/// Pages rendered ahead/behind the viewport so scrolling doesn't flash blanks.
const PREFETCH: usize = 1;
/// Largest texture side we render. Beyond this, deep zoom needs tiling (roadmap M2).
const MAX_TEX_SIDE: f32 = 8192.0;
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 8.0;

struct OpenDoc {
    doc_gen: u64,
    path: PathBuf,
    sizes: Vec<PageSize>,
    outline: Vec<OutlineItem>,
    meta: Metadata,
    /// Top of each page in content coordinates at `layout_zoom`.
    tops: Vec<f32>,
    content: Vec2,
    layout_zoom: f32,
}

impl OpenDoc {
    fn relayout(&mut self, zoom: f32) {
        self.tops.clear();
        let mut y = MARGIN;
        let mut w: f32 = 0.0;
        for s in &self.sizes {
            self.tops.push(y);
            y += s.height * zoom + GAP;
            w = w.max(s.width * zoom);
        }
        self.content = vec2(w + 2.0 * MARGIN, y - GAP + MARGIN);
        self.layout_zoom = zoom;
    }

    fn max_page_width(&self) -> f32 {
        self.sizes.iter().map(|s| s.width).fold(0.0, f32::max)
    }

    /// Index of the page under content-space y.
    fn page_at(&self, y: f32) -> usize {
        self.tops.partition_point(|&t| t <= y).saturating_sub(1)
    }
}

struct PageTex {
    tex: TextureHandle,
    scale: f32,
    bytes: usize,
}

#[derive(PartialEq, Clone, Copy)]
enum SideTab {
    Contents,
    Info,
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

    sidebar: Option<SideTab>,
    merge: MergeDialog,
    split: SplitDialog,
    status: Option<String>,
    status_tx: Sender<String>,
    status_rx: Receiver<String>,
}

impl Viewer {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> Self {
        let worker = Worker::spawn(cc.egui_ctx.clone());
        if let Some(p) = initial {
            worker.open(p);
        }
        let (status_tx, status_rx) = mpsc::channel();
        Self {
            worker,
            doc: None,
            textures: HashMap::new(),
            zoom: 1.0,
            fit_width: true,
            scroll: Vec2::ZERO,
            pending_scroll: None,
            current_page: 0,
            page_input: String::new(),
            sidebar: Some(SideTab::Contents),
            merge: MergeDialog::default(),
            split: SplitDialog::default(),
            status: None,
            status_tx,
            status_rx,
        }
    }

    fn open_dialog(&self) {
        if let Some(p) = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).pick_file() {
            self.worker.open(p);
        }
    }

    fn jump_to(&mut self, page: usize, top_pt: Option<f32>) {
        if let Some(doc) = &self.doc {
            let page = page.min(doc.sizes.len().saturating_sub(1));
            let y = doc.tops[page] + top_pt.unwrap_or(0.0) * self.zoom - MARGIN;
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

    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.worker.events.try_recv() {
            match ev {
                Event::Opened { doc_gen, path, sizes, outline, meta } => {
                    let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("{title} — Bookmark")));
                    self.textures.clear();
                    self.doc = Some(OpenDoc {
                        doc_gen,
                        path,
                        sizes,
                        outline,
                        meta,
                        tops: Vec::new(),
                        content: Vec2::ZERO,
                        layout_zoom: 0.0,
                    });
                    self.fit_width = true;
                    self.scroll = Vec2::ZERO;
                    self.pending_scroll = Some(Vec2::ZERO);
                    self.current_page = 0;
                    self.status = None;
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
                Event::Failed(msg) => self.status = Some(msg),
            }
        }
        while let Ok(msg) = self.status_rx.try_recv() {
            self.status = Some(msg);
        }
    }

    fn handle_input(&mut self, ctx: &egui::Context, viewport: Vec2) {
        let mut zoom_to: Option<f32> = None;
        let mut scroll_by = 0.0;
        let mut go_page: Option<usize> = None;
        let n: usize = self.doc.as_ref().map_or(0, |d| d.sizes.len());

        let typing = ctx.text_edit_focused();
        ctx.input_mut(|i| {
            if let Some(path) = i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| !p.as_os_str().is_empty()) {
                self.worker.open(path);
            }
            if i.consume_key(Modifiers::COMMAND, Key::O) {
                self.status = Some("__open__".into());
            }
            if i.consume_key(Modifiers::COMMAND, Key::Equals) || i.consume_key(Modifiers::COMMAND, Key::Plus) {
                zoom_to = Some(self.zoom * 1.25);
            }
            if i.consume_key(Modifiers::COMMAND, Key::Minus) {
                zoom_to = Some(self.zoom / 1.25);
            }
            if i.consume_key(Modifiers::COMMAND, Key::Num0) {
                self.fit_width = true;
            }
            // Pinch or ctrl/cmd + wheel.
            let dz = i.zoom_delta();
            if (dz - 1.0).abs() > 1e-4 {
                zoom_to = Some(self.zoom * dz);
            }
            if typing {
                return;
            }
            if i.consume_key(Modifiers::NONE, Key::PageDown) || i.consume_key(Modifiers::NONE, Key::Space) {
                scroll_by = viewport.y * 0.9;
            }
            if i.consume_key(Modifiers::NONE, Key::PageUp) || i.consume_key(Modifiers::SHIFT, Key::Space) {
                scroll_by = -viewport.y * 0.9;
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

        if self.status.as_deref() == Some("__open__") {
            self.status = None;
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

    fn toolbar(&mut self, ui: &mut egui::Ui, viewport_h: f32) {
        ui.horizontal(|ui| {
            if ui.button("Open…").on_hover_text("⌘O").clicked() {
                self.open_dialog();
            }
            ui.separator();
            let side = self.sidebar.is_some();
            if ui.selectable_label(side, "☰ Sidebar").clicked() {
                self.sidebar = if side { None } else { Some(SideTab::Contents) };
            }
            ui.separator();

            let Some(n) = self.doc.as_ref().map(|d| d.sizes.len()) else {
                ui.weak("Drop a PDF here or press ⌘O");
                return;
            };

            // Page navigation
            if ui.button("◀").clicked() {
                self.jump_to(self.current_page.saturating_sub(1), None);
            }
            let resp = ui.add(egui::TextEdit::singleline(&mut self.page_input).desired_width(40.0));
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
                && let Ok(p) = self.page_input.trim().parse::<usize>() {
                    self.jump_to(p.saturating_sub(1), None);
                }
            if !resp.has_focus() {
                self.page_input = (self.current_page + 1).to_string();
            }
            ui.label(format!("/ {n}"));
            if ui.button("▶").clicked() {
                self.jump_to(self.current_page + 1, None);
            }
            ui.separator();

            // Zoom
            if ui.button("−").clicked() {
                self.fit_width = false;
                self.set_zoom(self.zoom / 1.25, viewport_h);
            }
            ui.label(format!("{:.0}%", self.zoom * 100.0));
            if ui.button("+").clicked() {
                self.fit_width = false;
                self.set_zoom(self.zoom * 1.25, viewport_h);
            }
            ui.toggle_value(&mut self.fit_width, "Fit width");
            ui.separator();

            if ui.button("Merge…").clicked() {
                self.merge.open = true;
                if self.merge.files.is_empty()
                    && let Some(d) = &self.doc {
                        self.merge.files.push(d.path.clone());
                    }
            }
            if ui.button("Split…").clicked() {
                self.split.open = true;
            }
        });
    }

    fn sidebar_ui(&mut self, ui: &mut egui::Ui) {
        let Some(tab) = self.sidebar else { return };
        let mut tab = tab;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut tab, SideTab::Contents, "Contents");
            ui.selectable_value(&mut tab, SideTab::Info, "Info");
        });
        self.sidebar = Some(tab);
        ui.separator();

        let Some(doc) = &self.doc else {
            ui.weak("No document open.");
            return;
        };

        match tab {
            SideTab::Contents => {
                if doc.outline.is_empty() {
                    ui.weak("This document has no outline.");
                    return;
                }
                // The section containing the current page is highlighted.
                let active = doc.outline.iter().rposition(|o| o.page.is_some_and(|p| p <= self.current_page));
                let mut jump = None;
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    for (i, item) in doc.outline.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add_space(item.depth as f32 * 12.0);
                            let label = ui.selectable_label(active == Some(i), &item.title);
                            let label = match item.page {
                                Some(p) => label.on_hover_text(format!("Page {}", p + 1)),
                                None => label.on_hover_text(item.uri.as_deref().unwrap_or("")),
                            };
                            if label.clicked()
                                && let Some(p) = item.page {
                                    jump = Some((p, item.top));
                                }
                        });
                    }
                });
                if let Some((p, top)) = jump {
                    self.jump_to(p, top);
                }
            }
            SideTab::Info => {
                let m = &doc.meta;
                let file_size = std::fs::metadata(&doc.path).map(|m| m.len()).unwrap_or(0);
                egui::Grid::new("meta").num_columns(2).striped(true).spacing([12.0, 6.0]).show(ui, |ui| {
                    let mut row = |k: &str, v: &str| {
                        if !v.is_empty() {
                            ui.strong(k);
                            ui.add(egui::Label::new(v).wrap());
                            ui.end_row();
                        }
                    };
                    row("File", &doc.path.file_name().unwrap_or_default().to_string_lossy());
                    row("Size", &format!("{:.1} MB", file_size as f64 / 1e6));
                    row("Pages", &m.page_count.to_string());
                    row("Title", &m.title);
                    row("Author", &m.author);
                    row("Subject", &m.subject);
                    row("Keywords", &m.keywords);
                    row("Creator", &m.creator);
                    row("Producer", &m.producer);
                    row("Created", &pretty_date(&m.creation_date));
                    row("Modified", &pretty_date(&m.mod_date));
                    row("Format", &m.format);
                    row("Encryption", &m.encryption);
                    row("Form", if m.has_form { "yes" } else { "no" });
                    if let Some(s) = doc.sizes.first() {
                        row("Page size", &format!("{:.0} × {:.0} pt ({:.0} × {:.0} mm)", s.width, s.height, s.width / 72.0 * 25.4, s.height / 72.0 * 25.4));
                    }
                });
            }
        }
    }

    fn pages_ui(&mut self, ui: &mut egui::Ui) {
        let ppp = ui.ctx().pixels_per_point();
        let avail = ui.available_size();

        let Some(doc) = self.doc.as_mut() else {
            ui.centered_and_justified(|ui| ui.weak("Open a PDF with ⌘O, or drop one onto this window."));
            return;
        };

        if self.fit_width {
            let z = ((avail.x - 2.0 * MARGIN - 16.0) / doc.max_page_width()).clamp(MIN_ZOOM, MAX_ZOOM);
            if (z - self.zoom).abs() > 1e-3 {
                // Re-anchor the scroll position to the new zoom.
                let ratio = z / self.zoom;
                self.pending_scroll.get_or_insert(vec2(0.0, self.scroll.y * ratio));
                self.zoom = z;
            }
        }
        if doc.layout_zoom != self.zoom {
            doc.relayout(self.zoom);
        }

        let mut area = egui::ScrollArea::both().auto_shrink(false);
        if let Some(s) = self.pending_scroll.take() {
            area = area.scroll_offset(s);
        }

        let zoom = self.zoom;
        let textures = &self.textures;
        let out = area.show_viewport(ui, |ui, vp| {
            let content = vec2(doc.content.x.max(vp.width()), doc.content.y);
            ui.set_min_size(content);
            let origin = ui.max_rect().min;
            let painter = ui.painter();
            let page_bg = Color32::WHITE;
            let shadow = ui.visuals().widgets.noninteractive.bg_stroke.color;

            let first = doc.page_at(vp.min.y);
            let last = doc.page_at(vp.max.y);
            let mut visible = Vec::new();

            for i in first..=last {
                let s = doc.sizes[i];
                let size = vec2(s.width * zoom, s.height * zoom);
                let x = (content.x - size.x) / 2.0;
                let rect = Rect::from_min_size(origin + vec2(x, doc.tops[i]), size);
                painter.rect_filled(rect.translate(vec2(1.5, 2.0)), 2.0, shadow);
                painter.rect_filled(rect, 0.0, page_bg);
                if let Some(t) = textures.get(&i) {
                    // Draws a stale-resolution texture stretched while the sharp one renders.
                    painter.image(t.tex.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
                visible.push(i);
            }
            (first, last, vp)
        });

        let (first, last, vp) = out.inner;
        self.scroll = out.state.clamped_offset();
        self.current_page = doc.page_at(vp.center().y.min(vp.min.y + vp.height() * 0.3));

        // --- Decide what to render, nearest-to-centre first, then prefetch.
        let n = doc.sizes.len();
        let centre = doc.page_at(vp.center().y);
        let mut order: Vec<usize> = (first..=last).collect();
        order.sort_by_key(|&p| p.abs_diff(centre));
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
            .filter_map(|&p| {
                let s = doc.sizes[p];
                let mut scale = zoom * ppp;
                let side = s.width.max(s.height) * scale;
                if side > MAX_TEX_SIDE {
                    scale *= MAX_TEX_SIDE / side;
                }
                let scale = (scale * 100.0).round() / 100.0;
                match self.textures.get(&p) {
                    Some(t) if (t.scale - scale).abs() < 0.01 => None,
                    _ => Some(Job { doc_gen: doc.doc_gen, page: p, scale }),
                }
            })
            .collect();
        self.worker.want(jobs);

        // --- Evict textures that are no longer near the viewport.
        let keep_lo = first.saturating_sub(PREFETCH + 1);
        let keep_hi = last + PREFETCH + 1;
        self.textures.retain(|&p, _| p >= keep_lo && p <= keep_hi);
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(s) = &self.status {
                ui.label(s);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let tex: usize = self.textures.values().map(|t| t.bytes).sum();
                ui.weak(format!("{} pages cached · {:.1} MB", self.textures.len(), tex as f64 / 1e6))
                    .on_hover_text("Rendered page textures currently held in memory");
            });
        });
    }
}

impl eframe::App for Viewer {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_events(&ctx);
        let viewport = ctx.content_rect().size();
        self.handle_input(&ctx, viewport);

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(2.0);
            self.toolbar(ui, viewport.y);
            ui.add_space(2.0);
        });
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.sidebar.is_some() {
            egui::Panel::left("sidebar")
                .resizable(true)
                .default_size(260.0)
                .size_range(160.0..=500.0)
                .show(ui, |ui| self.sidebar_ui(ui));
        }
        egui::CentralPanel::no_frame().show(ui, |ui| self.pages_ui(ui));

        let doc_info = self.doc.as_ref().map(|d| (&d.path, d.sizes.len()));
        self.split.show(&ctx, &self.status_tx, doc_info);
        self.merge.show(&ctx, &self.status_tx);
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
