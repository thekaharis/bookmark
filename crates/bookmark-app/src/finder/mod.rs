//! Quick open (`⌘O` / `^K O`): fuzzy-find a PDF without leaving the keyboard.
//!
//! Two scopes, toggled with Tab:
//! - **Recent**: files opened previously, with saved page and timestamp.
//! - **All PDFs**: every PDF under the home folder (via Spotlight on macOS or a
//!   folder walk elsewhere; see `finder/index.rs`). Recent files rank first.
//!
//! Ranking uses fzy (see `fuzzy.rs`). Ranked indices are cached until the query
//! or candidate list changes, and rows are virtualized so thousands of PDFs draw
//! in constant time.

mod index;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontId, Frame, Id, Key, Layout, Margin, Modifiers, Rect, RichText, Sense,
    Stroke, TextEdit, TextFormat, pos2, text::LayoutJob, vec2,
};

use crate::fuzzy::Query;
use crate::icons::{self, Icon};
use crate::keys::{Cmd, key_cap};
use crate::recent::{RecentStore, relative_time, shorten_home, unix_now};
use crate::theme::{self, Palette};
use crate::widgets::{self, backdrop, icon_button, modal_frame};

use index::{IndexState, PdfIndex};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Recent,
    All,
}

pub enum FinderAction {
    Open(PathBuf),
    /// Forget a recent file.
    Remove(PathBuf),
    /// Open the OS file picker dialog.
    Browse,
}

struct Candidate {
    path: PathBuf,
    /// Display path with `~` substitution (e.g. `~/Documents/report.pdf`).
    display: String,
    /// Byte length of `display` excluding `.pdf`, so queries don't match the extension.
    stem_len: usize,
    /// Index into `RecentStore::entries` (0 = most recent), if this is a recent file.
    recent_idx: Option<usize>,
}

impl Candidate {
    fn new(path: PathBuf, recent_idx: Option<usize>) -> Self {
        let display = shorten_home(&path);
        let stem_len = if display.to_ascii_lowercase().ends_with(".pdf") { display.len() - 4 } else { display.len() };
        Self { path, display, stem_len, recent_idx }
    }

    fn stem(&self) -> &str {
        &self.display[..self.stem_len]
    }

    fn name_start(&self) -> usize {
        self.display.rfind('/').map_or(0, |i| i + 1)
    }

    /// Best fzy score for `query`: matching the filename alone earns [`NAME_BONUS`],
    /// while matching across folder paths still works (`work/inv`). Returns `(score, matched_in_name)`.
    fn score(&self, query: &Query) -> Option<(f64, bool)> {
        let name_score = query.score(&self.stem()[self.name_start()..]).map(|s| (s + NAME_BONUS, true));
        let path_score = query.score(self.stem()).map(|s| (s, false));
        let best = match (name_score, path_score) {
            (Some(n), Some(p)) => Some(if n.0 >= p.0 { n } else { p }),
            (n, p) => n.or(p),
        };
        let bonus = if self.recent_idx.is_some() { RECENT_BONUS } else { 0.0 };
        best.map(|(score, in_name)| (score + bonus, in_name))
    }

    /// Character indices in `display` that matched, aligned with the match chosen by [`Self::score`].
    fn match_positions(&self, query: &Query) -> Vec<usize> {
        match self.score(query) {
            Some((_, true)) => {
                let char_offset = self.display[..self.name_start()].chars().count();
                query.positions(&self.stem()[self.name_start()..]).into_iter().map(|i| i + char_offset).collect()
            }
            Some((_, false)) => query.positions(self.stem()),
            None => Vec::new(),
        }
    }
}

/// How the `COMMAND` modifier is written in key hints.
const CMD_SYMBOL: &str = if cfg!(target_os = "macos") { "⌘" } else { "^" };
const QUICK_OPEN_KEYS: [Key; 9] = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
const ROW_H: f32 = 46.0;
const LIST_H: f32 = 380.0;
/// Tie-breaker bonus for recent files (a consecutive match is worth 1.0).
const RECENT_BONUS: f64 = 0.15;
/// Preference for matches inside the filename over matches scattered in folder names.
const NAME_BONUS: f64 = 0.5;

