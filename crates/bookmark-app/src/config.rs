//! Bookmark's configuration: plain TOML files that the Preferences window
//! edits, and that can just as well be edited by hand.
//!
//! ```text
//! ~/.config/bookmark/            (%APPDATA%\Bookmark on Windows)
//!   settings.toml                appearance, viewing, markup, files
//!   keys.toml                    keyboard shortcuts (see keys.rs)
//!   themes/*.toml                your own themes (see theme.rs)
//! ```
//!
//! Files are only written when something is changed in Preferences (or a
//! file is opened from there). Writing keeps the comments and layout of an
//! existing file. A watcher picks up edits made elsewhere within a second.
//! A file with a mistake is reported and the last good version stays in use.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use eframe::egui;
use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Item, Table, Value};

use crate::keys::Keymap;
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
    /// Replaces the themes' accent colour ("" = keep the theme's).
    pub accent: String,
    /// Font family name, or a path to a font file ("" = SF Mono).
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
    /// Space between pages, in points.
    pub page_gap: f32,
    pub recolor: Recolor,
    /// Panes shown when Bookmark starts.
    pub sidebar: bool,
    pub tabs: bool,
    pub sidebar_tab: SidebarTab,
    /// How far ^E / ^X and the arrow keys scroll, in points.
    pub scroll_step: f32,
}

impl Default for View {
    fn default() -> Self {
        Self { zoom: Zoom::FitWidth, page_gap: 16.0, recolor: Recolor::Off, sidebar: true, tabs: true, sidebar_tab: SidebarTab::Contents, scroll_step: 48.0 }
    }
}

/// The zoom new documents open at.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Zoom {
    FitWidth,
    FitPage,
    /// 1.0 = 100%.
    Scale(f32),
}

impl TryFrom<String> for Zoom {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        match s.trim() {
            "fit-width" => Ok(Zoom::FitWidth),
            "fit-page" => Ok(Zoom::FitPage),
            t => t
                .trim_end_matches('%')
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|v| (10.0..=800.0).contains(v))
                .map(|v| Zoom::Scale(v / 100.0))
                .ok_or_else(|| format!("zoom: \"{s}\" should be \"fit-width\", \"fit-page\" or a percentage like \"100%\"")),
        }
    }
}

impl From<Zoom> for String {
    fn from(z: Zoom) -> String {
        match z {
            Zoom::FitWidth => "fit-width".into(),
            Zoom::FitPage => "fit-page".into(),
            Zoom::Scale(s) => format!("{:.0}%", s * 100.0),
        }
    }
}

/// Recolouring pages to the theme: white paper and black ink become the
/// theme's paper and ink colours (hues are kept), for reading at night.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Recolor {
    Off,
    /// Only while a dark theme is showing.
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
    /// Highlighter colour: yellow, green, blue, pink or violet.
    pub highlight: String,
    /// Pen colour: ink, red, blue, green or orange.
    pub pen: String,
    /// Pen width in points: 1, 2 or 4.
    pub pen_width: f32,
    /// Stored as the author of new highlights and drawings.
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
    /// Reopen documents at the page you left them.
    pub restore_position: bool,
    /// Reopen the documents that were open when Bookmark quit.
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

/// Comments for a fresh `settings.toml`, by key path.
const DOCS: &[(&str, &str)] = &[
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
    /// Read `settings.toml`. Unknown keys are reported (they're usually typos).
    pub fn from_toml(text: &str) -> Result<(Settings, Vec<String>), String> {
        let doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
        let settings: Settings = toml_edit::de::from_document(doc.clone()).map_err(|e| e.to_string().trim().to_owned())?;
        let known = to_document(&Settings::default());
        let mut unknown = Vec::new();
        unknown_keys(doc.as_table(), known.as_table(), "", &mut unknown);
        Ok((settings.clamped(), unknown.into_iter().map(|k| format!("unknown setting `{k}`")).collect()))
    }

    /// The text of `settings.toml`, keeping an `existing` file's comments.
    pub fn to_toml(&self, existing: Option<&str>) -> String {
        let mut doc = existing.and_then(|t| t.parse::<DocumentMut>().ok()).unwrap_or_else(template);
        merge(doc.as_table_mut(), to_document(self).as_table());
        doc.to_string()
    }

    /// Numbers kept in their sane ranges.
    fn clamped(mut self) -> Self {
        let a = &mut self.appearance;
        a.font_size = a.font_size.clamp(10.0, 16.0);
        a.roundness = a.roundness.clamp(0.0, 2.0);
        let v = &mut self.view;
        v.page_gap = v.page_gap.clamp(0.0, 64.0);
        v.scroll_step = v.scroll_step.clamp(8.0, 400.0);
        self.files.recent_limit = self.files.recent_limit.clamp(1, 1000);
        self
    }
}

