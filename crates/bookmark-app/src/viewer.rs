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

use crate::config::{self, Config, Mode, Recolor};
use crate::open_docs;
use crate::prefs::{Change, Prefs, Target};
use crate::print::{PrintDialog, PrintOptions, PrintRequest, PrintTarget};
use crate::search::{self, Search};

use eframe::egui::emath::GuiRounding;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Id, Key, Layout, Margin, Order, Rect, RichText,
    Sense, Shadow, Stroke, TextEdit, TextureHandle, TextureOptions, ThemePreference, Vec2, epaint::RectShape, pos2, vec2,
};

use crate::devshot::DevShot;
use crate::icons::{self, Icon};
use crate::keys::{self, Cmd, Keys};
use crate::links::{self, LinkClick};
use crate::markup::{HIGHLIGHTS, INKS, Markup, PageGeom, Request, SidebarAction, Tool, WIDTHS};
use bookmark_core::FieldKind;
use crate::fill::Fill;
use crate::finder::{Finder, FinderAction, Scope};
use crate::recent::RecentStore;
use crate::tabs::{self, DocState, Fit, OpenDoc, Tab, TabAction};
use crate::theme::{self, GUTTER, Palette, RADIUS_PAGE, RADIUS_PANE, TITLEBAR_H, TRAFFIC_LIGHTS_W};
use crate::tools::{MergeDialog, SplitDialog};
use crate::updater::{self, UpdateNotice, UpdateState, Updater};
use crate::widgets::{self, TREE_ROW_H, TreeRow, cmd_button, icon_button};
use crate::worker::{DocId, Edit, Event, Job, Worker};

/// Pages rendered ahead/behind the viewport so scrolling doesn't flash blanks.
const PREFETCH: usize = 1;
/// Pages whose texture would exceed this (deep zoom) aren't prefetched or kept
/// off-screen: one such page is already tens of MB.
const PREFETCH_MAX_BYTES: usize = 24 << 20;
/// Largest texture side we render. Beyond this, deep zoom needs tiling (roadmap M2).
const MAX_TEX_SIDE: f32 = 8192.0;
const TOAST_SECS: f64 = 4.5;
const TOAST_FADE: f64 = 0.4;

struct PageTex {
    tex: TextureHandle,
    scale: f32,
    recolor: Option<[[u8; 3]; 2]>,
    rotation: i32,
    bytes: usize,
}

/// Config changes not yet written to disk (written once edits pause).
#[derive(Default)]
struct Unsaved {
    settings: bool,
    keys: bool,
    themes: Vec<usize>,
    /// When the latest change was made.
    since: f64,
}

impl Unsaved {
    fn any(&self) -> bool {
        self.settings || self.keys || !self.themes.is_empty()
    }
}

/// Wait this long after the last change before writing config files.
const SAVE_AFTER: f64 = 0.6;

#[derive(PartialEq, Clone, Copy)]
pub enum SideTab {
    Contents,
    Info,
    Markup,
}

/// A question about unsaved highlights and drawings.
enum Confirm {
    Close(DocId),
    Quit,
    Update,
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

    keys: Keys,
    recent: RecentStore,
    finder: Finder,
    last_save: f64,
    help_open: bool,
    focus_page_input: bool,
    focus_filter: bool,
    /// Height of the page area last frame; screen-sized scrolls use it.
    canvas_h: f32,

    merge: MergeDialog,
    split: SplitDialog,
    print: PrintDialog,
    /// Print jobs whose PDF is still being exported: options and job title.
    pending_prints: HashMap<u64, (PrintOptions, String)>,
    next_print: u64,
    toasts: Vec<Toast>,
    status_tx: Sender<String>,
    status_rx: Receiver<String>,

    markup: Markup,
    fill: Fill,
    search: Search,
    confirm: Option<Confirm>,
    /// Tabs to close once their save succeeds (from "Save" in a close prompt, or ^K D).
    close_after_save: Vec<DocId>,
    /// Quit once these documents have saved.
    quit_after_save: Option<Vec<DocId>>,
    /// Apply the staged update and relaunch when `quit_after_save` finishes.
    restart_on_quit: bool,
    /// Closing for real: don't ask again.
    quitting: bool,
    fill_shot_done: bool,

    updater: Updater,

    cfg: Config,
    /// Pings when a config file changes on disk.
    cfg_watch: Option<Receiver<()>>,
    prefs: Prefs,
    unsaved: Unsaved,
    /// The font setting currently installed in egui.
    font: Option<String>,

    shot: Option<DevShot>,
}