#[derive(Default)]
pub struct Finder {
    pub open: bool,
    scope: Option<Scope>,
    query: String,
    selected: usize,
    /// Scroll the selected row into view after keyboard navigation (without fighting mouse scrolling).
    reveal_selected: bool,
    /// First visible row index from the previous frame (`⌘1–⌘9` open rows from here down).
    first_visible: usize,
    scroll_y: f32,
    /// Recent files that no longer exist on disk (checked once when opening).
    missing_paths: HashSet<PathBuf>,

    candidates: Vec<Candidate>,
    /// Indices into `candidates`, best match first. Recomputed only when `ranked_key` changes.
    ranked: Vec<usize>,
    ranked_key: Option<(String, Scope, usize)>,
    candidates_gen: usize,

    index: PdfIndex,
}

impl Finder {
    pub fn show_scope(&mut self, scope: Scope, store: &RecentStore, ctx: &egui::Context) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
        self.scroll_y = 0.0;
        self.missing_paths = store.entries.iter().filter(|e| !e.path.exists()).map(|e| e.path.clone()).collect();
        self.set_scope(scope, store, ctx);
    }

    /// Pre-fill the query string (used by the screenshot harness).
    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_owned();
    }

    fn set_scope(&mut self, scope: Scope, store: &RecentStore, ctx: &egui::Context) {
        self.scope = Some(scope);
        if scope == Scope::All {
            self.index.refresh(ctx);
        }
        self.rebuild_candidates(store);
    }

    fn rebuild_candidates(&mut self, store: &RecentStore) {
        let mut candidates: Vec<Candidate> = store
            .entries
            .iter()
            .enumerate()
            .map(|(idx, entry)| Candidate::new(entry.path.clone(), Some(idx)))
            .collect();

        if self.scope == Some(Scope::All) {
            let recent_paths: HashSet<&Path> = store.entries.iter().map(|e| e.path.as_path()).collect();
            let mut other_pdfs: Vec<Candidate> = self
                .index
                .paths
                .iter()
                .filter(|path| !recent_paths.contains(path.as_path()))
                .map(|path| Candidate::new(path.clone(), None))
                .collect();
            other_pdfs.sort_by_cached_key(|cand| display_file_name(&cand.display).to_lowercase());
            candidates.extend(other_pdfs);
        }

        self.candidates = candidates;
        self.candidates_gen += 1;
    }

    /// Re-rank candidates only when the query, scope, or candidate list changed.
    fn update_ranking(&mut self) {
        let Some(scope) = self.scope else { return };
        let key = (self.query.clone(), scope, self.candidates_gen);
        if self.ranked_key.as_ref() == Some(&key) {
            return;
        }
        let query = Query::new(&self.query);
        self.ranked = if query.is_empty() {
            (0..self.candidates.len()).collect()
        } else {
            let mut scored: Vec<(f64, usize)> = self
                .candidates
                .iter()
                .enumerate()
                .filter_map(|(idx, cand)| cand.score(&query).map(|(score, _)| (score, idx)))
                .collect();
            // Stable sort keeps recency / alphabetical tie-breaking intact.
            scored.sort_by(|a, b| b.0.total_cmp(&a.0));
            scored.into_iter().map(|(_, idx)| idx).collect()
        };
        self.ranked_key = Some(key);
        self.selected = 0;
        self.reveal_selected = true;
    }

    /// Draw the quick-open modal. `open_paths` lists documents currently open in tabs.
    pub fn show(&mut self, ctx: &egui::Context, store: &RecentStore, open_paths: &[&Path]) -> Option<FinderAction> {
        if !self.open {
            return None;
        }
        if self.index.poll() {
            self.rebuild_candidates(store);
        }
        self.update_ranking();

        let p = theme::palette(ctx);
        let (mut action, mut close) = self.handle_keyboard(ctx, store);

        let modal = egui::Modal::new(Id::unique("finder")).frame(modal_frame(&p, 10)).backdrop_color(backdrop(&p));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(640.0);
            if self.draw_header(ui, &p, store, &mut close) {
                action = Some(FinderAction::Browse);
            }
            ui.add_space(4.0);
            ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, p.border));
            ui.add_space(6.0);
            if let Some(list_action) = self.draw_list(ui, &p, store, open_paths) {
                action = Some(list_action);
            }
            ui.add_space(8.0);
            self.draw_footer(ui, &p);
        });

        if close || resp.should_close() || matches!(action, Some(FinderAction::Open(_) | FinderAction::Browse)) {
            self.open = false;
        }
        if let Some(FinderAction::Remove(path)) = &action {
            // Drop the row immediately so the list reflects removal on the same frame.
            self.candidates.retain(|cand| &cand.path != path);
            self.candidates_gen += 1;
        }
        action
    }

    /// Keyboard navigation: `↑/↓` or `^E/^X`, `PgUp/PgDn` or `^R/^C`, `↵` opens,
    /// `Tab` toggles scope, `^Y`/`⌘⌫` forgets recent, `⌘1–9` quick-opens, `⌘O` browses, `Esc` closes.
    fn handle_keyboard(&mut self, ctx: &egui::Context, store: &RecentStore) -> (Option<FinderAction>, bool) {
        let page_rows = (LIST_H / ROW_H) as usize;
        let count = self.ranked.len();
        let mut action = None;
        let mut close = false;
        let mut toggle_scope = false;

        ctx.input_mut(|input| {
            let mut delta = 0isize;
            if input.consume_key(Modifiers::NONE, Key::ArrowUp) || input.consume_key(Modifiers::CTRL, Key::E) {
                delta = -1;
            }
            if input.consume_key(Modifiers::NONE, Key::ArrowDown) || input.consume_key(Modifiers::CTRL, Key::X) {
                delta = 1;
            }
            if input.consume_key(Modifiers::NONE, Key::PageUp) || input.consume_key(Modifiers::CTRL, Key::R) {
                delta = -(page_rows as isize);
            }
            if input.consume_key(Modifiers::NONE, Key::PageDown) || input.consume_key(Modifiers::CTRL, Key::C) {
                delta = page_rows as isize;
            }
            if delta != 0 && count > 0 {
                self.selected = (self.selected as isize + delta).clamp(0, count as isize - 1) as usize;
                self.reveal_selected = true;
            }

            let selected_item = self.ranked.get(self.selected).map(|&idx| &self.candidates[idx]);
            if input.consume_key(Modifiers::NONE, Key::Enter)
                && let Some(item) = selected_item
            {
                action = Some(FinderAction::Open(item.path.clone()));
            }
            if (input.consume_key(Modifiers::CTRL, Key::Y) || input.consume_key(Modifiers::COMMAND, Key::Backspace))
                && let Some(item) = selected_item.filter(|it| it.recent_idx.is_some())
            {
                action = Some(FinderAction::Remove(item.path.clone()));
            }
            // `⌘1–⌘9` open the numbered visible rows; plain digits stay in the search box.
            for (slot, key) in QUICK_OPEN_KEYS.iter().enumerate() {
                if input.consume_key(Modifiers::COMMAND, *key)
                    && let Some(&idx) = self.ranked.get(self.first_visible + slot)
                {
                    action = Some(FinderAction::Open(self.candidates[idx].path.clone()));
                }
            }
            toggle_scope = input.consume_key(Modifiers::NONE, Key::Tab) || input.consume_key(Modifiers::SHIFT, Key::Tab);
            close |= input.consume_key(Modifiers::NONE, Key::Escape);
        });

        // Pressing Open again (`⌘O ⌘O`) or Browse hands off to the system file dialog.
        if crate::keys::take(ctx, Cmd::Open) || crate::keys::take(ctx, Cmd::Browse) {
            action = Some(FinderAction::Browse);
        }
        if toggle_scope {
            let next_scope = if self.scope == Some(Scope::All) { Scope::Recent } else { Scope::All };
            self.set_scope(next_scope, store, ctx);
            self.update_ranking();
        }
        (action, close)
    }

    /// Returns `true` when "Browse…" was clicked.
    fn draw_header(&mut self, ui: &mut egui::Ui, p: &Palette, store: &RecentStore, close: &mut bool) -> bool {
        let mut browse_clicked = false;
        Frame::new().inner_margin(Margin::symmetric(8, 5)).show(ui, |ui| {
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 26.0), Layout::left_to_right(Align::Center), |ui| {
                let (icon_rect, _) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Search, icon_rect, p.muted);
                ui.add_space(4.0);

                let hint = if self.scope == Some(Scope::All) { "Find a PDF" } else { "Recent files" };
                let edit = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .hint_text(RichText::new(hint).color(p.faint))
                        .font(theme::mono(13.0))
                        .frame(Frame::NONE)
                        .align(Align2::LEFT_CENTER)
                        // Lock focus so Tab doesn't leave the input (Tab toggles scope).
                        .lock_focus(true)
                        .desired_width(ui.available_width() - 300.0),
                );
                // Keep keyboard focus permanently in the search box so typing always works.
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
                    let tip = format!("Pick a file in the system's file browser  {}", browse_shortcuts());
                    browse_clicked = widgets::small_button(ui, "Browse…", false).on_hover_text(tip).clicked();
                });
            });
        });
        browse_clicked
    }

    fn draw_list(&mut self, ui: &mut egui::Ui, p: &Palette, store: &RecentStore, open_paths: &[&Path]) -> Option<FinderAction> {
        if self.ranked.is_empty() {
            let empty_msg = match (self.scope, self.query.trim().is_empty(), &self.index.state) {
                (Some(Scope::All), _, IndexState::Searching) if self.candidates.is_empty() => "Searching…",
                (Some(Scope::Recent), true, _) => "No recent files yet. Tab searches all PDFs",
                (Some(Scope::Recent), false, _) => "No recent match. Tab searches all PDFs",
                _ => "No matches",
            };
            ui.allocate_ui(vec2(ui.available_width(), 80.0), |ui| {
                ui.centered_and_justified(|ui| ui.label(RichText::new(empty_msg).color(p.faint)));
            });
            return None;
        }

        let mut scroll_area = egui::ScrollArea::vertical().max_height(LIST_H).auto_shrink([false, true]).id_salt("finder-list");
        if std::mem::take(&mut self.reveal_selected) {
            // Rows are virtualized, so compute the target scroll offset directly.
            let row_top = self.selected as f32 * ROW_H;
            let target = if row_top < self.scroll_y {
                row_top
            } else if row_top + ROW_H > self.scroll_y + LIST_H {
                row_top + ROW_H - LIST_H
            } else {
                self.scroll_y
            };
            scroll_area = scroll_area.vertical_scroll_offset(target.max(0.0));
        }

        let query = Query::new(&self.query);
        let now = unix_now();
        let mut action = None;
        let out = scroll_area.show_rows(ui, ROW_H, self.ranked.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            self.first_visible = range.start;
            for row_idx in range {
                if let Some(row_action) = self.draw_result_row(ui, p, store, open_paths, &query, now, row_idx) {
                    action = Some(row_action);
                }
            }
        });
        self.scroll_y = out.state.clamped_offset().y;
        action
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_result_row(
        &mut self,
        ui: &mut egui::Ui,
        p: &Palette,
        store: &RecentStore,
        open_paths: &[&Path],
        query: &Query,
        now: u64,
        row_idx: usize,
    ) -> Option<FinderAction> {
        let candidate = &self.candidates[self.ranked[row_idx]];
        let quick_label = Some(row_idx - self.first_visible)
            .filter(|&slot| slot < QUICK_OPEN_KEYS.len())
            .map(|slot| format!("{CMD_SYMBOL}{}", slot + 1));

        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::CLICK);
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        if resp.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
            self.selected = row_idx;
        }
        let action = resp.clicked().then(|| FinderAction::Open(candidate.path.clone()));

        let is_selected = row_idx == self.selected;
        if is_selected {
            ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), p.radius(8), p.selected);
        }
        let is_missing = self.missing_paths.contains(&candidate.path);
        let icon_rect = icons::square(pos2(rect.min.x + 20.0, rect.center().y), 16.0);
        icons::paint(ui.painter(), Icon::Document, icon_rect, if is_selected { p.text } else { p.muted });

        // Primary line: filename with fuzzy match highlights. Secondary line: parent folder.
        let hits = candidate.match_positions(query);
        let name_char_start = candidate.display.chars().count() - display_file_name(&candidate.display).chars().count();
        let text_x = rect.min.x + 38.0;
        let clip = Rect::from_min_max(pos2(text_x, rect.min.y), pos2(rect.max.x - 150.0, rect.max.y));

        let name_color = if is_missing {
            p.faint
        } else if is_selected {
            p.text
        } else {
            p.text.gamma_multiply(0.9)
        };
        let name_font = if is_selected { theme::medium(12.5) } else { theme::mono(12.5) };
        let name_job = build_highlighted_job("", &candidate.display, name_char_start.., &hits, name_font, name_color, p.accent);

        // Truncate long folder paths from the left (`…/Work/Reports`) so the closest folders stay visible.
        let dir_font = theme::mono(10.5);
        let char_w = ui.fonts_mut(|f| f.layout_no_wrap("m".into(), dir_font.clone(), p.faint).size().x);
        let max_dir_chars = (clip.width() / char_w) as usize;
        let dir_end = name_char_start.saturating_sub(1); // omit trailing '/'
        let (dir_prefix, dir_start) = if dir_end > max_dir_chars { ("…", dir_end + 1 - max_dir_chars) } else { ("", 0) };
        let dir_job = build_highlighted_job(dir_prefix, &candidate.display, dir_start..dir_end, &hits, dir_font, p.faint, p.accent);

        let name_galley = ui.fonts_mut(|f| f.layout_job(name_job));
        let dir_galley = ui.fonts_mut(|f| f.layout_job(dir_job));
        let name_clip = if quick_label.is_some() { clip.with_max_x(clip.max.x - 36.0) } else { clip };
        let name_y = rect.center().y - 8.0;
        let name_right = (text_x + name_galley.size().x).min(name_clip.max.x);

        ui.painter().with_clip_rect(name_clip).galley(pos2(text_x, name_y - name_galley.size().y / 2.0), name_galley, name_color);
        ui.painter().with_clip_rect(clip).galley(pos2(text_x, rect.center().y + 9.0 - dir_galley.size().y / 2.0), dir_galley, p.faint);

        if let Some(cap_text) = quick_label {
            let cap = Rect::from_min_size(pos2(name_right + 8.0, name_y - 8.0), vec2(26.0, 16.0));
            ui.painter().rect(cap, p.radius(4), if is_selected { p.pane } else { p.hover }, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
            ui.painter().text(cap.center(), Align2::CENTER_CENTER, cap_text, theme::mono(10.0), if is_selected { p.muted } else { p.faint });
        }

        // Right column: status/recency and saved reading page.
        let right_x = rect.max.x - 12.0;
        let recent_entry = candidate.recent_idx.and_then(|idx| store.entries.get(idx));
        let (status_text, status_color) = if is_missing {
            ("missing".to_owned(), p.danger)
        } else if open_paths.contains(&candidate.path.as_path()) {
            ("open".to_owned(), p.accent)
        } else if let Some(entry) = recent_entry {
            (relative_time(entry.opened, now), p.muted)
        } else {
            (String::new(), p.muted)
        };
        ui.painter().text(pos2(right_x, rect.center().y - 8.0), Align2::RIGHT_CENTER, status_text, theme::mono(11.0), status_color);
        if let Some(entry) = recent_entry.filter(|e| e.pages > 0) {
            let page_text = format!("p. {} / {}", entry.page + 1, entry.pages);
            ui.painter().text(pos2(right_x, rect.center().y + 9.0), Align2::RIGHT_CENTER, page_text, theme::mono(10.5), p.faint);
        }

        action
    }

    fn draw_footer(&self, ui: &mut egui::Ui, p: &Palette) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add_space(6.0);
            let quick_keys = format!("{CMD_SYMBOL}1–9");
            // Prefixes are off in here, so Open's own chord works even where one shadows it.
            let map = crate::keys::keymap();
            let mut browse_seqs = map.seqs(Cmd::Open).iter().chain(map.seqs(Cmd::Browse));
            let browse_key = browse_seqs.find(|seq| seq.then.is_none()).map(|seq| seq.label()).unwrap_or_default();
            let hints: &[(&str, &str)] = &[
                ("↑↓", "select"),
                ("↵", "open"),
                (&quick_keys, "quick open"),
                ("tab", "recent / all"),
                (&browse_key, "browse"),
            ];
            for (key, desc) in hints.iter().filter(|(k, _)| !k.is_empty()) {
                key_cap(ui, p, key);
                ui.label(RichText::new(*desc).font(theme::mono(11.0)).color(p.faint));
                ui.add_space(4.0);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.0);
                if self.scope == Some(Scope::All) && !self.index.denied.is_empty() {
                    let msg = format!("can't search {}", self.index.denied.join(", "));
                    let link = ui.add(egui::Label::new(RichText::new(msg).font(theme::mono(11.0)).color(p.danger)).sense(Sense::CLICK));
                    let link = link.on_hover_text(
                        "macOS hasn't given Bookmark access to these places.\nClick to open System Settings › Privacy & Security › Files & Folders, then allow Bookmark.",
                    );
                    if link.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        let pane = "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";
                        let _ = std::process::Command::new("open").arg(pane).spawn();
                    }
                    return;
                }
                let status = match (self.scope, &self.index.state) {
                    (Some(Scope::All), IndexState::Searching) => "searching…".to_owned(),
                    (Some(Scope::All), IndexState::Failed(err)) => format!("search failed: {err}"),
                    _ => format!("{} {}", self.ranked.len(), if self.ranked.len() == 1 { "file" } else { "files" }),
                };
                ui.label(RichText::new(status).font(theme::mono(11.0)).color(p.faint));
            });
        });
    }
}