fn to_document(s: &Settings) -> DocumentMut {
    let mut doc = toml_edit::ser::to_document(s).expect("settings serialize");
    // The serializer writes sections as inline tables; a hand-editable file wants [sections].
    for (_, item) in doc.as_table_mut().iter_mut() {
        if let Some(t) = item.as_inline_table_mut() {
            *item = Item::Table(std::mem::take(t).into_table());
        }
    }
    doc
}

/// A fresh `settings.toml`: the defaults, with a comment above each setting.
fn template() -> DocumentMut {
    let mut doc = to_document(&Settings::default());
    doc.as_table_mut().decor_mut().set_prefix("# Bookmark settings. Changes apply as soon as the file is saved.\n\n");
    for (section, item) in doc.as_table_mut().iter_mut() {
        let Some(table) = item.as_table_mut() else { continue };
        if let Some((_, doc)) = DOCS.iter().find(|(k, _)| *k == section.get()) {
            table.decor_mut().set_prefix(format!("\n# {doc}\n"));
        }
        let keys: Vec<String> = table.iter().map(|(k, _)| k.to_owned()).collect();
        for k in keys {
            let path = format!("{}.{k}", section.get());
            if let Some((_, doc)) = DOCS.iter().find(|(p, _)| *p == path)
                && let Some(mut key) = table.key_mut(&k)
            {
                key.leaf_decor_mut().set_prefix(format!("# {doc}\n"));
            }
        }
    }
    doc
}

fn unknown_keys(have: &Table, known: &Table, path: &str, out: &mut Vec<String>) {
    for (k, item) in have.iter() {
        let full = if path.is_empty() { k.to_owned() } else { format!("{path}.{k}") };
        match (item, known.get(k)) {
            (_, None) => out.push(full),
            (Item::Table(t), Some(Item::Table(kt))) => unknown_keys(t, kt, &full, out),
            _ => {}
        }
    }
}

/// Copy `new` into `existing`, changing only values that differ and keeping
/// each value's surrounding comments and spacing.
fn merge(existing: &mut Table, new: &Table) {
    for (k, item) in new.iter() {
        match (existing.get_mut(k), item) {
            (Some(Item::Table(old)), Item::Table(t)) => merge(old, t),
            (_, Item::Value(v)) => set_value(existing, k, v.clone()),
            _ => {
                existing.insert(k, item.clone());
            }
        }
    }
}

/// Set `table[key] = value`, keeping the old value's decor (comments, spacing).
pub fn set_value(table: &mut Table, key: &str, mut value: Value) {
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => {
            if old.clone().decorated("", "").to_string() != value.clone().decorated("", "").to_string() {
                *value.decor_mut() = old.decor().clone();
                *old = value;
            }
        }
        None => {
            table.insert(key, Item::Value(value));
        }
    }
}

// ------------------------------------------------------------------------ files

pub fn config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("BOOKMARK_CONFIG_DIR") {
        return Some(d.into());
    }
    // Screenshot runs and tests point the data folder somewhere throwaway; keep config there too.
    if let Some(d) = std::env::var_os("BOOKMARK_DATA_DIR") {
        return Some(PathBuf::from(d).join("config"));
    }
    if cfg!(windows) {
        return std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Bookmark"));
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|d| d.join("bookmark"))
}

/// Which parts of the configuration a reload changed.
#[derive(Default, Debug)]
pub struct Changed {
    pub settings: bool,
    pub keys: bool,
    pub themes: bool,
}

impl Changed {
    pub fn any(&self) -> bool {
        self.settings || self.keys || self.themes
    }
}

pub struct Config {
    pub dir: Option<PathBuf>,
    pub settings: Settings,
    pub keymap: Keymap,
    /// Built-in themes, then the user's (a user theme replaces a built-in of the same name).
    pub themes: Vec<ThemeSpec>,
    /// File contents as last read or written, to notice real changes (and not our own writes).
    seen: HashMap<PathBuf, String>,
}

impl Config {
    /// Everything at its defaults, touching no files (for tests).
    pub fn defaults() -> Self {
        Self { dir: None, settings: Settings::default(), keymap: Keymap::default(), themes: theme::builtin_themes(), seen: HashMap::new() }
    }