impl Viewer {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Vec<PathBuf>) -> Self {
        let ctx = &cc.egui_ctx;
        let shot = DevShot::from_env();
        let (cfg, problems) = Config::load();
        let cfg_watch = cfg.dir.clone().map(|d| config::watch(ctx.clone(), d));
        let view = cfg.settings.view.clone();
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
            last_save: 0.0,
            help_open: false,
            focus_page_input: false,
            focus_filter: false,
            canvas_h: 600.0,
            merge: MergeDialog::default(),
            split: SplitDialog::default(),
            print: PrintDialog::default(),
            pending_prints: HashMap::new(),
            next_print: 1,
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
            unsaved: Unsaved::default(),
            font: None,
            shot,
        };
        v.apply_config(ctx);
        v.markup_from_settings();
        for p in problems {
            v.toast(ctx, format!("Error: {p}"));
        }
        if let Some(tab) = v.shot.as_ref().and_then(|s| s.tab) {
            v.side_tab = tab;
        }
        if let Some(prefix) = v.shot.as_ref().and_then(|s| s.prefix) {
            v.keys.set_pending(prefix);
        }
        if let Some(tool) = v.shot.as_ref().and_then(|s| s.tool) {
            v.markup.tool = tool;
        }
        // A document that launched the app (a Finder double-click) counts as given.
        open_docs::set_context(ctx);
        let mut initial = initial;
        initial.extend(open_docs::take());
        // No files given: pick up the last session's tabs, if that's wanted.
        if initial.is_empty() && v.cfg.settings.files.reopen_tabs && v.shot.is_none() {
            let (paths, active) = crate::recent::load_session();
            v.open_paths(paths);
            if let Some(t) = active.and_then(|i| v.tabs.get(i)) {
                v.active = Some(t.id);
            }
        } else {
            v.open_paths(initial);
        }
        if v.cfg.settings.updates.check_on_startup && v.shot.is_none() {
            v.updater.check_in_background(ctx);
        }
        v
    }

    // ------------------------------------------------------------------ config

    /// Put the configuration into effect: look, fonts, keys, and the rest.
    fn apply_config(&mut self, ctx: &egui::Context) {
        let s = &self.cfg.settings;
        let a = &s.appearance;
        let mut look = theme::Look {
            light: self.cfg.theme(&a.light_theme, false).0.palette(),
            dark: self.cfg.theme(&a.dark_theme, true).0.palette(),
            scale: a.font_size / theme::BASE_FONT_SIZE,
            motion: if a.reduce_motion { 0.0 } else { 1.0 },
        };
        for pal in [&mut look.light, &mut look.dark] {
            if let Some(accent) = theme::parse_hex(&a.accent) {
                pal.accent = accent;
                pal.accent_text = theme::on(accent);
            }
            pal.round = a.roundness;
        }
        theme::apply(ctx, look);
        // The screenshot harness may pin a theme.
        match self.shot.as_ref().and_then(|s| s.theme) {
            Some(t) => ctx.set_theme(t),
            None => ctx.set_theme(match a.mode {
                Mode::System => ThemePreference::System,
                Mode::Light => ThemePreference::Light,
                Mode::Dark => ThemePreference::Dark,
            }),
        }

        // Fonts are only reloaded when the setting changes (it rebuilds the glyph atlas).
        if self.font.as_deref() != Some(a.font.as_str()) {
            let font = a.font.clone();
            let (regular, medium, fallbacks) = if font.trim().is_empty() {
                let (r, m) = theme::default_fonts();
                (r, m, Vec::new()) // SF Mono has the key symbols itself
            } else {
                match crate::fonts::resolve(&font, crate::recent::data_dir().as_deref()) {
                    // Another font may lack ⌘ and friends: SF Mono and Apple Symbols stand in.
                    Ok((r, m)) => (Some(r), m, theme::symbol_fallbacks()),
                    Err(e) => {
                        self.toast(ctx, format!("Error: font: {e}"));
                        let (r, m) = theme::default_fonts();
                        (r, m, Vec::new())
                    }
                }
            };
            theme::set_fonts(ctx, regular, medium, fallbacks);
            self.font = Some(font);
        }

        let s = &self.cfg.settings;
        keys::set_keymap(self.cfg.keymap.clone());
        self.worker.set_author(&s.markup.author);
        self.recent.set_limit(s.files.recent_limit);
        let names = [(s.appearance.light_theme.clone(), false), (s.appearance.dark_theme.clone(), true)];
        for (name, dark) in names {
            if !self.cfg.theme(&name, dark).1 {
                let msg = format!("Error: no {} theme called \"{name}\"; using Bookmark's", if dark { "dark" } else { "light" });
                if !self.toasts.iter().any(|t| t.text == msg) {
                    self.toast(ctx, msg);
                }
            }
        }
    }

    /// The highlighter and pen the settings ask for.
    fn markup_from_settings(&mut self) {
        let m = &self.cfg.settings.markup;
        let find = |list: &[(&str, [f32; 3])], name: &str| list.iter().position(|(n, _)| n.eq_ignore_ascii_case(name));
        self.markup.highlight = find(&HIGHLIGHTS, &m.highlight).unwrap_or(0);
        self.markup.ink = find(&INKS, &m.pen).unwrap_or(0);
        self.markup.width = WIDTHS.iter().position(|&w| w == m.pen_width).unwrap_or(1);
    }

    /// Remember highlighter and pen choices made in the sidebar.
    fn markup_to_settings(&mut self, now: f64) {
        let m = &mut self.cfg.settings.markup;
        let (h, i, w) = (HIGHLIGHTS[self.markup.highlight].0, INKS[self.markup.ink].0, WIDTHS[self.markup.width]);
        if !m.highlight.eq_ignore_ascii_case(h) || !m.pen.eq_ignore_ascii_case(i) || m.pen_width != w {
            (m.highlight, m.pen, m.pen_width) = (h.to_lowercase(), i.to_lowercase(), w);
            self.unsaved.settings = true;
            self.unsaved.since = now;
        }
    }

    /// Apply what Preferences changed, and queue it for saving.
    fn prefs_changed(&mut self, ctx: &egui::Context, changes: Vec<Change>) {
        if changes.is_empty() {
            return;
        }
        let now = ctx.input(|i| i.time);
        let mut apply = false;
        for c in changes {
            match c {
                Change::Settings => {
                    self.unsaved.settings = true;
                    self.markup_from_settings();
                    apply = true;
                }
                Change::Keys => {
                    self.unsaved.keys = true;
                    apply = true;
                }
                Change::Theme(i) => {
                    if !self.unsaved.themes.contains(&i) {
                        self.unsaved.themes.push(i);
                    }
                    apply = true;
                }
                Change::Themes => {
                    // Saved already; indices of unsaved themes may have moved.
                    self.flush_config(ctx);
                    apply = true;
                }
                Change::ClearRecent => {
                    self.recent.clear();
                    self.recent.save();
                }
                Change::Edit(target) => self.edit_config_file(ctx, target),
                Change::CheckUpdates => self.updater.check_now(ctx),
                Change::InstallUpdate => {
                    self.prefs.open = false;
                    self.trigger_update(ctx);
                }
            }
            self.unsaved.since = now;
        }
        if apply {
            self.apply_config(ctx);
        }
    }

    /// Write queued config changes. With `force` false, only once edits have paused.
    fn save_config(&mut self, ctx: &egui::Context, force: bool) {
        if !self.unsaved.any() {
            return;
        }
        let now = ctx.input(|i| i.time);
        let wait = SAVE_AFTER - (now - self.unsaved.since);
        if !force && wait > 0.0 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
            return;
        }
        self.flush_config(ctx);
    }

    fn flush_config(&mut self, ctx: &egui::Context) {
        let u = std::mem::take(&mut self.unsaved);
        let mut errors = Vec::new();
        if u.settings {
            errors.extend(self.cfg.save_settings().err());
        }
        if u.keys {
            errors.extend(self.cfg.save_keys().err());
        }
        for i in u.themes {
            if i < self.cfg.themes.len() && !self.cfg.themes[i].builtin() {
                errors.extend(self.cfg.save_theme(i).err());
            }
        }
        for e in errors {
            self.toast(ctx, format!("Error: couldn't save settings: {e:#}"));
        }
    }

    /// Open a config file in the text editor (writing it first if it doesn't exist yet).
    fn edit_config_file(&mut self, ctx: &egui::Context, target: Target) {
        self.flush_config(ctx);
        let path = match target {
            Target::Settings => self.cfg.settings_path(),
            Target::Keys => self.cfg.keys_path(),
            Target::Themes => self.cfg.themes_dir(),
            Target::Theme(i) => self.cfg.themes.get(i).and_then(|t| t.file.clone()),
        };
        let Some(path) = path else { return };
        let made = match target {
            Target::Settings if !path.exists() => self.cfg.save_settings(),
            Target::Keys if !path.exists() => self.cfg.save_keys(),
            Target::Themes => std::fs::create_dir_all(&path).map_err(Into::into),
            _ => Ok(()),
        };
        match made {
            Ok(()) => config::reveal(&path),
            Err(e) => self.toast(ctx, format!("Error: {e:#}")),
        }
    }

    /// Pick up config files edited outside Bookmark.
    fn watch_config(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.cfg_watch else { return };
        if rx.try_iter().count() == 0 {
            return;
        }
        let mut problems = Vec::new();
        let changed = self.cfg.reload(&mut problems);
        for p in problems {
            self.toast(ctx, format!("Error: {p}"));
        }
        if changed.any() {
            if changed.settings {
                self.markup_from_settings();
            }
            self.apply_config(ctx);
        }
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
            self.tabs.insert(insert_at, Tab::new(id, path, self.cfg.settings.view.zoom));
            insert_at += 1;
            focus.get_or_insert(id);
        }
        if focus.is_some() {
            self.active = focus;
        }
    }

    /// The system file dialog (⌘O inside the finder).
    /// The system file dialog, starting in the current document's folder.
    fn browse(&mut self) {
        let mut dialog = rfd::FileDialog::new().add_filter("PDF", &["pdf"]);
        if let Some(dir) = self.tab().and_then(|t| t.path.parent()) {
            dialog = dialog.set_directory(dir);
        }
        if let Some(paths) = dialog.pick_files() {
            self.open_paths(paths);
        }
    }

    /// True if `tab` has unsaved worker edits or uncommitted text in a form field.
    fn is_tab_dirty(&self, tab: &Tab) -> bool {
        tab.edit.dirty || self.fill.has_uncommitted(tab.id)
    }

    fn any_dirty(&self) -> bool {
        self.tabs.iter().any(|t| self.is_tab_dirty(t))
    }

    /// Send any uncommitted form text to the worker without leaving the spotlight.
    fn flush_fill(&mut self) -> Option<DocId> {
        let (doc, edit) = self.fill.flush()?;
        self.worker.edit(doc, edit);
        Some(doc)
    }

    /// Send any uncommitted form text for `id` to the worker, keeping focus.
    fn flush_fill_for(&mut self, id: DocId) -> bool {
        if let Some(edit) = self.fill.flush_for(id) {
            self.worker.edit(id, edit);
            true
        } else {
            false
        }
    }

    /// Leave the form spotlight, optionally committing any uncommitted text.
    fn leave_fill(&mut self, keep: bool) -> Option<DocId> {
        let (doc, edit) = self.fill.leave_now(keep)?;
        self.worker.edit(doc, edit);
        Some(doc)
    }

    /// Leave the form spotlight if it belongs to `id`, optionally committing text.
    fn leave_fill_for(&mut self, id: DocId, keep: bool) -> bool {
        if let Some(edit) = self.fill.leave_for(id, keep) {
            self.worker.edit(id, edit);
            true
        } else {
            false
        }
    }

    /// Close a tab, asking first if it has unsaved edits.
    fn request_close(&mut self, id: DocId) {
        if self.tabs.iter().any(|t| t.id == id && self.is_tab_dirty(t)) {
            self.confirm = Some(Confirm::Close(id));
        } else {
            self.close_tab(id);
        }
    }

    /// Quit, asking first if anything is unsaved.
    fn request_quit(&mut self, ctx: &egui::Context) {
        if self.any_dirty() {
            self.confirm = Some(Confirm::Quit);
        } else {
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Download the available release, or restart if it's already staged.
    fn trigger_update(&mut self, ctx: &egui::Context) {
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

    /// Restart to apply the staged update, asking about unsaved edits first.
    fn request_update_restart(&mut self, ctx: &egui::Context) {
        if self.any_dirty() {
            self.confirm = Some(Confirm::Update);
        } else {
            self.finish_update_restart(ctx);
        }
    }

    /// Hand the staged update off to the swap-and-relaunch helper and close.
    fn finish_update_restart(&mut self, ctx: &egui::Context) {
        let open_files: Vec<PathBuf> = self.tabs.iter().map(|t| t.path.clone()).collect();
        match self.updater.apply_and_relaunch(&open_files) {
            Ok(()) => {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(e) => {
                self.restart_on_quit = false;
                self.toast(ctx, format!("Error: couldn't install update: {e:#}"));
            }
        }
    }

    fn save(&self, id: DocId) {
        self.worker.edit(id, Edit::Save);
    }

    /// Close without asking (unsaved changes are dropped).
    fn close_tab(&mut self, id: DocId) {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else { return };
        self.fill.leave_for(id, false);
        self.remember_tab(i);
        self.recent.save();
        self.worker.close(id);
        self.tabs.remove(i);
        if self.active == Some(id) {
            // Focus the tab that slid into this slot, or the one above it.
            self.active = self.tabs.get(i).or_else(|| i.checked_sub(1).and_then(|j| self.tabs.get(j))).map(|t| t.id);
        }
    }

    /// Copy a tab's reading position and markers into the recent-files store.
    fn remember_tab(&mut self, i: usize) {
        let t = &self.tabs[i];
        // While a jump is pending, the scroll position is stale (e.g. right after opening).
        if t.doc().is_some() && t.pending_jump.is_none() {
            let page = t.position().map_or(t.current_page, |p| p.0);
            self.recent.update(&t.path, page, &t.markers);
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

    /// A modal dialog owns the keyboard and covers the page controls.
    fn dialog_open(&self) -> bool {
        self.merge.open || self.split.open || self.print.open || self.finder.open || self.help_open || self.prefs.open || self.confirm.is_some()
    }

    fn toast(&mut self, ctx: &egui::Context, text: String) {
        let error = text.starts_with("Error");
        self.toasts.push(Toast { text, error, born: ctx.input(|i| i.time) });
    }

    // ------------------------------------------------------------------ events

    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.worker.events.try_recv() {
            match ev {
                Event::Opened { doc, info, outline, meta } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == doc) {
                        let pages = info.sizes.len();
                        t.annots = info.annots;
                        t.fields = info.fields;
                        t.links = info.links;
                        t.state = DocState::Ready(OpenDoc::new(info.sizes, outline, meta));
                        t.pending_scroll = Some(Vec2::ZERO);
                        // Pick up where you left off, with your markers.
                        let restore = self.cfg.settings.files.restore_position;
                        if let Some(r) = self.recent.get(&t.path) {
                            t.markers = r.markers;
                            if restore && r.page > 0 && r.page < pages {
                                t.jump_to(r.page, None);
                                t.current_page = r.page; // shown in the tab strip before the tab is first drawn
                            }
                        }
                        self.recent.touch(&t.path, pages);
                        self.recent.save();
                    }
                }
                Event::OpenFailed { doc, error } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == doc) {
                        let name = t.name();
                        t.state = DocState::Failed(error.clone());
                        self.toast(ctx, format!("Error: couldn't open {name}: {error}"));
                    }
                }
                Event::PasswordRequired { doc, wrong } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == doc) {
                        t.password = None;
                        t.state = DocState::Locked { wrong, input: String::new(), focus: true, reveal: false };
                    }
                }
                Event::Rendered { job, image } => {
                    if self.active != Some(job.doc) || self.textures_for != Some(job.doc) {
                        continue; // tab switched away while rendering
                    }
                    let bytes = image.pixels.len() * 4;
                    match self.textures.get_mut(&job.page) {
                        Some(t) => {
                            t.tex.set(image, TextureOptions::LINEAR);
                            t.scale = job.scale;
                            t.recolor = job.recolor;
                            t.rotation = job.rotation;
                            t.bytes = bytes;
                        }
                        None => {
                            let tex = ctx.load_texture(format!("page-{}", job.page), image, TextureOptions::LINEAR);
                            self.textures.insert(job.page, PageTex { tex, scale: job.scale, recolor: job.recolor, rotation: job.rotation, bytes });
                        }
                    }
                }
                Event::PageChanged { doc, page, annots, fields, links, size } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == doc) {
                        t.annots.retain(|a| a.page != page);
                        t.annots.extend(annots);
                        t.fields.retain(|f| f.page != page);
                        t.fields.extend(fields);
                        t.links.retain(|l| l.page != page);
                        t.links.extend(links);
                        // A permanent rotation changed this page's size (and page space).
                        if let DocState::Ready(d) = &mut t.state {
                            d.set_base_size(page, size);
                        }
                    }
                    if self.textures_for == Some(doc)
                        && let Some(t) = self.textures.get_mut(&page)
                    {
                        t.scale = -1.0; // stale: re-render, keep showing the old pixels meanwhile
                    }
                }
                Event::DocReloaded { doc, annots, fields, links, sizes, file_size } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == doc) {
                        t.annots = annots;
                        t.fields = fields;
                        t.links = links;
                        if let DocState::Ready(d) = &mut t.state {
                            d.meta.file_size = file_size;
                            d.set_base_sizes(sizes);
                        }
                        if let Some((d, id)) = self.markup.selected
                            && d == doc
                            && !t.annots.iter().any(|a| a.id == id)
                        {
                            self.markup.selected = None;
                        }
                        self.fill.rebind_after_reload(doc, &t.fields);
                    }
                }
                Event::Selection { request, selection } => self.markup.selection_arrived(request, selection),
                Event::SearchHits { doc, generation, hits, searched, done } => {
                    self.search.arrived(doc, generation, hits, searched, done);
                    let at = self.reading_position();
                    if let Some(action) = self.search.pending_step(at) {
                        self.search_action(action);
                    }
                }
                Event::Edited { doc, state } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == doc) {
                        t.edit = state;
                    }
                }
                Event::Saved { doc, result, copy, file_size } => match (result, copy) {
                    (Ok(()), Some(dst)) => self.toast(ctx, format!("Saved a copy as {}", tabs::file_name(&dst))),
                    (Ok(()), None) => {
                        if let Some(sz) = file_size
                            && let Some(t) = self.tabs.iter_mut().find(|t| t.id == doc)
                            && let DocState::Ready(d) = &mut t.state
                        {
                            d.meta.file_size = sz;
                        }
                        if let Some(i) = self.close_after_save.iter().position(|&d| d == doc) {
                            self.close_after_save.remove(i);
                            if !self.close_after_save.contains(&doc) {
                                self.close_tab(doc);
                            }
                        }
                        if let Some(waiting) = &mut self.quit_after_save {
                            waiting.retain(|&d| d != doc);
                            if waiting.is_empty() {
                                self.quit_after_save = None;
                                if self.restart_on_quit {
                                    self.finish_update_restart(ctx);
                                } else {
                                    self.quitting = true;
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            }
                        }
                    }
                    (Err(e), copy) => {
                        // Don't close or quit if an in-place save failed: the changes would be lost.
                        if copy.is_none() {
                            self.close_after_save.retain(|&d| d != doc);
                            self.quit_after_save = None;
                            self.restart_on_quit = false;
                        }
                        self.toast(ctx, format!("Error: couldn't save: {e}"));
                    }
                },
                Event::PrintExported { doc, request_id, dst, page_count, result } => {
                    let Some((options, title)) = self.pending_prints.remove(&request_id) else { continue };
                    match result {
                        Ok(()) if page_count > 0 => {
                            let tx = self.status_tx.clone();
                            let ctx = ctx.clone();
                            std::thread::spawn(move || {
                                let msg = match crate::print::submit_print_job(&dst, &options, &title) {
                                    Ok(msg) => msg,
                                    Err(e) => format!("Error: couldn't print: {e:#}"),
                                };
                                let _ = tx.send(msg);
                                ctx.request_repaint();
                            });
                        }
                        Ok(()) => {
                            let _ = std::fs::remove_file(&dst);
                            self.toast(ctx, "Error: the print copy had no pages".into());
                        }
                        Err(e) => {
                            let _ = std::fs::remove_file(&dst);
                            let name = self.tabs.iter().find(|t| t.id == doc).map(|t| t.name());
                            let what = name.unwrap_or_else(|| "this document".to_owned());
                            self.toast(ctx, format!("Error: couldn't prepare {what} for printing: {e}"));
                        }
                    }
                }
                Event::EditFailed { error } => self.toast(ctx, format!("Error: {error}")),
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
        if let Some(notice) = self.updater.poll() {
            match notice {
                UpdateNotice::ReadyToRestart => self.request_update_restart(ctx),
                UpdateNotice::Failed(err) => self.toast(ctx, format!("Error: couldn't update: {err}")),
            }
        }

        let title = self.tab().map_or_else(|| "Bookmark".to_owned(), |t| format!("{} — Bookmark", t.name()));
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    fn handle_input(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect()
        });
        if !dropped.is_empty() {
            self.open_paths(dropped);
        }

        let blocked = self.dialog_open();
        // A focused form field takes plain keys (Space, arrows, letters) too.
        let typing = ctx.text_edit_focused() || self.fill.active();
        for cmd in self.keys.process(ctx, typing, blocked) {
            self.execute(ctx, cmd);
        }

        // Pinch / ⌘-scroll zoom.
        let dz = ctx.input(|i| i.zoom_delta());
        if (dz - 1.0).abs() > 1e-4 && !blocked {
            let h = self.canvas_h;
            if let Some(tab) = self.tab_mut() {
                tab.zoom_by(dz, h);
            }
        }
    }

    /// Run one command, from the keyboard or a button.
    fn execute(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let line = self.cfg.settings.view.scroll_step;
        let h = self.canvas_h;
        match cmd {
            Cmd::Open => self.finder.show_scope(Scope::All, &self.recent, ctx),
            Cmd::Recent => self.finder.show_scope(Scope::Recent, &self.recent, ctx),
            Cmd::Browse => self.browse(),
            Cmd::SaveCopy => {
                self.flush_fill();
                self.save_copy();
            }
            Cmd::Save | Cmd::SaveClose | Cmd::Abandon | Cmd::CloseTab | Cmd::Undo | Cmd::Redo => {
                let Some(tab) = self.tab() else { return };
                let (id, state) = (tab.id, tab.edit);
                match cmd {
                    Cmd::Save => {
                        let committed = self.flush_fill_for(id);
                        if state.dirty || committed {
                            self.save(id);
                        } else {
                            self.toast(ctx, "No unsaved changes".into());
                        }
                    }
                    Cmd::SaveClose => {
                        let committed = self.leave_fill_for(id, true);
                        if state.dirty || committed {
                            if committed || !self.close_after_save.contains(&id) {
                                self.close_after_save.push(id);
                                self.save(id);
                            }
                        } else {
                            self.close_tab(id);
                        }
                    }
                    Cmd::Abandon => self.close_tab(id),
                    Cmd::CloseTab => self.request_close(id),
                    Cmd::Undo if state.can_undo => self.worker.edit(id, Edit::Undo),
                    Cmd::Redo if state.can_redo => self.worker.edit(id, Edit::Redo),
                    _ => {}
                }
            }
            Cmd::Quit => self.request_quit(ctx),
            Cmd::ToolSelect => self.markup.tool = Tool::Select,
            Cmd::ToolHighlight => {
                self.leave_fill(true);
                self.markup.tool = Tool::Highlight;
            }
            Cmd::ToolPen => {
                self.leave_fill(true);
                self.markup.tool = Tool::Pen;
            }
            Cmd::ToolEraser => {
                self.leave_fill(true);
                self.markup.tool = Tool::Eraser;
            }
            Cmd::ShowMarkup => {
                self.sidebar_open = true;
                self.side_tab = SideTab::Markup;
            }
            Cmd::Merge => self.open_merge(),
            Cmd::Split => self.split.open = self.tab().is_some_and(|t| t.doc().is_some()),
            Cmd::Print => self.open_print(ctx),
            Cmd::NextTab => self.cycle_tab(1),
            Cmd::PrevTab => self.cycle_tab(-1),
            Cmd::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Cmd::ToggleTabs => self.tabs_open = !self.tabs_open,
            Cmd::ToggleTheme => {
                // Flip what's showing, and remember it.
                self.cfg.settings.appearance.mode = if theme::palette(ctx).dark { Mode::Light } else { Mode::Dark };
                self.prefs_changed(ctx, vec![Change::Settings]);
            }
            Cmd::Preferences => self.prefs.open = !self.prefs.open,
            Cmd::ShowContents | Cmd::FindContents => {
                self.sidebar_open = true;
                self.side_tab = SideTab::Contents;
                self.focus_filter = cmd == Cmd::FindContents;
            }
            Cmd::ShowInfo => {
                self.sidebar_open = true;
                self.side_tab = SideTab::Info;
            }
            Cmd::Help => self.help_open = !self.help_open,
            Cmd::GotoPage => self.focus_page_input = true,
            Cmd::Copy => {
                let text = self.tab().and_then(|t| self.markup.selected_text(t.id)).map(str::to_owned);
                match text {
                    Some(text) => {
                        let words = text.split_whitespace().count();
                        ctx.copy_text(text);
                        self.toast(ctx, format!("Copied {words} word{}", if words == 1 { "" } else { "s" }));
                    }
                    None => self.toast(ctx, "Select some text first: drag across it with the Select tool".into()),
                }
            }
            Cmd::Find => {
                // Start from the selected text, if it's a short phrase.
                let picked = self.tab().and_then(|t| self.markup.selected_text(t.id)).filter(|t| !t.contains('\n') && t.len() <= 120).map(str::to_owned);
                self.search.show(picked.as_deref());
            }
            Cmd::FindNext | Cmd::FindPrev => {
                if self.search.query.trim().is_empty() {
                    self.search.show(None);
                } else {
                    self.search.open = true;
                    let at = self.reading_position();
                    if let Some(a) = self.search.step(if cmd == Cmd::FindNext { 1 } else { -1 }, at) {
                        self.search_action(a);
                    }
                }
            }
            Cmd::RotateCw | Cmd::RotateCcw | Cmd::RotateAllCw | Cmd::RotateAllCcw => {
                let delta = if matches!(cmd, Cmd::RotateCw | Cmd::RotateAllCw) { 90 } else { -90 };
                let all = matches!(cmd, Cmd::RotateAllCw | Cmd::RotateAllCcw);
                let Some(tab) = self.tab_mut() else { return };
                let page = tab.current_page;
                if let Some(doc) = tab.doc_mut() {
                    if all {
                        doc.rotate_view_all(delta);
                    } else {
                        doc.rotate_view_page(page, delta);
                    }
                }
            }
            Cmd::SaveRotation => {
                let Some(i) = self.active_idx() else { return };
                let id = self.tabs[i].id;
                self.flush_fill_for(id);
                let changes = self.tabs[i].doc().map(|d| d.pending_rotations()).unwrap_or_default();
                if changes.is_empty() {
                    self.toast(ctx, "No view rotation to save — rotate a page first".into());
                    return;
                }
                // Drop the viewer-only rotation, then make it a real (undoable)
                // PDF edit and save it.
                if let Some(doc) = self.tabs[i].doc_mut() {
                    doc.reset_view_rotation();
                }
                self.worker.edit(id, Edit::RotatePages(changes));
                self.worker.edit(id, Edit::Save);
            }
            _ => {
                let msg = self.tab_mut().and_then(|tab| tab_command(tab, cmd, line, h));
                if let Some(m) = msg {
                    self.toast(ctx, m);
                }
            }
        }
    }

    /// Where the reader is: the page at the top of the view and the offset into it.
    fn reading_position(&self) -> (usize, f32) {
        self.tab().map_or((0, 0.0), |t| t.position().unwrap_or((t.current_page, 0.0)))
    }

    fn search_action(&mut self, action: search::Action) {
        match action {
            search::Action::Close => self.search.close(&self.worker),
            search::Action::Show(i) => {
                let (page, (top, bottom)) = (self.search.matches[i].page, self.search.matches[i].span());
                let h = self.canvas_h;
                if let Some(tab) = self.tab_mut() {
                    reveal(tab, page, top, bottom, h);
                }
            }
        }
    }

    fn open_merge(&mut self) {
        self.merge.open = true;
        if self.merge.files.is_empty() {
            // Start from the open tabs, in tab order.
            self.merge.files = self.tabs.iter().filter(|t| t.doc().is_some()).map(|t| t.path.clone()).collect();
        }
    }

    /// Show the Print dialog for the active document (printers are found in the background).
    fn open_print(&mut self, ctx: &egui::Context) {
        let Some(tab) = self.tab() else { return };
        if tab.doc().is_none() {
            return;
        }
        self.print.begin(ctx);
    }

    /// Export the chosen pages, then hand the PDF to the printer off the UI thread.
    /// Committing form text first puts it ahead of the export in the worker's queue.
    fn start_print(&mut self, request: PrintRequest) {
        let Some(tab) = self.tab() else { return };
        let id = tab.id;
        let rotations = tab.doc().map_or_else(Vec::new, |d| d.pending_rotations());
        self.flush_fill_for(id);

        let request_id = self.next_print;
        self.next_print += 1;
        let dst = crate::print::temp_pdf_path(request_id);
        self.pending_prints.insert(request_id, (request.options, request.job_title));
        self.worker.edit(id, Edit::ExportPrint { pages: request.pages, rotations, dst, request_id });
    }

    /// Write the document, with any edits, to a new file.
    fn save_copy(&mut self) {
        let Some(tab) = self.tab() else { return };
        let stem = tab.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let id = tab.id;
        let mut dialog = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).set_file_name(format!("{stem} copy.pdf"));
        if let Some(dir) = tab.path.parent() {
            dialog = dialog.set_directory(dir);
        }
        if let Some(dst) = dialog.save_file() {
            self.worker.edit(id, Edit::SaveCopy(dst));
        }
    }

    // --------------------------------------------------------------- title bar

    fn titlebar(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let ctx = ui.ctx().clone();
        let bar = ui.max_rect();
        let drag = ui.interact(bar, Id::unique("titlebar-drag"), Sense::CLICK | Sense::DRAG);
        if drag.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if drag.double_clicked() {
            let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
        }

        // Buttons run the same commands as their keyboard shortcuts.
        let mut clicked = None;
        let mut update_clicked = false;
        let mut button = |ui: &mut egui::Ui, icon, label, cmd| {
            if cmd_button(ui, icon, label, cmd, false).clicked() {
                clicked = Some(cmd);
            }
        };
        ui.horizontal_centered(|ui| {
            ui.add_space(if cfg!(target_os = "macos") { TRAFFIC_LIGHTS_W } else { 8.0 });
            button(ui, Icon::Sidebar, "Toggle sidebar", Cmd::ToggleSidebar);
            ui.add_space(6.0);

            // Right-side actions first so the breadcrumb can take what's left.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                button(ui, Icon::SidebarRight, "Toggle tabs", Cmd::ToggleTabs);
                button(ui, Icon::Gear, "Preferences", Cmd::Preferences);
                button(ui, Icon::Theme, if p.dark { "Light theme" } else { "Dark theme" }, Cmd::ToggleTheme);
                button(ui, Icon::Keyboard, "Keyboard shortcuts", Cmd::Help);
                let has_doc = self.tab().is_some_and(|t| t.doc().is_some());
                ui.add_enabled_ui(has_doc, |ui| button(ui, Icon::Print, "Print…", Cmd::Print));
                ui.add_enabled_ui(has_doc, |ui| button(ui, Icon::Split, "Split…", Cmd::Split));
                button(ui, Icon::Merge, "Merge…", Cmd::Merge);
                button(ui, Icon::Open, "Open…", Cmd::Open);
                if self.update_pill(ui) {
                    update_clicked = true;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| self.breadcrumb(ui, p));
            });
        });
        if let Some(cmd) = clicked {
            self.execute(&ctx, cmd);
        }
        if update_clicked {
            self.trigger_update(&ctx);
        }
    }

    /// Compact "Update available" button in the title bar; hidden when up to date.
    fn update_pill(&self, ui: &mut egui::Ui) -> bool {
        let (label, spinning, tip, clickable) = match self.updater.state() {
            UpdateState::Available(rel) => {
                let current = updater::current_version_str();
                let action = if rel.asset.is_some() { "Click to download and update" } else { "Click to open the release page" };
                let tip = format!("Bookmark {} is available (you have {current})\n{action}", rel.version);
                ("Update available".to_owned(), false, tip, true)
            }
            UpdateState::Downloading { release, downloaded, total } => {
                let label = match updater::progress_pct(*downloaded, *total) {
                    Some(pct) => format!("Updating {pct}%…"),
                    None => "Updating…".to_owned(),
                };
                (label, true, format!("Downloading Bookmark {}…", release.version), false)
            }
            UpdateState::Installing { release } => ("Installing…".to_owned(), true, format!("Preparing Bookmark {}…", release.version), false),
            UpdateState::ReadyToRestart { release, .. } => (
                "Restart to update".to_owned(),
                false,
                format!("Bookmark {} is ready. Click to restart and install.", release.version),
                true,
            ),
            UpdateState::Idle | UpdateState::Checking | UpdateState::UpToDate | UpdateState::Error(_) => return false,
        };
        ui.add_space(4.0);
        let resp = widgets::update_button(ui, &label, spinning, &tip);
        ui.add_space(4.0);
        clickable && resp.clicked()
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
        widgets::segmented(ui, &mut side, &[(SideTab::Contents, "Contents"), (SideTab::Info, "Info"), (SideTab::Markup, "Markup")]);
        self.side_tab = side;
        ui.add_space(6.0);

        let tex_bytes: usize = self.textures.values().map(|t| t.bytes).sum();
        let (cached, open_tabs) = (self.textures.len(), self.tabs.len());
        let Some(i) = self.active_idx() else {
            ui.add_space(12.0);
            ui.label(RichText::new("No document").color(p.faint));
            return;
        };
        let Viewer { tabs, markup, fill, worker, focus_filter, .. } = self;
        let tab = &mut tabs[i];
        if tab.doc().is_none() {
            return;
        }
        let mut external = None;
        match side {
            SideTab::Markup => {
                let mut edit_state = tab.edit;
                edit_state.dirty |= fill.has_uncommitted(tab.id);
                match markup.sidebar(ui, p, tab.id, &tab.annots, edit_state) {
                    Some(SidebarAction::Jump { page, top }) => {
                        let y0 = tab.doc().and_then(|d| d.sizes.get(page)).map_or(0.0, |s| s.y0);
                        tab.leap_to(page, Some((top - y0 - 24.0).max(0.0)));
                    }
                    Some(SidebarAction::Edit(edit)) => {
                        if matches!(edit, Edit::Save)
                            && let Some(e) = fill.flush_for(tab.id)
                        {
                            worker.edit(tab.id, e);
                        }
                        worker.edit(tab.id, edit);
                    }
                    None => {}
                }
            }
            SideTab::Contents => external = contents_ui(ui, p, tab, focus_filter),
            SideTab::Info => {
                for action in info_ui(ui, p, tab, cached, tex_bytes, open_tabs) {
                    match action {
                        InfoAction::ResetForm => worker.edit(tab.id, Edit::ResetForm),
                        InfoAction::Rotate(delta) => {
                            let page = tab.current_page;
                            if let Some(doc) = tab.doc_mut() {
                                doc.rotate_view_page(page, delta);
                            }
                        }
                        InfoAction::RotateAll(delta) => {
                            if let Some(doc) = tab.doc_mut() {
                                doc.rotate_view_all(delta);
                            }
                        }
                        InfoAction::ResetRotation => {
                            if let Some(doc) = tab.doc_mut() {
                                doc.reset_view_rotation();
                            }
                        }
                        InfoAction::ApplyRotation | InfoAction::SaveRotation => {
                            let save = matches!(action, InfoAction::SaveRotation);
                            if let Some(e) = fill.flush_for(tab.id) {
                                worker.edit(tab.id, e);
                            }
                            if let Some(doc) = tab.doc_mut() {
                                let changes = doc.pending_rotations();
                                if !changes.is_empty() {
                                    doc.reset_view_rotation();
                                    worker.edit(tab.id, Edit::RotatePages(changes));
                                    if save {
                                        worker.edit(tab.id, Edit::Save);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(url) = external
            && let Err(e) = links::open_external(&url)
        {
            self.toast(ui.ctx(), format!("Error: {e}"));
        }
    }

    // ------------------------------------------------------------------ canvas

    fn canvas_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let canvas = ui.max_rect();
        self.canvas_h = canvas.height();
        let locked = self.tab().and_then(|t| match &t.state {
            DocState::Locked { .. } => Some((t.id, t.path.clone(), t.name())),
            _ => None,
        });
        if let Some((id, path, name)) = locked {
            self.locked_ui(ui, p, id, path, name);
            return;
        }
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
            DocState::Locked { .. } => {}
            DocState::Ready(_) => {
                self.pages_ui(ui, p);
                if !self.dialog_open() {
                    self.page_pill(ui, p, canvas);
                }
            }
        }
    }

    /// The password prompt shown instead of the pages of an encrypted PDF.
    fn locked_ui(&mut self, ui: &mut egui::Ui, p: &Palette, id: DocId, path: PathBuf, name: String) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else { return };
        let DocState::Locked { wrong, input, focus, reveal } = &mut tab.state else { return };
        let mut input = std::mem::take(input);
        let mut reveal = *reveal;
        let wrong = *wrong;
        let focus = *focus;
        let mut unlock = false;
        let mut close = false;

        let modal = egui::Modal::new(Id::unique(("password", id)))
            .frame(widgets::modal_frame(p, 20))
            .backdrop_color(widgets::backdrop(p));
        let resp = modal.show(ui.ctx(), |ui| {
            ui.set_width(360.0);
            ui.vertical_centered(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Lock, r, p.accent);
            });
            ui.add_space(10.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(&name).font(theme::medium(14.0)).color(p.text));
                ui.add_space(3.0);
                ui.label(RichText::new("This document is password-protected.").color(p.muted));
            });
            ui.add_space(14.0);

            Frame::new()
                .fill(p.canvas)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(p.r(8)))
                .inner_margin(Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let edit = ui.add(
                            TextEdit::singleline(&mut input)
                                .password(!reveal)
                                .hint_text(RichText::new("Password").color(p.faint))
                                .frame(Frame::NONE)
                                .desired_width((ui.available_width() - 58.0).max(80.0)),
                        );
                        if focus {
                            edit.request_focus();
                        }
                        if widgets::small_button(ui, if reveal { "Hide" } else { "Show" }, false).clicked() {
                            reveal = !reveal;
                        }
                    });
                });
            ui.add_space(6.0);
            // Reserve the line, so the card doesn't jump when the error appears.
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
            if wrong {
                ui.painter().text(row.left_center(), Align2::LEFT_CENTER, "Incorrect password. Try again.", theme::mono(11.0), p.danger);
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if widgets::button(ui, "Close", false).clicked() {
                    close = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let enabled = !input.is_empty();
                    if ui.add_enabled_ui(enabled, |ui| widgets::button(ui, "Unlock", true)).inner.clicked() {
                        unlock = true;
                    }
                });
            });
            if ui.input(|i| i.key_pressed(Key::Enter)) && !input.is_empty() {
                unlock = true;
            }
        });

        if unlock && !input.is_empty() {
            tab.password = Some(input.clone());
            tab.state = DocState::Loading;
            self.worker.open_with_password(id, path, input);
        } else if close || resp.should_close() {
            self.close_tab(id);
        } else {
            tab.state = DocState::Locked { wrong, input, focus: false, reveal };
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let r = ui.max_rect();
        let c = r.center() - vec2(0.0, 30.0);
        icons::paint(ui.painter(), Icon::Document, icons::square(c - vec2(0.0, 44.0), 44.0), p.faint);
        ui.painter().text(c + vec2(0.0, 6.0), Align2::CENTER_CENTER, "No document open", theme::medium(14.0), p.text);
        let open = keys::quick(Cmd::Open).map_or_else(|| "Open a PDF".to_owned(), |k| format!("{k} to open"));
        ui.painter().text(c + vec2(0.0, 28.0), Align2::CENTER_CENTER, format!("{open}, or drop PDFs anywhere"), theme::mono(12.0), p.muted);
        let btn = Rect::from_center_size(c + vec2(0.0, 70.0), vec2(120.0, 30.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(btn).layout(Layout::top_down(Align::Center)), |ui| {
            if widgets::button(ui, "Open file", true).clicked() {
                self.execute(ui.ctx(), Cmd::Open);
            }
        });
    }

    fn pages_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let ppp = ui.ctx().pixels_per_point();
        let avail = ui.available_size();
        let Some(i) = self.active_idx() else { return };
        let view = &self.cfg.settings.view;
        let (gap, recolor) = (view.page_gap, view.recolor);
        let Viewer { tabs, textures, textures_for, worker, idle, markup, fill, search, .. } = self;
        let tab = &mut tabs[i];
        // Recoloured pages come from the worker already tinted; others get the theme's paper tint.
        let recolor = match recolor {
            Recolor::Always => true,
            Recolor::Dark => p.dark,
            Recolor::Off => false,
        }
        .then(|| [p.recolor_paper, p.recolor_ink].map(|c| [c.r(), c.g(), c.b()]));
        let tint = if recolor.is_some() { Color32::WHITE } else { p.page_tint };
        if *textures_for != Some(tab.id) {
            // Switched tabs: free the previous tab's pages.
            textures.clear();
            *textures_for = Some(tab.id);
        }
        tab.layout(avail, gap);
        let (zoom, markers) = (tab.zoom, tab.markers);
        let DocState::Ready(doc) = &tab.state else { return };
        let page_count = doc.sizes.len();

        // Per-tab scroll state: egui remembers each tab's offset under its own id.
        let mut area = egui::ScrollArea::both().auto_shrink(false).id_salt(("pages", tab.id));
        if let Some(s) = tab.pending_scroll.take() {
            area = area.scroll_offset(s);
        }

        let shadow = Shadow { offset: [0, 2], blur: 14, spread: 0, color: p.shadow };
        let tex_ref = &*textures;
        let (tab_id, annots, fields, tab_links) = (tab.id, &tab.annots, &tab.fields, &tab.links);
        let out = area.show_viewport(ui, |ui, vp| {
            let mut geoms = Vec::new();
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
                painter.add(shadow.as_shape(rect, p.r(RADIUS_PAGE)));
                let paper = RectShape::filled(rect, p.r(RADIUS_PAGE), tint);
                match tex_ref.get(&i) {
                    // A stale-resolution texture is stretched until the sharp one arrives.
                    Some(t) => painter.add(paper.with_texture(t.tex.id(), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)))),
                    None => painter.add(paper),
                };
                // Place markers sit in the margin, like ribbons, at the marked spot.
                for (d, m) in markers.iter().enumerate() {
                    if let Some((pg, off)) = m
                        && *pg == i
                    {
                        let y = rect.min.y + off * zoom;
                        let badge = Rect::from_min_size(pos2(rect.min.x - 24.0, y), vec2(16.0, 20.0));
                        marker_badge(painter, badge, d, p);
                    }
                }
                let base = doc.base_sizes[i];
                geoms.push(PageGeom {
                    page: i,
                    rect,
                    origin: (base.x0, base.y0),
                    zoom,
                    base_size: (base.width, base.height),
                    view_rotation: doc.view_rotation(i),
                });
            }
            // Highlight / draw / erase / select on the visible pages.
            let mut requests = markup.canvas(ui, ui.clip_rect(), &geoms, tab_id, annots, tab_links, !fill.active(), p);
            search.paint(ui, &geoms, tab_id);
            // Forms are filled in with the Select tool (the others draw on the page).
            if markup.tool == Tool::Select {
                requests.extend(fill.canvas(ui, ui.clip_rect(), &geoms, tab_id, fields, p));
            } else if fill.active()
                && let Some((doc, edit)) = fill.leave_now(true)
            {
                requests.push(Request::Edit(doc, edit));
            }
            (first, last, vp, requests)
        });

        let (first, last, vp, requests) = out.inner;
        let mut reveal = None;
        let mut scroll = 0.0;
        let mut link_click = None;
        for r in requests {
            match r {
                Request::Select(s) => worker.select(s),
                Request::Edit(doc, edit) => worker.edit(doc, edit),
                // A third of the way down the view, measured from the page box.
                Request::Reveal { page, top } => reveal = Some((page, (top - doc.sizes[page].y0 - avail.y * 0.35 / zoom).max(0.0))),
                Request::Scroll(dy) => scroll += dy,
                Request::Link(click) => link_click = Some(click),
            }
        }
        tab.scroll = out.state.clamped_offset();
        tab.max_scroll = (out.content_size - out.inner_rect.size()).max(Vec2::ZERO);
        tab.current_page = doc.page_at(vp.min.y + vp.height() * 0.3);

        // Device pixels per point for a page, capped so its texture stays a sane size.
        let scale_of = |pg: usize| {
            let s = doc.sizes[pg];
            let scale = zoom * ppp * (MAX_TEX_SIDE / (s.width.max(s.height) * zoom * ppp)).min(1.0);
            (scale * 100.0).round() / 100.0 // quantized, so tiny zoom jitter doesn't re-render
        };
        let bytes_of = |pg: usize| (doc.sizes[pg].width * scale_of(pg)) as usize * (doc.sizes[pg].height * scale_of(pg)) as usize * 4;
        // Off-screen pages are prefetched (and kept) only while they're cheap.
        let margin = if bytes_of(first) <= PREFETCH_MAX_BYTES { PREFETCH } else { 0 };

        // Visible pages nearest the centre first, then the neighbours.
        let centre = doc.page_at(vp.center().y);
        let mut order: Vec<usize> = (first..=last).collect();
        order.sort_by_key(|&pg| pg.abs_diff(centre));
        // (Before page 0, `wrapping_sub` yields a huge index that the bounds filter drops.)
        order.extend((1..=margin).flat_map(|d| [last + d, first.wrapping_sub(d)]).filter(|&pg| pg < doc.sizes.len()));

        let jobs: Vec<Job> = order
            .into_iter()
            .filter(|pg| !tab.failed_pages.contains(pg))
            .map(|pg| Job { doc: tab.id, page: pg, scale: scale_of(pg), recolor, rotation: doc.view_rotation(pg) })
            .filter(|job| {
                textures
                    .get(&job.page)
                    .is_none_or(|t| (t.scale - job.scale).abs() >= 0.01 || t.recolor != job.recolor || t.rotation != job.rotation)
            })
            .collect();
        *idle = jobs.is_empty();
        worker.want(jobs);

        // Evict textures that are no longer near the viewport (one page of slack avoids thrashing).
        let keep = first.saturating_sub(margin + 1)..=last + margin + 1;
        textures.retain(|pg, _| keep.contains(pg));
        if let Some((page, top)) = reveal {
            tab.jump_to(page, Some(top));
        }
        if scroll != 0.0 {
            tab.scroll_by(0.0, scroll);
        }

        // Link clicks act last, so they can override a reveal from this frame.
        let mut link_error = None;
        if let Some(click) = link_click {
            match click {
                LinkClick::Internal { page, top } => {
                    // Link targets are in page space measured from the page's top
                    // edge (like outline targets), so they go straight to the
                    // layout; clamping guards against a stale target page.
                    let page = page.min(page_count.saturating_sub(1));
                    tab.leap_to(page, top);
                }
                LinkClick::External(url) => link_error = links::open_external(&url).err(),
            }
        }
        if let Some(e) = link_error {
            self.toast(ui.ctx(), format!("Error: {e}"));
        }
    }

    /// Floating page / zoom controls, bottom-centre of the canvas.
    fn page_pill(&mut self, ui: &mut egui::Ui, p: &Palette, canvas: Rect) {
        let Some(i) = self.active_idx() else { return };
        let Viewer { tabs, focus_page_input: focus_input, .. } = self;
        let tab = &mut tabs[i];
        let Some(n) = tab.page_count() else { return };
        let mut clicked = None;
        egui::Area::new(Id::unique("page-pill"))
            .order(Order::Middle) // below modal dialogs, above the pages
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(pos2(canvas.center().x, canvas.max.y - 14.0))
            .show(ui.ctx(), |ui| {
                widgets::floating_frame(p).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let mut button = |ui: &mut egui::Ui, icon, label, cmd, on| {
                            if cmd_button(ui, icon, label, cmd, on).clicked() {
                                clicked = Some(cmd);
                            }
                        };
                        button(ui, Icon::ChevronLeft, "Previous page", Cmd::PrevPage, false);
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
                        if std::mem::take(focus_input) {
                            field.request_focus();
                            tab.page_input.clear();
                        }
                        if field.lost_focus()
                            && ui.input(|i| i.key_pressed(Key::Enter))
                            && let Ok(pg) = tab.page_input.trim().parse::<usize>()
                        {
                            tab.leap_to(pg.saturating_sub(1), None);
                        }
                        if !field.has_focus() {
                            tab.page_input = (tab.current_page + 1).to_string();
                        }
                        ui.label(RichText::new(format!(" / {n}")).color(p.muted));
                        button(ui, Icon::ChevronRight, "Next page", Cmd::NextPage, false);
                        widgets::vsep(ui);
                        button(ui, Icon::Minus, "Zoom out", Cmd::ZoomOut, false);
                        ui.add_sized(
                            vec2(44.0, 24.0),
                            egui::Label::new(RichText::new(format!("{:.0}%", tab.zoom * 100.0)).color(p.text)).selectable(false),
                        );
                        button(ui, Icon::Plus, "Zoom in", Cmd::ZoomIn, false);
                        button(ui, Icon::FitWidth, "Fit width", Cmd::FitWidth, tab.fit == Fit::Width);
                        widgets::vsep(ui);
                        button(ui, Icon::RotateCcw, "Rotate page counter-clockwise", Cmd::RotateCcw, false);
                        button(ui, Icon::RotateCw, "Rotate page clockwise", Cmd::RotateCw, false);
                        if tab.doc().is_some_and(|d| d.has_view_rotation()) {
                            widgets::vsep(ui);
                            let tip = format!("Apply view rotation to PDF and save  {}", keys::hint(Cmd::SaveRotation));
                            if widgets::small_button(ui, "Save rot.", true).on_hover_text(tip).clicked() {
                                clicked = Some(Cmd::SaveRotation);
                            }
                        }
                    });
                });
            });
        if let Some(cmd) = clicked {
            self.execute(ui.ctx(), cmd);
        }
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
                    let alpha = ((TOAST_SECS - age) / TOAST_FADE).clamp(0.0, 1.0) as f32;
                    widgets::floating_frame(p).inner_margin(Margin::symmetric(12, 8)).multiply_with_opacity(alpha).show(ui, |ui| {
                        ui.set_max_width(360.0);
                        let color = if t.error { p.danger } else { p.text };
                        ui.add(egui::Label::new(RichText::new(&t.text).color(color.gamma_multiply(alpha))).wrap());
                    });
                    ui.add_space(6.0);
                }
            });
        // Wake up when the oldest toast starts fading, then every frame while it fades.
        let until_fade = self.toasts.iter().map(|t| TOAST_SECS - TOAST_FADE - (now - t.born)).fold(f64::MAX, f64::min);
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(until_fade.max(0.0)));
    }

    fn tab_strip_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        match tabs::strip(ui, p, &self.tabs, self.active) {
            Some(TabAction::Activate(id)) => self.active = Some(id),
            Some(TabAction::Close(id)) => self.request_close(id),
            Some(TabAction::Move { from, to }) => {
                let t = self.tabs.remove(from);
                self.tabs.insert(to, t);
            }
            Some(TabAction::Open) => self.execute(ui.ctx(), Cmd::Open),
            None => {}
        }
    }
}

