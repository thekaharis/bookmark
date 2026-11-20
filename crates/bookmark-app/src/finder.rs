//! Quick open: fuzzy-find a PDF and open it, without leaving the keyboard.
//!
//! Two scopes, switched with Tab:
//! - **Recent**: files you opened before, with where you left off.
//! - **All PDFs**: every PDF in your home folder, found by Spotlight on a
//!   background thread (folder walk on other platforms). Recent files rank first.
//!
//! Ranking is fzy (see `fuzzy.rs`). Results are cached and only re-ranked when
//! the query or the candidates change, and only visible rows are drawn, so a
//! library of thousands of PDFs costs the same per frame as a handful.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Id, Key, Layout, Margin, Modifiers, Rect, RichText, Sense, Stroke, TextEdit,
    TextFormat, pos2, text::LayoutJob, vec2,
};

use crate::fuzzy::Query;
use crate::icons::{self, Icon};
use crate::keys::{Cmd, key_cap};
use crate::recent::{RecentStore, ago, now, tilde};
use crate::theme::{self, Palette};
use crate::widgets::{self, backdrop, icon_button, modal_frame};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Recent,
    All,
}

pub enum FinderAction {
    Open(PathBuf),
    /// Forget a recent file.
    Remove(PathBuf),
    /// Fall back to the system file dialog.
    Browse,
}

struct Item {
    path: PathBuf,
    /// `~/Documents/report.pdf`: what is shown.
    display: String,
    /// Length (in bytes) of `display` without the `.pdf` extension: what the query
    /// matches. Every result is a PDF, so the extension would only add noise
    /// (`rep` matching the `p` of `.pdf`).
    stem_len: usize,
    /// Index in the recent list (0 = most recent), if it's a recent file.
    recent: Option<usize>,
}

impl Item {
    fn new(path: PathBuf, recent: Option<usize>) -> Self {
        let display = tilde(&path);
        let stem_len = if display.to_ascii_lowercase().ends_with(".pdf") { display.len() - 4 } else { display.len() };
        Self { path, display, stem_len, recent }
    }

    fn stem(&self) -> &str {
        &self.display[..self.stem_len]
    }

    /// Byte offset where the file name starts in `display`.
    fn name_start(&self) -> usize {
        self.display.rfind('/').map_or(0, |i| i + 1)
    }

    /// Best score for `q`: the file name alone (with a bonus), or the whole path,
    /// so `report` prefers names while `work/inv` still matches across folders.
    /// The flag says whether the name won.
    fn score(&self, q: &Query) -> Option<(f64, bool)> {
        let name = q.score(&self.stem()[self.name_start()..]).map(|s| (s + NAME_BONUS, true));
        let full = q.score(self.stem()).map(|s| (s, false));
        let best = match (name, full) {
            (Some(n), Some(f)) => Some(if n.0 >= f.0 { n } else { f }),
            (n, f) => n.or(f),
        };
        best.map(|(s, in_name)| (s + if self.recent.is_some() { RECENT_BONUS } else { 0.0 }, in_name))
    }

    /// Matched character positions in `display`, for the match `score` chose.
    fn hits(&self, q: &Query) -> Vec<usize> {
        match self.score(q) {
            Some((_, true)) => {
                let offset = self.display[..self.name_start()].chars().count();
                q.positions(&self.stem()[self.name_start()..]).into_iter().map(|i| i + offset).collect()
            }
            Some((_, false)) => q.positions(self.stem()),
            None => Vec::new(),
        }
    }
}

const QUICK_KEYS: [Key; 9] = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];

const ROW_H: f32 = 46.0;
const LIST_H: f32 = 380.0;
/// Recent files win close calls against the rest of the library
/// (a consecutive character is worth 1.0).
const RECENT_BONUS: f64 = 0.15;
/// A match inside the file name beats the same letters found in the folders.
const NAME_BONUS: f64 = 0.5;

#[derive(Default)]
pub struct Finder {
    pub open: bool,
    scope: Option<Scope>,
    query: String,
    selected: usize,
    /// Bring the selection into view (only after keyboard moves, so mouse scrolling isn't fought).
    reveal: bool,
    /// First row on screen last frame: ⌘1–⌘9 open the rows from here down.
    first_visible: usize,
    scroll_y: f32,
    /// Recent files that no longer exist; checked once per opening, not every frame.
    missing: HashSet<PathBuf>,

