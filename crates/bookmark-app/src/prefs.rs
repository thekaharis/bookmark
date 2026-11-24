//! The Preferences window (⌘, or ^O P): a friendly face for the config files.
//!
//! ```text
//! ╭──────────────┬───────────────────────────────────────────────╮
//! │ ◐ Appearance │ Appearance                                 ✕  │
//! │ ◍ Themes     │ THEME                                          │
//! │ ▤ Viewing    │ ╭───────────────────────────────────────────╮  │
//! │ ✎ Markup     │ │ Appearance          [System|Light|Dark]   │  │
//! │ ▭ Files      │ │ Light theme  [card] [card] [card]         │  │
//! │ ⌨ Shortcuts  │ ╰───────────────────────────────────────────╯  │
//! ╰──────────────┴───────────────────────────────────────────────╯
//! ```
//!
//! Every control edits the in-memory [`Config`] directly and reports a
//! [`Change`]; the viewer applies it at once and saves it to disk shortly
//! after (so dragging a colour doesn't write a file every frame).

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, Event, Frame, Id, Key, Layout, Margin, Rect, RichText, Sense,
    Stroke, StrokeKind, TextEdit, Ui, pos2, vec2,
};

use crate::config::{Config, Mode, Recolor, SidebarTab, Zoom};
use crate::fonts;
use crate::icons::{self, Icon};
use crate::keys::{COMMANDS, Chord, Cmd, Group, Keymap, Seq, Then, key_cap};
use crate::markup::{HIGHLIGHTS, INKS, WIDTHS, color32};
use crate::theme::{self, Palette, SLOTS, ThemeSpec};
use crate::updater::{self, UpdateState};
use crate::widgets;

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
        Self::ALL.into_iter().find(|x| x.title().eq_ignore_ascii_case(s))
    }
}

/// What a frame of Preferences changed, for the viewer to apply and save.
#[derive(Debug, PartialEq)]
pub enum Change {
    Settings,
    Keys,
    /// A theme's colours or name (index into `Config::themes`).
    Theme(usize),
    /// Themes were added or removed (already done on disk).
    Themes,
    ClearRecent,
    Edit(Target),
    CheckUpdates,
    InstallUpdate,
}

/// A config file or folder to open in another app.
#[derive(Debug, PartialEq)]
pub enum Target {
    Settings,
    Keys,
    Themes,
    Theme(usize),
}

/// A shortcut being recorded: the command, and the prefix pressed so far.
struct Recording {
    cmd: Cmd,
    first: Option<Chord>,
}

/// Accent colours offered as swatches (any colour can be typed in).
const ACCENTS: [(&str, &str); 6] =
    [("Slate", "#7b97b5"), ("Sage", "#87a17a"), ("Clay", "#c08268"), ("Plum", "#a487b4"), ("Ochre", "#c29d58"), ("Teal", "#5f9f99")];

const NAV_W: f32 = 176.0;
const LABEL_W: f32 = 0.46;

pub struct Prefs {
    pub open: bool,
    pub section: Section,
    filter: String,
    font_filter: String,
    fonts_open: bool,
    recording: Option<Recording>,
    /// A message under the section title: (text, is error, when).
    note: Option<(String, bool, f64)>,
    /// The theme selected in the theme editor.
    theme: usize,
    /// A destructive button waiting for its second click: (which, when).
    armed: Option<(&'static str, f64)>,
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
            theme: 0,
            armed: None,
        }
    }
}

impl Prefs {
    pub fn show_section(&mut self, s: Section) {
        self.open = true;
        self.section = s;
    }

