//! Bookmark's configuration: plain TOML files edited by Preferences and equally
//! comfortable to edit by hand.
//!
//! ```text
//! ~/.config/bookmark/            (%APPDATA%\Bookmark on Windows)
//!   settings.toml                appearance, viewing, markup, files, updates
//!   keys.toml                    keyboard shortcuts (see keys/)
//!   themes/*.toml                user themes (see theme.rs)
//! ```
//!
//! Files are only written when something is changed in Preferences (or when a
//! config file is opened from there). Writing preserves existing comments and
//! formatting. A background watcher picks up external edits within a second;
//! a malformed file is reported and the last good version stays active.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use eframe::egui;
use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Item, Table, Value};

use crate::keys::Keymap;
use crate::tabs::file_name;
use crate::theme::{self, ThemeSpec};

// --------------------------------------------------------------------- settings

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub appearance: Appearance,
    pub view: View,
    pub markup: MarkupPrefs,
    pub files: Files,
    pub updates: Updates,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub mode: Mode,
    pub light_theme: String,
    pub dark_theme: String,
    /// Overrides the themes' accent color (`""` = keep the theme's own).
    pub accent: String,
    /// Installed font family name, or a path to a font file (`""` = SF Mono).
    pub font: String,
    pub font_size: f32,
    pub roundness: f32,
    pub reduce_motion: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            mode: Mode::System,
            light_theme: "Bookmark Light".into(),
            dark_theme: "Bookmark Dark".into(),
            accent: String::new(),
            font: String::new(),
            font_size: theme::BASE_FONT_SIZE,
            roundness: 1.0,
            reduce_motion: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    System,
    Light,
    Dark,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    pub zoom: Zoom,
    /// Vertical gap between pages, in points.
    pub page_gap: f32,
    pub recolor: Recolor,
    /// Panes shown when Bookmark starts.
    pub sidebar: bool,
    pub tabs: bool,
    pub sidebar_tab: SidebarTab,
    /// Distance scrolled by `^E` / `^X` and arrow keys, in points.
    pub scroll_step: f32,
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: Zoom::FitWidth,
            page_gap: 16.0,
            recolor: Recolor::Off,
            sidebar: true,
            tabs: true,
            sidebar_tab: SidebarTab::Contents,
            scroll_step: 48.0,
        }
    }
}

/// Default zoom applied to newly opened documents.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Zoom {
    FitWidth,
    FitPage,
    /// `1.0` = 100%.
    Scale(f32),
}

impl TryFrom<String> for Zoom {
    type Error = String;

    fn try_from(raw: String) -> Result<Self, String> {
        match raw.trim() {
            "fit-width" => Ok(Zoom::FitWidth),
            "fit-page" => Ok(Zoom::FitPage),
            other => other
                .trim_end_matches('%')
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|pct| (10.0..=800.0).contains(pct))
                .map(|pct| Zoom::Scale(pct / 100.0))
                .ok_or_else(|| format!("zoom: \"{raw}\" should be \"fit-width\", \"fit-page\" or a percentage like \"100%\"")),
        }
    }
}

impl From<Zoom> for String {
    fn from(zoom: Zoom) -> String {
        match zoom {
            Zoom::FitWidth => "fit-width".into(),
            Zoom::FitPage => "fit-page".into(),
            Zoom::Scale(scale) => format!("{:.0}%", scale * 100.0),
        }
    }
}