    items: Vec<Item>,
    /// Indices into `items`, best first. Rebuilt when `ranked_for` is stale.
    ranked: Vec<usize>,
    ranked_for: Option<(String, Scope, usize)>,
    /// Bumped whenever `items` changes.
    items_gen: usize,

    index: PdfIndex,
}

impl Finder {
    pub fn show_scope(&mut self, scope: Scope, store: &RecentStore, ctx: &egui::Context) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
        self.scroll_y = 0.0;
        self.missing = store.entries.iter().filter(|e| !e.path.exists()).map(|e| e.path.clone()).collect();
        self.set_scope(scope, store, ctx);
    }

    /// For the screenshot harness.
    pub fn set_query(&mut self, q: &str) {
        self.query = q.to_owned();
    }

    fn set_scope(&mut self, scope: Scope, store: &RecentStore, ctx: &egui::Context) {
        self.scope = Some(scope);
        if scope == Scope::All {
            self.index.refresh(ctx); // results stream in; the previous list shows meanwhile
        }
        self.rebuild_items(store);
    }

    fn rebuild_items(&mut self, store: &RecentStore) {
        let recent = store.entries.iter().enumerate().map(|(i, e)| (e.path.clone(), Some(i)));
        let mut items: Vec<Item> = recent.map(|(path, recent)| Item::new(path, recent)).collect();
        if self.scope == Some(Scope::All) {
            let known: HashSet<&Path> = store.entries.iter().map(|e| e.path.as_path()).collect();
            let mut rest: Vec<Item> = self
                .index
                .paths
                .iter()
                .filter(|p| !known.contains(p.as_path()))
                .map(|p| Item::new(p.clone(), None))
                .collect();
            rest.sort_by_cached_key(|it| file_name(&it.display).to_lowercase());
            items.extend(rest);
        }
        self.items = items;
        self.items_gen += 1;
    }

    /// Re-rank only when the query, scope or candidates changed.
    fn rank(&mut self) {
        let Some(scope) = self.scope else { return };
        let key = (self.query.clone(), scope, self.items_gen);
        if self.ranked_for.as_ref() == Some(&key) {
            return;
        }
        let q = Query::new(&self.query);
        self.ranked = if q.is_empty() {
            (0..self.items.len()).collect()
        } else {
            let mut scored: Vec<(f64, usize)> = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, it)| it.score(&q).map(|(s, _)| (s, i)))
                .collect();
            // Stable: equal scores keep list order (recent first, then by name).
            scored.sort_by(|a, b| b.0.total_cmp(&a.0));
            scored.into_iter().map(|(_, i)| i).collect()
        };
        self.ranked_for = Some(key);
        self.selected = 0;
        self.reveal = true;
    }

    /// `open_now`: paths already open in tabs (marked in the list).
    pub fn show(&mut self, ctx: &egui::Context, store: &RecentStore, open_now: &[&Path]) -> Option<FinderAction> {
        if !self.open {
            return None;
        }
        if self.index.poll() {
            self.rebuild_items(store);
        }
        self.rank();
        let p = theme::palette(ctx);
        let mut action = None;
        let mut close = false;

        // Keyboard: ↑/↓ or ^E/^X move, PgUp/PgDn jump, ↵ opens, Tab switches scope,
        // ^Y forgets a recent file, ⌘O browses, Esc closes.
        let page = (LIST_H / ROW_H) as usize;
        let n = self.ranked.len();
        let mut toggle_scope = false;
        ctx.input_mut(|i| {
            let mut moved = 0isize;
            if i.consume_key(Modifiers::NONE, Key::ArrowUp) || i.consume_key(Modifiers::CTRL, Key::E) {
                moved = -1;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowDown) || i.consume_key(Modifiers::CTRL, Key::X) {
                moved = 1;
            }
            if i.consume_key(Modifiers::NONE, Key::PageUp) || i.consume_key(Modifiers::CTRL, Key::R) {
                moved = -(page as isize);
            }
            if i.consume_key(Modifiers::NONE, Key::PageDown) || i.consume_key(Modifiers::CTRL, Key::C) {
                moved = page as isize;
            }
            if moved != 0 && n > 0 {
                self.selected = (self.selected as isize + moved).clamp(0, n as isize - 1) as usize;
                self.reveal = true;
            }
            let selected = self.ranked.get(self.selected).map(|&k| &self.items[k]);
            if i.consume_key(Modifiers::NONE, Key::Enter)
                && let Some(it) = selected
            {
                action = Some(FinderAction::Open(it.path.clone()));
            }
            if (i.consume_key(Modifiers::CTRL, Key::Y) || i.consume_key(Modifiers::COMMAND, Key::Backspace))
                && let Some(it) = selected.filter(|it| it.recent.is_some())
            {
                action = Some(FinderAction::Remove(it.path.clone()));
            }
            // ⌘1–⌘9 open the numbered rows. (Plain digits stay in the search box: "2026", "q3".)
            for (n, key) in QUICK_KEYS.iter().enumerate() {
                if i.consume_key(Modifiers::COMMAND, *key)
                    && let Some(&k) = self.ranked.get(self.first_visible + n)
                {
                    action = Some(FinderAction::Open(self.items[k].path.clone()));
                }
            }
            toggle_scope = i.consume_key(Modifiers::NONE, Key::Tab) || i.consume_key(Modifiers::SHIFT, Key::Tab);
            close |= i.consume_key(Modifiers::NONE, Key::Escape);
        });
        // The open shortcut again (⌘O ⌘O), or the browse one, goes to the system's file dialog.
        if crate::keys::take(ctx, Cmd::Open) || crate::keys::take(ctx, Cmd::Browse) {
            action = Some(FinderAction::Browse);
        }
        if toggle_scope {
            let next = if self.scope == Some(Scope::All) { Scope::Recent } else { Scope::All };
            self.set_scope(next, store, ctx);
            self.rank();
        }

        let modal = egui::Modal::new(Id::unique("finder")).frame(modal_frame(&p, 10)).backdrop_color(backdrop(&p));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(640.0);
            if self.header(ui, &p, store, &mut close) {
                action = Some(FinderAction::Browse);
            }
            ui.add_space(4.0);
            ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, p.border));
            ui.add_space(6.0);
            if let Some(a) = self.list(ui, &p, store, open_now) {
                action = Some(a);
            }
            ui.add_space(8.0);
            self.footer(ui, &p);
        });

        if close || resp.should_close() || matches!(action, Some(FinderAction::Open(_) | FinderAction::Browse)) {
            self.open = false;
        }
        if let Some(FinderAction::Remove(path)) = &action {
            // The store changes after we return; drop the row here so the list updates now.
            self.items.retain(|it| &it.path != path);
            self.items_gen += 1;
        }
        action
    }

    /// Returns true when "Browse…" was clicked.
    fn header(&mut self, ui: &mut egui::Ui, p: &Palette, store: &RecentStore, close: &mut bool) -> bool {
        let mut browse = false;
        Frame::new().inner_margin(Margin::symmetric(8, 5)).show(ui, |ui| {
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), Layout::left_to_right(Align::Center), |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Search, r, p.muted);
                ui.add_space(4.0);
                let hint = if self.scope == Some(Scope::All) { "Find a PDF" } else { "Recent files" };
                let edit = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .hint_text(RichText::new(hint).color(p.faint))
                        .font(theme::mono(13.0))
                        .frame(Frame::NONE)
                        .align(egui::Align2::LEFT_CENTER)
                        // Claim Tab, so egui doesn't move focus away (we use Tab to switch scope).
                        .lock_focus(true)
                        .desired_width(ui.available_width() - 300.0),
                );
                // The search box is the only text input here: it always keeps the keyboard,
                // whatever was clicked or pressed, so you can type at any moment.
                if !edit.has_focus() {
                    edit.request_focus();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, Icon::Close, "Close  esc").clicked() {
                        *close = true;
                    }
                    ui.add_space(4.0);
                    let mut scope = self.scope.unwrap_or(Scope::Recent);
                    ui.allocate_ui(vec2(170.0, 28.0), |ui| {
                        widgets::segmented(ui, &mut scope, &[(Scope::Recent, "Recent"), (Scope::All, "All PDFs")]);
                    });
                    if Some(scope) != self.scope {
                        self.set_scope(scope, store, ui.ctx());
                    }
                    ui.add_space(2.0);
                    let tip = format!("Pick a file in the system's file browser  {}", browse_keys());
                    browse = widgets::small_button(ui, "Browse…", false).on_hover_text(tip).clicked();
                });
            });
        });
        browse
    }

    fn list(&mut self, ui: &mut egui::Ui, p: &Palette, store: &RecentStore, open_now: &[&Path]) -> Option<FinderAction> {
        if self.ranked.is_empty() {
            let msg = match (self.scope, self.query.trim().is_empty(), &self.index.state) {
                (Some(Scope::All), _, IndexState::Searching) if self.items.is_empty() => "Searching…",
                (Some(Scope::Recent), true, _) => "No recent files yet. Tab searches all PDFs",
                (Some(Scope::Recent), false, _) => "No recent match. Tab searches all PDFs",
                _ => "No matches",
            };
            ui.allocate_ui(vec2(ui.available_width(), 80.0), |ui| {
                ui.centered_and_justified(|ui| ui.label(RichText::new(msg).color(p.faint)));
            });
            return None;
        }

        let mut area = egui::ScrollArea::vertical().max_height(LIST_H).auto_shrink([false, true]).id_salt("finder-list");
        if std::mem::take(&mut self.reveal) {
            // Rows are virtualized, so scroll by arithmetic rather than scroll_to_rect.
            let top = self.selected as f32 * ROW_H;
            let target = if top < self.scroll_y {
                top
            } else if top + ROW_H > self.scroll_y + LIST_H {
                top + ROW_H - LIST_H
            } else {
                self.scroll_y
            };
            area = area.vertical_scroll_offset(target.max(0.0));
        }

        let q = Query::new(&self.query);
        let now = now();
        let mut action = None;
        let out = area.show_rows(ui, ROW_H, self.ranked.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            self.first_visible = range.start;
            for n in range {
                let it = &self.items[self.ranked[n]];
                // ⌘1–⌘9 for the first nine rows on screen.
                let quick = Some(n - self.first_visible).filter(|&k| k < QUICK_KEYS.len()).map(|k| format!("⌘{}", k + 1));
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::CLICK);
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                    self.selected = n;
                }
                if resp.clicked() {
                    action = Some(FinderAction::Open(it.path.clone()));
                }
                let sel = n == self.selected;
                if sel {
                    ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), p.r(8), p.selected);
                }
                let missing = self.missing.contains(&it.path);
                let icon = icons::square(pos2(rect.min.x + 20.0, rect.center().y), 16.0);
                icons::paint(ui.painter(), Icon::Document, icon, if sel { p.text } else { p.muted });

                // Name on the first line, folder below; matched characters in the accent colour.
                let hits = it.hits(&q);
                let split = it.display.chars().count() - file_name(&it.display).chars().count();
                let x = rect.min.x + 38.0;
                let clip = egui::Rect::from_min_max(pos2(x, rect.min.y), pos2(rect.max.x - 150.0, rect.max.y));
                let name_color = if missing { p.faint } else if sel { p.text } else { p.text.gamma_multiply(0.9) };
                let name_font = if sel { theme::medium(12.5) } else { theme::mono(12.5) };
                let name = highlighted("", &it.display, split.., &hits, name_font, name_color, p.accent);
                // Long folders lose their start, not their end: `…/Work/Reports` is the useful part.
                // The font is monospace, so a character count is an exact width.
                let dir_font = theme::mono(10.5);
                let char_w = ui.fonts_mut(|f| f.layout_no_wrap("m".into(), dir_font.clone(), p.faint).size().x);
                let fits = (clip.width() / char_w) as usize;
                let dir_end = split.saturating_sub(1); // without the trailing '/'
                let (prefix, dir_start) = if dir_end > fits { ("…", dir_end + 1 - fits) } else { ("", 0) };
                let dir = highlighted(prefix, &it.display, dir_start..dir_end, &hits, dir_font, p.faint, p.accent);
                let name = ui.fonts_mut(|f| f.layout_job(name));
                let dir = ui.fonts_mut(|f| f.layout_job(dir));
                // Leave room after the name for its key cap.
                let name_clip = if quick.is_some() { clip.with_max_x(clip.max.x - 36.0) } else { clip };
                let name_y = rect.center().y - 8.0;
                let name_end = (x + name.size().x).min(name_clip.max.x);
                ui.painter().with_clip_rect(name_clip).galley(pos2(x, name_y - name.size().y / 2.0), name, name_color);
                ui.painter().with_clip_rect(clip).galley(pos2(x, rect.center().y + 9.0 - dir.size().y / 2.0), dir, p.faint);
                if let Some(label) = quick {
                    let cap = Rect::from_min_size(pos2(name_end + 8.0, name_y - 8.0), vec2(26.0, 16.0));
                    ui.painter().rect(cap, p.r(4), if sel { p.pane } else { p.hover }, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
                    ui.painter().text(cap.center(), Align2::CENTER_CENTER, label, theme::mono(10.0), if sel { p.muted } else { p.faint });
                }

                // Right column: status, and where you left off.
                let rx = rect.max.x - 12.0;
                let entry = it.recent.and_then(|i| store.entries.get(i));
                let (status, color) = if missing {
                    ("missing".to_owned(), p.danger)
                } else if open_now.contains(&it.path.as_path()) {
                    ("open".to_owned(), p.accent)
                } else if let Some(e) = entry {
                    (ago(e.opened, now), p.muted)
                } else {
                    (String::new(), p.muted)
                };
                ui.painter().text(pos2(rx, rect.center().y - 8.0), Align2::RIGHT_CENTER, status, theme::mono(11.0), color);
                if let Some(e) = entry.filter(|e| e.pages > 0) {
                    let at = format!("p. {} / {}", e.page + 1, e.pages);
                    ui.painter().text(pos2(rx, rect.center().y + 9.0), Align2::RIGHT_CENTER, at, theme::mono(10.5), p.faint);
                }
            }
        });
        self.scroll_y = out.state.clamped_offset().y;
        action
    }

    fn footer(&self, ui: &mut egui::Ui, p: &Palette) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add_space(6.0);
            let browse = crate::keys::quick(Cmd::Open).or_else(|| crate::keys::quick(Cmd::Browse)).unwrap_or_default();
            let hints: &[(&str, &str)] = &[("↑↓", "select"), ("↵", "open"), ("⌘1–9", "quick open"), ("tab", "recent / all"), (&browse, "browse")];
            for (k, what) in hints.iter().filter(|(k, _)| !k.is_empty()) {
                key_cap(ui, p, k);
                ui.label(RichText::new(*what).font(theme::mono(11.0)).color(p.faint));
                ui.add_space(4.0);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.0);
                if self.scope == Some(Scope::All) && !self.index.denied.is_empty() {
                    let text = format!("can't search {}", self.index.denied.join(", "));
                    let link = ui.add(egui::Label::new(RichText::new(text).font(theme::mono(11.0)).color(p.danger)).sense(Sense::CLICK));
                    let link = link.on_hover_text(
                        "macOS hasn't given Bookmark access to these places.\nClick to open System Settings › Privacy & Security › Files & Folders, then allow Bookmark.",
                    );
                    if link.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        let pane = "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";
                        let _ = std::process::Command::new("open").arg(pane).spawn();
                    }
                    return;
                }
                let status = match (self.scope, &self.index.state) {
                    (Some(Scope::All), IndexState::Searching) => "searching…".to_owned(),
                    (Some(Scope::All), IndexState::Failed(e)) => format!("search failed: {e}"),
                    _ => format!("{} {}", self.ranked.len(), if self.ranked.len() == 1 { "file" } else { "files" }),
                };
                ui.label(RichText::new(status).font(theme::mono(11.0)).color(p.faint));
            });
        });
    }
}

