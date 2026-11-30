//! In-document text search: a compact bar floating at the top of the canvas,
//! with matches highlighted across visible pages.
//!
//! ```text
//!              ╭ ⌕ transformer        3 / 41 │ ˄ ˅ ✕ ╮
//! ```
//!
//! The render worker searches page by page (starting at the current reading
//! page and wrapping around) only when idle from rendering. Matches stream in
//! and stay sorted in reading order.

use bookmark_core::{Hit, Quad, quad_bounds};
use eframe::egui::{self, Align2, Color32, Frame, Id, Key, Order, Rect, RichText, Shape, Stroke, TextEdit, Ui, pos2, vec2};

use crate::icons::{self, Icon};
use crate::keys::Cmd;
use crate::markup::PageGeom;
use crate::theme::{self, Palette};
use crate::widgets;
use crate::worker::{DocId, Worker};

/// Debounce pause after typing before dispatching a background search.
const TYPE_DEBOUNCE_SECS: f64 = 0.15;
/// Cap total stored matches so searching a huge book for "e" stays bounded.
const MAX_TOTAL_HITS: usize = 20_000;

pub struct Match {
    pub page: usize,
    pub quads: Vec<Quad>,
}

impl Match {
    /// Reading order sort key: `(page, line_y, left_x)`.
    fn sort_key(&self) -> (usize, i32, i32) {
        let first = self.quads.first().map_or([(0.0, 0.0); 4], |q| *q);
        (self.page, (first[0].1 / 2.0).round() as i32, first[0].0 as i32)
    }

    /// Vertical `(top, bottom)` span of this match in page space.
    pub fn span(&self) -> (f32, f32) {
        let ys = self.quads.iter().flat_map(|q| q.iter().map(|pt| pt.1));
        ys.fold((f32::MAX, f32::MIN), |(lo, hi), y| (lo.min(y), hi.max(y)))
    }
}

/// Action requested by the search bar for the viewer to perform.
pub enum Action {
    /// Scroll to show match at this index (now the active match).
    Show(usize),
    Close,
}

#[derive(Default)]
pub struct Search {
    pub open: bool,
    pub query: String,
    needs_focus: bool,
    /// Document, generation, and needle of the active/completed search.
    doc: Option<DocId>,
    generation: u64,
    searched_for: String,
    /// Timestamp of the latest keystroke (search starts after [`TYPE_DEBOUNCE_SECS`]).
    typed_at: Option<f64>,
    pub matches: Vec<Match>,
    pub current: Option<usize>,
    /// Deferred step direction (`+1` / `-1`) waiting for the first matches to arrive.
    pending_step: Option<isize>,
    pages_searched: usize,
    total_pages: usize,
    done: bool,
}

impl Search {
    /// Open and focus the search bar, optionally pre-filling `initial_query`.
    pub fn show(&mut self, initial_query: Option<&str>) {
        self.open = true;
        self.needs_focus = true;
        if let Some(text) = initial_query {
            self.query = text.to_owned();
            self.typed_at = Some(f64::MIN);
        }
    }

    pub fn close(&mut self, worker: &Worker) {
        self.open = false;
        self.matches.clear();
        self.current = None;
        self.doc = None;
        self.searched_for.clear();
        worker.stop_search();
    }

    /// Merge a batch of hits streamed back from the worker.
    pub fn arrived(&mut self, doc: DocId, generation: u64, hits: Vec<(usize, Vec<Hit>)>, searched: usize, done: bool) {
        if Some(doc) != self.doc || generation != self.generation {
            return; // discard results from a superseded search
        }
        let prev_key = self.current.map(|idx| self.matches[idx].sort_key());
        for (page, page_hits) in hits {
            let remaining = MAX_TOTAL_HITS.saturating_sub(self.matches.len());
            self.matches.extend(page_hits.into_iter().take(remaining).map(|quads| Match { page, quads }));
        }
        self.matches.sort_by_key(Match::sort_key);
        // Keep tracking the same logical match even if earlier pages arrived later.
        self.current = prev_key.and_then(|key| self.matches.iter().position(|m| m.sort_key() == key));
        self.pages_searched = searched;
        self.done = done;
    }