    pub fn show(&mut self, ctx: &egui::Context, cfg: &mut Config, recent_count: usize, update_state: &UpdateState) -> Vec<Change> {
        let mut out = Vec::new();
        if !self.open {
            self.recording = None;
            return out;
        }
        let p = theme::palette(ctx);
        let now = ctx.input(|i| i.time);
        // A shortcut being recorded takes the keyboard before anything else sees it.
        if self.recording.is_some() {
            self.record(ctx, &mut cfg.keymap, &mut out, now);
        }
        if self.note.as_ref().is_some_and(|(_, _, t)| now - t > 6.0) {
            self.note = None;
        }
        if self.armed.is_some_and(|(_, t)| now - t > 3.0) {
            self.armed = None;
        }

        let screen = ctx.content_rect().size();
        let size = vec2((screen.x - 80.0).clamp(600.0, 920.0), (screen.y - 80.0).clamp(400.0, 660.0));
        let modal = egui::Modal::new(Id::unique("prefs")).frame(widgets::modal_frame(&p, 0)).backdrop_color(widgets::backdrop(&p));
        let resp = modal.show(ctx, |ui| {
            ui.set_min_size(size);
            ui.set_max_size(size);
            let full = ui.max_rect();
            let nav = Rect::from_min_size(full.min, vec2(NAV_W, full.height()));
            let r = p.r(14);
            ui.painter().rect_filled(nav, CornerRadius { nw: r, sw: r, ne: 0, se: 0 }, p.base);
            ui.painter().vline(nav.max.x, nav.y_range(), Stroke::new(1.0, p.border));
            self.nav(ui, &p, nav, cfg, &mut out);

            let body = Rect::from_min_max(pos2(nav.max.x + 1.0, full.min.y), full.max);
            ui.scope_builder(egui::UiBuilder::new().max_rect(body.shrink2(vec2(24.0, 18.0))), |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(self.section.title()).font(theme::medium(15.0)).color(p.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::Close, "Close  esc").clicked() {
                            self.open = false;
                        }
                    });
                });
                if let Some((msg, err, _)) = &self.note {
                    ui.label(RichText::new(msg).font(theme::mono(11.5)).color(if *err { p.danger } else { p.muted }));
                }
                ui.add_space(4.0);
                egui::ScrollArea::vertical().auto_shrink(false).id_salt(("prefs", self.section)).show(ui, |ui| {
                    ui.set_width(ui.available_width() - 6.0);
                    match self.section {
                        Section::Appearance => self.appearance(ui, &p, cfg, &mut out),
                        Section::Themes => self.themes(ui, &p, cfg, &mut out, now),
                        Section::Viewing => viewing(ui, &p, cfg, &mut out),
                        Section::Markup => markup(ui, &p, cfg, &mut out),
                        Section::Files => self.files(ui, &p, cfg, &mut out, recent_count, now),
                        Section::Shortcuts => self.shortcuts(ui, &p, cfg, &mut out, now),
                        Section::Updates => updates(ui, &p, cfg, update_state, &mut out),
                    }
                    ui.add_space(12.0);
                });
            });
        });
        if resp.should_close() && self.recording.is_none() {
            self.open = false;
        }
        out
    }

    fn nav(&mut self, ui: &mut Ui, p: &Palette, nav: Rect, cfg: &Config, out: &mut Vec<Change>) {
        let mut y = nav.min.y + 16.0;
        let title = ui.painter().layout_no_wrap("Preferences".into(), theme::medium(12.0), p.muted);
        ui.painter().galley(pos2(nav.min.x + 18.0, y + 4.0), title, p.muted);
        y += 34.0;
        for s in Section::ALL {
            let row = Rect::from_min_size(pos2(nav.min.x + 8.0, y), vec2(nav.width() - 16.0, 30.0));
            let resp = ui.interact(row, Id::unique(("prefs-nav", s.title())), Sense::CLICK).on_hover_cursor(CursorIcon::PointingHand);
            let on = self.section == s;
            if resp.clicked() {
                self.section = s;
                self.recording = None;
                self.note = None;
            }
            let bg = if on { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
            ui.painter().rect_filled(row, p.r(RADIUS_ROW), bg);
            let fg = if on || resp.hovered() { p.text } else { p.muted };
            icons::paint(ui.painter(), s.icon(), icons::square(pos2(row.min.x + 18.0, row.center().y), 14.0), fg);
            let font = if on { theme::medium(12.5) } else { theme::mono(12.5) };
            ui.painter().text(pos2(row.min.x + 36.0, row.center().y), Align2::LEFT_CENTER, s.title(), font, fg);
            y += 32.0;
        }
        // Where the files are, at the bottom.
        if let Some(dir) = &cfg.dir {
            let text = crate::recent::tilde(dir);
            let r = Rect::from_min_max(pos2(nav.min.x + 8.0, nav.max.y - 44.0), pos2(nav.max.x - 8.0, nav.max.y - 12.0));
            let resp = ui.interact(r, Id::unique("prefs-folder"), Sense::CLICK).on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Open the settings folder");
            if resp.hovered() {
                ui.painter().rect_filled(r, p.r(RADIUS_ROW), p.hover);
            }
            let c = if resp.hovered() { p.muted } else { p.faint };
            ui.painter().text(pos2(r.min.x + 10.0, r.min.y + 9.0), Align2::LEFT_CENTER, "Saved in", theme::mono(10.5), p.faint);
            // Long paths keep their end (the folder name), which says the most.
            let n = text.chars().count();
            let text = if n > 22 { format!("…{}", text.chars().skip(n - 21).collect::<String>()) } else { text };
            ui.painter().text(pos2(r.min.x + 10.0, r.min.y + 23.0), Align2::LEFT_CENTER, text, theme::mono(10.5), c);
            if resp.clicked() {
                out.push(Change::Edit(Target::Settings));
            }
        }
    }

    // ---------------------------------------------------------------- appearance

    fn appearance(&mut self, ui: &mut Ui, p: &Palette, cfg: &mut Config, out: &mut Vec<Change>) {
        let mut changed = false;
        group(ui, p, "Theme", |r| {
            r.row("Appearance", Some("System follows macOS"), |ui| {
                let a = &mut cfg.settings.appearance;
                let mut m = a.mode;
                segmented(ui, &mut m, &[(Mode::System, "System"), (Mode::Light, "Light"), (Mode::Dark, "Dark")], 240.0);
                changed |= m != a.mode;
                a.mode = m;
            });
            for dark in [false, true] {
                r.block(|ui| {
                    ui.label(RichText::new(if dark { "Dark theme" } else { "Light theme" }).color(p.text));
                    ui.add_space(6.0);
                    let current = if dark { cfg.settings.appearance.dark_theme.clone() } else { cfg.settings.appearance.light_theme.clone() };
                    let (active, _) = cfg.theme(&current, dark);
                    let active = active.name.clone();
                    let mut pick = None;
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
                        for t in cfg.themes.iter().filter(|t| t.dark == dark) {
                            if theme_card(ui, p, t, t.name == active, cfg.settings.appearance.accent.as_str()).clicked() {
                                pick = Some(t.name.clone());
                            }
                        }
                    });
                    if let Some(name) = pick {
                        let a = &mut cfg.settings.appearance;
                        *(if dark { &mut a.dark_theme } else { &mut a.light_theme }) = name;
                        changed = true;
                    }
                });
            }
            let theirs = {
                let a = &cfg.settings.appearance;
                if p.dark { cfg.theme(&a.dark_theme, true).0 } else { cfg.theme(&a.light_theme, false).0 }.palette().accent
            };
            r.row("Accent colour", Some("Replaces the themes' own accent"), |ui| {
                let a = &mut cfg.settings.appearance;
                let mut text = a.accent.clone();
                let field = text_field(ui, p, &mut text, "#rrggbb", 84.0);
                if field.changed() && (text.is_empty() || theme::parse_hex(&text).is_some()) {
                    a.accent = text;
                    changed = true;
                }
                ui.add_space(4.0);
                for (name, hex) in ACCENTS.iter().rev() {
                    let c = theme::parse_hex(hex).unwrap();
                    if widgets::swatch(ui, c, a.accent.eq_ignore_ascii_case(hex), name).clicked() {
                        a.accent = (*hex).into();
                        changed = true;
                    }
                }
                if widgets::swatch(ui, theirs, a.accent.is_empty(), "The theme's own").clicked() {
                    a.accent.clear();
                    changed = true;
                }
            });
        });

        group(ui, p, "Text", |r| {
            r.row("Font", Some("Any installed font, or a path to a font file"), |ui| {
                let a = &cfg.settings.appearance;
                let label = if a.font.is_empty() { "SF Mono (default)".to_owned() } else { a.font.clone() };
                if dropdown(ui, p, &label, self.fonts_open).clicked() {
                    self.fonts_open = !self.fonts_open;
                    fonts::scan_in_background(ui.ctx());
                }
            });
            if self.fonts_open {
                r.block(|ui| {
                    if let Some(font) = font_list(ui, p, &mut self.font_filter, &cfg.settings.appearance.font) {
                        cfg.settings.appearance.font = font;
                        self.fonts_open = false;
                        changed = true;
                    }
                });
            }
            r.row("Text size", Some("Sidebar, tabs and dialogs; not the pages"), |ui| {
                changed |= widgets::stepper(ui, &mut cfg.settings.appearance.font_size, 0.5, 10.0..=16.0, |v| format!("{v:.1} pt"));
            });
        });

        group(ui, p, "Shape & motion", |r| {
            r.row("Roundness", Some("Corners of panes, buttons and pages"), |ui| {
                changed |= widgets::stepper(ui, &mut cfg.settings.appearance.roundness, 0.25, 0.0..=2.0, |v| {
                    if v == 0.0 { "Square".into() } else { format!("{:.0}%", v * 100.0) }
                });
            });
            r.row("Reduce motion", Some("No fades or glides"), |ui| {
                changed |= widgets::toggle(ui, &mut cfg.settings.appearance.reduce_motion);
            });
        });
        if changed {
            out.push(Change::Settings);
        }
    }

    // -------------------------------------------------------------------- themes

    fn themes(&mut self, ui: &mut Ui, p: &Palette, cfg: &mut Config, out: &mut Vec<Change>, now: f64) {
        self.theme = self.theme.min(cfg.themes.len() - 1);
        ui.label(
            RichText::new("A theme is a small file in the themes folder. Built-in themes can't be changed: duplicate one to make it yours.")
                .font(theme::mono(11.5))
                .color(p.muted),
        );
        ui.add_space(10.0);
        let height = ui.available_height().max(360.0);
        ui.horizontal_top(|ui| {
            // The list.
            ui.allocate_ui_with_layout(vec2(200.0, height), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for dark in [false, true] {
                    ui.add_space(if dark { 10.0 } else { 0.0 });
                    ui.label(RichText::new(if dark { "DARK" } else { "LIGHT" }).font(theme::medium(10.5)).color(p.faint));
                    ui.add_space(2.0);
                    for (i, t) in cfg.themes.iter().enumerate().filter(|(_, t)| t.dark == dark) {
                        if theme_row(ui, p, t, self.theme == i).clicked() {
                            self.theme = i;
                        }
                    }
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if widgets::small_button(ui, "Duplicate", false).clicked() {
                        let src = &cfg.themes[self.theme];
                        let mut copy = ThemeSpec { name: unique_name(cfg, &format!("{} copy", src.name)), file: None, ..src.clone() };
                        // Built-ins list every colour; a copy keeps them, so it starts identical.
                        copy.file = None;
                        cfg.themes.push(copy);
                        let i = cfg.themes.len() - 1;
                        match cfg.save_theme(i) {
                            Ok(()) => {
                                self.theme = i;
                                out.push(Change::Themes);
                            }
                            Err(e) => {
                                cfg.themes.pop();
                                self.note = Some((format!("Couldn't create the theme: {e:#}"), true, now));
                            }
                        }
                    }
                    let user = !cfg.themes[self.theme].builtin();
                    if user {
                        let armed = self.armed.is_some_and(|(w, _)| w == "delete-theme");
                        if widgets::small_button(ui, if armed { "Really delete?" } else { "Delete" }, false).clicked() {
                            if armed {
                                self.armed = None;
                                let name = cfg.themes[self.theme].name.clone();
                                match cfg.delete_theme(self.theme) {
                                    Ok(()) => {
                                        let a = &mut cfg.settings.appearance;
                                        let d = crate::config::Appearance::default();
                                        if a.light_theme == name && !cfg.themes.iter().any(|t| t.name == name) {
                                            a.light_theme = d.light_theme;
                                        }
                                        if a.dark_theme == name && !cfg.themes.iter().any(|t| t.name == name) {
                                            a.dark_theme = d.dark_theme;
                                        }
                                        self.theme = self.theme.min(cfg.themes.len() - 1);
                                        out.push(Change::Themes);
                                        out.push(Change::Settings);
                                    }
                                    Err(e) => self.note = Some((format!("{e:#}"), true, now)),
                                }
                            } else {
                                self.armed = Some(("delete-theme", now));
                            }
                        }
                    }
                });
                ui.add_space(6.0);
                if widgets::small_button(ui, "Open themes folder", false).clicked() {
                    out.push(Change::Edit(Target::Themes));
                }
            });
            ui.add_space(18.0);
            // The selected theme.
            ui.vertical(|ui| self.theme_editor(ui, p, cfg, out, now));
        });
    }

    fn theme_editor(&mut self, ui: &mut Ui, p: &Palette, cfg: &mut Config, out: &mut Vec<Change>, now: f64) {
        let i = self.theme;
        let editable = !cfg.themes[i].builtin();
        let (name, dark) = (cfg.themes[i].name.clone(), cfg.themes[i].dark);
        let a = &cfg.settings.appearance;
        let in_use = if dark { cfg.theme(&a.dark_theme, true).0.name == name } else { cfg.theme(&a.light_theme, false).0.name == name };

        ui.horizontal(|ui| {
            if editable {
                let id = Id::unique(("theme-name", i));
                let mut buf = ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_else(|| name.clone());
                let field = text_field(ui, p, &mut buf, "Name", 180.0);
                if !field.has_focus() {
                    buf = name.clone();
                }
                ui.data_mut(|d| d.insert_temp(id, buf.clone()));
                let new = buf.trim();
                if field.changed() && !new.is_empty() && new != name {
                    if cfg.themes.iter().any(|t| t.name == new) {
                        self.note = Some((format!("There's already a theme called \"{new}\""), true, now));
                    } else {
                        let a = &mut cfg.settings.appearance;
                        for slot in [&mut a.light_theme, &mut a.dark_theme] {
                            if *slot == name {
                                *slot = new.to_owned();
                                out.push(Change::Settings);
                            }
                        }
                        cfg.themes[i].name = new.to_owned();
                        out.push(Change::Theme(i));
                    }
                }
            } else {
                ui.label(RichText::new(&name).font(theme::medium(13.0)).color(p.text));
                ui.label(RichText::new("built-in").font(theme::mono(11.0)).color(p.faint));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if in_use {
                    ui.label(RichText::new(if dark { "Your dark theme" } else { "Your light theme" }).font(theme::mono(11.5)).color(p.muted));
                } else if widgets::small_button(ui, if dark { "Use as dark theme" } else { "Use as light theme" }, true).clicked() {
                    let a = &mut cfg.settings.appearance;
                    *(if dark { &mut a.dark_theme } else { &mut a.light_theme }) = name.clone();
                    if a.mode != Mode::System && (a.mode == Mode::Dark) != dark {
                        a.mode = if dark { Mode::Dark } else { Mode::Light };
                    }
                    out.push(Change::Settings);
                }
                if editable && widgets::small_button(ui, "Open file", false).clicked() {
                    out.push(Change::Edit(Target::Theme(i)));
                }
            });
        });
        ui.add_space(10.0);

        let palette = cfg.themes[i].palette();
        let mut card = Frame::new().fill(p.canvas).stroke(Stroke::new(1.0, p.border)).corner_radius(p.r(10)).inner_margin(Margin::symmetric(14, 6));
        card.inner_margin.bottom = 8;
        card.show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (s, slot) in SLOTS.iter().enumerate() {
                if s > 0 {
                    separator(ui, p);
                }
                let set = cfg.themes[i].colors[s].is_some();
                ui.horizontal(|ui| {
                    ui.set_min_height(30.0);
                    ui.label(RichText::new(slot.label).color(p.text));
                    ui.label(RichText::new(slot.key).font(theme::mono(10.5)).color(p.faint));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut c = slot.get(&palette);
                        if editable && set && widgets::icon_button(ui, Icon::Reset, "Derive it from the theme's other colours").clicked() {
                            cfg.themes[i].colors[s] = None;
                            out.push(Change::Theme(i));
                        }
                        if editable {
                            let id = Id::unique(("hex", i, s));
                            let mut buf = ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_default();
                            let field = text_field(ui, p, &mut buf, "", 92.0);
                            if !field.has_focus() {
                                buf = theme::to_hex(c);
                            } else if field.changed()
                                && let Some(new) = theme::parse_hex(&buf)
                            {
                                cfg.themes[i].colors[s] = Some(new);
                                out.push(Change::Theme(i));
                            }
                            ui.data_mut(|d| d.insert_temp(id, buf));
                        } else {
                            ui.label(RichText::new(theme::to_hex(c)).font(theme::mono(11.5)).color(p.muted));
                        }
                        if !set {
                            ui.label(RichText::new("derived").font(theme::mono(10.5)).color(p.faint));
                        }
                        let resp = color_chip(ui, p, c, editable);
                        if editable {
                            egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                                if egui::color_picker::color_picker_color32(ui, &mut c, egui::color_picker::Alpha::OnlyBlend) {
                                    cfg.themes[i].colors[s] = Some(c);
                                    out.push(Change::Theme(i));
                                }
                            });
                        }
                    });
                });
            }
        });
    }

    // --------------------------------------------------------------------- files

    fn files(&mut self, ui: &mut Ui, p: &Palette, cfg: &mut Config, out: &mut Vec<Change>, recent_count: usize, now: f64) {
        let mut changed = false;
        group(ui, p, "Opening documents", |r| {
            r.row("Remember the page", Some("Reopen documents where you left off"), |ui| {
                changed |= widgets::toggle(ui, &mut cfg.settings.files.restore_position);
            });
            r.row("Reopen tabs", Some("Open the documents from last time when Bookmark starts"), |ui| {
                changed |= widgets::toggle(ui, &mut cfg.settings.files.reopen_tabs);
            });
        });
        group(ui, p, "Recent files", |r| {
            r.row("Remember", Some("How many recent files the finder lists"), |ui| {
                let mut n = cfg.settings.files.recent_limit as f32;
                if widgets::stepper(ui, &mut n, 10.0, 10.0..=500.0, |v| format!("{v:.0} files")) {
                    cfg.settings.files.recent_limit = n as usize;
                    changed = true;
                }
            });
            r.row("Forget recent files", Some(&format!("{recent_count} remembered, with their pages and markers")), |ui| {
                let armed = self.armed.is_some_and(|(w, _)| w == "clear-recent");
                ui.add_enabled_ui(recent_count > 0, |ui| {
                    if widgets::small_button(ui, if armed { "Click again to clear" } else { "Clear" }, false).clicked() {
                        if armed {
                            self.armed = None;
                            out.push(Change::ClearRecent);
                            self.note = Some(("Recent files cleared".into(), false, now));
                        } else {
                            self.armed = Some(("clear-recent", now));
                        }
                    }
                });
            });
        });
        group(ui, p, "Configuration files", |r| {
            let files = [
                ("settings.toml", "Everything on these pages", Target::Settings),
                ("keys.toml", "Keyboard shortcuts", Target::Keys),
                ("themes/", "Your themes, one file each", Target::Themes),
            ];
            for (name, what, target) in files {
                r.row(name, Some(what), |ui| {
                    let label = if target == Target::Themes { "Open folder" } else { "Edit" };
                    if widgets::small_button(ui, label, false).clicked() {
                        out.push(Change::Edit(target));
                    }
                });
            }
            r.block(|ui| {
                ui.label(
                    RichText::new("Edits to these files apply as soon as they're saved. A file with a mistake is reported, and the last good version stays in use.")
                        .font(theme::mono(11.0))
                        .color(p.faint),
                );
            });
        });
        if changed {
            out.push(Change::Settings);
        }
    }

    // ----------------------------------------------------------------- shortcuts

    fn shortcuts(&mut self, ui: &mut Ui, p: &Palette, cfg: &mut Config, out: &mut Vec<Change>, now: f64) {
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let mut left = ui.new_child(egui::UiBuilder::new().max_rect(bar.with_max_x(bar.max.x - 130.0)).layout(Layout::left_to_right(Align::Center)));
        left.vertical(|ui| widgets::search_field(ui, &mut self.filter, "Filter shortcuts"));
        {
            let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(Layout::right_to_left(Align::Center)));
            {
                let all_default = COMMANDS.iter().all(|c| cfg.keymap.is_default(c.cmd));
                let armed = self.armed.is_some_and(|(w, _)| w == "reset-keys");
                ui.add_enabled_ui(!all_default, |ui| {
                    if widgets::small_button(ui, if armed { "Reset all?" } else { "Reset all" }, false).clicked() {
                        if armed {
                            self.armed = None;
                            cfg.keymap = Keymap::default();
                            out.push(Change::Keys);
                        } else {
                            self.armed = Some(("reset-keys", now));
                        }
                    }
                });
            }
        }
        ui.label(
            RichText::new("Click + and press the keys; click a shortcut to remove it.")
                .font(theme::mono(11.0))
                .color(p.faint),
        );

        let filter = self.filter.trim().to_lowercase();
        let matches = |c: &crate::keys::CmdInfo, map: &Keymap| {
            filter.is_empty()
                || c.label.to_lowercase().contains(&filter)
                || c.name.contains(&filter)
                || map.seqs(c.cmd).iter().any(|s| s.label().to_lowercase().contains(&filter) || s.text().contains(&filter))
        };
        for g in Group::ALL {
            let cmds: Vec<&crate::keys::CmdInfo> = COMMANDS.iter().filter(|c| c.group == g && matches(c, &cfg.keymap)).collect();
            if cmds.is_empty() {
                continue;
            }
            group(ui, p, g.title(), |r| {
                for info in cmds {
                    r.row_wide(info.label, |ui| {
                        let cmd = info.cmd;
                        if !cfg.keymap.is_default(cmd) && widgets::icon_button(ui, Icon::Reset, "Back to the default").clicked() {
                            cfg.keymap.set(cmd, Keymap::defaults_of(cmd));
                            out.push(Change::Keys);
                        }
                        let recording = self.recording.as_ref().filter(|r| r.cmd == cmd);
                        match recording {
                            Some(rec) => {
                                let text = match rec.first {
                                    Some(f) => format!("{} …", f.label()),
                                    None => "Press keys…".into(),
                                };
                                recording_cap(ui, p, &text);
                                if widgets::icon_button(ui, Icon::Close, "Cancel  esc").clicked() {
                                    self.recording = None;
                                }
                            }
                            None => {
                                if widgets::icon_button(ui, Icon::Plus, "Add a shortcut").clicked() {
                                    self.recording = Some(Recording { cmd, first: None });
                                    self.note = None;
                                }
                            }
                        }
                        let seqs = cfg.keymap.seqs(cmd).to_vec();
                        for s in seqs.iter().rev() {
                            if removable_cap(ui, p, &s.label()).clicked() {
                                let rest: Vec<Seq> = seqs.iter().filter(|x| *x != s).copied().collect();
                                cfg.keymap.set(cmd, rest);
                                out.push(Change::Keys);
                            }
                        }
                        if seqs.is_empty() && self.recording.as_ref().is_none_or(|r| r.cmd != cmd) {
                            ui.label(RichText::new("none").font(theme::mono(11.0)).color(p.faint));
                        }
                    });
                }
            });
        }
    }

    /// Read keys for the shortcut being recorded, and swallow them.
    fn record(&mut self, ctx: &egui::Context, map: &mut Keymap, out: &mut Vec<Change>, now: f64) {
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            let Event::Key { key, pressed: true, repeat: false, modifiers, .. } = ev else { continue };
            let Some(rec) = &mut self.recording else { break };
            if key == Key::Escape {
                self.recording = None;
                break;
            }
            let chord = Chord::new(key, modifiers);
            let seq = match rec.first {
                None if map.is_prefix(&chord) => {
                    rec.first = Some(chord); // wait for the second key
                    continue;
                }
                None => Seq { first: chord, then: None },
                Some(first) => {
                    let marker = matches!(rec.cmd, Cmd::GotoMarker(_) | Cmd::SetMarker(_));
                    let digit = matches!(key, Key::Num0 | Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 | Key::Num6 | Key::Num7 | Key::Num8 | Key::Num9);
                    Seq { first, then: Some(if marker && digit { Then::Digit } else { Then::Key(key) }) }
                }
            };
            let cmd = rec.cmd;
            self.recording = None;
            self.note = Some(assign(map, cmd, seq).map_or_else(|e| (e, true), |m| (m, false))).map(|(m, e)| (m, e, now));
            out.push(Change::Keys);
            break;
        }
        // Nothing else reacts to the keys pressed while recording.
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Key { .. } | Event::Text(_))));
    }
}

