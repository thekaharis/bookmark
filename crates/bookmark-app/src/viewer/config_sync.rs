//! Configuration synchronization: applying themes, fonts, keymaps, and markup
//! defaults, debouncing saves to disk, and hot-reloading external file edits.

use eframe::egui::{self, ThemePreference};

use crate::config::{self, Mode};
use crate::keys;
use crate::markup::{HIGHLIGHTS, INKS, WIDTHS};
use crate::prefs::{Change, Target};
use crate::theme;

use super::{SAVE_DEBOUNCE_SECS, Viewer};

impl Viewer {
    /// Apply the current configuration: palette, fonts, keymap, author, and recent limit.
    pub(super) fn apply_config(&mut self, ctx: &egui::Context) {
        let appearance = &self.cfg.settings.appearance;
        let mut look = theme::Look {
            light: self.cfg.theme(&appearance.light_theme, false).0.palette(),
            dark: self.cfg.theme(&appearance.dark_theme, true).0.palette(),
            scale: appearance.font_size / theme::BASE_FONT_SIZE,
            motion: if appearance.reduce_motion { 0.0 } else { 1.0 },
        };
        for palette in [&mut look.light, &mut look.dark] {
            if let Some(accent) = theme::parse_hex(&appearance.accent) {
                palette.accent = accent;
                palette.accent_text = theme::contrast_text_on(accent);
            }
            palette.roundness = appearance.roundness;
        }
        theme::apply(ctx, look);

        // The screenshot harness may pin a specific light/dark mode.
        match self.shot.as_ref().and_then(|s| s.theme) {
            Some(forced) => ctx.set_theme(forced),
            None => ctx.set_theme(match appearance.mode {
                Mode::System => ThemePreference::System,
                Mode::Light => ThemePreference::Light,
                Mode::Dark => ThemePreference::Dark,
            }),
        }

        // Reload fonts only when the font setting actually changes (rebuilding the glyph atlas is expensive).
        if self.active_font.as_deref() != Some(appearance.font.as_str()) {
            let font_name = appearance.font.clone();
            let (regular, medium, fallbacks) = if font_name.trim().is_empty() {
                let (regular, medium) = theme::default_fonts();
                (regular, medium, Vec::new()) // SF Mono already includes key symbols
            } else {
                match crate::fonts::resolve(&font_name, crate::recent::data_dir().as_deref()) {
                    // User-chosen fonts may lack ⌘ and friends: SF Mono and Apple Symbols stand in.
                    Ok((regular, medium)) => (Some(regular), medium, theme::symbol_fallbacks()),
                    Err(err) => {
                        self.toast(ctx, format!("Error: font: {err}"));
                        let (regular, medium) = theme::default_fonts();
                        (regular, medium, Vec::new())
                    }
                }
            };
            theme::set_fonts(ctx, regular, medium, fallbacks);
            self.active_font = Some(font_name);
        }

        let settings = &self.cfg.settings;
        keys::set_keymap(self.cfg.keymap.clone());
        self.worker.set_author(&settings.markup.author);
        self.recent.set_limit(settings.files.recent_limit);

        let selected_themes = [
            (settings.appearance.light_theme.clone(), false),
            (settings.appearance.dark_theme.clone(), true),
        ];
        for (name, is_dark) in selected_themes {
            if !self.cfg.theme(&name, is_dark).1 {
                let kind = if is_dark { "dark" } else { "light" };
                let msg = format!("Error: no {kind} theme called \"{name}\"; using Bookmark's");
                if !self.toasts.iter().any(|t| t.text == msg) {
                    self.toast(ctx, msg);
                }
            }
        }
    }

    /// Sync the sidebar's highlighter and pen selectors from saved settings.
    pub(super) fn markup_from_settings(&mut self) {
        let markup_cfg = &self.cfg.settings.markup;
        let find_color = |list: &[(&str, [f32; 3])], name: &str| {
            list.iter().position(|(n, _)| n.eq_ignore_ascii_case(name))
        };
        self.markup.highlight = find_color(&HIGHLIGHTS, &markup_cfg.highlight).unwrap_or(0);
        self.markup.ink = find_color(&INKS, &markup_cfg.pen).unwrap_or(0);
        self.markup.width = WIDTHS.iter().position(|&w| w == markup_cfg.pen_width).unwrap_or(1);
    }