/// Outline tree. Returns an external URL the user asked to open, if any.
fn contents_ui(ui: &mut egui::Ui, p: &Palette, tab: &mut Tab, focus_filter: &mut bool) -> Option<String> {
    let active = tab.active_outline();
    let doc = tab.doc()?;
    if doc.outline.is_empty() {
        ui.add_space(12.0);
        ui.label(RichText::new("This document has no outline.").color(p.faint));
        return None;
    }

    // Reveal the section being read when it changes.
    if active != tab.last_active {
        let ancestors: Vec<usize> = active.map(|a| doc.ancestors(a).collect()).unwrap_or_default();
        tab.last_active = active;
        tab.expanded.extend(ancestors);
        tab.tree_scroll_to = true;
    }

    let field = widgets::search_field(ui, &mut tab.filter, "Filter contents");
    if std::mem::take(focus_filter) {
        field.request_focus();
    }
    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
    ui.add_space(4.0);

    let scroll_to_active = std::mem::take(&mut tab.tree_scroll_to);
    let doc = tab.doc()?;
    let filter = tab.filter.trim().to_lowercase();
    let visible: Vec<usize> = if filter.is_empty() {
        (0..doc.outline.len()).filter(|&i| doc.ancestors(i).all(|a| tab.expanded.contains(&a))).collect()
    } else {
        (0..doc.outline.len()).filter(|&i| doc.titles_lower[i].contains(&filter)).collect()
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
    let mut open = None;
    let mut toggle = None;
    // Enter in the filter jumps to the first match.
    if enter
        && !filter.is_empty()
        && let Some(item) = visible.first().map(|&i| &doc.outline[i])
    {
        if let Some(pg) = item.page {
            jump = Some((pg, item.top));
        } else if let Some(uri) = &item.uri {
            open = Some(uri.clone());
        }
    }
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
                } else if let Some(uri) = &item.uri {
                    // An outline entry pointing outside the document.
                    open = Some(uri.clone());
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
        tab.leap_to(pg, top);
    }
    open
}