/// Bind `seq` to `cmd`, taking it away from any command that had it.
/// Returns what happened, for the note line.
fn assign(map: &mut Keymap, cmd: Cmd, seq: Seq) -> Result<String, String> {
    let label = seq.label();
    if seq.then.is_none() && map.is_prefix(&seq.first) {
        return Err(format!("{label} starts other shortcuts, so it can't be one on its own"));
    }
    if map.seqs(cmd).contains(&seq) {
        return Ok(format!("{label} already runs {}", cmd.info().label));
    }
    let mut msg = format!("{label} now runs {}", cmd.info().label);
    if let Some(other) = map.conflict(&seq, cmd) {
        let keep: Vec<Seq> = map.seqs(other).iter().filter(|s| **s != seq && !(s.first == seq.first && s.then.is_none())).copied().collect();
        map.set(other, keep);
        msg += &format!(" (no longer {})", other.info().label);
    }
    let mut seqs = map.seqs(cmd).to_vec();
    seqs.push(seq);
    map.set(cmd, seqs);
    Ok(msg)
}

// ----------------------------------------------------------------- simple pages

fn viewing(ui: &mut Ui, p: &Palette, cfg: &mut Config, out: &mut Vec<Change>) {
    let mut changed = false;
    let v = &mut cfg.settings.view;
    group(ui, p, "Pages", |r| {
        r.row("Zoom", Some("For documents you open"), |ui| {
            #[derive(Clone, Copy, PartialEq)]
            enum Z {
                W,
                P,
                F,
            }
            let mut z = match v.zoom {
                Zoom::FitWidth => Z::W,
                Zoom::FitPage => Z::P,
                Zoom::Scale(_) => Z::F,
            };
            let before = z;
            if let Zoom::Scale(s) = &mut v.zoom {
                let mut pct = *s * 100.0;
                if widgets::stepper(ui, &mut pct, 25.0, 25.0..=400.0, |v| format!("{v:.0}%")) {
                    *s = pct / 100.0;
                    changed = true;
                }
            }
            segmented(ui, &mut z, &[(Z::W, "Fit width"), (Z::P, "Fit page"), (Z::F, "Fixed")], 250.0);
            if z != before {
                v.zoom = match z {
                    Z::W => Zoom::FitWidth,
                    Z::P => Zoom::FitPage,
                    Z::F => Zoom::Scale(1.0),
                };
                changed = true;
            }
        });
        r.row("Space between pages", None, |ui| {
            changed |= widgets::stepper(ui, &mut v.page_gap, 4.0, 0.0..=64.0, |v| format!("{v:.0} pt"));
        });
        r.row("Recolour pages", Some("Paper and ink take the theme's colours, for reading in the dark"), |ui| {
            let mut c = v.recolor;
            segmented(ui, &mut c, &[(Recolor::Off, "Off"), (Recolor::Dark, "Dark themes"), (Recolor::Always, "Always")], 270.0);
            changed |= c != v.recolor;
            v.recolor = c;
        });
        r.row("Line scroll", Some("How far ^E, ^X and the arrow keys move"), |ui| {
            changed |= widgets::stepper(ui, &mut v.scroll_step, 8.0, 8.0..=200.0, |v| format!("{v:.0} pt"));
        });
    });
    group(ui, p, "When Bookmark starts", |r| {
        r.row("Show the sidebar", None, |ui| changed |= widgets::toggle(ui, &mut v.sidebar));
        r.row("Show the tabs", None, |ui| changed |= widgets::toggle(ui, &mut v.tabs));
        r.row("Sidebar opens on", None, |ui| {
            let mut t = v.sidebar_tab;
            segmented(ui, &mut t, &[(SidebarTab::Contents, "Contents"), (SidebarTab::Info, "Info"), (SidebarTab::Markup, "Markup")], 250.0);
            changed |= t != v.sidebar_tab;
            v.sidebar_tab = t;
        });
    });
    if changed {
        out.push(Change::Settings);
    }
}

