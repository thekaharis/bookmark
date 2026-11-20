//! Searching the document's text: a small bar floating at the top of the
//! canvas, with matches marked on the pages.
//!
//! ```text
//!              ╭ ⌕ transformer        3 / 41 │ ˄ ˅ ✕ ╮
//! ```
//!
//! The worker searches page by page, starting at the page being read and
//! wrapping around, and only when it has nothing to render; matches stream
//! in and are kept in document order. Typing restarts the search (after a
//! short pause); Enter / Shift+Enter (or ^L, ⌘G / ⌘⇧G) step through matches.

use bookmark_core::{Hit, Quad};
use eframe::egui::{self, Align2, Color32, Frame, Id, Key, Order, Rect, RichText, Shape, Stroke, TextEdit, Ui, pos2, vec2};

use crate::icons::{self, Icon};
use crate::keys::Cmd;
use crate::markup::PageGeom;
use crate::theme::{self, Palette};
use crate::widgets;
use crate::worker::{DocId, Worker};

/// Pause after typing before searching, so each keystroke doesn't start a search.
const TYPE_PAUSE: f64 = 0.15;
/// Matches kept in all, so searching a huge document for "e" stays bounded.
const MAX_HITS: usize = 20_000;

pub struct Match {
    pub page: usize,
    pub quads: Vec<Quad>,
}

impl Match {
    /// Reading order: page, then line (top), then left to right.
    fn key(&self) -> (usize, i32, i32) {
        let q = self.quads.first().map_or([(0.0, 0.0); 4], |q| *q);
        (self.page, (q[0].1 / 2.0).round() as i32, q[0].0 as i32)
    }

    /// Top and bottom in page space.
    pub fn span(&self) -> (f32, f32) {
        let ys = self.quads.iter().flat_map(|q| q.iter().map(|p| p.1));
        let (lo, hi) = ys.fold((f32::MAX, f32::MIN), |(lo, hi), y| (lo.min(y), hi.max(y)));
        (lo, hi)
    }
}

/// What the bar wants the viewer to do.
pub enum Action {
    /// Show this match (it's now the current one).
    Show(usize),
    Close,
}

#[derive(Default)]
pub struct Search {
    pub open: bool,
    pub query: String,
    focus: bool,
    /// The search running or finished: its document, generation and needle.
    doc: Option<DocId>,
    generation: u64,
    searched_for: String,
    /// When the query last changed (a search starts after a pause).
    typed_at: Option<f64>,
    pub matches: Vec<Match>,
    pub current: Option<usize>,
    /// Step to the first match after the reading position once matches arrive.
    jump_pending: Option<isize>,
    searched: usize,
    total: usize,
    done: bool,
}