/// What the Info sidebar asks the viewer to do.
#[derive(Clone, Copy)]
enum InfoAction {
    ResetForm,
    /// Rotate the current page's view by these clockwise degrees.
    Rotate(i32),
    /// Rotate every page's view by these clockwise degrees.
    RotateAll(i32),
    ResetRotation,
    /// Apply the pending view rotation to the PDF as an undoable edit.
    ApplyRotation,
    /// Apply it and save.
    SaveRotation,
}

fn info_ui(ui: &mut egui::Ui, p: &Palette, tab: &Tab, cached: usize, tex_bytes: usize, open_tabs: usize) -> Vec<InfoAction> {
    let mut actions = Vec::new();
    let Some(doc) = tab.doc() else { return actions };
    let m = &doc.meta;
    let size = doc.sizes.first().map(|s| {
        format!("{:.0} × {:.0} pt  ·  {:.0} × {:.0} mm", s.width, s.height, s.width / 72.0 * 25.4, s.height / 72.0 * 25.4)
    });

    // A section is a heading plus key/value rows; sections whose values are all empty are skipped.
    let section = |ui: &mut egui::Ui, title: &str, rows: &[(&str, &str)]| {
        if rows.iter().all(|(_, v)| v.is_empty()) {
            return;
        }
        ui.add_space(14.0);
        ui.label(RichText::new(title.to_uppercase()).font(theme::medium(10.5)).color(p.faint));
        ui.add_space(2.0);
        for (key, value) in rows.iter().filter(|(_, v)| !v.is_empty()) {
            ui.add_space(6.0);
            ui.label(RichText::new(*key).font(theme::mono(11.0)).color(p.muted));
            ui.add(egui::Label::new(RichText::new(*value).color(p.text)).wrap());
        }
    };

    egui::ScrollArea::vertical().auto_shrink(false).id_salt("info").show(ui, |ui| {
        ui.add_space(-8.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        let created = pretty_date(&m.creation_date);
        let modified = pretty_date(&m.mod_date);
        let size_mb = match m.file_size {
            n if n < 1_000_000 => format!("{:.0} KB", (n as f64 / 1e3).max(1.0)),
            n => format!("{:.1} MB", n as f64 / 1e6),
        };
        let pages = m.page_count.to_string();
        let name = tab.name();
        section(ui, "Document", &[("Title", &m.title), ("Author", &m.author), ("Subject", &m.subject), ("Keywords", &m.keywords)]);
        section(
            ui,
            "File",
            &[("Name", &name), ("Size", &size_mb), ("Pages", &pages), ("Page size", size.as_deref().unwrap_or("")), ("Format", &m.format), ("Encryption", &m.encryption)],
        );

        // Forms: how much is filled in, and a way to start over.
        let fillable: Vec<_> = tab.fields.iter().filter(|f| !f.read_only && f.kind != FieldKind::Other).collect();
        if !fillable.is_empty() {
            let filled = fillable.iter().filter(|f| if f.on_state.is_some() { f.is_on() } else { !f.value.is_empty() }).count();
            section(ui, "Form", &[("Fields", &format!("{} fields · {filled} filled", fillable.len()))]);
            ui.add_space(6.0);
            let undo = keys::primary(Cmd::Undo).map(|k| format!(" (undo with {k})")).unwrap_or_default();
            if widgets::small_button(ui, "Reset form", false).on_hover_text(format!("Clear every field{undo}")).clicked() {
                actions.push(InfoAction::ResetForm);
            }
        }

        // Rotation: viewer-only first, then turning it into a real PDF edit.
        ui.add_space(14.0);
        ui.label(RichText::new("ROTATION").font(theme::medium(10.5)).color(p.faint));
        ui.add_space(4.0);
        let rotation = doc.view_rotation(tab.current_page);
        let state = if rotation == 0 { "upright".to_owned() } else { format!("{rotation}° clockwise") };
        ui.label(RichText::new(format!("Page {} · {state}", tab.current_page + 1)).font(theme::mono(11.0)).color(p.muted));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(RichText::new("Page").font(theme::mono(11.0)).color(p.muted));
            if widgets::icon_button(ui, Icon::RotateCcw, &format!("Rotate page counter-clockwise  {}", keys::hint(Cmd::RotateCcw))).clicked() {
                actions.push(InfoAction::Rotate(-90));
            }
            if widgets::icon_button(ui, Icon::RotateCw, &format!("Rotate page clockwise  {}", keys::hint(Cmd::RotateCw))).clicked() {
                actions.push(InfoAction::Rotate(90));
            }
            ui.add_space(8.0);
            ui.label(RichText::new("All").font(theme::mono(11.0)).color(p.muted));
            if widgets::icon_button(ui, Icon::RotateCcw, &format!("Rotate all pages counter-clockwise  {}", keys::hint(Cmd::RotateAllCcw))).clicked() {
                actions.push(InfoAction::RotateAll(-90));
            }
            if widgets::icon_button(ui, Icon::RotateCw, &format!("Rotate all pages clockwise  {}", keys::hint(Cmd::RotateAllCw))).clicked() {
                actions.push(InfoAction::RotateAll(90));
            }
        });
        if doc.has_view_rotation() {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if widgets::small_button(ui, "Reset", false).on_hover_text("Show the PDF's own orientation again").clicked() {
                    actions.push(InfoAction::ResetRotation);
                }
                if widgets::small_button(ui, "Apply", false)
                    .on_hover_text("Make the rotation a real PDF edit (undoable), without saving yet")
                    .clicked()
                {
                    actions.push(InfoAction::ApplyRotation);
                }
                if widgets::small_button(ui, "Apply & save", true).on_hover_text(format!("Apply rotation & save  {}", keys::hint(Cmd::SaveRotation))).clicked() {
                    actions.push(InfoAction::SaveRotation);
                }
            });
        }

        section(ui, "History", &[("Created", &created), ("Modified", &modified), ("Creator", &m.creator), ("Producer", &m.producer)]);

        let set: Vec<String> =
            tab.markers.iter().enumerate().filter_map(|(d, m)| m.map(|(pg, _)| format!("{d} → p. {}", pg + 1))).collect();
        let markers = if set.is_empty() { "None yet".to_owned() } else { set.join("   ") };
        let how = format!(
            "{} sets · {} jumps",
            keys::primary(Cmd::SetMarker(0)).unwrap_or_else(|| "—".into()),
            keys::primary(Cmd::GotoMarker(0)).unwrap_or_else(|| "—".into())
        );
        section(ui, "Markers", &[(&how, &markers)]);

        let held = format!("{cached}  ·  {:.1} MB", tex_bytes as f64 / 1e6);
        let tabs_note = format!("{open_tabs}  (only the active one holds pages)");
        section(ui, "Memory", &[("Rendered pages held", &held), ("Open tabs", &tabs_note)]);
        ui.add_space(12.0);
    });
    actions
}