/// `prefix`, then the characters of `text` in `range` (char indices), with `hits` highlighted.
fn highlighted(
    prefix: &str,
    text: &str,
    range: impl std::ops::RangeBounds<usize>,
    hits: &[usize],
    font: FontId,
    color: Color32,
    accent: Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal = TextFormat::simple(font.clone(), color);
    let hit = TextFormat { font_id: theme::medium(font.size), color: accent, ..Default::default() };
    let mut run = prefix.to_owned();
    let mut run_hit = false;
    for (i, c) in text.chars().enumerate().filter(|(i, _)| range.contains(i)) {
        let is_hit = hits.binary_search(&i).is_ok();
        if is_hit != run_hit && !run.is_empty() {
            job.append(&std::mem::take(&mut run), 0.0, if run_hit { hit.clone() } else { normal.clone() });
        }
        run_hit = is_hit;
        run.push(c);
    }
    job.append(&run, 0.0, if run_hit { hit } else { normal });
    job
}

fn file_name(display: &str) -> &str {
    display.rsplit('/').next().unwrap_or(display)
}

// ------------------------------------------------------------------ the index

#[derive(Default, PartialEq)]
enum IndexState {
    #[default]
    Idle,
    Searching,
    Failed(String),
}

/// Every PDF under the home folder, refreshed in the background each time
/// "All PDFs" is opened. The previous result stays usable while refreshing.
#[derive(Default)]
struct PdfIndex {
    paths: Vec<PathBuf>,
    /// Places macOS didn't let us search (see `request_access`).
    denied: Vec<String>,
    state: IndexState,
    rx: Option<Receiver<Result<Found, String>>>,
}

