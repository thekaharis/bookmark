//! The main application window and tab lifecycle.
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
//! Memory model: only the active tab holds rendered page textures, and only for
//! pages in or right around the viewport. Background tabs keep only their page
//! layout, so memory scales with window size and zoom rather than document
//! length or tab count.

mod canvas;
mod chrome;
mod commands;
mod config_sync;
mod devshot_driver;
mod scroll_bench;
mod events;
mod sidebar;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use eframe::egui::{self, Color32, CornerRadius, Frame, Key, Margin, Rect, Stroke, TextureHandle, vec2};

use crate::config::{self, Config};
use crate::devshot::DevShot;
use crate::fill::Fill;
use crate::finder::{Finder, FinderAction};
use crate::keys::Keys;
use crate::markup::Markup;
use crate::open_docs;
use crate::prefs::Prefs;
use crate::print::{PrintDialog, PrintOptions, PrintTarget};
use crate::recent::RecentStore;
use crate::search::Search;
use crate::tabs::Tab;
use crate::theme::{self, GUTTER, RADIUS_PANE, TITLEBAR_H};
use crate::tools::{MergeDialog, SplitDialog};
use crate::updater::{UpdateState, Updater};
use crate::worker::{DocId, Edit, Worker};

/// Wait this long after the last config edit before writing config files.
const SAVE_DEBOUNCE_SECS: f64 = 0.6;
const TOAST_LIFETIME_SECS: f64 = 4.5;
const TOAST_FADE_SECS: f64 = 0.4;

/// Cached GPU texture for one rendered page of the active document.
pub(super) struct PageTex {
    pub tex: TextureHandle,
    pub scale: f32,
    pub recolor: Option<[[u8; 3]; 2]>,
    pub rotation: i32,
    pub bytes: usize,
}

/// Config changes waiting to be flushed to disk once edits pause.
#[derive(Default)]
pub(super) struct UnsavedConfig {
    pub settings: bool,
    pub keys: bool,
    pub themes: Vec<usize>,
    /// Timestamp of the most recent change.
    pub since: f64,
}