impl eframe::App for Viewer {
    /// Take Tab presses away from egui before it sees them. egui would otherwise move
    /// its own keyboard focus to the next button in the window, and a later Enter would
    /// "click" it. Tab belongs to the form navigation, except while a text box such as
    /// the finder or a search field is being typed in (and the form isn't).
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if ctx.text_edit_focused() && !self.fill.active() {
            return;
        }
        self.fill.take_tabs(&mut raw_input.events);
        if self.dialog_open() {
            self.fill.end_frame(); // not for a form behind a dialog
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        for i in 0..self.tabs.len() {
            self.remember_tab(i);
        }
        self.recent.save();
        if self.shot.is_none() {
            let paths: Vec<&std::path::Path> = self.tabs.iter().map(|t| t.path.as_path()).collect();
            crate::recent::save_session(&paths, self.active_idx());
        }
        let u = std::mem::take(&mut self.unsaved);
        if u.settings {
            let _ = self.cfg.save_settings();
        }
        if u.keys {
            let _ = self.cfg.save_keys();
        }
        for i in u.themes {
            if self.cfg.themes.get(i).is_some_and(|t| !t.builtin()) {
                let _ = self.cfg.save_theme(i);
            }
        }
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
        // The window's close button or ⌘Q: ask about unsaved changes first.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.any_dirty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm = Some(Confirm::Quit);
        }

