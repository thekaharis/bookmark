//! The Preferences window (`⌘,` or `^O P`): a friendly UI over the TOML config files.
//!
//! ```text
//! ╭──────────────┬───────────────────────────────────────────────╮
//! │ ◐ Appearance │ Appearance                                 ✕  │
//! │ ◍ Themes     │ THEME                                         │
//! │ ▤ Viewing    │ ╭───────────────────────────────────────────╮ │
//! │ ✎ Markup     │ │ Appearance          [System|Light|Dark]   │ │
//! │ ▭ Files      │ │ Light theme  [card] [card] [card]         │ │
//! │ ⌨ Shortcuts  │ ╰───────────────────────────────────────────╯ │
//! ╰──────────────┴───────────────────────────────────────────────╯
//! ```
//!
//! Controls mutate the in-memory [`Config`] directly and emit [`Change`] values;
//! the viewer applies them immediately and debounces writing to disk so dragging
//! a color picker doesn't rewrite files every frame.

mod layout;
mod pages;
mod shortcuts;
mod themes;

use eframe::egui::{self, Align, Align2, Color32, CornerRadius, CursorIcon, Id, Layout, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};

use crate::config::Config;
use crate::icons::{self, Icon};
use crate::keys::{Chord, Cmd};
use crate::theme::{self, Palette};
use crate::updater::UpdateState;
use crate::widgets;

use layout::RADIUS_ROW;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Section {
    Appearance,
    Themes,
    Viewing,
    Markup,
    Files,
    Shortcuts,
    Updates,
}

impl Section {
    const ALL: [Section; 7] = [
        Section::Appearance,
        Section::Themes,
        Section::Viewing,
        Section::Markup,
        Section::Files,
        Section::Shortcuts,
        Section::Updates,
    ];

    fn title(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Themes => "Themes",
            Section::Viewing => "Viewing",
            Section::Markup => "Markup",
            Section::Files => "Files",
            Section::Shortcuts => "Shortcuts",
            Section::Updates => "Updates",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Section::Appearance => Icon::Theme,
            Section::Themes => Icon::Palette,
            Section::Viewing => Icon::Document,
            Section::Markup => Icon::Pen,
            Section::Files => Icon::Open,
            Section::Shortcuts => Icon::Keyboard,
            Section::Updates => Icon::Update,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|section| section.title().eq_ignore_ascii_case(s))
    }
}

/// What a frame of Preferences changed, for the viewer to apply and persist.
#[derive(Debug, PartialEq)]
pub enum Change {
    Settings,
    Keys,
    /// A theme's colors or name changed (index into `Config::themes`).
    Theme(usize),
    /// A theme was added or deleted (already persisted on disk).
    Themes,
    ClearRecent,
    Edit(Target),
    CheckUpdates,
    InstallUpdate,
}

/// Which config file or folder to open in an external editor / file manager.
#[derive(Debug, PartialEq)]
pub enum Target {
    Settings,
    Keys,
    Themes,
    Theme(usize),
}

/// Shortcut currently being recorded: target command and optional prefix chord pressed so far.
pub(super) struct Recording {
    pub(super) cmd: Cmd,
    pub(super) first: Option<Chord>,
}

const NAV_W: f32 = 176.0;

pub struct Prefs {
    pub open: bool,
    pub section: Section,
    pub(super) filter: String,
    pub(super) font_filter: String,
    pub(super) fonts_open: bool,
    pub(super) recording: Option<Recording>,
    /// Transient banner under the section title: `(message, is_error, created_at)`.
    pub(super) note: Option<(String, bool, f64)>,
    /// Currently selected theme index in the Themes editor.
    pub(super) selected_theme: usize,
    /// Destructive action awaiting a second confirmation click: `(action_id, armed_at)`.
    pub(super) armed: Option<(&'static str, f64)>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            open: false,
            section: Section::Appearance,
            filter: String::new(),
            font_filter: String::new(),
            fonts_open: false,
            recording: None,
            note: None,
            selected_theme: 0,
            armed: None,
        }
    }
}