impl PdfIndex {
    fn refresh(&mut self, ctx: &egui::Context) {
        if self.rx.is_some() {
            return; // already searching
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(find_pdfs());
            ctx.request_repaint();
        });
        self.rx = Some(rx);
        self.state = IndexState::Searching;
    }

    /// Pick up a finished search. Returns true if the paths changed.
    fn poll(&mut self) -> bool {
        let Some(result) = self.rx.as_ref().and_then(|rx| rx.try_recv().ok()) else { return false };
        self.rx = None;
        match result {
            Ok(found) => {
                self.state = IndexState::Idle;
                self.denied = found.denied;
                let changed = found.paths != self.paths;
                self.paths = found.paths;
                changed
            }
            Err(e) => {
                self.state = IndexState::Failed(e);
                false
            }
        }
    }
}

/// What a search found, and which protected places macOS kept it out of.
struct Found {
    paths: Vec<PathBuf>,
    denied: Vec<String>,
}

/// Find PDFs: Spotlight on macOS (fast, already indexed), otherwise walk the
/// usual document folders. `BOOKMARK_SEARCH_DIR` overrides where to look (walk).
fn find_pdfs() -> Result<Found, String> {
    if let Some(dir) = std::env::var_os("BOOKMARK_SEARCH_DIR") {
        return Ok(Found { paths: walk(&[PathBuf::from(dir)]), denied: Vec::new() });
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or("no home folder")?;
    if !cfg!(target_os = "macos") {
        return Ok(Found { paths: walk(&["Documents", "Downloads", "Desktop"].map(|d| home.join(d))), denied: Vec::new() });
    }
    let denied = request_access(&home);
    let out = std::process::Command::new("mdfind")
        .arg("-onlyin")
        .arg(&home)
        .arg("kMDItemContentType == 'com.adobe.pdf'")
        .output()
        .map_err(|e| format!("Spotlight: {e}"))?;
    if !out.status.success() {
        return Err("Spotlight search failed".into());
    }
    let lib = home.join("Library");
    let keep_in_lib = [lib.join("Mobile Documents"), lib.join("CloudStorage")]; // iCloud, Google Drive, Dropbox & co.
    let mut paths: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(PathBuf::from)
        .filter(|p| !p.starts_with(&lib) || keep_in_lib.iter().any(|k| p.starts_with(k)))
        .filter(|p| !is_hidden(p))
        .collect();
    paths.sort();
    Ok(Found { paths, denied })
}

/// macOS hides Documents, Downloads, Desktop and cloud drives from apps the
/// user hasn't allowed, and Spotlight silently leaves their files out of our
/// results. Reading each place once makes macOS ask ("Bookmark would like to
/// access…"); this blocks until answered, so the search afterwards sees what
/// was allowed. Returns the places that stay off-limits.
fn request_access(home: &Path) -> Vec<String> {
    let mut places: Vec<(String, PathBuf)> = ["Documents", "Downloads", "Desktop"].map(|d| (d.to_owned(), home.join(d))).into();
    places.push(("iCloud Drive".into(), home.join("Library/Mobile Documents/com~apple~CloudDocs")));
    if let Ok(drives) = std::fs::read_dir(home.join("Library/CloudStorage")) {
        places.extend(drives.flatten().map(|d| (cloud_label(&d.file_name().to_string_lossy()), d.path())));
    }
    let mut denied: Vec<String> = places
        .into_iter()
        .filter(|(_, p)| p.exists())
        .filter(|(_, p)| matches!(std::fs::read_dir(p), Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied))
        .map(|(label, _)| label)
        .collect();
    denied.dedup();
    denied
}

/// `GoogleDrive-me@example.com` → `Google Drive`.
fn cloud_label(dir: &str) -> String {
    let provider = dir.split('-').next().unwrap_or(dir);
    match provider {
        "GoogleDrive" => "Google Drive".into(),
        "OneDrive" => "OneDrive".into(),
        "Dropbox" => "Dropbox".into(),
        "Box" => "Box".into(),
        other => other.to_owned(),
    }
}

fn is_hidden(p: &Path) -> bool {
    p.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
}

/// Depth- and size-limited walk for PDFs, skipping hidden folders.
fn walk(roots: &[PathBuf]) -> Vec<PathBuf> {
    const MAX_DEPTH: usize = 10;
    const MAX_FILES: usize = 50_000;
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = roots.iter().map(|r| (r.clone(), 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() && depth < MAX_DEPTH => stack.push((path, depth + 1)),
                Ok(t) if t.is_file() && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("pdf")) => {
                    out.push(path);
                    if out.len() >= MAX_FILES {
                        return out;
                    }
                }
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// The shortcuts that browse from inside the finder: the open shortcut again, or browse's own.
fn browse_keys() -> String {
    let map = crate::keys::keymap();
    let open = map.seqs(Cmd::Open).iter().chain(map.seqs(Cmd::Browse)).filter(|s| s.then.is_none());
    open.map(|s| s.label()).collect::<Vec<_>>().join("  ·  ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, recent: Option<usize>) -> Item {
        Item::new(PathBuf::from(path), recent)
    }

    #[test]
    fn names_beat_folders_and_extensions_are_ignored() {
        let q = Query::new("rep");
        let in_name = item("/docs/Work/Quarterly Report.pdf", None);
        let in_folder = item("/docs/Work/Reports/Quarterly Review.pdf", None);
        assert!(in_name.score(&q).unwrap().0 > in_folder.score(&q).unwrap().0);
        // `rep` must not match "README" via the `p` of ".pdf".
        assert!(item("/x/README.pdf", None).score(&q).is_none());
        // Queries across folders still work.
        assert!(item("/docs/Work/invoice-031.pdf", None).score(&Query::new("work/inv")).is_some());
    }

    #[test]
    fn highlights_point_into_the_name() {
        let it = item("/docs/Work/Reports/Quarterly Report.pdf", None);
        let hits = it.hits(&Query::new("rep"));
        let chars: Vec<char> = it.display.chars().collect();
        assert_eq!(hits.iter().map(|&i| chars[i]).collect::<String>(), "Rep");
        assert!(hits[0] > it.display.rfind('/').unwrap(), "highlight the name, not the Reports folder");
    }

    #[test]
    fn walk_finds_pdfs_and_skips_hidden() {
        let root = std::env::temp_dir().join(format!("bookmark-walk-{}", std::process::id()));
        for f in ["a/one.pdf", "a/b/two.PDF", "a/notes.txt", ".secret/three.pdf"] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"").unwrap();
        }
        let found: Vec<String> = walk(std::slice::from_ref(&root)).iter().map(|p| p.file_name().unwrap().to_string_lossy().into()).collect();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.contains(&"one.pdf".into()) && found.contains(&"two.PDF".into()));
    }

    #[test]
    fn tab_switches_scope_and_typing_continues() {
        use eframe::egui::{Context, Event, RawInput, Rect};
        // Point "All PDFs" at an empty folder so the test never runs a real search.
        let empty = std::env::temp_dir().join(format!("bookmark-empty-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        // SAFETY: no other test reads this variable.
        unsafe { std::env::set_var("BOOKMARK_SEARCH_DIR", &empty) };

        let (ctx, store, mut finder) = (Context::default(), RecentStore::default(), Finder::default());
        let frame = |finder: &mut Finder, events: Vec<Event>| {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 820.0));
            ctx.begin_pass(RawInput { events, screen_rect: Some(screen), ..Default::default() });
            finder.show(&ctx, &store, &[]);
            ctx.end_pass().textures_delta.clear();
        };
        let key = |key, pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };

        finder.show_scope(Scope::Recent, &store, &ctx);
        frame(&mut finder, vec![]);
        frame(&mut finder, vec![Event::Text("rep".into())]);
        assert_eq!(finder.query, "rep");

        frame(&mut finder, vec![key(Key::Tab, true), key(Key::Tab, false)]);
        frame(&mut finder, vec![]);
        assert_eq!(finder.scope, Some(Scope::All), "Tab switches to All PDFs");
        frame(&mut finder, vec![Event::Text("ort".into())]);
        assert_eq!(finder.query, "report", "typing goes on into the search box after Tab, without clicking it");

        frame(&mut finder, vec![key(Key::Tab, true), key(Key::Tab, false)]);
        frame(&mut finder, vec![Event::Text("s".into())]);
        assert_eq!((finder.scope, finder.query.as_str()), (Some(Scope::Recent), "reports"));
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn command_digits_open_the_numbered_rows() {
        use crate::recent::Recent;
        use eframe::egui::{Context, Event, RawInput};
        let entry = |p: &str| Recent { path: PathBuf::from(p), opened: 0, page: 0, pages: 1, markers: [None; 10] };
        let mut store = RecentStore::default();
        store.entries = vec![entry("/x/alpha.pdf"), entry("/x/beta.pdf"), entry("/x/gamma 2026.pdf")];

        let (ctx, mut finder) = (Context::default(), Finder::default());
        let frame = |finder: &mut Finder, events: Vec<Event>| {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 820.0));
            ctx.begin_pass(RawInput { events, screen_rect: Some(screen), ..Default::default() });
            let action = finder.show(&ctx, &store, &[]);
            ctx.end_pass().textures_delta.clear();
            action
        };
        let cmd = |key| {
            let m = Modifiers::COMMAND;
            vec![
                Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: m },
                Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: m },
            ]
        };

        finder.show_scope(Scope::Recent, &store, &ctx);
        frame(&mut finder, vec![]);
        // Plain digits are search text, not shortcuts.
        assert!(frame(&mut finder, vec![Event::Text("2".into())]).is_none());
        assert_eq!(finder.query, "2");
        frame(&mut finder, vec![]); // re-ranked at the start of the next frame
        assert_eq!(finder.ranked.len(), 1, "only gamma 2026 matches");
        frame(&mut finder, vec![Event::Key { key: Key::Backspace, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        frame(&mut finder, vec![]);
        assert_eq!(finder.query, "");

        match frame(&mut finder, cmd(Key::Num2)) {
            Some(FinderAction::Open(p)) => assert_eq!(p, PathBuf::from("/x/beta.pdf")),
            _ => panic!("⌘2 opens the second row"),
        }

        // The open shortcut again hands over to the system's file browser.
        finder.show_scope(Scope::Recent, &store, &ctx);
        frame(&mut finder, vec![]);
        assert!(matches!(frame(&mut finder, cmd(Key::O)), Some(FinderAction::Browse)), "⌘O ⌘O browses");
        assert!(!finder.open);
    }

    /// Runs the real Spotlight query. Prints only a count and a time.
    /// `cargo test -p bookmark-app spotlight -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn spotlight_finds_pdfs() {
        let t = std::time::Instant::now();
        let found = find_pdfs().unwrap();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        println!("no access: {:?}", found.denied);
        let items: Vec<Item> = found.paths.into_iter().map(|p| Item::new(p, None)).collect();
        let q = Query::new("rep");
        let t = std::time::Instant::now();
        let hits = items.iter().filter(|it| it.score(&q).is_some()).count();
        let rank_ms = t.elapsed().as_secs_f64() * 1e3;
        println!("{} PDFs found in {ms:.0} ms; scoring all for \"rep\" took {rank_ms:.2} ms ({hits} matches)", items.len());
        let cloud = items.iter().filter(|it| it.path.to_string_lossy().contains("/Library/CloudStorage/")).count();
        println!("under ~/Library/CloudStorage: {cloud}");
        if let Ok(q) = std::env::var("PROBE") {
            let q = Query::new(&q);
            let mut ranked: Vec<(f64, &Item)> = items.iter().filter_map(|it| it.score(&q).map(|(s, _)| (s, it))).collect();
            ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
            let first_cloud = ranked.iter().position(|(_, it)| it.path.to_string_lossy().contains("/CloudStorage/"));
            println!("probe: {} matches, first CloudStorage hit at rank {first_cloud:?}", ranked.len());
        }
        assert!(!items.is_empty());
    }
}