    /// Read every config file. Problems are returned for the user to see.
    pub fn load() -> (Self, Vec<String>) {
        let mut c = Self { dir: config_dir(), ..Self::defaults() };
        let mut problems = Vec::new();
        c.reload(&mut problems);
        (c, problems)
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

    /// Re-read files whose contents changed since we last saw them.
    pub fn reload(&mut self, problems: &mut Vec<String>) -> Changed {
        let mut changed = Changed::default();
        if let Some(path) = self.settings_path()
            && let Some(text) = self.fresh(&path)
        {
            match Settings::from_toml(&text) {
                Ok((s, warnings)) => {
                    problems.extend(warnings.into_iter().map(|w| format!("settings.toml: {w}")));
                    changed.settings = s != self.settings;
                    self.settings = s;
                }
                Err(e) => problems.push(format!("settings.toml: {e}")),
            }
        }
        if let Some(path) = self.keys_path()
            && let Some(text) = self.fresh(&path)
        {
            match Keymap::from_toml(&text) {
                Ok((k, warnings)) => {
                    problems.extend(warnings.into_iter().map(|w| format!("keys.toml: {w}")));
                    changed.keys = k != self.keymap;
                    self.keymap = k;
                }
                Err(e) => problems.push(format!("keys.toml: {e}")),
            }
        }
        if let Some(dir) = self.themes_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
                .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "toml")).collect())
                .unwrap_or_default();
            files.sort();
            // Theme files that were deleted, then new or edited ones.
            let gone: Vec<PathBuf> = self.seen.keys().filter(|k| k.starts_with(&dir) && !files.contains(k)).cloned().collect();
            for g in &gone {
                self.seen.remove(g);
            }
            let mut any_fresh = !gone.is_empty();
            for f in &files {
                any_fresh |= self.fresh(f).is_some();
            }
            if any_fresh {
                let mut themes = theme::builtin_themes();
                for f in files {
                    let Ok(text) = std::fs::read_to_string(&f) else { continue };
                    match ThemeSpec::parse(&text, Some(f.clone())) {
                        Ok(t) => match themes.iter().position(|x| x.name == t.name) {
                            Some(i) if themes[i].builtin() => themes[i] = t,
                            Some(_) => problems.push(format!("themes/{}: another theme is already called \"{}\"", file_name(&f), t.name)),
                            None => themes.push(t),
                        },
                        Err(e) => problems.push(format!("themes/{}: {e}", file_name(&f))),
                    }
                }
                changed.themes = themes != self.themes;
                self.themes = themes;
            }
        }
        changed
    }

    /// The file's text if it differs from what we last saw (or wrote).
    fn fresh(&mut self, path: &Path) -> Option<String> {
        let text = std::fs::read_to_string(path).ok()?;
        if self.seen.get(path) == Some(&text) {
            return None;
        }
        self.seen.insert(path.to_owned(), text.clone());
        Some(text)
    }

    fn write(&mut self, path: &Path, text: String) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        // Write-and-rename, so neither an editor nor the watcher ever sees half a file.
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, &text).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
        self.seen.insert(path.to_owned(), text);
        Ok(())
    }

    pub fn save_settings(&mut self) -> Result<()> {
        let path = self.settings_path().context("no folder for settings")?;
        let existing = std::fs::read_to_string(&path).ok();
        let text = self.settings.to_toml(existing.as_deref());
        self.write(&path, text)
    }

    pub fn save_keys(&mut self) -> Result<()> {
        let path = self.keys_path().context("no folder for settings")?;
        let existing = std::fs::read_to_string(&path).ok();
        let text = self.keymap.to_toml(existing.as_deref());
        self.write(&path, text)
    }

    /// Write a user theme to its file (giving it one if it's new).
    pub fn save_theme(&mut self, i: usize) -> Result<()> {
        let dir = self.themes_dir().context("no folder for themes")?;
        if self.themes[i].file.is_none() {
            let slug: String = self.themes[i].name.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
            let slug = slug.trim_matches('-').to_owned();
            let slug = if slug.is_empty() { "theme".to_owned() } else { slug };
            let mut path = dir.join(format!("{slug}.toml"));
            let mut n = 2;
            while path.exists() {
                path = dir.join(format!("{slug}-{n}.toml"));
                n += 1;
            }
            self.themes[i].file = Some(path);
        }
        let path = self.themes[i].file.clone().unwrap();
        let text = self.themes[i].to_toml();
        self.write(&path, text)
    }

    /// Delete a user theme's file. Built-in themes can't be deleted.
    pub fn delete_theme(&mut self, i: usize) -> Result<()> {
        let Some(path) = self.themes[i].file.clone() else { return Ok(()) };
        std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        self.seen.remove(&path);
        let name = self.themes.remove(i).name;
        // If it replaced a built-in theme of the same name, bring that one back.
        if let Some(b) = theme::builtin_themes().into_iter().find(|t| t.name == name) {
            self.themes.insert(i.min(self.themes.len()), b);
        }
        Ok(())
    }

    /// The theme called `name` with the right appearance, or Bookmark's own.
    pub fn theme(&self, name: &str, dark: bool) -> (&ThemeSpec, bool) {
        match self.themes.iter().find(|t| t.name == name && t.dark == dark) {
            Some(t) => (t, true),
            None => (self.themes.iter().find(|t| t.dark == dark && t.builtin()).expect("built-in themes exist"), false),
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Watch the config folder: polls file times once a second (a handful of
/// `stat` calls, no wakeups of the UI unless something changed).
pub fn watch(ctx: egui::Context, dir: PathBuf) -> Receiver<()> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("config-watch".into())
        .spawn(move || {
            let stamp = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
            let snapshot = || {
                let mut s = vec![stamp(&dir.join("settings.toml")), stamp(&dir.join("keys.toml")), stamp(&dir.join("themes"))];
                if let Ok(rd) = std::fs::read_dir(dir.join("themes")) {
                    let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                    files.sort();
                    s.extend(files.iter().map(|f| stamp(f)));
                }
                s
            };
            let mut last = snapshot();
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let now = snapshot();
                if now != last {
                    last = now;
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

/// Open a file in the default text editor, or a folder in the file manager.
pub fn reveal(path: &Path) {
    let _ = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        if path.is_file() {
            c.arg("-t"); // the default text editor, whatever .toml is associated with
        }
        c.arg(path).spawn()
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
        let (mut s, _) = Settings::from_toml(mine).unwrap();
        assert_eq!(s.appearance.mode, Mode::Dark);
        assert_eq!(s.view, View::default(), "missing settings take their defaults");
        s.appearance.font_size = 14.0;
        let text = s.to_toml(Some(mine));
        assert!(text.starts_with("# my settings\n[appearance]\nmode = \"dark\"   # always dark\nfont_size = 14.0\n"), "{text}");
        assert_eq!(Settings::from_toml(&text).unwrap().0, s);
    }

    #[test]
    fn mistakes_are_reported() {
        let (_, w) = Settings::from_toml("[view]\nzom = \"fit-page\"\n").unwrap();
        assert_eq!(w, vec!["unknown setting `view.zom`".to_owned()]);
        let e = Settings::from_toml("[view]\nzoom = \"huge\"\n").unwrap_err();
        assert!(e.contains("fit-width"), "{e}");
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
        let mut c = Config { dir: Some(dir.clone()), ..Config::defaults() };
        let mut problems = Vec::new();
        assert!(!c.reload(&mut problems).any(), "nothing there yet");

        c.settings.view.page_gap = 30.0;
        c.save_settings().unwrap();
        assert!(!c.reload(&mut problems).any(), "our own write isn't a change");

        std::fs::write(dir.join("settings.toml"), "[view]\npage_gap = 8\n").unwrap();
        assert!(c.reload(&mut problems).settings);
        assert_eq!(c.settings.view.page_gap, 8.0);

        std::fs::create_dir_all(dir.join("themes")).unwrap();
        std::fs::write(dir.join("themes/moss.toml"), "name = \"Moss\"\nappearance = \"dark\"\n[colors]\naccent = \"#9bb87a\"\n").unwrap();
        std::fs::write(dir.join("themes/broken.toml"), "appearance = \"dim\"\n").unwrap();
        assert!(c.reload(&mut problems).themes);
        assert!(c.theme("Moss", true).1);
        assert!(problems.iter().any(|p| p.contains("broken.toml")), "{problems:?}");
        assert!(!c.theme("Moss", false).1, "a dark theme can't be the light theme");

        std::fs::write(dir.join("settings.toml"), "[view\n").unwrap();
        problems.clear();
        c.reload(&mut problems);
        assert_eq!(c.settings.view.page_gap, 8.0, "a broken file keeps the last good settings");
        assert_eq!(problems.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