    /// Launch or restart the worker search when the query or active tab changes.
    /// `active_doc`: `Some((doc_id, page_count, current_page))`.
    pub fn tick(&mut self, now: f64, worker: &Worker, active_doc: Option<(DocId, usize, usize)>, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let Some((doc, page_count, start_page)) = active_doc else { return };
        let query = self.query.trim();
        let needs_restart = query != self.searched_for || Some(doc) != self.doc;
        if !needs_restart {
            return;
        }
        if let Some(typed_at) = self.typed_at {
            let wait = TYPE_DEBOUNCE_SECS - (now - typed_at);
            if wait > 0.0 {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
                return;
            }
        }
        self.typed_at = None;
        self.generation += 1;
        self.doc = Some(doc);
        self.searched_for = query.to_owned();
        self.matches.clear();
        self.current = None;
        self.pages_searched = 0;
        self.total_pages = page_count;
        self.done = query.is_empty();
        if query.is_empty() {
            worker.stop_search();
        } else {
            worker.search(doc, self.generation, query, start_page, page_count);
            self.pending_step = Some(1);
        }
    }

    /// Step to the next (`dir = 1`) or previous (`dir = -1`) match.
    /// When no match is active yet, starts from `reading_pos` (`(page, offset_pt)`).
    pub fn step(&mut self, dir: isize, reading_pos: (usize, f32)) -> Option<Action> {
        if self.matches.is_empty() {
            if !self.done {
                self.pending_step = Some(dir);
            }
            return None;
        }
        let count = self.matches.len();
        let next_idx = match self.current {
            Some(idx) => (idx as isize + dir).rem_euclid(count as isize) as usize,
            None => {
                let cursor_key = (reading_pos.0, (reading_pos.1 / 2.0).round() as i32, i32::MIN);
                let first_after = self.matches.iter().position(|m| m.sort_key() >= cursor_key);
                match (dir > 0, first_after) {
                    (true, Some(idx)) => idx,
                    (true, None) => 0,
                    (false, Some(idx)) => (idx + count - 1) % count,
                    (false, None) => count - 1,
                }
            }
        };
        self.current = Some(next_idx);
        self.pending_step = None;
        Some(Action::Show(next_idx))
    }

    /// Execute a deferred step once the first matches have arrived.
    pub fn pending_step(&mut self, reading_pos: (usize, f32)) -> Option<Action> {
        let dir = self.pending_step?;
        if self.matches.is_empty() {
            return None;
        }
        self.step(dir, reading_pos)
    }

    /// Draw the floating search bar centered near the top of `canvas`.
    pub fn bar(&mut self, ctx: &egui::Context, p: &Palette, canvas: Rect, reading_pos: (usize, f32)) -> Option<Action> {
        if !self.open {
            return None;
        }
        let mut action = None;
        egui::Area::new(Id::unique("search-bar"))
            .order(Order::Middle)
            .pivot(Align2::CENTER_TOP)
            .fixed_pos(pos2(canvas.center().x, canvas.min.y + 12.0))
            .show(ctx, |ui| {
                widgets::floating_frame(p).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let (icon_rect, _) = ui.allocate_exact_size(vec2(16.0, 26.0), egui::Sense::hover());
                        icons::paint(ui.painter(), Icon::Search, icons::square(icon_rect.center(), 14.0), p.muted);

                        let field = ui.add(
                            TextEdit::singleline(&mut self.query)
                                .id_salt("search-field")
                                .hint_text(RichText::new("Search the document").color(p.faint))
                                .font(theme::mono(12.5))
                                .frame(Frame::NONE)
                                .align(Align2::LEFT_CENTER)
                                .desired_width(230.0),
                        );
                        if std::mem::take(&mut self.needs_focus) {
                            field.request_focus();
                            select_all_text(ui, field.id, &self.query);
                        }
                        if field.changed() {
                            self.typed_at = Some(ui.input(|i| i.time));
                        }

                        let (enter, shift, esc) = ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift, i.key_pressed(Key::Escape)));
                        if field.lost_focus() && esc {
                            action = Some(Action::Close);
                        } else if field.lost_focus() && enter {
                            action = self.step(if shift { -1 } else { 1 }, reading_pos);
                            field.request_focus();
                        }

                        self.draw_match_counter(ui, p);
                        widgets::vertical_separator(ui);
                        ui.add_enabled_ui(!self.matches.is_empty(), |ui| {
                            if widgets::cmd_button(ui, Icon::ChevronUp, "Previous match", Cmd::FindPrev, false).clicked() {
                                action = self.step(-1, reading_pos);
                            }
                            if widgets::cmd_button(ui, Icon::ChevronDown, "Next match", Cmd::FindNext, false).clicked() {
                                action = self.step(1, reading_pos);
                            }
                        });
                        if widgets::icon_button(ui, Icon::Close, "Close  esc").clicked() {
                            action = Some(Action::Close);
                        }
                    });
                });
            });
        action
    }

    /// Match count ("3 / 41", "41+ found", "No matches") plus a subtle progress underline.
    fn draw_match_counter(&self, ui: &mut Ui, p: &Palette) {
        let (text, color) = if self.searched_for.is_empty() {
            (String::new(), p.faint)
        } else if self.matches.is_empty() && self.done {
            ("No matches".to_owned(), p.danger)
        } else {
            let count = self.matches.len();
            let plus = if self.done { "" } else { "+" };
            match self.current {
                Some(idx) => (format!("{} / {count}{plus}", idx + 1), p.muted),
                None if count > 0 => (format!("{count}{plus} found"), p.muted),
                None => (String::new(), p.muted),
            }
        };

        let (rect, _) = ui.allocate_exact_size(vec2(92.0, 26.0), egui::Sense::hover());
        if !self.done && !self.searched_for.is_empty() {
            let progress = self.pages_searched as f32 / self.total_pages.max(1) as f32;
            let bar_y = rect.max.y - 3.0;
            ui.painter().hline(rect.min.x..=rect.max.x, bar_y, Stroke::new(1.5, p.border));
            ui.painter().hline(rect.min.x..=rect.min.x + rect.width() * progress, bar_y, Stroke::new(1.5, p.accent));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
        }
        if !text.is_empty() {
            ui.painter().text(pos2(rect.max.x - 4.0, rect.center().y), Align2::RIGHT_CENTER, text, theme::mono(11.5), color);
        }
    }

    /// Paint search-match highlights on the currently visible pages.
    pub fn paint(&self, ui: &Ui, pages: &[PageGeom], doc: DocId) {
        if !self.open || self.doc != Some(doc) || self.matches.is_empty() {
            return;
        }
        let (Some(first_page), Some(last_page)) = (pages.first().map(|g| g.page), pages.last().map(|g| g.page)) else {
            return;
        };
        let start = self.matches.partition_point(|m| m.page < first_page);
        let normal_fill = Color32::from_rgba_unmultiplied(255, 196, 40, 80);
        let current_fill = Color32::from_rgba_unmultiplied(255, 140, 0, 120);
        let painter = ui.painter();

        for (idx, m) in self.matches.iter().enumerate().skip(start).take_while(|(_, m)| m.page <= last_page) {
            let Some(geom) = pages.iter().find(|g| g.page == m.page) else { continue };
            let is_current = self.current == Some(idx);
            for quad in &m.quads {
                let rect = geom.rect_to_screen(quad_bounds(quad)).expand(1.0);
                painter.rect_filled(rect, 2.0, if is_current { current_fill } else { normal_fill });
                if is_current {
                    painter.add(Shape::rect_stroke(
                        rect.expand(1.0),
                        3.0,
                        Stroke::new(1.5, Color32::from_rgb(235, 120, 0)),
                        egui::StrokeKind::Outside,
                    ));
                }
            }
        }
    }
}