fn markup(ui: &mut Ui, p: &Palette, cfg: &mut Config, out: &mut Vec<Change>) {
    let mut changed = false;
    let m = &mut cfg.settings.markup;
    group(ui, p, "Tools", |r| {
        r.row("Highlighter", Some("Remembered when you pick one in the sidebar"), |ui| {
            for (name, c) in HIGHLIGHTS.iter().rev() {
                if widgets::swatch(ui, color32(*c), m.highlight.eq_ignore_ascii_case(name), name).clicked() {
                    m.highlight = name.to_lowercase();
                    changed = true;
                }
            }
        });
        r.row("Pen", None, |ui| {
            for (name, c) in INKS.iter().rev() {
                if widgets::swatch(ui, color32(*c), m.pen.eq_ignore_ascii_case(name), name).clicked() {
                    m.pen = name.to_lowercase();
                    changed = true;
                }
            }
        });
        r.row("Pen width", None, |ui| {
            let mut w = WIDTHS.iter().position(|&w| w == m.pen_width).unwrap_or(1);
            let opts: Vec<(usize, String)> = WIDTHS.iter().enumerate().map(|(i, w)| (i, format!("{w} pt"))).collect();
            let opts: Vec<(usize, &str)> = opts.iter().map(|(i, s)| (*i, s.as_str())).collect();
            let before = w;
            segmented(ui, &mut w, &opts, 180.0);
            if w != before {
                m.pen_width = WIDTHS[w];
                changed = true;
            }
        });
    });
    group(ui, p, "Author", |r| {
        r.row("Your name", Some("Saved with your highlights and drawings, as PDF readers show it"), |ui| {
            changed |= text_field(ui, p, &mut m.author, "Anonymous", 200.0).changed();
        });
    });
    if changed {
        out.push(Change::Settings);
    }
}