/// Recoloring pages to match the theme: white paper and black ink become the
/// theme's paper and ink colors while preserving hues, for night reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Recolor {
    Off,
    /// Only when a dark theme is active.
    Dark,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarTab {
    Contents,
    Info,
    Markup,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MarkupPrefs {
    /// Highlighter color name: `yellow`, `green`, `blue`, `pink`, or `violet`.
    pub highlight: String,
    /// Pen color name: `ink`, `red`, `blue`, `green`, or `orange`.
    pub pen: String,
    /// Pen width in points: `1`, `2`, or `4`.
    pub pen_width: f32,
    /// Author name stored on new highlights and drawings.
    pub author: String,
}

impl Default for MarkupPrefs {
    fn default() -> Self {
        Self { highlight: "yellow".into(), pen: "ink".into(), pen_width: 2.0, author: String::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Files {
    /// Reopen documents at the page where you left off.
    pub restore_position: bool,
    /// Reopen the tabs that were open when Bookmark quit.
    pub reopen_tabs: bool,
    pub recent_limit: usize,
}

impl Default for Files {
    fn default() -> Self {
        Self { restore_position: true, reopen_tabs: false, recent_limit: 60 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Updates {
    /// Check GitHub for a newer Bookmark release when the app starts.
    pub check_on_startup: bool,
}

impl Default for Updates {
    fn default() -> Self {
        Self { check_on_startup: true }
    }
}

/// Inline documentation comments inserted into a freshly created `settings.toml`.
const SETTING_DOCS: &[(&str, &str)] = &[
    ("appearance", "How Bookmark looks. Your own themes go in the \"themes\" folder next to this file."),
    ("appearance.mode", "\"system\" follows the OS; or \"light\" or \"dark\""),
    ("appearance.light_theme", "Theme names, from the built-in ones or your themes folder"),
    ("appearance.accent", "Overrides the themes' accent colour, e.g. \"#c47a5a\" (\"\" = the theme's)"),
    ("appearance.font", "A font family, e.g. \"JetBrains Mono\", or a path to a .ttf/.otf file (\"\" = SF Mono)"),
    ("appearance.font_size", "Interface text size, 10–16"),
    ("appearance.roundness", "Corner roundness, 0 (square) to 2"),
    ("appearance.reduce_motion", "Turn off animations"),
    ("view", "Reading"),
    ("view.zoom", "Zoom for newly opened documents: \"fit-width\", \"fit-page\" or a percentage like \"100%\""),
    ("view.page_gap", "Space between pages, in points"),
    ("view.recolor", "Recolour pages to the theme's paper and ink: \"off\", \"dark\" (with dark themes) or \"always\""),
    ("view.sidebar", "Panes and sidebar tab shown at startup"),
    ("view.sidebar_tab", "\"contents\", \"info\" or \"markup\""),
    ("view.scroll_step", "How far one line scroll (^E, ^X, arrows) moves, in points"),
    ("markup", "Highlight & draw"),
    ("markup.highlight", "yellow, green, blue, pink or violet"),
    ("markup.pen", "ink, red, blue, green or orange"),
    ("markup.pen_width", "1, 2 or 4 points"),
    ("markup.author", "Your name, saved with your highlights and drawings"),
    ("files", "Files"),
    ("files.restore_position", "Reopen documents at the page you left them"),
    ("files.reopen_tabs", "Reopen the documents that were open when you quit"),
    ("files.recent_limit", "How many recent files to remember"),
    ("updates", "Updates"),
    ("updates.check_on_startup", "Check GitHub for a newer Bookmark release when the app starts"),
];

impl Settings {
    /// Parse `settings.toml` and warn about any unknown keys (typically typos).
    pub fn from_toml(text: &str) -> Result<(Settings, Vec<String>), String> {
        let doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
        let settings: Settings = toml_edit::de::from_document(doc.clone()).map_err(|e| e.to_string().trim().to_owned())?;
        let schema = serialize_to_document(&Settings::default());
        let mut unknown = Vec::new();
        collect_unknown_keys(doc.as_table(), schema.as_table(), "", &mut unknown);
        let warnings = unknown.into_iter().map(|key| format!("unknown setting `{key}`")).collect();
        Ok((settings.clamped(), warnings))
    }

    /// Render `settings.toml`, preserving comments and layout from `existing` if present.
    pub fn to_toml(&self, existing: Option<&str>) -> String {
        let mut doc = existing.and_then(|t| t.parse::<DocumentMut>().ok()).unwrap_or_else(default_template);
        merge_tables(doc.as_table_mut(), serialize_to_document(self).as_table());
        doc.to_string()
    }

    /// Clamp numeric settings to safe ranges.
    fn clamped(mut self) -> Self {
        self.appearance.font_size = self.appearance.font_size.clamp(10.0, 16.0);
        self.appearance.roundness = self.appearance.roundness.clamp(0.0, 2.0);
        self.view.page_gap = self.view.page_gap.clamp(0.0, 64.0);
        self.view.scroll_step = self.view.scroll_step.clamp(8.0, 400.0);
        self.files.recent_limit = self.files.recent_limit.clamp(1, 1000);
        self
    }
}

fn serialize_to_document(settings: &Settings) -> DocumentMut {
    let mut doc = toml_edit::ser::to_document(settings).expect("settings must serialize");
    // Convert top-level inline tables to standard `[section]` tables for hand editing.
    for (_, item) in doc.as_table_mut().iter_mut() {
        if let Some(inline) = item.as_inline_table_mut() {
            *item = Item::Table(std::mem::take(inline).into_table());
        }
    }
    doc
}

/// Build a freshly commented `settings.toml` from default values.
fn default_template() -> DocumentMut {
    let mut doc = serialize_to_document(&Settings::default());
    doc.as_table_mut()
        .decor_mut()
        .set_prefix("# Bookmark settings. Changes apply as soon as the file is saved.\n\n");
    for (section, item) in doc.as_table_mut().iter_mut() {
        let Some(table) = item.as_table_mut() else { continue };
        if let Some((_, comment)) = SETTING_DOCS.iter().find(|(k, _)| *k == section.get()) {
            table.decor_mut().set_prefix(format!("\n# {comment}\n"));
        }
        let keys: Vec<String> = table.iter().map(|(k, _)| k.to_owned()).collect();
        for key_name in keys {
            let full_path = format!("{}.{key_name}", section.get());
            if let Some((_, comment)) = SETTING_DOCS.iter().find(|(p, _)| *p == full_path)
                && let Some(mut key) = table.key_mut(&key_name)
            {
                key.leaf_decor_mut().set_prefix(format!("# {comment}\n"));
            }
        }
    }
    doc
}

fn collect_unknown_keys(actual: &Table, expected: &Table, prefix: &str, out: &mut Vec<String>) {
    for (key, item) in actual.iter() {
        let full_path = if prefix.is_empty() { key.to_owned() } else { format!("{prefix}.{key}") };
        match (item, expected.get(key)) {
            (_, None) => out.push(full_path),
            (Item::Table(sub), Some(Item::Table(expected_sub))) => collect_unknown_keys(sub, expected_sub, &full_path, out),
            _ => {}
        }
    }
}

/// Recursively update `existing` with values from `updated`, preserving surrounding
/// comments and spacing on unchanged or updated keys.
fn merge_tables(existing: &mut Table, updated: &Table) {
    for (key, item) in updated.iter() {
        match (existing.get_mut(key), item) {
            (Some(Item::Table(old_sub)), Item::Table(new_sub)) => merge_tables(old_sub, new_sub),
            (_, Item::Value(val)) => set_value_preserving_decor(existing, key, val.clone()),
            _ => {
                existing.insert(key, item.clone());
            }
        }
    }
}

/// Set `table[key] = value`, keeping any existing inline comments and spacing.
pub fn set_value_preserving_decor(table: &mut Table, key: &str, mut value: Value) {
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(existing) => {
            if existing.clone().decorated("", "").to_string() != value.clone().decorated("", "").to_string() {
                *value.decor_mut() = existing.decor().clone();
                *existing = value;
            }
        }
        None => {
            table.insert(key, Item::Value(value));
        }
    }
}

// ------------------------------------------------------------------------ files

pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("BOOKMARK_CONFIG_DIR") {
        return Some(dir.into());
    }
    // Screenshot runs and tests redirect data to a throwaway folder; isolate config there too.
    if let Some(dir) = std::env::var_os("BOOKMARK_DATA_DIR") {
        return Some(PathBuf::from(dir).join("config"));
    }
    if cfg!(windows) {
        return std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Bookmark"));
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|d| d.join("bookmark"))
}

/// Flags indicating which parts of the configuration changed during a reload.
#[derive(Default, Debug)]
pub struct ReloadedSections {
    pub settings: bool,
    pub keys: bool,
    pub themes: bool,
}

impl ReloadedSections {
    pub fn any(&self) -> bool {
        self.settings || self.keys || self.themes
    }
}

pub struct Config {
    pub dir: Option<PathBuf>,
    pub settings: Settings,
    pub keymap: Keymap,
    /// Built-in themes followed by user themes (a user theme with the same name replaces a built-in).
    pub themes: Vec<ThemeSpec>,
    /// Last-seen content per file, used to ignore our own writes and detect external edits.
    last_seen: HashMap<PathBuf, String>,
}

impl Config {
    /// Default configuration touching no files (used in tests).
    pub fn defaults() -> Self {
        Self {
            dir: None,
            settings: Settings::default(),
            keymap: Keymap::default(),
            themes: theme::builtin_themes(),
            last_seen: HashMap::new(),
        }
    }

    /// Load all configuration files from disk, returning any user-facing warnings/errors.
    pub fn load() -> (Self, Vec<String>) {
        let mut cfg = Self { dir: config_dir(), ..Self::defaults() };
        let mut problems = Vec::new();
        cfg.reload(&mut problems);
        (cfg, problems)
    }

    pub fn settings_path(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("settings.toml"))
    }

    pub fn keys_path(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("keys.toml"))
    }

    pub fn themes_dir(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("themes"))
    }

    /// Re-read any config files whose contents changed since we last read or wrote them.
    pub fn reload(&mut self, problems: &mut Vec<String>) -> ReloadedSections {
        ReloadedSections {
            settings: self.reload_settings(problems),
            keys: self.reload_keys(problems),
            themes: self.reload_themes(problems),
        }
    }

    fn reload_settings(&mut self, problems: &mut Vec<String>) -> bool {
        let Some(path) = self.settings_path() else { return false };
        let Some(text) = self.read_if_changed(&path) else { return false };
        match Settings::from_toml(&text) {
            Ok((parsed, warnings)) => {
                problems.extend(warnings.into_iter().map(|w| format!("settings.toml: {w}")));
                let changed = parsed != self.settings;
                self.settings = parsed;
                changed
            }
            Err(err) => {
                problems.push(format!("settings.toml: {err}"));
                false
            }
        }
    }

    fn reload_keys(&mut self, problems: &mut Vec<String>) -> bool {
        let Some(path) = self.keys_path() else { return false };
        let Some(text) = self.read_if_changed(&path) else { return false };
        match Keymap::from_toml(&text) {
            Ok((parsed, warnings)) => {
                problems.extend(warnings.into_iter().map(|w| format!("keys.toml: {w}")));
                let changed = parsed != self.keymap;
                self.keymap = parsed;
                changed
            }
            Err(err) => {
                problems.push(format!("keys.toml: {err}"));
                false
            }
        }
    }

    fn reload_themes(&mut self, problems: &mut Vec<String>) -> bool {
        let Some(dir) = self.themes_dir() else { return false };
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "toml")).collect())
            .unwrap_or_default();
        files.sort();

        // Detect deleted theme files as well as added or modified ones.
        let removed: Vec<PathBuf> = self
            .last_seen
            .keys()
            .filter(|path| path.starts_with(&dir) && !files.contains(path))
            .cloned()
            .collect();
        for path in &removed {
            self.last_seen.remove(path);
        }
        let mut any_changed = !removed.is_empty();
        for file in &files {
            any_changed |= self.read_if_changed(file).is_some();
        }
        if !any_changed {
            return false;
        }

        let mut loaded = theme::builtin_themes();
        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else { continue };
            match ThemeSpec::parse(&text, Some(file.clone())) {
                Ok(spec) => match loaded.iter().position(|existing| existing.name == spec.name) {
                    Some(idx) if loaded[idx].is_builtin() => loaded[idx] = spec,
                    Some(_) => problems.push(format!("themes/{}: another theme is already called \"{}\"", file_name(&file), spec.name)),
                    None => loaded.push(spec),
                },
                Err(err) => problems.push(format!("themes/{}: {err}", file_name(&file))),
            }
        }
        let changed = loaded != self.themes;
        self.themes = loaded;
        changed
    }

    /// Return the file's text if it differs from what we last read or wrote.
    fn read_if_changed(&mut self, path: &Path) -> Option<String> {
        let text = std::fs::read_to_string(path).ok()?;
        if self.last_seen.get(path) == Some(&text) {
            return None;
        }
        self.last_seen.insert(path.to_owned(), text.clone());
        Some(text)
    }

    fn write_atomic(&mut self, path: &Path, text: String) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        // Write-and-rename so neither an editor nor the watcher ever sees a partial file.
        let temp_path = path.with_extension("toml.tmp");
        std::fs::write(&temp_path, &text).with_context(|| format!("writing {}", temp_path.display()))?;
        std::fs::rename(&temp_path, path).with_context(|| format!("writing {}", path.display()))?;
        self.last_seen.insert(path.to_owned(), text);
        Ok(())
    }

    pub fn save_settings(&mut self) -> Result<()> {
        let path = self.settings_path().context("no folder for settings")?;
        let existing = std::fs::read_to_string(&path).ok();
        let text = self.settings.to_toml(existing.as_deref());
        self.write_atomic(&path, text)
    }

    pub fn save_keys(&mut self) -> Result<()> {
        let path = self.keys_path().context("no folder for settings")?;
        let existing = std::fs::read_to_string(&path).ok();
        let text = self.keymap.to_toml(existing.as_deref());
        self.write_atomic(&path, text)
    }

    /// Write a user theme to disk, choosing a unique filename if it is new.
    pub fn save_theme(&mut self, index: usize) -> Result<()> {
        let dir = self.themes_dir().context("no folder for themes")?;
        if self.themes[index].file.is_none() {
            let raw_slug: String = self.themes[index]
                .name
                .to_lowercase()
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '-' })
                .collect();
            let slug = raw_slug.trim_matches('-');
            let slug = if slug.is_empty() { "theme" } else { slug };

            let mut candidate = dir.join(format!("{slug}.toml"));
            let mut suffix = 2;
            while candidate.exists() {
                candidate = dir.join(format!("{slug}-{suffix}.toml"));
                suffix += 1;
            }
            self.themes[index].file = Some(candidate);
        }
        let path = self.themes[index].file.clone().unwrap();
        let text = self.themes[index].to_toml();
        self.write_atomic(&path, text)
    }

    /// Delete a user theme's file. Built-in themes cannot be deleted.
    pub fn delete_theme(&mut self, index: usize) -> Result<()> {
        let Some(path) = self.themes[index].file.clone() else { return Ok(()) };
        std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        self.last_seen.remove(&path);
        let removed_name = self.themes.remove(index).name;
        // If this user theme overrode a built-in theme of the same name, restore the built-in.
        if let Some(builtin) = theme::builtin_themes().into_iter().find(|t| t.name == removed_name) {
            self.themes.insert(index.min(self.themes.len()), builtin);
        }
        Ok(())
    }

    /// Look up the theme named `name` matching `dark`, or fall back to Bookmark's default.
    /// Returns `(theme, exact_match_found)`.
    pub fn theme(&self, name: &str, dark: bool) -> (&ThemeSpec, bool) {
        match self.themes.iter().find(|t| t.name == name && t.dark == dark) {
            Some(found) => (found, true),
            None => (
                self.themes.iter().find(|t| t.dark == dark && t.is_builtin()).expect("built-in themes exist"),
                false,
            ),
        }
    }
}