/// Select all characters inside a `TextEdit` so typing immediately replaces the previous query.
fn select_all_text(ui: &Ui, id: Id, text: &str) {
    if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) {
        let range = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(text.chars().count()));
        state.cursor.set_char_range(Some(range));
        state.store(ui.ctx(), id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(x: f32, y: f32) -> Hit {
        vec![[(x, y), (x + 20.0, y), (x, y + 10.0), (x + 20.0, y + 10.0)]]
    }

    fn searching() -> Search {
        let mut s = Search { open: true, doc: Some(1), generation: 3, searched_for: "fox".into(), total_pages: 10, ..Default::default() };
        s.arrived(1, 3, vec![(5, vec![hit(300.0, 100.0), hit(72.0, 100.0)])], 6, false);
        s
    }

    #[test]
    fn matches_stay_in_reading_order_as_they_stream_in() {
        let mut s = searching();
        assert_eq!(s.step(1, (5, 50.0)).map(|_| s.current), Some(Some(0)), "the first match below the reading position");
        s.arrived(1, 3, vec![(1, vec![hit(72.0, 400.0)])], 10, true);
        assert_eq!(s.matches.iter().map(|m| m.page).collect::<Vec<_>>(), vec![1, 5, 5]);
        assert_eq!(s.current, Some(1), "still the same match");
        assert_eq!(s.matches[1].quads[0][0].0, 72.0, "left before right on a line");
        s.arrived(1, 2, vec![(9, vec![hit(0.0, 0.0)])], 10, true);
        assert_eq!(s.matches.len(), 3, "answers to an older search are ignored");
    }

    #[test]
    fn stepping_wraps_around() {
        let mut s = searching();
        s.step(1, (9, 0.0));
        assert_eq!(s.current, Some(0), "past the last match, next wraps to the first");
        s.step(-1, (0, 0.0));
        assert_eq!(s.current, Some(1));
        let mut s = searching();
        s.step(-1, (0, 0.0));
        assert_eq!(s.current, Some(1), "previous from the top goes to the last");
    }
}
