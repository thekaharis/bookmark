//! Standard Preferences pages: Appearance, Viewing, Markup, Files, and Updates.

use eframe::egui::{RichText, Ui, vec2};

use crate::config::{Config, Mode, Recolor, SidebarTab, Zoom};
use crate::fonts;
use crate::markup::{HIGHLIGHTS, INKS, WIDTHS, color32};
use crate::theme::{self, Palette};
use crate::updater::{self, UpdateState};
use crate::widgets;

use super::layout::{dropdown, font_list, group, segmented, text_field};
use super::themes::theme_card;
use super::{Change, Prefs, Target};

/// Curated accent swatches offered in Appearance (any custom `#rrggbb` can also be typed).
const ACCENT_SWATCHES: [(&str, &str); 6] = [
    ("Slate", "#7b97b5"),
    ("Sage", "#87a17a"),
    ("Clay", "#c08268"),
    ("Plum", "#a487b4"),
    ("Ochre", "#c29d58"),
    ("Teal", "#5f9f99"),
];

impl Prefs {
    pub(super) fn appearance_page(&mut self, ui: &mut Ui, p: &Palette, cfg: &mut Config, changes: &mut Vec<Change>) {
        let mut changed = false;

        group(ui, p, "Theme", |rows| {
            rows.row("Appearance", Some(if cfg!(target_os = "macos") { "System follows macOS" } else { "System follows the desktop" }), |ui| {
                let appearance = &mut cfg.settings.appearance;
                let mut mode = appearance.mode;
                segmented(ui, &mut mode, &[(Mode::System, "System"), (Mode::Light, "Light"), (Mode::Dark, "Dark")], 240.0);
                changed |= mode != appearance.mode;
                appearance.mode = mode;
            });

            for dark in [false, true] {
                rows.block(|ui| {
                    ui.label(RichText::new(if dark { "Dark theme" } else { "Light theme" }).color(p.text));
                    ui.add_space(6.0);
                    let current = if dark {
                        cfg.settings.appearance.dark_theme.clone()
                    } else {
                        cfg.settings.appearance.light_theme.clone()
                    };
                    let active_name = cfg.theme(&current, dark).0.name.clone();
                    let mut chosen = None;
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
                        for spec in cfg.themes.iter().filter(|t| t.dark == dark) {
                            if theme_card(ui, p, spec, spec.name == active_name, &cfg.settings.appearance.accent).clicked() {
                                chosen = Some(spec.name.clone());
                            }
                        }
                    });
                    if let Some(name) = chosen {
                        let appearance = &mut cfg.settings.appearance;
                        *(if dark { &mut appearance.dark_theme } else { &mut appearance.light_theme }) = name;
                        changed = true;
                    }
                });
            }

            let theme_own_accent = {
                let a = &cfg.settings.appearance;
                let active_spec = if p.dark { cfg.theme(&a.dark_theme, true).0 } else { cfg.theme(&a.light_theme, false).0 };
                active_spec.palette().accent
            };
            rows.row("Accent colour", Some("Replaces the themes' own accent"), |ui| {
                let appearance = &mut cfg.settings.appearance;
                let mut hex_input = appearance.accent.clone();
                let field = text_field(ui, p, &mut hex_input, "#rrggbb", 84.0);
                if field.changed() && (hex_input.is_empty() || theme::parse_hex(&hex_input).is_some()) {
                    appearance.accent = hex_input;
                    changed = true;
                }
                ui.add_space(4.0);
                for (name, hex) in ACCENT_SWATCHES.iter().rev() {
                    let color = theme::parse_hex(hex).expect("built-in swatch hex is valid");
                    if widgets::swatch(ui, color, appearance.accent.eq_ignore_ascii_case(hex), name).clicked() {
                        appearance.accent = (*hex).into();
                        changed = true;
                    }
                }
                if widgets::swatch(ui, theme_own_accent, appearance.accent.is_empty(), "The theme's own").clicked() {
                    appearance.accent.clear();
                    changed = true;
                }
            });
        });

        group(ui, p, "Text", |rows| {
            rows.row("Font", Some("Any installed font, or a path to a font file"), |ui| {
                let font_setting = &cfg.settings.appearance.font;
                let label = if font_setting.is_empty() { if cfg!(target_os = "macos") { "SF Mono (default)" } else { "Hack (default)" }.to_owned() } else { font_setting.clone() };
                if dropdown(ui, p, &label, self.fonts_open).clicked() {
                    self.fonts_open = !self.fonts_open;
                    fonts::scan_in_background(ui.ctx());
                }
            });
            if self.fonts_open {
                rows.block(|ui| {
                    if let Some(font) = font_list(ui, p, &mut self.font_filter, &cfg.settings.appearance.font) {
                        cfg.settings.appearance.font = font;
                        self.fonts_open = false;
                        changed = true;
                    }
                });
            }
            rows.row("Text size", Some("Sidebar, tabs and dialogs; not the pages"), |ui| {
                changed |= widgets::stepper(ui, &mut cfg.settings.appearance.font_size, 0.5, 10.0..=16.0, |v| format!("{v:.1} pt"));
            });
        });

        group(ui, p, "Shape & motion", |rows| {
            rows.row("Roundness", Some("Corners of panes, buttons and pages"), |ui| {
                changed |= widgets::stepper(ui, &mut cfg.settings.appearance.roundness, 0.25, 0.0..=2.0, |v| {
                    if v == 0.0 { "Square".into() } else { format!("{:.0}%", v * 100.0) }
                });
            });
            rows.row("Reduce motion", Some("No fades or glides"), |ui| {
                changed |= widgets::toggle(ui, &mut cfg.settings.appearance.reduce_motion);
            });
        });

        if changed {
            changes.push(Change::Settings);
        }
    }

    pub(super) fn files_page(
        &mut self,
        ui: &mut Ui,
        p: &Palette,
        cfg: &mut Config,
        changes: &mut Vec<Change>,
        recent_count: usize,
        now: f64,
    ) {
        let mut changed = false;

        group(ui, p, "Opening documents", |rows| {
            rows.row("Remember the page", Some("Reopen documents where you left off"), |ui| {
                changed |= widgets::toggle(ui, &mut cfg.settings.files.restore_position);
            });
            rows.row("Reopen tabs", Some("Open the documents from last time when Bookmark starts"), |ui| {
                changed |= widgets::toggle(ui, &mut cfg.settings.files.reopen_tabs);
            });
        });

        group(ui, p, "Recent files", |rows| {
            rows.row("Remember", Some("How many recent files the finder lists"), |ui| {
                let mut limit = cfg.settings.files.recent_limit as f32;
                if widgets::stepper(ui, &mut limit, 10.0, 10.0..=500.0, |v| format!("{v:.0} files")) {
                    cfg.settings.files.recent_limit = limit as usize;
                    changed = true;
                }
            });
            rows.row(
                "Forget recent files",
                Some(&format!("{recent_count} remembered, with their pages and markers")),
                |ui| {
                    ui.add_enabled_ui(recent_count > 0, |ui| {
                        if self.confirm_button(ui, "clear-recent", "Clear", "Click again to clear", now) {
                            changes.push(Change::ClearRecent);
                            self.note = Some(("Recent files cleared".into(), false, now));
                        }
                    });
                },
            );
        });

        group(ui, p, "Configuration files", |rows| {
            let files = [
                ("settings.toml", "Everything on these pages", Target::Settings),
                ("keys.toml", "Keyboard shortcuts", Target::Keys),
                ("themes/", "Your themes, one file each", Target::Themes),
            ];
            for (name, description, target) in files {
                rows.row(name, Some(description), |ui| {
                    let label = if target == Target::Themes { "Open folder" } else { "Edit" };
                    if widgets::small_button(ui, label, false).clicked() {
                        changes.push(Change::Edit(target));
                    }
                });
            }
            rows.block(|ui| {
                ui.label(
                    RichText::new(
                        "Edits to these files apply as soon as they're saved. A file with a mistake is reported, and the last good version stays in use.",
                    )
                    .font(theme::mono(11.0))
                    .color(p.faint),
                );
            });
        });

        if changed {
            changes.push(Change::Settings);
        }
    }
}