        egui::Panel::top("titlebar")
            .exact_size(TITLEBAR_H)
            .frame(Frame::NONE.fill(p.base))
            .show_separator_line(false)
            .show(ui, |ui| self.titlebar(ui, &p));

        let pane = |fill: Color32| {
            Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(p.r(RADIUS_PANE)))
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

        let now = ctx.input(|i| i.time);
        let doc = self.tab().and_then(|t| t.page_count().map(|n| (t.id, n, t.current_page)));
        self.search.tick(now, &self.worker, doc, &ctx);
        let at = self.reading_position();
        if doc.is_some()
            && let Some(action) = self.search.bar(&ctx, &p, canvas, at)
        {
            self.search_action(action);
        }
        // Esc closes the search bar too (once nothing on the page wanted it).
        if self.search.open && !self.dialog_open() && !ctx.text_edit_focused() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            self.search.close(&self.worker);
        }
        self.toasts_ui(&ctx, &p, canvas);
        self.keys.overlay(&ctx, &p, canvas.left_bottom() + vec2(14.0, -66.0)); // clear of the page pill

        if self.finder.open {
            let open_now: Vec<&std::path::Path> = self.tabs.iter().map(|t| t.path.as_path()).collect();
            match self.finder.show(&ctx, &self.recent, &open_now) {
                Some(FinderAction::Open(path)) if path.exists() => self.open_paths(vec![path]),
                Some(FinderAction::Open(path)) => self.toast(&ctx, format!("Error: {} no longer exists", path.display())),
                Some(FinderAction::Remove(path)) => {
                    self.recent.remove(&path);
                    self.recent.save();
                }
                Some(FinderAction::Browse) => self.browse(),
                None => {}
            }
        }
        if self.help_open {
            self.help_open = help_modal(&ctx, &p);
        }
        if self.prefs.open {
            let changes = self.prefs.show(&ctx, &mut self.cfg, self.recent.entries.len(), self.updater.state());
            self.prefs_changed(&ctx, changes);
            if !self.prefs.open {
                self.save_config(&ctx, true); // closing Preferences writes everything
            }
        }
        self.markup_to_settings(ctx.input(|i| i.time));
        self.save_config(&ctx, false);
        self.confirm_ui(&ctx, &p);

        // Keep reading positions on disk, at most every few seconds.
        if let Some(i) = self.active_idx() {
            self.remember_tab(i);
        }
        let now = ctx.input(|i| i.time);
        if now - self.last_save > 5.0 {
            self.recent.save();
            self.last_save = now;
        }

        if self.split.open {
            let doc = self.active_idx().and_then(|i| self.tabs[i].page_count().map(|n| (&self.tabs[i].path, n)));
            let password = self.active_idx().and_then(|i| self.tabs[i].password.as_deref());
            self.split.show(&ctx, &self.status_tx, doc, password);
        }
        if self.merge.open {
            let open_now: Vec<&std::path::Path> = self.tabs.iter().map(|t| t.path.as_path()).collect();
            self.merge.show(&ctx, &self.status_tx, &open_now);
        }
        if self.print.open {
            let target = self.tab().and_then(|t| {
                t.page_count().map(|n| PrintTarget { name: t.name(), page_count: n, current_page: t.current_page })
            });
            if let Some(request) = self.print.show(&ctx, target) {
                self.start_print(request);
            }
        }

        self.fill.end_frame();
        if let Some(shot) = self.shot.take() {
            self.shot = Some(self.drive_shot(&ctx, shot));
        }
    }
}