impl UnsavedConfig {
    pub fn any(&self) -> bool {
        self.settings || self.keys || !self.themes.is_empty()
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum SideTab {
    Contents,
    Info,
    Markup,
}

/// Pending confirmation prompt about unsaved edits.
pub(super) enum ConfirmAction {
    Close(DocId),
    Quit,
    Update,
}

pub(super) struct Toast {
    pub text: String,
    pub is_error: bool,
    pub created_at: f64,
}

pub struct Viewer {
    pub(super) worker: Worker,
    pub(super) tabs: Vec<Tab>,
    pub(super) active: Option<DocId>,
    pub(super) next_id: DocId,

    /// Page textures for the active tab only.
    pub(super) textures: HashMap<usize, PageTex>,
    pub(super) textures_for: Option<DocId>,
    /// Reading direction for the active tab: +1 scrolling down/forward, -1 up.
    pub(super) scroll_direction: i8,
    /// Vertical scroll offset and zoom of the active tab on the previous frame (None after tab switch).
    pub(super) last_scroll_y: Option<(f32, f32)>,
    /// Pages the canvas asked the worker for on the last frame.
    pub(super) wanted_jobs: Vec<crate::worker::Job>,
    /// Smoothed time to render one page of the active document, in ms (0 = unknown).
    pub(super) render_ms: f32,
    /// Smoothed vertical scroll speed of the active tab, in points per second.
    pub(super) scroll_speed: f32,
    /// True when every visible page has a sharp texture at the target scale.
    pub(super) idle: bool,
    pub(super) window_title: String,

    pub(super) sidebar_open: bool,
    pub(super) tabs_open: bool,
    pub(super) side_tab: SideTab,

    pub(super) keys: Keys,
    pub(super) recent: RecentStore,
    pub(super) finder: Finder,
    pub(super) last_recent_save: f64,
    pub(super) help_open: bool,
    pub(super) focus_page_input: bool,
    pub(super) focus_filter: bool,
    /// Height of the page area on the previous frame; screen-sized scrolls use it.
    pub(super) canvas_height: f32,

    pub(super) merge: MergeDialog,
    pub(super) split: SplitDialog,
    pub(super) print: PrintDialog,
    /// Print jobs whose PDF is still being exported: `(options, job_title)`.
    pub(super) pending_prints: HashMap<u64, (PrintOptions, String)>,
    pub(super) next_print_id: u64,
    pub(super) toasts: Vec<Toast>,
    pub(super) status_tx: Sender<String>,
    pub(super) status_rx: Receiver<String>,

    pub(super) markup: Markup,
    pub(super) fill: Fill,
    pub(super) search: Search,
    pub(super) confirm: Option<ConfirmAction>,
    /// Tabs to close once their save succeeds (from "Save" in a close prompt, or ^K D).
    pub(super) close_after_save: Vec<DocId>,
    /// Quit once every document in this list finishes saving.
    pub(super) quit_after_save: Option<Vec<DocId>>,
    /// Apply the staged update and relaunch when `quit_after_save` completes.
    pub(super) restart_on_quit: bool,
    /// Window is closing for real; skip the unsaved-changes confirmation.
    pub(super) quitting: bool,
    pub(super) fill_shot_done: bool,

    pub(super) updater: Updater,

    pub(super) cfg: Config,
    /// Receives pings when a config file changes on disk.
    pub(super) cfg_watch: Option<Receiver<()>>,
    pub(super) prefs: Prefs,
    pub(super) unsaved: UnsavedConfig,
    /// The font setting currently installed in egui.
    pub(super) active_font: Option<String>,

    pub(super) shot: Option<DevShot>,
    scroll_bench: Option<scroll_bench::ScrollBench>,
}

impl Viewer {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Vec<PathBuf>) -> Self {
        let ctx = &cc.egui_ctx;
        let shot = DevShot::from_env();
        let (cfg, problems) = Config::load();
        let cfg_watch = cfg.dir.clone().map(|dir| config::watch(ctx.clone(), dir));
        let view = cfg.settings.view.clone();
        let (status_tx, status_rx) = mpsc::channel();

        let mut viewer = Self {
            worker: Worker::spawn(cc.egui_ctx.clone()),
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            textures: HashMap::new(),
            textures_for: None,
            scroll_direction: 1,
            last_scroll_y: None,
            wanted_jobs: Vec::new(),
            render_ms: 0.0,
            scroll_speed: 0.0,
            idle: true,
            window_title: String::new(),
            sidebar_open: view.sidebar,
            tabs_open: view.tabs,
            side_tab: match view.sidebar_tab {
                config::SidebarTab::Contents => SideTab::Contents,
                config::SidebarTab::Info => SideTab::Info,
                config::SidebarTab::Markup => SideTab::Markup,
            },
            keys: Keys::default(),
            recent: RecentStore::load(),
            finder: Finder::default(),
            last_recent_save: 0.0,
            help_open: false,
            focus_page_input: false,
            focus_filter: false,
            canvas_height: 600.0,
            merge: MergeDialog::default(),
            split: SplitDialog::default(),
            print: PrintDialog::default(),
            pending_prints: HashMap::new(),
            next_print_id: 1,
            toasts: Vec::new(),
            status_tx,
            status_rx,
            markup: Markup::default(),
            fill: Fill::default(),
            search: Search::default(),
            confirm: None,
            close_after_save: Vec::new(),
            quit_after_save: None,
            restart_on_quit: false,
            quitting: false,
            fill_shot_done: false,
            updater: Updater::new(),
            cfg,
            cfg_watch,
            prefs: Prefs::default(),
            unsaved: UnsavedConfig::default(),
            active_font: None,
            shot,
            scroll_bench: scroll_bench::ScrollBench::from_env(),
        };

        viewer.apply_config(ctx);
        viewer.markup_from_settings();
        for problem in problems {
            viewer.toast(ctx, format!("Error: {problem}"));
        }

        // Apply any screenshot harness overrides before opening files.
        if let Some(tab) = viewer.shot.as_ref().and_then(|s| s.tab) {
            viewer.side_tab = tab;
        }
        if let Some(prefix) = viewer.shot.as_ref().and_then(|s| s.prefix) {
            viewer.keys.set_pending(prefix);
        }
        if let Some(tool) = viewer.shot.as_ref().and_then(|s| s.tool) {
            viewer.markup.tool = tool;
        }

        // A document that launched the app (e.g. a Finder double-click) counts as given.
        open_docs::set_context(ctx);
        let mut initial_paths = initial;
        initial_paths.extend(open_docs::take());
        if initial_paths.is_empty() && viewer.cfg.settings.files.reopen_tabs && viewer.shot.is_none() {
            let (paths, active_index) = crate::recent::load_session();
            viewer.open_paths(paths);
            if let Some(tab) = active_index.and_then(|i| viewer.tabs.get(i)) {
                viewer.active = Some(tab.id);
            }
        } else {
            viewer.open_paths(initial_paths);
        }

        if viewer.cfg.settings.updates.check_on_startup && viewer.shot.is_none() {
            viewer.updater.check_in_background(ctx);
        }
        viewer
    }

    // -------------------------------------------------------------------- tabs

    pub(super) fn active_idx(&self) -> Option<usize> {
        let id = self.active?;
        self.tabs.iter().position(|t| t.id == id)
    }

    pub(super) fn tab(&self) -> Option<&Tab> {
        self.active_idx().map(|i| &self.tabs[i])
    }

    pub(super) fn tab_mut(&mut self) -> Option<&mut Tab> {
        self.active_idx().map(|i| &mut self.tabs[i])
    }

    /// Open files as tabs right after the active one. Already-open files are focused instead.
    /// The first file in `paths` becomes the active tab.
    pub(super) fn open_paths(&mut self, paths: Vec<PathBuf>) {
        let mut focus = None;
        let mut insert_at = self.active_idx().map_or(self.tabs.len(), |i| i + 1);
        for path in paths {
            let path = path.canonicalize().unwrap_or(path);
            if let Some(existing) = self.tabs.iter().find(|t| t.path == path) {
                focus.get_or_insert(existing.id);
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            self.worker.open(id, path.clone());
            self.tabs.insert(insert_at, Tab::new(id, path, self.cfg.settings.view.zoom));
            insert_at += 1;
            focus.get_or_insert(id);
        }
        if focus.is_some() {
            self.active = focus;
        }
    }

    /// Show the system file picker, starting in the current document's directory.
    pub(super) fn browse(&mut self) {
        let mut dialog = rfd::FileDialog::new().add_filter("PDF", &["pdf"]);
        if let Some(dir) = self.tab().and_then(|t| t.path.parent()) {
            dialog = dialog.set_directory(dir);
        }
        if let Some(paths) = dialog.pick_files() {
            self.open_paths(paths);
        }
    }

    /// True if `tab` has unsaved worker edits or uncommitted text in a form field.
    pub(super) fn is_tab_dirty(&self, tab: &Tab) -> bool {
        tab.edit.dirty || self.fill.has_uncommitted(tab.id)
    }

    pub(super) fn any_dirty(&self) -> bool {
        self.tabs.iter().any(|t| self.is_tab_dirty(t))
    }

    /// Send any uncommitted form text to the worker without leaving the spotlight.
    pub(super) fn flush_fill(&mut self) -> Option<DocId> {
        let (doc, edit) = self.fill.flush()?;
        self.worker.edit(doc, edit);
        Some(doc)
    }

    /// Send any uncommitted form text for `id` to the worker, keeping focus.
    pub(super) fn flush_fill_for(&mut self, id: DocId) -> bool {
        if let Some(edit) = self.fill.flush_for(id) {
            self.worker.edit(id, edit);
            true
        } else {
            false
        }
    }

    /// Leave the form spotlight, optionally committing any uncommitted text.
    pub(super) fn leave_fill(&mut self, keep: bool) -> Option<DocId> {
        let (doc, edit) = self.fill.leave_now(keep)?;
        self.worker.edit(doc, edit);
        Some(doc)
    }

    /// Leave the form spotlight if it belongs to `id`, optionally committing text.
    pub(super) fn leave_fill_for(&mut self, id: DocId, keep: bool) -> bool {
        if let Some(edit) = self.fill.leave_for(id, keep) {
            self.worker.edit(id, edit);
            true
        } else {
            false
        }
    }

    /// Close a tab, prompting first if it has unsaved edits.
    pub(super) fn request_close(&mut self, id: DocId) {
        if self.tabs.iter().any(|t| t.id == id && self.is_tab_dirty(t)) {
            self.confirm = Some(ConfirmAction::Close(id));
        } else {
            self.close_tab(id);
        }
    }

    /// Quit the app, prompting first if any open tab has unsaved edits.
    pub(super) fn request_quit(&mut self, ctx: &egui::Context) {
        if self.any_dirty() {
            self.confirm = Some(ConfirmAction::Quit);
        } else {
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Download the available release, or restart if it is already staged.
    pub(super) fn trigger_update(&mut self, ctx: &egui::Context) {
        match self.updater.state() {
            UpdateState::Available(_) => {
                if let Some(msg) = self.updater.start_update(ctx) {
                    self.toast(ctx, msg);
                }
            }
            UpdateState::ReadyToRestart { .. } => self.request_update_restart(ctx),
            _ => {}
        }
    }

    /// Restart to apply the staged update, prompting about unsaved edits first.
    pub(super) fn request_update_restart(&mut self, ctx: &egui::Context) {
        if self.any_dirty() {
            self.confirm = Some(ConfirmAction::Update);
        } else {
            self.finish_update_restart(ctx);
        }
    }

    /// Hand the staged update off to the swap-and-relaunch helper and close the window.
    pub(super) fn finish_update_restart(&mut self, ctx: &egui::Context) {
        let open_files: Vec<PathBuf> = self.tabs.iter().map(|t| t.path.clone()).collect();
        match self.updater.apply_and_relaunch(&open_files) {
            Ok(()) => {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(err) => {
                self.restart_on_quit = false;
                self.toast(ctx, format!("Error: couldn't install update: {err:#}"));
            }
        }
    }

    pub(super) fn save(&self, id: DocId) {
        self.worker.edit(id, Edit::Save);
    }

    /// Close a tab immediately without prompting (unsaved changes are discarded).
    pub(super) fn close_tab(&mut self, id: DocId) {
        let Some(index) = self.tabs.iter().position(|t| t.id == id) else { return };
        self.fill.leave_for(id, false);
        self.remember_tab(index);
        self.recent.save();
        self.worker.close(id);
        self.tabs.remove(index);
        if self.active == Some(id) {
            // Focus the tab that slid into this slot, or the one immediately above it.
            self.active = self.tabs.get(index).or_else(|| index.checked_sub(1).and_then(|j| self.tabs.get(j))).map(|t| t.id);
        }
    }

    /// Record a tab's reading position and markers into the recent-files store.
    pub(super) fn remember_tab(&mut self, index: usize) {
        let tab = &self.tabs[index];
        // While a jump is pending, the scroll position is stale (e.g. right after opening).
        if tab.doc().is_some() && tab.pending_jump.is_none() {
            let page = tab.position().map_or(tab.current_page, |pos| pos.0);
            self.recent.update(&tab.path, page, &tab.markers);
        }
    }

    pub(super) fn cycle_tab(&mut self, delta: isize) {
        let count = self.tabs.len() as isize;
        if let Some(index) = self.active_idx()
            && count > 1
        {
            let next = (index as isize + delta).rem_euclid(count) as usize;
            self.active = Some(self.tabs[next].id);
        }
    }

    /// True while a modal dialog owns keyboard input and covers page controls.
    pub(super) fn dialog_open(&self) -> bool {
        self.merge.open
            || self.split.open
            || self.print.open
            || self.finder.open
            || self.help_open
            || self.prefs.open
            || self.confirm.is_some()
    }

    pub(super) fn toast(&mut self, ctx: &egui::Context, text: String) {
        let is_error = text.starts_with("Error");
        self.toasts.push(Toast { text, is_error, created_at: ctx.input(|i| i.time) });
    }

    /// Show all active modal dialogs (finder, help, preferences, confirm, merge/split/print).
    fn show_modals(&mut self, ctx: &egui::Context, p: &theme::Palette) {
        if self.finder.open {
            let open_paths: Vec<&std::path::Path> = self.tabs.iter().map(|t| t.path.as_path()).collect();
            match self.finder.show(ctx, &self.recent, &open_paths) {
                Some(FinderAction::Open(path)) if path.exists() => self.open_paths(vec![path]),
                Some(FinderAction::Open(path)) => self.toast(ctx, format!("Error: {} no longer exists", path.display())),
                Some(FinderAction::Remove(path)) => {
                    self.recent.remove(&path);
                    self.recent.save();
                }
                Some(FinderAction::Browse) => self.browse(),
                None => {}
            }
        }
        if self.help_open {
            self.help_open = chrome::help_modal(ctx);
        }
        if self.prefs.open {
            let changes = self.prefs.show(ctx, &mut self.cfg, self.recent.entries.len(), self.updater.state());
            self.prefs_changed(ctx, changes);
            if !self.prefs.open {
                self.save_config(ctx, true); // closing Preferences flushes immediately
            }
        }
        self.markup_to_settings(ctx.input(|i| i.time));
        self.save_config(ctx, false);
        self.confirm_ui(ctx, p);

        if self.split.open {
            let doc = self.active_idx().and_then(|i| self.tabs[i].page_count().map(|n| (&self.tabs[i].path, n)));
            let password = self.active_idx().and_then(|i| self.tabs[i].password.as_deref());
            self.split.show(ctx, &self.status_tx, doc, password);
        }
        if self.merge.open {
            let open_paths: Vec<&std::path::Path> = self.tabs.iter().map(|t| t.path.as_path()).collect();
            self.merge.show(ctx, &self.status_tx, &open_paths);
        }
        if self.print.open {
            let target = self.tab().and_then(|t| {
                t.page_count().map(|page_count| PrintTarget {
                    name: t.name(),
                    page_count,
                    current_page: t.current_page,
                })
            });
            if let Some(request) = self.print.show(ctx, target) {
                self.start_print(request);
            }
        }
    }
}

impl eframe::App for Viewer {
    /// Intercept Tab presses before egui sees them. egui would otherwise move
    /// keyboard focus to the next button in the window, causing a later Enter to
    /// trigger it. Tab belongs to form navigation unless a non-form text input
    /// (such as the finder or search bar) is focused.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if ctx.text_edit_focused() && !self.fill.active() {
            return;
        }
        self.fill.take_tabs(&mut raw_input.events);
        if self.dialog_open() {
            self.fill.end_frame(); // don't deliver Tab to a form behind a dialog
        }
    }

    fn on_exit(&mut self) {
        for index in 0..self.tabs.len() {
            self.remember_tab(index);
        }
        self.recent.save();
        if self.shot.is_none() {
            let paths: Vec<&std::path::Path> = self.tabs.iter().map(|t| t.path.as_path()).collect();
            crate::recent::save_session(&paths, self.active_idx());
        }
        let _ = self.write_unsaved_config();
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.watch_config(&ctx);
        let p = theme::palette(&ctx);
        self.handle_events(&ctx);

        let opened = open_docs::take();
        if !opened.is_empty() {
            self.open_paths(opened);
        }
        self.handle_input(&ctx);

        // Window close button or ⌘Q: confirm before discarding unsaved edits.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.any_dirty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm = Some(ConfirmAction::Quit);
        }

        egui::Panel::top("titlebar")
            .exact_size(TITLEBAR_H)
            .frame(Frame::NONE.fill(p.base))
            .show_separator_line(false)
            .show(ui, |ui| self.titlebar(ui, &p));

        let pane_frame = |fill: Color32| {
            Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(p.radius(RADIUS_PANE)))
        };

        if self.sidebar_open {
            egui::Panel::left("sidebar")
                .resizable(true)
                .default_size(280.0)
                .size_range(200.0..=480.0)
                .show_separator_line(false)
                .frame(pane_frame(p.pane).inner_margin(Margin::same(8)).outer_margin(Margin {
                    left: GUTTER,
                    right: 0,
                    top: 0,
                    bottom: GUTTER,
                }))
                .show(ui, |ui| self.sidebar_ui(ui, &p));
        }

        if self.tabs_open {
            egui::Panel::right("tabs")
                .resizable(true)
                .default_size(224.0)
                .size_range(170.0..=380.0)
                .show_separator_line(false)
                .frame(pane_frame(p.pane).inner_margin(Margin::same(8)).outer_margin(Margin {
                    left: 0,
                    right: GUTTER,
                    top: 0,
                    bottom: GUTTER,
                }))
                .show(ui, |ui| self.tab_strip_ui(ui, &p));
        }

        let mut canvas = Rect::NOTHING;
        egui::CentralPanel::no_frame()
            .frame(pane_frame(p.canvas).outer_margin(Margin { left: GUTTER, right: GUTTER, top: 0, bottom: GUTTER }))
            .show(ui, |ui| {
                canvas = ui.max_rect();
                // Keep page content clipped inside the pane's rounded corners.
                ui.set_clip_rect(canvas.shrink(1.0));
                self.canvas_ui(ui, &p);
            });

        let now = ctx.input(|i| i.time);
        let active_doc = self.tab().and_then(|t| t.page_count().map(|n| (t.id, n, t.current_page)));
        self.search.tick(now, &self.worker, active_doc, &ctx);
        let reading_pos = self.reading_position();
        if active_doc.is_some()
            && let Some(action) = self.search.bar(&ctx, &p, canvas, reading_pos)
        {
            self.search_action(action);
        }
        // Escape also closes the search bar once nothing on the page claimed it.
        if self.search.open
            && !self.dialog_open()
            && !ctx.text_edit_focused()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
        {
            self.search.close(&self.worker);
        }

        self.toasts_ui(&ctx, &p, canvas);
        self.keys.overlay(&ctx, &p, canvas.left_bottom() + vec2(14.0, -66.0)); // clear of the page pill
        self.show_modals(&ctx, &p);

        // Persist reading positions periodically.
        if let Some(index) = self.active_idx() {
            self.remember_tab(index);
        }
        let now = ctx.input(|i| i.time);
        if now - self.last_recent_save > 5.0 {
            self.recent.save();
            self.last_recent_save = now;
        }

        self.fill.end_frame();
        if let Some(bench) = self.scroll_bench.take() {
            self.scroll_bench = Some(self.drive_scroll_bench(&ctx, bench));
        }
        if let Some(shot) = self.shot.take() {
            self.shot = Some(self.drive_shot(&ctx, shot));
        }
    }
}