pub(super) fn viewing_page(ui: &mut Ui, p: &Palette, cfg: &mut Config, changes: &mut Vec<Change>) {
    let mut changed = false;
    let view = &mut cfg.settings.view;

    group(ui, p, "Pages", |rows| {
        rows.row("Zoom", Some("For documents you open"), |ui| {
            #[derive(Clone, Copy, PartialEq)]
            enum ZoomMode {
                FitWidth,
                FitPage,
                Fixed,
            }
            let mut mode = match view.zoom {
                Zoom::FitWidth => ZoomMode::FitWidth,
                Zoom::FitPage => ZoomMode::FitPage,
                Zoom::Scale(_) => ZoomMode::Fixed,
            };
            let prev_mode = mode;
            if let Zoom::Scale(scale) = &mut view.zoom {
                let mut pct = *scale * 100.0;
                if widgets::stepper(ui, &mut pct, 25.0, 25.0..=400.0, |v| format!("{v:.0}%")) {
                    *scale = pct / 100.0;
                    changed = true;
                }
            }
            segmented(
                ui,
                &mut mode,
                &[(ZoomMode::FitWidth, "Fit width"), (ZoomMode::FitPage, "Fit page"), (ZoomMode::Fixed, "Fixed")],
                250.0,
            );
            if mode != prev_mode {
                view.zoom = match mode {
                    ZoomMode::FitWidth => Zoom::FitWidth,
                    ZoomMode::FitPage => Zoom::FitPage,
                    ZoomMode::Fixed => Zoom::Scale(1.0),
                };
                changed = true;
            }
        });
        rows.row("Space between pages", None, |ui| {
            changed |= widgets::stepper(ui, &mut view.page_gap, 4.0, 0.0..=64.0, |v| format!("{v:.0} pt"));
        });
        rows.row("Recolour pages", Some("Paper and ink take the theme's colours, for reading in the dark"), |ui| {
            let mut recolor = view.recolor;
            segmented(ui, &mut recolor, &[(Recolor::Off, "Off"), (Recolor::Dark, "Dark themes"), (Recolor::Always, "Always")], 270.0);
            changed |= recolor != view.recolor;
            view.recolor = recolor;
        });
        rows.row("Line scroll", Some("How far ^E, ^X and the arrow keys move"), |ui| {
            changed |= widgets::stepper(ui, &mut view.scroll_step, 8.0, 8.0..=200.0, |v| format!("{v:.0} pt"));
        });
    });

    group(ui, p, "When Bookmark starts", |rows| {
        rows.row("Show the sidebar", None, |ui| changed |= widgets::toggle(ui, &mut view.sidebar));
        rows.row("Show the tabs", None, |ui| changed |= widgets::toggle(ui, &mut view.tabs));
        rows.row("Sidebar opens on", None, |ui| {
            let mut tab = view.sidebar_tab;
            segmented(
                ui,
                &mut tab,
                &[(SidebarTab::Contents, "Contents"), (SidebarTab::Info, "Info"), (SidebarTab::Markup, "Markup")],
                250.0,
            );
            changed |= tab != view.sidebar_tab;
            view.sidebar_tab = tab;
        });
    });

    if changed {
        changes.push(Change::Settings);
    }
}