impl Viewer {
    /// "Save changes?" before closing a tab or quitting with unsaved edits.
    fn confirm_ui(&mut self, ctx: &egui::Context, p: &Palette) {
        let Some(confirm) = &self.confirm else { return };
        let dirty: Vec<DocId> = self.tabs.iter().filter(|t| self.is_tab_dirty(t)).map(|t| t.id).collect();
        let (title, body, save_label, discard_label) = match confirm {
            Confirm::Close(id) => {
                let name = self.tabs.iter().find(|t| t.id == *id).map(|t| t.name()).unwrap_or_default();
                (format!("Save changes to {name}?"), "Your edits will be lost if you don't save them.".to_owned(), "Save", "Don't save")
            }
            Confirm::Quit => {
                let n = dirty.len();
                let what = if n == 1 { "1 document has".to_owned() } else { format!("{n} documents have") };
                (format!("{what} unsaved changes"), "Save them before quitting?".to_owned(), "Save & quit", "Quit without saving")
            }
            Confirm::Update => {
                let n = dirty.len();
                let what = if n == 1 { "1 document has".to_owned() } else { format!("{n} documents have") };
                let ver = self.updater.state().release().map(|r| format!("Bookmark {} is ready to install. ", r.version)).unwrap_or_default();
                (format!("{what} unsaved changes"), format!("{ver}Save them before restarting?"), "Save & restart", "Restart without saving")
            }
        };
        #[derive(PartialEq)]
        enum Choice {
            Save,
            Discard,
            Cancel,
        }
        let mut choice = None;
        let modal = egui::Modal::new(Id::unique("confirm")).frame(widgets::modal_frame(p, 18)).backdrop_color(widgets::backdrop(p));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new(&title).font(theme::medium(14.0)).color(p.text));
            ui.add_space(4.0);
            ui.label(RichText::new(&body).color(p.muted));
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                if widgets::button(ui, discard_label, false).clicked() {
                    choice = Some(Choice::Discard);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::button(ui, save_label, true).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                        choice = Some(Choice::Save);
                    }
                    if widgets::button(ui, "Cancel", false).clicked() {
                        choice = Some(Choice::Cancel);
                    }
                });
            });
        });
        if resp.should_close() && choice.is_none() {
            choice = Some(Choice::Cancel);
        }
        let Some(choice) = choice else { return };
        match (self.confirm.take().unwrap(), choice) {
            (_, Choice::Cancel) => {}
            (Confirm::Close(id), Choice::Save) => {
                let committed = self.leave_fill_for(id, true);
                if committed || !self.close_after_save.contains(&id) {
                    self.close_after_save.push(id);
                    self.save(id);
                }
            }
            (Confirm::Close(id), Choice::Discard) => self.close_tab(id),
            (Confirm::Quit, Choice::Save) => {
                self.leave_fill(true);
                if dirty.is_empty() {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    for &id in &dirty {
                        self.save(id);
                    }
                    self.quit_after_save = Some(dirty);
                }
            }
            (Confirm::Quit, Choice::Discard) => {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            (Confirm::Update, Choice::Save) => {
                self.leave_fill(true);
                if dirty.is_empty() {
                    self.finish_update_restart(ctx);
                } else {
                    for &id in &dirty {
                        self.save(id);
                    }
                    self.restart_on_quit = true;
                    self.quit_after_save = Some(dirty);
                }
            }
            (Confirm::Update, Choice::Discard) => {
                self.finish_update_restart(ctx);
            }
        }
    }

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
        if ready && std::env::var_os("BOOKMARK_DIRTY").is_some() && let Some(t) = self.tab_mut() {
            t.edit.dirty = true; // show the unsaved state (screenshots only)
            t.edit.can_undo = true;
        }
        if ready
            && let Ok(name) = std::env::var("BOOKMARK_FIELD")
            && let Some(i) = self.active_idx()
            && let Some(f) = self.tabs[i].fields.iter().find(|f| f.name == name).cloned()
            && !self.fill_shot_done
        {
            self.fill_shot_done = true; // open that field's editor or list (screenshots only)
            self.fill.focus(&f, self.tabs[i].id, &mut Vec::new());
            if matches!(f.kind, FieldKind::Choice { .. }) {
                self.fill.open_choices();
            }
            if let Ok(text) = std::env::var("BOOKMARK_TYPE") {
                self.fill.type_text(&text);
            }
        }
        // BOOKMARK_FIND=query opens the search bar; BOOKMARK_SELECT=page:x:y:page:x:y selects text.
        if ready && !self.fill_shot_done && std::env::var_os("BOOKMARK_FIELD").is_none() {
            self.fill_shot_done = true;
            if let Ok(q) = std::env::var("BOOKMARK_FIND") {
                self.search.show(Some(&q));
            }
            let nums: Vec<f32> = std::env::var("BOOKMARK_SELECT").unwrap_or_default().split(':').filter_map(|v| v.parse().ok()).collect();
            if let (&[p0, x0, y0, p1, x1, y1], Some(t)) = (nums.as_slice(), self.tab()) {
                let req = crate::worker::SelectRequest { doc: t.id, from: (p0 as usize, (x0, y0)), to: (p1 as usize, (x1, y1)), snap: bookmark_core::Snap::Chars };
                self.markup.expect_text(req);
                self.worker.select(req);
            }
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
                "print" => {
                    self.print.begin(ctx);
                    self.print.options.page_mode = crate::print::PageMode::Range;
                    self.print.options.range_text = "1-2, 3".into();
                }
                "recent" => self.finder.show_scope(Scope::Recent, &self.recent, ctx),
                "find" => {
                    self.finder.show_scope(Scope::All, &self.recent, ctx);
                    self.finder.set_query(&std::env::var("BOOKMARK_QUERY").unwrap_or_default());
                }
                "help" => self.help_open = true,
                "prefs" => {
                    let section = std::env::var("BOOKMARK_PREFS").ok().and_then(|s| crate::prefs::Section::parse(&s));
                    self.prefs.show_section(section.unwrap_or(crate::prefs::Section::Appearance));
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

/// Commands that act on the active tab. Returns a message to show, if any.
fn tab_command(tab: &mut Tab, cmd: Cmd, line: f32, h: f32) -> Option<String> {
    let n = tab.page_count()?;
    let (page, off) = tab.position().unwrap_or((tab.current_page, 0.0));
    match cmd {
        Cmd::LineUp => tab.scroll_by(0.0, -line),
        Cmd::LineDown => tab.scroll_by(0.0, line),
        Cmd::HalfUp => tab.scroll_by(0.0, -h * 0.5),
        Cmd::HalfDown => tab.scroll_by(0.0, h * 0.5),
        Cmd::ScreenUp => tab.scroll_by(0.0, -h * 0.9),
        Cmd::ScreenDown => tab.scroll_by(0.0, h * 0.9),
        Cmd::ScrollLeft => tab.scroll_by(-line * 2.0, 0.0),
        Cmd::ScrollRight => tab.scroll_by(line * 2.0, 0.0),
        // Previous page: first back to the top of this page if we're partway down it.
        Cmd::PrevPage => tab.jump_to(if off > 24.0 { page } else { page.saturating_sub(1) }, None),
        Cmd::NextPage => tab.jump_to((page + 1).min(n - 1), None),
        Cmd::Top => tab.leap_to(0, None),
        Cmd::End => tab.leap_to(n - 1, None),
        Cmd::PrevSection | Cmd::NextSection | Cmd::PrevChapter | Cmd::NextChapter => {
            let forward = matches!(cmd, Cmd::NextSection | Cmd::NextChapter);
            let chapters = matches!(cmd, Cmd::PrevChapter | Cmd::NextChapter);
            match tab.section_target(forward, chapters) {
                Some((pg, top)) => tab.leap_to(pg, top),
                None if tab.doc().is_some_and(|d| d.outline.is_empty()) => return Some("This document has no outline".into()),
                None => {
                    let what = if chapters { "chapter" } else { "section" };
                    return Some(format!("No {} {what}", if forward { "next" } else { "previous" }));
                }
            }
        }
        Cmd::Back => {
            if !tab.go_back() {
                return Some("No earlier position".into());
            }
        }
        Cmd::GotoMarker(d) => match tab.markers[d as usize] {
            Some((pg, off)) => tab.leap_to(pg, Some(off)),
            None => {
                let how = keys::keymap().seqs(Cmd::SetMarker(0)).first().map(|s| format!(". {} sets it", s.label().replace("0–9", &d.to_string())));
                return Some(format!("Marker {d} isn't set{}", how.unwrap_or_default()));
            }
        },
        Cmd::SetMarker(d) => {
            tab.markers[d as usize] = Some((page, off));
            return Some(format!("Marker {d} set on p. {}", page + 1));
        }
        Cmd::ZoomIn => tab.zoom_by(1.25, h),
        Cmd::ZoomOut => tab.zoom_by(1.0 / 1.25, h),
        Cmd::ActualSize => tab.set_zoom(1.0, h),
        Cmd::FitWidth => tab.toggle_fit(Fit::Width),
        Cmd::FitPage => tab.toggle_fit(Fit::Page),
        _ => {}
    }
    None
}

/// Scroll so the span `top..bottom` (page space) of `page` is in view, unless
/// it already is (clear of the search bar above and the page pill below).
fn reveal(tab: &mut Tab, page: usize, top: f32, bottom: f32, view_h: f32) {
    let Some(doc) = tab.doc() else { return };
    let (Some(s), Some(&page_top)) = (doc.sizes.get(page), doc.tops.get(page)) else { return };
    let y = |v: f32| page_top + (v - s.y0) * tab.zoom;
    let visible = y(top) >= tab.scroll.y + 56.0 && y(bottom) <= tab.scroll.y + view_h - 72.0;
    if !visible {
        tab.jump_to(page, Some((top - s.y0 - view_h * 0.35 / tab.zoom).max(0.0)));
    }
}

/// A small ribbon with the marker's digit, drawn in the page margin.
fn marker_badge(painter: &egui::Painter, r: Rect, digit: usize, p: &Palette) {
    let notch = 5.0;
    let pts = vec![
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        pos2(r.center().x, r.max.y - notch),
        r.left_bottom(),
    ];
    painter.add(egui::Shape::convex_polygon(pts, p.accent, Stroke::NONE));
    painter.text(pos2(r.center().x, r.min.y + 7.5), Align2::CENTER_CENTER, digit.to_string(), theme::medium(10.5), p.accent_text);
}

/// The keyboard shortcut sheet. Returns whether it stays open.
fn help_modal(ctx: &egui::Context, p: &Palette) -> bool {
    let mut close = false;
    let modal = egui::Modal::new(Id::unique("help")).frame(widgets::modal_frame(p, 20)).backdrop_color(widgets::backdrop(p));
    let resp = modal.show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 100.0).clamp(640.0, 1120.0));
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new("Keyboard shortcuts").font(theme::medium(14.0)).color(p.text));
                ui.add_space(2.0);
                ui.label(RichText::new("WordStar style: hold Ctrl (^), or press a prefix (^K ^Q ^O) and then a key.").color(p.muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                close |= icon_button(ui, Icon::Close, "Close  esc").clicked();
            });
        });
        ui.add_space(14.0);
        keys::help_ui(ui, p);
    });
    close |= keys::take(ctx, Cmd::Help);
    !(close || resp.should_close())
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