fn updates(ui: &mut Ui, p: &Palette, cfg: &mut Config, state: &UpdateState, out: &mut Vec<Change>) {
    let mut changed = false;
    let current = updater::current_version_str();
    group(ui, p, "Bookmark", |r| {
        let subtitle = match state {
            UpdateState::Idle => format!("Installed version {current}"),
            UpdateState::Checking => "Checking GitHub for a newer release…".to_owned(),
            UpdateState::UpToDate => format!("Bookmark {current} is up to date"),
            UpdateState::Available(rel) => format!("Bookmark {} is available (you have {current})", rel.version),
            UpdateState::Downloading { release, downloaded, total } => {
                if let Some(pct) = updater::progress_pct(*downloaded, *total) {
                    format!("Downloading Bookmark {} ({pct}%)…", release.version)
                } else {
                    format!("Downloading Bookmark {}…", release.version)
                }
            }
            UpdateState::Installing { release } => format!("Preparing Bookmark {}…", release.version),
            UpdateState::ReadyToRestart { release, .. } => format!("Bookmark {} is ready to install", release.version),
            UpdateState::Error(e) => format!("Couldn't check for updates: {e}"),
        };
        r.row(&format!("Version {current}"), Some(&subtitle), |ui| {
            match state {
                UpdateState::Available(rel) => {
                    let label = if rel.asset.is_some() { "Update now" } else { "Open release" };
                    if widgets::small_button(ui, label, true).clicked() {
                        out.push(Change::InstallUpdate);
                    }
                }
                UpdateState::ReadyToRestart { .. } => {
                    if widgets::small_button(ui, "Restart to update", true).clicked() {
                        out.push(Change::InstallUpdate);
                    }
                }
                UpdateState::Downloading { .. } | UpdateState::Installing { .. } => {
                    ui.add_enabled_ui(false, |ui| widgets::small_button(ui, "Updating…", false));
                }
                UpdateState::Checking => {
                    ui.add_enabled_ui(false, |ui| widgets::small_button(ui, "Checking…", false));
                }
                UpdateState::Idle | UpdateState::UpToDate | UpdateState::Error(_) => {
                    if widgets::small_button(ui, "Check now", false).clicked() {
                        out.push(Change::CheckUpdates);
                    }
                }
            }
        });
        r.row("Check on startup", Some("Look for a newer release on GitHub when Bookmark opens"), |ui| {
            changed |= widgets::toggle(ui, &mut cfg.settings.updates.check_on_startup);
        });
    });
    if changed {
        out.push(Change::Settings);
    }
}