/// Watch `dir` on a background thread by polling metadata once per second
/// (just a few `stat` calls; wakes the UI only when a file changes).
pub fn watch(ctx: egui::Context, dir: PathBuf) -> Receiver<()> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("config-watch".into())
        .spawn(move || {
            let file_stamp = |path: &Path| {
                std::fs::metadata(path).ok().map(|meta| (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len()))
            };
            let take_snapshot = || {
                let mut stamps = vec![
                    file_stamp(&dir.join("settings.toml")),
                    file_stamp(&dir.join("keys.toml")),
                    file_stamp(&dir.join("themes")),
                ];
                if let Ok(entries) = std::fs::read_dir(dir.join("themes")) {
                    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                    files.sort();
                    stamps.extend(files.iter().map(|path| file_stamp(path)));
                }
                stamps
            };

            let mut previous = take_snapshot();
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let current = take_snapshot();
                if current != previous {
                    previous = current;
                    if tx.send(()).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        })
        .expect("spawn config watcher");
    rx
}

/// Open a config file in the user's default text editor, or a folder in the file manager.
pub fn open_in_external_app(path: &Path) {
    let _ = if cfg!(target_os = "macos") {
        let mut cmd = std::process::Command::new("open");
        if path.is_file() {
            cmd.arg("-t"); // default text editor, regardless of `.toml` association
        }
        cmd.arg(path).spawn()
    } else if cfg!(windows) {
        std::process::Command::new("explorer").arg(path).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(path).spawn()
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_settings_file_is_documented_and_round_trips() {
        let text = Settings::default().to_toml(None);
        assert!(text.contains("# \"system\" follows the OS"), "{text}");
        assert!(text.contains("[appearance]") && text.contains("font_size = 12.5"), "{text}");
        let (back, warnings) = Settings::from_toml(&text).unwrap();
        assert_eq!(back, Settings::default());
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn saving_keeps_comments_and_only_changes_values() {
        let mine = "# my settings\n[appearance]\nmode = \"dark\"   # always dark\nfont_size = 13\n";
        let (mut settings, _) = Settings::from_toml(mine).unwrap();
        assert_eq!(settings.appearance.mode, Mode::Dark);
        assert_eq!(settings.view, View::default(), "missing settings take their defaults");
        settings.appearance.font_size = 14.0;
        let text = settings.to_toml(Some(mine));
        assert!(
            text.starts_with("# my settings\n[appearance]\nmode = \"dark\"   # always dark\nfont_size = 14.0\n"),
            "{text}"
        );
        assert_eq!(Settings::from_toml(&text).unwrap().0, settings);
    }

    #[test]
    fn mistakes_are_reported() {
        let (_, warnings) = Settings::from_toml("[view]\nzom = \"fit-page\"\n").unwrap();
        assert_eq!(warnings, vec!["unknown setting `view.zom`".to_owned()]);
        let err = Settings::from_toml("[view]\nzoom = \"huge\"\n").unwrap_err();
        assert!(err.contains("fit-width"), "{err}");
        assert!(Settings::from_toml("[appearance]\nmode = \"sepia\"\n").is_err());
        let (s, _) = Settings::from_toml("[appearance]\nfont_size = 40\n").unwrap();
        assert_eq!(s.appearance.font_size, 16.0, "clamped");
        let (s, _) = Settings::from_toml("[view]\nzoom = \"125%\"\n").unwrap();
        assert_eq!(s.view.zoom, Zoom::Scale(1.25));
    }

    #[test]
    fn watcher_notices_edits() {
        let dir = std::env::temp_dir().join(format!("bookmark-watch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rx = watch(egui::Context::default(), dir.clone());
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(dir.join("keys.toml"), "save = [\"ctrl+g\"]\n").unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(3)).is_ok(), "a new keys.toml is noticed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_folder_load_save_and_reload() {
        let dir = std::env::temp_dir().join(format!("bookmark-config-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = Config { dir: Some(dir.clone()), ..Config::defaults() };
        let mut problems = Vec::new();
        assert!(!cfg.reload(&mut problems).any(), "nothing there yet");

        cfg.settings.view.page_gap = 30.0;
        cfg.save_settings().unwrap();
        assert!(!cfg.reload(&mut problems).any(), "our own write isn't a change");

        std::fs::write(dir.join("settings.toml"), "[view]\npage_gap = 8\n").unwrap();
        assert!(cfg.reload(&mut problems).settings);
        assert_eq!(cfg.settings.view.page_gap, 8.0);

        std::fs::create_dir_all(dir.join("themes")).unwrap();
        std::fs::write(
            dir.join("themes/moss.toml"),
            "name = \"Moss\"\nappearance = \"dark\"\n[colors]\naccent = \"#9bb87a\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("themes/broken.toml"), "appearance = \"dim\"\n").unwrap();
        assert!(cfg.reload(&mut problems).themes);
        assert!(cfg.theme("Moss", true).1);
        assert!(problems.iter().any(|p| p.contains("broken.toml")), "{problems:?}");
        assert!(!cfg.theme("Moss", false).1, "a dark theme can't be the light theme");

        std::fs::write(dir.join("settings.toml"), "[view\n").unwrap();
        problems.clear();
        cfg.reload(&mut problems);
        assert_eq!(cfg.settings.view.page_gap, 8.0, "a broken file keeps the last good settings");
        assert_eq!(problems.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