pub(super) fn markup_page(ui: &mut Ui, p: &Palette, cfg: &mut Config, changes: &mut Vec<Change>) {
    let mut changed = false;
    let markup = &mut cfg.settings.markup;

    group(ui, p, "Tools", |rows| {
        rows.row("Highlighter", Some("Remembered when you pick one in the sidebar"), |ui| {
            for (name, rgb) in HIGHLIGHTS.iter().rev() {
                if widgets::swatch(ui, color32(*rgb), markup.highlight.eq_ignore_ascii_case(name), name).clicked() {
                    markup.highlight = name.to_lowercase();
                    changed = true;
                }
            }
        });
        rows.row("Pen", None, |ui| {
            for (name, rgb) in INKS.iter().rev() {
                if widgets::swatch(ui, color32(*rgb), markup.pen.eq_ignore_ascii_case(name), name).clicked() {
                    markup.pen = name.to_lowercase();
                    changed = true;
                }
            }
        });
        rows.row("Pen width", None, |ui| {
            let mut width_idx = WIDTHS.iter().position(|&w| w == markup.pen_width).unwrap_or(1);
            let labels: Vec<(usize, String)> = WIDTHS.iter().enumerate().map(|(i, w)| (i, format!("{w} pt"))).collect();
            let options: Vec<(usize, &str)> = labels.iter().map(|(i, s)| (*i, s.as_str())).collect();
            let prev = width_idx;
            segmented(ui, &mut width_idx, &options, 180.0);
            if width_idx != prev {
                markup.pen_width = WIDTHS[width_idx];
                changed = true;
            }
        });
    });

    group(ui, p, "Author", |rows| {
        rows.row("Your name", Some("Saved with your highlights and drawings, as PDF readers show it"), |ui| {
            changed |= text_field(ui, p, &mut markup.author, "Anonymous", 200.0).changed();
        });
    });

    if changed {
        changes.push(Change::Settings);
    }
}

