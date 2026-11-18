//! Recently opened files: where you were, and your markers, per file.
//!
//! Stored as one small tab-separated text file in the platform's app-data
//! folder (`~/Library/Application Support/Bookmark/recent.tsv` on macOS):
//!
//! ```text
//! path <TAB> opened (unix secs) <TAB> page <TAB> page count <TAB> markers ("0:12:40.5,3:80:0")
//! ```
//! No serialization crates needed, and it stays readable by hand.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align, Frame, Id, Key, Layout, Margin, RichText, Sense, Stroke, TextEdit, vec2};

use crate::icons::{self, Icon};
use crate::keys::key_cap;
use crate::theme;
use crate::widgets::{backdrop, icon_button, modal_frame};

const MAX_ENTRIES: usize = 60;

/// A position in a document: page index and offset from the page top, in points.
pub type Pos = (usize, f32);
pub type Markers = [Option<Pos>; 10];

#[derive(Clone, Debug)]
pub struct Recent {
    pub path: PathBuf,
    pub opened: u64,
    pub page: usize,
    pub pages: usize,
    pub markers: Markers,
}

#[derive(Default)]
pub struct RecentStore {
    pub entries: Vec<Recent>,
    file: Option<PathBuf>,
    dirty: bool,
}

pub fn data_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("BOOKMARK_DATA_DIR") {
        return Some(d.into());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "macos") {
        home.map(|h| h.join("Library/Application Support/Bookmark"))
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Bookmark"))
    } else {
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or(home.map(|h| h.join(".local/share"))).map(|d| d.join("bookmark"))
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl RecentStore {
    pub fn load() -> Self {
        let file = data_dir().map(|d| d.join("recent.tsv"));
        let entries = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).map(|s| s.lines().filter_map(parse).collect()).unwrap_or_default();
        Self { entries, file, dirty: false }
    }

    pub fn get(&self, path: &Path) -> Option<&Recent> {
        self.entries.iter().find(|e| e.path == path)
    }

    /// Record that `path` was just opened, moving it to the top.
    pub fn touch(&mut self, path: &Path, pages: usize) {
        let mut entry = match self.entries.iter().position(|e| e.path == path) {
            Some(i) => self.entries.remove(i),
            None => Recent { path: path.to_owned(), opened: 0, page: 0, pages, markers: [None; 10] },
        };
        entry.opened = now();
        entry.pages = pages;
        self.entries.insert(0, entry);
        self.entries.truncate(MAX_ENTRIES);
        self.dirty = true;
    }

    /// Remember the reading position and markers of an open document.
    pub fn update(&mut self, path: &Path, page: usize, markers: &Markers) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.path == path)
            && (e.page != page || e.markers != *markers)
        {
            e.page = page;
            e.markers = *markers;
            self.dirty = true;
        }
    }

    pub fn remove(&mut self, path: &Path) {
        self.entries.retain(|e| e.path != path);
        self.dirty = true;
    }

    /// Write to disk if anything changed (atomic: temp file + rename).
    pub fn save(&mut self) {
        let Some(file) = &self.file else { return };
        if !self.dirty {
            return;
        }
        let mut out = String::new();
        for e in &self.entries {
            let p = e.path.to_string_lossy();
            if p.contains(['\t', '\n']) {
                continue;
            }
            let markers: Vec<String> =
                e.markers.iter().enumerate().filter_map(|(i, m)| m.map(|(pg, off)| format!("{i}:{pg}:{off:.1}"))).collect();
            out.push_str(&format!("{p}\t{}\t{}\t{}\t{}\n", e.opened, e.page, e.pages, markers.join(",")));
        }
        let ok = file.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && {
            let tmp = file.with_extension("tmp");
            std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, file).is_ok()
        };
        if ok {
            self.dirty = false;
        }
    }
}

fn parse(line: &str) -> Option<Recent> {
    let mut f = line.split('\t');
    let path = PathBuf::from(f.next()?);
    let opened = f.next()?.parse().ok()?;
    let page = f.next()?.parse().ok()?;
    let pages = f.next()?.parse().ok()?;
    let mut markers = [None; 10];
    for m in f.next().unwrap_or("").split(',').filter(|m| !m.is_empty()) {
        let mut parts = m.split(':');
        let (Some(i), Some(pg), Some(off)) = (parts.next(), parts.next(), parts.next()) else { continue };
        if let (Ok(i), Ok(pg), Ok(off)) = (i.parse::<usize>(), pg.parse(), off.parse()) && i < 10 {
            markers[i] = Some((pg, off));
        }
    }
    Some(Recent { path, opened, page, pages, markers })
}