/// Build an egui `LayoutJob` for `prefix` + the character slice `range` of `text`,
/// styling any character index listed in `hits` with medium weight and `accent` color.
fn build_highlighted_job(
    prefix: &str,
    text: &str,
    range: impl std::ops::RangeBounds<usize>,
    hits: &[usize],
    font: FontId,
    color: Color32,
    accent: Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal_fmt = TextFormat::simple(font.clone(), color);
    let hit_fmt = TextFormat { font_id: theme::medium(font.size), color: accent, ..Default::default() };

    let mut run = prefix.to_owned();
    let mut run_is_hit = false;
    for (idx, ch) in text.chars().enumerate().filter(|(idx, _)| range.contains(idx)) {
        let is_hit = hits.binary_search(&idx).is_ok();
        if is_hit != run_is_hit && !run.is_empty() {
            job.append(&std::mem::take(&mut run), 0.0, if run_is_hit { hit_fmt.clone() } else { normal_fmt.clone() });
        }
        run_is_hit = is_hit;
        run.push(ch);
    }
    job.append(&run, 0.0, if run_is_hit { hit_fmt } else { normal_fmt });
    job
}

fn display_file_name(display: &str) -> &str {
    display.rsplit('/').next().unwrap_or(display)
}

/// Single-chord shortcuts that open the OS file browser from inside the finder.
fn browse_shortcuts() -> String {
    let map = crate::keys::keymap();
    map.seqs(Cmd::Open)
        .iter()
        .chain(map.seqs(Cmd::Browse))
        .filter(|seq| seq.then.is_none())
        .map(|seq| seq.label())
        .collect::<Vec<_>>()
        .join("  ·  ")
}