// ------------------------------------------------------------------ form layout

const RADIUS_ROW: u8 = 6;

/// A titled card of rows.
fn group(ui: &mut Ui, p: &Palette, title: &str, body: impl FnOnce(&mut Rows)) {
    ui.add_space(14.0);
    ui.label(RichText::new(title.to_uppercase()).font(theme::medium(10.5)).color(p.faint));
    ui.add_space(6.0);
    Frame::new().fill(p.canvas).stroke(Stroke::new(1.0, p.border)).corner_radius(p.r(10)).inner_margin(Margin::symmetric(14, 2)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        body(&mut Rows { ui, p: *p, n: 0 });
    });
}

struct Rows<'a> {
    ui: &'a mut Ui,
    p: Palette,
    n: usize,
}

impl Rows<'_> {
    fn sep(&mut self) {
        if self.n > 0 {
            separator(self.ui, &self.p);
        }
        self.n += 1;
    }

    /// A label (with an optional hint under it) on the left, controls on the
    /// right, both centred on the row. Text is measured first, so the row has
    /// its final height before anything is placed.
    fn row(&mut self, label: &str, hint: Option<&str>, controls: impl FnOnce(&mut Ui)) {
        self.sep();
        let p = self.p;
        let ui = &mut *self.ui;
        let w = ui.available_width();
        let wrap = w * LABEL_W;
        let label = ui.painter().layout(label.to_owned(), theme::mono(12.5), p.text, wrap);
        let hint = hint.map(|h| ui.painter().layout(h.to_owned(), theme::mono(11.0), p.faint, wrap));
        let text_h = label.size().y + hint.as_ref().map_or(0.0, |h| 2.0 + h.size().y);
        let (rect, _) = ui.allocate_exact_size(vec2(w, text_h.max(28.0) + 18.0), Sense::hover());
        let mut y = rect.center().y - text_h / 2.0;
        ui.painter().galley(pos2(rect.min.x, y), label.clone(), p.text);
        y += label.size().y + 2.0;
        if let Some(h) = hint {
            ui.painter().galley(pos2(rect.min.x, y), h, p.faint);
        }
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)));
        c.spacing_mut().item_spacing.x = 6.0;
        controls(&mut c);
    }

    /// One line of label, controls on the right (shortcut rows).
    fn row_wide(&mut self, label: &str, controls: impl FnOnce(&mut Ui)) {
        self.sep();
        let p = self.p;
        let ui = &mut *self.ui;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
        ui.painter().text(pos2(rect.min.x, rect.center().y), Align2::LEFT_CENTER, label, theme::mono(12.5), p.text);
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)));
        c.spacing_mut().item_spacing.x = 6.0;
        controls(&mut c);
    }

    /// A full-width block (theme cards, the font list).
    fn block(&mut self, body: impl FnOnce(&mut Ui)) {
        self.sep();
        self.ui.add_space(12.0);
        body(self.ui);
        self.ui.add_space(12.0);
    }
}