/// "just now", "12 min ago", "yesterday", "2026-03-14".
pub fn ago(then: u64, now: u64) -> String {
    let s = now.saturating_sub(then);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        86_400..172_800 => "yesterday".into(),
        172_800..604_800 => format!("{} days ago", s / 86_400),
        _ => {
            let (y, m, d) = civil_from_days((then / 86_400) as i64);
            format!("{y}-{m:02}-{d:02}")
        }
    }
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

// ------------------------------------------------------------------ dialog

#[derive(Default)]
pub struct RecentDialog {
    pub open: bool,
    filter: String,
    selected: usize,
    focus_filter: bool,
    /// Bring the selected row into view (only after keyboard moves, so mouse scrolling isn't fought).
    reveal_selected: bool,
    /// Files that no longer exist, checked once when the dialog opens rather than every frame.
    missing: Vec<PathBuf>,
}

pub enum RecentAction {
    Open(PathBuf),
    Remove(PathBuf),
}

impl RecentDialog {
    pub fn show_dialog(&mut self, store: &RecentStore) {
        self.open = true;
        self.filter.clear();
        self.selected = 0;
        self.focus_filter = true;
        self.missing = store.entries.iter().filter(|e| !e.path.exists()).map(|e| e.path.clone()).collect();
    }

    /// `open_now`: paths already open in tabs (marked in the list).
    pub fn show(&mut self, ctx: &egui::Context, store: &RecentStore, open_now: &[&Path]) -> Option<RecentAction> {
        if !self.open {
            return None;
        }
        let p = theme::palette(ctx);
        let filter = self.filter.trim().to_lowercase();
        let list: Vec<&Recent> =
            store.entries.iter().filter(|e| filter.is_empty() || e.path.to_string_lossy().to_lowercase().contains(&filter)).collect();
        self.selected = self.selected.min(list.len().saturating_sub(1));

        // Keyboard: ↑/↓ or the diamond (^E/^X), Enter opens, ^Y / ⌘⌫ forgets, Esc closes.
        let mut action = None;
        let mut close = false;
        ctx.input_mut(|i| {
            let up = i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) || i.consume_key(egui::Modifiers::CTRL, Key::E);
            let down = i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) || i.consume_key(egui::Modifiers::CTRL, Key::X);
            if up {
                self.selected = self.selected.saturating_sub(1);
            }
            if down && self.selected + 1 < list.len() {
                self.selected += 1;
            }
            self.reveal_selected |= up || down;
            if i.consume_key(egui::Modifiers::NONE, Key::Enter)
                && let Some(e) = list.get(self.selected)
            {
                action = Some(RecentAction::Open(e.path.clone()));
            }
            if (i.consume_key(egui::Modifiers::CTRL, Key::Y) || i.consume_key(egui::Modifiers::COMMAND, Key::Backspace))
                && let Some(e) = list.get(self.selected)
            {
                action = Some(RecentAction::Remove(e.path.clone()));
            }
            close |= i.consume_key(egui::Modifiers::NONE, Key::Escape);
        });

        let now = now();

        let resp = egui::Modal::new(Id::unique("recent")).frame(modal_frame(&p, 10)).backdrop_color(backdrop(&p)).show(ctx, |ui| {
            ui.set_width(560.0);
            // Search row
            Frame::new().inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 22.0), Layout::left_to_right(Align::Center), |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
                    icons::paint(ui.painter(), Icon::Search, r, p.muted);
                    ui.add_space(4.0);
                    let edit = ui.add(
                        TextEdit::singleline(&mut self.filter)
                            .hint_text(RichText::new("Recent files").color(p.faint))
                            .font(theme::mono(13.0))
                            .frame(Frame::NONE)
                            .desired_width(ui.available_width() - 30.0),
                    );
                    if std::mem::take(&mut self.focus_filter) {
                        edit.request_focus();
                    }
                    if edit.changed() {
                        self.selected = 0;
                    }
                    if icon_button(ui, Icon::Close, "Close  esc").clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(4.0);
            ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, p.border));
            ui.add_space(6.0);

            if list.is_empty() {
                ui.add_space(24.0);
                ui.vertical_centered(|ui| {
                    let msg = if store.entries.is_empty() { "No recent files yet" } else { "No matches" };
                    ui.label(RichText::new(msg).color(p.faint));
                });
                ui.add_space(24.0);
            }

            egui::ScrollArea::vertical().max_height(380.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for (n, e) in list.iter().enumerate() {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
                    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                        self.selected = n;
                    }
                    if resp.clicked() {
                        action = Some(RecentAction::Open(e.path.clone()));
                    }
                    let sel = n == self.selected;
                    if sel {
                        ui.painter().rect_filled(rect, 8, p.selected);
                        if std::mem::take(&mut self.reveal_selected) {
                            ui.scroll_to_rect(rect, None);
                        }
                    }
                    let exists = !self.missing.contains(&e.path);
                    let name = e.path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    let dir = e.path.parent().map(tilde).unwrap_or_default();

                    let icon = icons::square(egui::pos2(rect.min.x + 20.0, rect.center().y), 16.0);
                    icons::paint(ui.painter(), Icon::Document, icon, if sel { p.text } else { p.muted });

                    let x = rect.min.x + 38.0;
                    let name_color = if !exists { p.faint } else if sel { p.text } else { p.text.gamma_multiply(0.9) };
                    let right_w = 150.0;
                    let clip = egui::Rect::from_min_max(egui::pos2(x, rect.min.y), egui::pos2(rect.max.x - right_w, rect.max.y));
                    let font = if sel { theme::medium(12.5) } else { theme::mono(12.5) };
                    ui.painter().with_clip_rect(clip).text(egui::pos2(x, rect.center().y - 8.0), egui::Align2::LEFT_CENTER, name, font, name_color);
                    ui.painter().with_clip_rect(clip).text(egui::pos2(x, rect.center().y + 9.0), egui::Align2::LEFT_CENTER, dir, theme::mono(10.5), p.faint);

                    let rx = rect.max.x - 12.0;
                    let status = if !exists {
                        ("missing".to_owned(), p.danger)
                    } else if open_now.contains(&e.path.as_path()) {
                        ("open".to_owned(), p.accent)
                    } else {
                        (ago(e.opened, now), p.muted)
                    };
                    ui.painter().text(egui::pos2(rx, rect.center().y - 8.0), egui::Align2::RIGHT_CENTER, status.0, theme::mono(11.0), status.1);
                    if e.pages > 0 {
                        ui.painter().text(
                            egui::pos2(rx, rect.center().y + 9.0),
                            egui::Align2::RIGHT_CENTER,
                            format!("p. {} / {}", e.page + 1, e.pages),
                            theme::mono(10.5),
                            p.faint,
                        );
                    }
                }
            });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.add_space(6.0);
                for (k, what) in [("↑↓", "select"), ("^E ^X", ""), ("↵", "open"), ("^Y", "forget"), ("esc", "close")] {
                    key_cap(ui, &p, k);
                    if !what.is_empty() {
                        ui.label(RichText::new(what).font(theme::mono(11.0)).color(p.faint));
                        ui.add_space(6.0);
                    }
                }
            });
        });
        if close || resp.should_close() || matches!(action, Some(RecentAction::Open(_))) {
            self.open = false;
        }
        action
    }
}

/// `/Users/me/Documents` → `~/Documents`.
fn tilde(p: &Path) -> String {
    let s = p.display().to_string();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && s.starts_with(&h) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_line() {
        let mut m = [None; 10];
        m[0] = Some((12, 40.5));
        m[3] = Some((80, 0.0));
        let e = Recent { path: "/a/b.pdf".into(), opened: 1_700_000_000, page: 7, pages: 99, markers: m };
        let line = format!("/a/b.pdf\t{}\t7\t99\t0:12:40.5,3:80:0.0", e.opened);
        let back = parse(&line).unwrap();
        assert_eq!(back.page, 7);
        assert_eq!(back.pages, 99);
        assert_eq!(back.markers, m);
    }

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
        assert_eq!(ago(100, 130), "just now");
        assert_eq!(ago(0, 3 * 3600), "3 h ago");
    }
}