#[cfg(test)]
mod tests {
    use super::index::find_pdfs;
    use super::*;

    fn candidate(path: &str, recent: Option<usize>) -> Candidate {
        Candidate::new(PathBuf::from(path), recent)
    }

    #[test]
    fn names_beat_folders_and_extensions_are_ignored() {
        let q = Query::new("rep");
        let in_name = candidate("/docs/Work/Quarterly Report.pdf", None);
        let in_folder = candidate("/docs/Work/Reports/Quarterly Review.pdf", None);
        assert!(in_name.score(&q).unwrap().0 > in_folder.score(&q).unwrap().0);
        // `rep` must not match "README" via the `p` of ".pdf".
        assert!(candidate("/x/README.pdf", None).score(&q).is_none());
        // Queries across folders still work.
        assert!(candidate("/docs/Work/invoice-031.pdf", None).score(&Query::new("work/inv")).is_some());
    }

    #[test]
    fn highlights_point_into_the_name() {
        let cand = candidate("/docs/Work/Reports/Quarterly Report.pdf", None);
        let hits = cand.match_positions(&Query::new("rep"));
        let chars: Vec<char> = cand.display.chars().collect();
        assert_eq!(hits.iter().map(|&i| chars[i]).collect::<String>(), "Rep");
        assert!(hits[0] > cand.display.rfind('/').unwrap(), "highlight the name, not the Reports folder");
    }