impl Prefs {
    pub fn show_section(&mut self, section: Section) {
        self.open = true;
        self.section = section;
    }

    /// Two-click confirmation button for destructive actions: first click arms it
    /// (changing the label to `armed_label` for 3 seconds), second click returns `true`.
    pub(super) fn confirm_button(
        &mut self,
        ui: &mut Ui,
        action_id: &'static str,
        idle_label: &str,
        armed_label: &str,
        now: f64,
    ) -> bool {
        let is_armed = self.armed.is_some_and(|(id, _)| id == action_id);
        let label = if is_armed { armed_label } else { idle_label };
        if !widgets::small_button(ui, label, false).clicked() {
            return false;
        }
        if is_armed {
            self.armed = None;
            true
        } else {
            self.armed = Some((action_id, now));
            false
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        cfg: &mut Config,
        recent_count: usize,
        update_state: &UpdateState,
    ) -> Vec<Change> {
        let mut changes = Vec::new();
        if !self.open {
            self.recording = None;
            return changes;
        }
        let p = theme::palette(ctx);
        let now = ctx.input(|i| i.time);

        // Shortcut recording captures keyboard input before any other widget sees it.
        if self.recording.is_some() {
            self.record_shortcut(ctx, &mut cfg.keymap, &mut changes, now);
        }
        if self.note.as_ref().is_some_and(|(_, _, created)| now - created > 6.0) {
            self.note = None;
        }
        if self.armed.is_some_and(|(_, armed_at)| now - armed_at > 3.0) {
            self.armed = None;
        }

        let screen = ctx.content_rect().size();
        let modal_size = vec2((screen.x - 80.0).clamp(600.0, 920.0), (screen.y - 80.0).clamp(400.0, 660.0));
        let modal = egui::Modal::new(Id::unique("prefs"))
            .frame(widgets::modal_frame(&p, 0))
            .backdrop_color(widgets::backdrop(&p));

        let resp = modal.show(ctx, |ui| {
            ui.set_min_size(modal_size);
            ui.set_max_size(modal_size);
            let full = ui.max_rect();
            let nav_rect = Rect::from_min_size(full.min, vec2(NAV_W, full.height()));
            let corner_r = p.radius(14);
            ui.painter().rect_filled(nav_rect, CornerRadius { nw: corner_r, sw: corner_r, ne: 0, se: 0 }, p.base);
            ui.painter().vline(nav_rect.max.x, nav_rect.y_range(), Stroke::new(1.0, p.border));
            self.draw_nav(ui, &p, nav_rect, cfg, &mut changes);

            let body_rect = Rect::from_min_max(pos2(nav_rect.max.x + 1.0, full.min.y), full.max);
            ui.scope_builder(egui::UiBuilder::new().max_rect(body_rect.shrink2(vec2(24.0, 18.0))), |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(self.section.title()).font(theme::medium(15.0)).color(p.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::Close, "Close  esc").clicked() {
                            self.open = false;
                        }
                    });
                });
                if let Some((msg, is_error, _)) = &self.note {
                    ui.label(RichText::new(msg).font(theme::mono(11.5)).color(if *is_error { p.danger } else { p.muted }));
                }
                ui.add_space(4.0);
                egui::ScrollArea::vertical().auto_shrink(false).id_salt(("prefs", self.section)).show(ui, |ui| {
                    ui.set_width(ui.available_width() - 6.0);
                    match self.section {
                        Section::Appearance => self.appearance_page(ui, &p, cfg, &mut changes),
                        Section::Themes => self.themes_page(ui, &p, cfg, &mut changes, now),
                        Section::Viewing => pages::viewing_page(ui, &p, cfg, &mut changes),
                        Section::Markup => pages::markup_page(ui, &p, cfg, &mut changes),
                        Section::Files => self.files_page(ui, &p, cfg, &mut changes, recent_count, now),
                        Section::Shortcuts => self.shortcuts_page(ui, &p, cfg, &mut changes, now),
                        Section::Updates => pages::updates_page(ui, &p, cfg, update_state, &mut changes),
                    }
                    ui.add_space(12.0);
                });
            });
        });

        if resp.should_close() && self.recording.is_none() {
            self.open = false;
        }
        changes
    }

    fn draw_nav(&mut self, ui: &mut Ui, p: &Palette, nav: Rect, cfg: &Config, changes: &mut Vec<Change>) {
        let mut y = nav.min.y + 16.0;
        let title = ui.painter().layout_no_wrap("Preferences".into(), theme::medium(12.0), p.muted);
        ui.painter().galley(pos2(nav.min.x + 18.0, y + 4.0), title, p.muted);
        y += 34.0;

        for section in Section::ALL {
            let row = Rect::from_min_size(pos2(nav.min.x + 8.0, y), vec2(nav.width() - 16.0, 30.0));
            let resp = ui
                .interact(row, Id::unique(("prefs-nav", section.title())), Sense::CLICK)
                .on_hover_cursor(CursorIcon::PointingHand);
            let active = self.section == section;
            if resp.clicked() {
                self.section = section;
                self.recording = None;
                self.note = None;
            }
            let bg = if active { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
            ui.painter().rect_filled(row, p.radius(RADIUS_ROW), bg);
            let fg = if active || resp.hovered() { p.text } else { p.muted };
            icons::paint(ui.painter(), section.icon(), icons::square(pos2(row.min.x + 18.0, row.center().y), 14.0), fg);
            let font = if active { theme::medium(12.5) } else { theme::mono(12.5) };
            ui.painter().text(pos2(row.min.x + 36.0, row.center().y), Align2::LEFT_CENTER, section.title(), font, fg);
            y += 32.0;
        }

        // Config directory shortcut pinned to the bottom of the navigation column.
        if let Some(dir) = &cfg.dir {
            let display_dir = crate::recent::shorten_home(dir);
            let footer_rect = Rect::from_min_max(pos2(nav.min.x + 8.0, nav.max.y - 44.0), pos2(nav.max.x - 8.0, nav.max.y - 12.0));
            let resp = ui
                .interact(footer_rect, Id::unique("prefs-folder"), Sense::CLICK)
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Open the settings folder");
            if resp.hovered() {
                ui.painter().rect_filled(footer_rect, p.radius(RADIUS_ROW), p.hover);
            }
            let color = if resp.hovered() { p.muted } else { p.faint };
            ui.painter().text(pos2(footer_rect.min.x + 10.0, footer_rect.min.y + 9.0), Align2::LEFT_CENTER, "Saved in", theme::mono(10.5), p.faint);
            // Keep the tail of long paths (the folder name itself is the most recognizable part).
            let char_count = display_dir.chars().count();
            let shortened = if char_count > 22 {
                format!("…{}", display_dir.chars().skip(char_count - 21).collect::<String>())
            } else {
                display_dir
            };
            ui.painter().text(pos2(footer_rect.min.x + 10.0, footer_rect.min.y + 23.0), Align2::LEFT_CENTER, shortened, theme::mono(10.5), color);
            if resp.clicked() {
                changes.push(Change::Edit(Target::Settings));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_draw_every_section() {
        let ctx = egui::Context::default();
        let mut cfg = Config::defaults();
        let mut prefs = Prefs { open: true, ..Default::default() };
        for section in Section::ALL {
            prefs.section = section;
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
                    ..Default::default()
                };
                let mut full = ctx.run_ui(input, |ui| {
                    let changes = prefs.show(ui.ctx(), &mut cfg, 3, &UpdateState::Idle);
                    assert!(changes.is_empty(), "{section:?}: drawing alone changes nothing: {changes:?}");
                });
                full.textures_delta.clear();
            }
        }
    }
}