impl Search {
    /// Open the bar and put the cursor in it, optionally searching for `text`.
    pub fn show(&mut self, text: Option<&str>) {
        self.open = true;
        self.focus = true;
        if let Some(t) = text {
            self.query = t.to_owned();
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

    /// Matches from the worker.
    pub fn arrived(&mut self, doc: DocId, generation: u64, hits: Vec<(usize, Vec<Hit>)>, searched: usize, done: bool) {
        if Some(doc) != self.doc || generation != self.generation {
            return; // an older search
        }
        let current = self.current.map(|i| self.matches[i].key());
        for (page, page_hits) in hits {
            let room = MAX_HITS.saturating_sub(self.matches.len());
            self.matches.extend(page_hits.into_iter().take(room).map(|quads| Match { page, quads }));
        }
        self.matches.sort_by_key(Match::key);
        // Keep pointing at the same match after new ones are slotted in before it.
        self.current = current.and_then(|k| self.matches.iter().position(|m| m.key() == k));
        self.searched = searched;
        self.done = done;
    }

    /// Start a search of `doc` if the query changed (after a pause) or the tab did.
    /// `pages`: the page count; `at`: the page being read.
    pub fn tick(&mut self, now: f64, worker: &Worker, doc: Option<(DocId, usize, usize)>, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let Some((doc, pages, at)) = doc else { return };
        let query = self.query.trim();
        let changed = query != self.searched_for || Some(doc) != self.doc;
        if !changed {
            return;
        }
        if let Some(t) = self.typed_at {
            let wait = TYPE_PAUSE - (now - t);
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
        (self.searched, self.total, self.done) = (0, pages, query.is_empty());
        if query.is_empty() {
            worker.stop_search();
        } else {
            worker.search(doc, self.generation, query, at, pages);
            self.jump_pending = Some(1);
        }
    }

    /// Step to the next (`dir` 1) or previous (-1) match. From no current
    /// match, start at the reading position (`at`: page and offset).
    pub fn step(&mut self, dir: isize, at: (usize, f32)) -> Option<Action> {
        if self.matches.is_empty() {
            if !self.done {
                self.jump_pending = Some(dir); // as soon as there is one
            }
            return None;
        }
        let n = self.matches.len();
        let i = match self.current {
            Some(i) => (i as isize + dir).rem_euclid(n as isize) as usize,
            None => {
                let here = (at.0, (at.1 / 2.0).round() as i32, i32::MIN);
                let after = self.matches.iter().position(|m| m.key() >= here);
                match (dir > 0, after) {
                    (true, Some(i)) => i,
                    (true, None) => 0,
                    (false, Some(i)) => (i + n - 1) % n,
                    (false, None) => n - 1,
                }
            }
        };
        self.current = Some(i);
        self.jump_pending = None;
        Some(Action::Show(i))
    }

    /// A step waiting for the first matches, now that they're here.
    pub fn pending_step(&mut self, at: (usize, f32)) -> Option<Action> {
        let dir = self.jump_pending?;
        if self.matches.is_empty() {
            return None;
        }
        self.step(dir, at)
    }

    /// The bar, centred at the top of the canvas.
    pub fn bar(&mut self, ctx: &egui::Context, p: &Palette, canvas: Rect, at: (usize, f32)) -> Option<Action> {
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
                        let (r, _) = ui.allocate_exact_size(vec2(16.0, 26.0), egui::Sense::hover());
                        icons::paint(ui.painter(), Icon::Search, icons::square(r.center(), 14.0), p.muted);
                        let field = ui.add(
                            TextEdit::singleline(&mut self.query)
                                .id_salt("search-field")
                                .hint_text(RichText::new("Search the document").color(p.faint))
                                .font(theme::mono(12.5))
                                .frame(Frame::NONE)
                                .align(Align2::LEFT_CENTER)
                                .desired_width(230.0),
                        );
                        if std::mem::take(&mut self.focus) {
                            field.request_focus();
                            select_all(ui, field.id, &self.query);
                        }
                        if field.changed() {
                            self.typed_at = Some(ui.input(|i| i.time));
                        }
                        // Enter / Shift+Enter step through matches (and keep the cursor here); Esc closes.
                        let (enter, shift, esc) = ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift, i.key_pressed(Key::Escape)));
                        if field.lost_focus() && esc {
                            action = Some(Action::Close);
                        } else if field.lost_focus() && enter {
                            action = self.step(if shift { -1 } else { 1 }, at);
                            field.request_focus();
                        }
                        self.count(ui, p);
                        widgets::vsep(ui);
                        let busy = self.matches.is_empty();
                        ui.add_enabled_ui(!busy, |ui| {
                            if widgets::cmd_button(ui, Icon::ChevronUp, "Previous match", Cmd::FindPrev, false).clicked() {
                                action = self.step(-1, at);
                            }
                            if widgets::cmd_button(ui, Icon::ChevronDown, "Next match", Cmd::FindNext, false).clicked() {
                                action = self.step(1, at);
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

    /// "3 / 41", "41 so far…", "No matches".
    fn count(&self, ui: &mut Ui, p: &Palette) {
        let (text, color) = if self.searched_for.is_empty() {
            (String::new(), p.faint)
        } else if self.matches.is_empty() && self.done {
            ("No matches".to_owned(), p.danger)
        } else {
            let n = self.matches.len();
            let more = if self.done { "" } else { "+" };
            match self.current {
                Some(i) => (format!("{} / {n}{more}", i + 1), p.muted),
                None if n > 0 => (format!("{n}{more} found"), p.muted),
                None => (String::new(), p.muted),
            }
        };
        let w = 92.0;
        let (r, _) = ui.allocate_exact_size(vec2(w, 26.0), egui::Sense::hover());
        if !self.done && !self.searched_for.is_empty() {
            // Progress as a thin line under the count.
            let frac = self.searched as f32 / self.total.max(1) as f32;
            let y = r.max.y - 3.0;
            ui.painter().hline(r.min.x..=r.max.x, y, Stroke::new(1.5, p.border));
            ui.painter().hline(r.min.x..=r.min.x + r.width() * frac, y, Stroke::new(1.5, p.accent));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
        }
        if !text.is_empty() {
            ui.painter().text(pos2(r.max.x - 4.0, r.center().y), Align2::RIGHT_CENTER, text, theme::mono(11.5), color);
        }
    }

    /// Mark the matches on the visible pages.
    pub fn paint(&self, ui: &Ui, pages: &[PageGeom], doc: DocId) {
        if !self.open || self.doc != Some(doc) || self.matches.is_empty() {
            return;
        }
        let (Some(first), Some(last)) = (pages.first().map(|g| g.page), pages.last().map(|g| g.page)) else { return };
        let start = self.matches.partition_point(|m| m.page < first);
        let fill = Color32::from_rgba_unmultiplied(255, 196, 40, 80);
        let current_fill = Color32::from_rgba_unmultiplied(255, 140, 0, 120);
        let painter = ui.painter();
        for (i, m) in self.matches.iter().enumerate().skip(start).take_while(|(_, m)| m.page <= last) {
            let Some(g) = pages.iter().find(|g| g.page == m.page) else { continue };
            let on = self.current == Some(i);
            for q in &m.quads {
                let r = g.rect_to_screen(crate::markup::bbox(q)).expand(1.0);
                painter.rect_filled(r, 2.0, if on { current_fill } else { fill });
                if on {
                    painter.add(Shape::rect_stroke(r.expand(1.0), 3.0, Stroke::new(1.5, Color32::from_rgb(235, 120, 0)), egui::StrokeKind::Outside));
                }
            }
        }
    }
}

/// Select all of a text field's contents, so typing replaces the old query.
fn select_all(ui: &Ui, id: Id, text: &str) {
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
        let mut s = Search { open: true, doc: Some(1), generation: 3, searched_for: "fox".into(), total: 10, ..Default::default() };
        s.arrived(1, 3, vec![(5, vec![hit(300.0, 100.0), hit(72.0, 100.0)])], 6, false);
        s
    }

    #[test]
    fn matches_stay_in_reading_order_as_they_stream_in() {
        let mut s = searching();
        assert_eq!(s.step(1, (5, 50.0)).map(|_| s.current), Some(Some(0)), "the first match below the reading position");
        // Pages before the start page arrive later (the search wraps around).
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