fn separator(ui: &mut Ui, p: &Palette) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0, p.border));
}

/// `segmented`, at a fixed width.
fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)], width: f32) {
    ui.allocate_ui_with_layout(vec2(width, 28.0), Layout::top_down(Align::Min), |ui| widgets::segmented(ui, value, options));
}

fn text_field(ui: &mut Ui, p: &Palette, text: &mut String, hint: &str, width: f32) -> egui::Response {
    ui.add(
        TextEdit::singleline(text)
            .hint_text(RichText::new(hint).color(p.faint))
            .font(theme::mono(12.0))
            .desired_width(width)
            .frame(Frame::new().fill(p.pane).stroke(Stroke::new(1.0, p.border)).corner_radius(p.r(RADIUS_ROW)).inner_margin(Margin::symmetric(8, 5))),
    )
}

/// A button that shows a value and opens a list.
fn dropdown(ui: &mut Ui, p: &Palette, label: &str, open: bool) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(label.to_owned(), theme::mono(12.0), p.text);
    let size = vec2(galley.size().x + 40.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::CLICK);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let bg = if resp.hovered() || open { p.hover } else { p.pane };
    ui.painter().rect(rect, p.r(RADIUS_ROW), bg, Stroke::new(1.0, p.border), StrokeKind::Inside);
    ui.painter().galley(pos2(rect.min.x + 10.0, rect.center().y - galley.size().y / 2.0), galley, p.text);
    let chevron = if open { Icon::ChevronUp } else { Icon::ChevronDown };
    icons::paint(ui.painter(), chevron, icons::square(pos2(rect.max.x - 16.0, rect.center().y), 12.0), p.muted);
    resp
}

/// The installed fonts, filterable. Returns the font picked ("" = default).
fn font_list(ui: &mut Ui, p: &Palette, filter: &mut String, current: &str) -> Option<String> {
    let mut pick = None;
    let field = widgets::search_field(ui, filter, "Filter fonts, or type a path to a font file");
    let typed = filter.trim().to_owned();
    if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && (typed.contains('/') || typed.ends_with(".ttf") || typed.ends_with(".otf")) {
        pick = Some(typed.clone());
    }
    ui.add_space(4.0);
    let Some(families) = fonts::families() else {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            icons::spinner(ui.painter(), r.center(), 6.0, ui.input(|i| i.time), p.muted);
            ui.label(RichText::new("Looking for installed fonts…").color(p.muted));
        });
        ui.ctx().request_repaint();
        return pick;
    };
    let f = typed.to_lowercase();
    // Monospaced families first: Bookmark is designed around one.
    let mut list: Vec<&fonts::Family> = families.iter().filter(|x| f.is_empty() || x.name.to_lowercase().contains(&f)).collect();
    list.sort_by_key(|x| !x.monospaced);
    let mut row = |ui: &mut Ui, name: &str, tag: &str, value: &str| {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::CLICK);
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        let on = current.eq_ignore_ascii_case(value);
        let bg = if on { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
        ui.painter().rect_filled(rect, p.r(RADIUS_ROW), bg);
        ui.painter().text(pos2(rect.min.x + 10.0, rect.center().y), Align2::LEFT_CENTER, name, theme::mono(12.0), p.text);
        ui.painter().text(pos2(rect.max.x - 10.0, rect.center().y), Align2::RIGHT_CENTER, tag, theme::mono(10.5), p.faint);
        if resp.clicked() {
            pick = Some(value.to_owned());
        }
    };
    egui::ScrollArea::vertical().max_height(220.0).id_salt("font-list").show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        if f.is_empty() {
            row(ui, "SF Mono", "default", "");
        }
        for fam in list.iter().take(400) {
            row(ui, &fam.name, if fam.monospaced { "mono" } else { "" }, &fam.name);
        }
        if list.is_empty() {
            ui.label(RichText::new("No installed font matches.").color(p.faint));
        }
    });
    pick
}