    #[test]
    fn tab_switches_scope_and_typing_continues() {
        use eframe::egui::{Context, Event, RawInput, Rect};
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
        assert_eq!(finder.scope, Some(Scope::All));
        frame(&mut finder, vec![Event::Text("ort".into())]);
        assert_eq!(finder.query, "report");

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
        assert!(frame(&mut finder, vec![Event::Text("2".into())]).is_none());
        assert_eq!(finder.query, "2");
        frame(&mut finder, vec![]);
        assert_eq!(finder.ranked.len(), 1);
        frame(&mut finder, vec![Event::Key { key: Key::Backspace, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        frame(&mut finder, vec![]);
        assert_eq!(finder.query, "");

        match frame(&mut finder, cmd(Key::Num2)) {
            Some(FinderAction::Open(p)) => assert_eq!(p, PathBuf::from("/x/beta.pdf")),
            _ => panic!("⌘2 opens the second row"),
        }

        finder.show_scope(Scope::Recent, &store, &ctx);
        frame(&mut finder, vec![]);
        assert!(matches!(frame(&mut finder, cmd(Key::O)), Some(FinderAction::Browse)));
        assert!(!finder.open);
    }

    #[test]
    #[ignore]
    fn spotlight_finds_pdfs() {
        let t = std::time::Instant::now();
        let found = find_pdfs().unwrap();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        println!("no access: {:?}", found.denied);
        let items: Vec<Candidate> = found.paths.into_iter().map(|p| Candidate::new(p, None)).collect();
        let q = Query::new("rep");
        let t = std::time::Instant::now();
        let hits = items.iter().filter(|it| it.score(&q).is_some()).count();
        let rank_ms = t.elapsed().as_secs_f64() * 1e3;
        println!("{} PDFs found in {ms:.0} ms; scoring all for \"rep\" took {rank_ms:.2} ms ({hits} matches)", items.len());
        assert!(!items.is_empty());
    }
}