pub(super) fn updates_page(
    ui: &mut Ui,
    p: &Palette,
    cfg: &mut Config,
    state: &UpdateState,
    changes: &mut Vec<Change>,
) {
    let mut changed = false;
    let current = updater::current_version_str();

    group(ui, p, "Bookmark", |rows| {
        let subtitle = match state {
            UpdateState::Idle => format!("Installed version {current}"),
            UpdateState::Checking => "Checking GitHub for a newer release…".to_owned(),
            UpdateState::UpToDate => format!("Bookmark {current} is up to date"),
            UpdateState::Available(rel) => format!("Bookmark {} is available (you have {current})", rel.version),
            UpdateState::Downloading { release, downloaded, total } => match updater::progress_pct(*downloaded, *total) {
                Some(pct) => format!("Downloading Bookmark {} ({pct}%)…", release.version),
                None => format!("Downloading Bookmark {}…", release.version),
            },
            UpdateState::Installing { release } => format!("Preparing Bookmark {}…", release.version),
            UpdateState::ReadyToRestart { release, .. } => format!("Bookmark {} is ready to install", release.version),
            UpdateState::Error(err) => format!("Couldn't check for updates: {err}"),
        };

        rows.row(&format!("Version {current}"), Some(&subtitle), |ui| match state {
            UpdateState::Available(rel) => {
                let label = if rel.asset.is_some() { "Update now" } else { "Open release" };
                if widgets::small_button(ui, label, true).clicked() {
                    changes.push(Change::InstallUpdate);
                }
            }
            UpdateState::ReadyToRestart { .. } => {
                if widgets::small_button(ui, "Restart to update", true).clicked() {
                    changes.push(Change::InstallUpdate);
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
                    changes.push(Change::CheckUpdates);
                }
            }
        });

        rows.row("Check on startup", Some("Look for a newer release on GitHub when Bookmark opens"), |ui| {
            changed |= widgets::toggle(ui, &mut cfg.settings.updates.check_on_startup);
        });
    });

    if changed {
        changes.push(Change::Settings);
    }
}