/// A miniature of the window in a theme's colours.
fn theme_card(ui: &mut Ui, p: &Palette, t: &ThemeSpec, on: bool, accent: &str) -> egui::Response {
    let mut pal = t.palette();
    if let Some(a) = theme::parse_hex(accent) {
        pal.accent = a;
    }
    let (rect, resp) = ui.allocate_exact_size(vec2(124.0, 100.0), Sense::CLICK);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let card = Rect::from_min_size(rect.min + vec2(2.0, 2.0), vec2(120.0, 72.0));
    let painter = ui.painter();
    if on {
        painter.rect_stroke(card.expand(2.5), p.r(10), Stroke::new(2.0, p.accent), StrokeKind::Middle);
    } else if resp.hovered() {
        painter.rect_stroke(card.expand(2.0), p.r(10), Stroke::new(1.0, p.faint), StrokeKind::Middle);
    }
    painter.rect(card, p.r(8), pal.base, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    // Sidebar pane with a few rows, one selected.
    let side = Rect::from_min_max(card.min + vec2(5.0, 9.0), pos2(card.min.x + 40.0, card.max.y - 5.0));
    painter.rect(side, p.r(4), pal.pane, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    for (n, (w, c)) in [(22.0, pal.text), (18.0, pal.muted), (24.0, pal.muted), (14.0, pal.faint)].into_iter().enumerate() {
        let y = side.min.y + 7.0 + n as f32 * 9.0;
        if n == 1 {
            painter.rect_filled(Rect::from_min_size(pos2(side.min.x + 3.0, y - 3.0), vec2(side.width() - 6.0, 7.0)), 2.0, pal.selected);
        }
        painter.rect_filled(Rect::from_min_size(pos2(side.min.x + 6.0, y - 1.0), vec2(w, 2.5)), 1.0, c);
    }
    // Canvas with a page.
    let canvas = Rect::from_min_max(pos2(side.max.x + 4.0, side.min.y), pos2(card.max.x - 5.0, side.max.y));
    painter.rect(canvas, p.r(4), pal.canvas, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let page = Rect::from_center_size(canvas.center() + vec2(0.0, 3.0), vec2(42.0, canvas.height() - 6.0));
    painter.rect_filled(page, 1.5, pal.page_tint);
    let ink = theme::mix(Color32::from_gray(40), pal.page_tint, 0.15);
    for n in 0..4 {
        let y = page.min.y + 8.0 + n as f32 * 7.0;
        let w = if n == 3 { 20.0 } else { 32.0 };
        painter.rect_filled(Rect::from_min_size(pos2(page.min.x + 5.0, y), vec2(w, 2.0)), 1.0, ink.gamma_multiply(0.7));
    }
    // Title bar dots and the accent.
    for n in 0..3 {
        painter.circle_filled(pos2(card.min.x + 7.0 + n as f32 * 5.0, card.min.y + 5.0), 1.4, pal.faint);
    }
    painter.rect_filled(Rect::from_min_size(pos2(card.max.x - 22.0, card.min.y + 3.5), vec2(14.0, 3.0)), 1.5, pal.accent);
    // Name.
    let font = if on { theme::medium(11.5) } else { theme::mono(11.5) };
    let fg = if on || resp.hovered() { p.text } else { p.muted };
    painter.text(pos2(card.center().x, card.max.y + 13.0), Align2::CENTER_CENTER, &t.name, font, fg);
    resp
}

/// One theme in the editor's list.
fn theme_row(ui: &mut Ui, p: &Palette, t: &ThemeSpec, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::CLICK);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let bg = if on { p.selected } else if resp.hovered() { p.hover } else { Color32::TRANSPARENT };
    ui.painter().rect_filled(rect, p.r(RADIUS_ROW), bg);
    let pal = t.palette();
    let c = pos2(rect.min.x + 16.0, rect.center().y);
    ui.painter().circle(c, 7.0, pal.base, Stroke::new(1.0, p.border));
    ui.painter().circle_filled(c + vec2(2.5, 2.5), 3.0, pal.accent);
    let fg = if on || resp.hovered() { p.text } else { p.muted };
    ui.painter().text(pos2(rect.min.x + 32.0, rect.center().y), Align2::LEFT_CENTER, &t.name, theme::mono(12.0), fg);
    if t.builtin() {
        ui.painter().text(pos2(rect.max.x - 8.0, rect.center().y), Align2::RIGHT_CENTER, "built-in", theme::mono(10.0), p.faint);
    }
    resp
}

/// A colour square; clickable when `editable`.
fn color_chip(ui: &mut Ui, p: &Palette, c: Color32, editable: bool) -> egui::Response {
    let sense = if editable { Sense::CLICK } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 20.0), sense);
    let resp = if editable { resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Pick a colour") } else { resp };
    // A checkerboard under translucent colours.
    if c.a() < 255 {
        let half = Rect::from_min_size(rect.min, rect.size() / 2.0);
        ui.painter().rect_filled(rect, p.r(4), Color32::from_gray(200));
        ui.painter().rect_filled(half, 0.0, Color32::from_gray(150));
        ui.painter().rect_filled(half.translate(rect.size() / 2.0), 0.0, Color32::from_gray(150));
    }
    ui.painter().rect(rect, p.r(4), c, Stroke::new(1.0, if resp.hovered() { p.muted } else { p.border }), StrokeKind::Inside);
    resp
}

/// A key cap that removes itself on click (shows ✕ on hover).
fn removable_cap(ui: &mut Ui, p: &Palette, text: &str) -> egui::Response {
    let resp = key_cap(ui, p, text).interact(Sense::CLICK).on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Remove");
    if resp.hovered() {
        let r = resp.rect;
        ui.painter().rect(r, p.r(5), p.selected, Stroke::new(1.0, p.danger.gamma_multiply(0.6)), StrokeKind::Inside);
        let g = ui.painter().layout_no_wrap(text.to_owned(), theme::medium(11.0), p.danger);
        ui.painter().galley(r.center() - g.size() / 2.0, g, p.danger);
    }
    resp
}

fn recording_cap(ui: &mut Ui, p: &Palette, text: &str) {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::medium(11.0), p.accent);
    let size = vec2(galley.size().x + 14.0, (galley.size().y + 4.0).max(20.0));
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let pulse = (ui.input(|i| i.time) * 3.0).sin() as f32 * 0.25 + 0.75;
    ui.painter().rect(rect, p.r(5), p.accent.gamma_multiply(0.12), Stroke::new(1.0, p.accent.gamma_multiply(pulse)), StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, p.accent);
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
}

fn unique_name(cfg: &Config, base: &str) -> String {
    let mut name = base.to_owned();
    let mut n = 2;
    while cfg.themes.iter().any(|t| t.name == name) {
        name = format!("{base} {n}");
        n += 1;
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigning_moves_a_shortcut_between_commands() {
        let mut map = Keymap::default();
        let cmd_s = Seq::parse("cmd+s").unwrap();
        let msg = assign(&mut map, Cmd::Help, cmd_s).unwrap();
        assert!(msg.contains("no longer Save"), "{msg}");
        assert!(map.seqs(Cmd::Help).contains(&cmd_s));
        assert!(!map.seqs(Cmd::Save).contains(&cmd_s));
        assert!(assign(&mut map, Cmd::Help, Seq::parse("ctrl+k").unwrap()).is_err(), "a prefix can't stand alone");
        assert!(assign(&mut map, Cmd::Help, cmd_s).unwrap().contains("already"));
    }

    #[test]
    fn preferences_draw_every_section() {
        let ctx = egui::Context::default();
        let mut cfg = Config::defaults();
        let mut prefs = Prefs { open: true, ..Default::default() };
        for s in Section::ALL {
            prefs.section = s;
            for _ in 0..2 {
                let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))), ..Default::default() };
                let mut full = ctx.run_ui(input, |ui| {
                    let changes = prefs.show(ui.ctx(), &mut cfg, 3, &UpdateState::Idle);
                    assert!(changes.is_empty(), "{s:?}: drawing alone changes nothing: {changes:?}");
                });
                full.textures_delta.clear();
            }
        }
    }
}