    /// Persist highlighter and pen choices made in the markup sidebar back into settings.
    pub(super) fn markup_to_settings(&mut self, now: f64) {
        let markup_cfg = &mut self.cfg.settings.markup;
        let highlight = HIGHLIGHTS[self.markup.highlight].0;
        let ink = INKS[self.markup.ink].0;
        let width = WIDTHS[self.markup.width];
        if !markup_cfg.highlight.eq_ignore_ascii_case(highlight)
            || !markup_cfg.pen.eq_ignore_ascii_case(ink)
            || markup_cfg.pen_width != width
        {
            markup_cfg.highlight = highlight.to_lowercase();
            markup_cfg.pen = ink.to_lowercase();
            markup_cfg.pen_width = width;
            self.unsaved.settings = true;
            self.unsaved.since = now;
        }
    }

    /// Apply changes emitted by the Preferences window and queue them for saving.
    pub(super) fn prefs_changed(&mut self, ctx: &egui::Context, changes: Vec<Change>) {
        if changes.is_empty() {
            return;
        }
        let now = ctx.input(|i| i.time);
        let mut needs_apply = false;
        for change in changes {
            match change {
                Change::Settings => {
                    self.unsaved.settings = true;
                    self.markup_from_settings();
                    needs_apply = true;
                }
                Change::Keys => {
                    self.unsaved.keys = true;
                    needs_apply = true;
                }
                Change::Theme(index) => {
                    if !self.unsaved.themes.contains(&index) {
                        self.unsaved.themes.push(index);
                    }
                    needs_apply = true;
                }
                Change::Themes => {
                    // Already written to disk; indices of queued themes may have shifted.
                    self.flush_config(ctx);
                    needs_apply = true;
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
        if needs_apply {
            self.apply_config(ctx);
        }
    }

    /// Write queued config changes. When `force` is false, waits until edits pause.
    pub(super) fn save_config(&mut self, ctx: &egui::Context, force: bool) {
        if !self.unsaved.any() {
            return;
        }
        let now = ctx.input(|i| i.time);
        let remaining = SAVE_DEBOUNCE_SECS - (now - self.unsaved.since);
        if !force && remaining > 0.0 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining));
            return;
        }
        self.flush_config(ctx);
    }

    /// Flush all queued config files and show any write errors as toasts.
    pub(super) fn flush_config(&mut self, ctx: &egui::Context) {
        for err in self.write_unsaved_config() {
            self.toast(ctx, format!("Error: couldn't save settings: {err:#}"));
        }
    }

    /// Write every dirty config file to disk, returning any errors encountered.
    pub(super) fn write_unsaved_config(&mut self) -> Vec<anyhow::Error> {
        let unsaved = std::mem::take(&mut self.unsaved);
        let mut errors = Vec::new();
        if unsaved.settings {
            errors.extend(self.cfg.save_settings().err());
        }
        if unsaved.keys {
            errors.extend(self.cfg.save_keys().err());
        }
        for index in unsaved.themes {
            if self.cfg.themes.get(index).is_some_and(|t| !t.is_builtin()) {
                errors.extend(self.cfg.save_theme(index).err());
            }
        }
        errors
    }

    /// Open a config file or directory in the user's external app, creating it first if missing.
    pub(super) fn edit_config_file(&mut self, ctx: &egui::Context, target: Target) {
        self.flush_config(ctx);
        let path = match target {
            Target::Settings => self.cfg.settings_path(),
            Target::Keys => self.cfg.keys_path(),
            Target::Themes => self.cfg.themes_dir(),
            Target::Theme(index) => self.cfg.themes.get(index).and_then(|t| t.file.clone()),
        };
        let Some(path) = path else { return };
        let prepared = match target {
            Target::Settings if !path.exists() => self.cfg.save_settings(),
            Target::Keys if !path.exists() => self.cfg.save_keys(),
            Target::Themes => std::fs::create_dir_all(&path).map_err(Into::into),
            _ => Ok(()),
        };
        match prepared {
            Ok(()) => config::open_in_external_app(&path),
            Err(err) => self.toast(ctx, format!("Error: {err:#}")),
        }
    }

    /// Reload config files edited outside Bookmark.
    pub(super) fn watch_config(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.cfg_watch else { return };
        if rx.try_iter().count() == 0 {
            return;
        }
        let mut problems = Vec::new();
        let reloaded = self.cfg.reload(&mut problems);
        for problem in problems {
            self.toast(ctx, format!("Error: {problem}"));
        }
        if reloaded.any() {
            if reloaded.settings {
                self.markup_from_settings();
            }
            self.apply_config(ctx);
        }
    }
}
