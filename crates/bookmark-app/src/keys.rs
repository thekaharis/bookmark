//! WordStar-style keyboard control, rebindable.
//!
//! The left hand never leaves the home row: Ctrl plus the "diamond"
//! (E S D X) and its neighbours moves through the document, and three
//! prefix keys open families of commands, as in WordStar:
//!
//! ```text
//!   ^Q  quick movement   (top/end, sections, chapters, go to page, markers, back)
//!   ^K  files & blocks   (open, recent, save, close, merge, split, set markers)
//!   ^O  onscreen         (zoom, fit, sidebar, tabs, theme, preferences)
//! ```
//!
//! After a prefix the second key may be pressed with or without Ctrl.
//! Hesitate and a menu of the prefix's commands appears.
//!
//! Every command and its default keys live in one table, [`COMMANDS`]. The
//! [`Keymap`] built from it (and from the user's `keys.toml`) drives
//! dispatch, the prefix menus, tooltips and the help sheet, so they can't
//! drift apart. Any chord that starts a two-key sequence is a prefix, so new
//! prefixes can be made in `keys.toml` too.

use std::sync::{Arc, LazyLock, RwLock};

use eframe::egui::{self, Event, Key, Modifiers, RichText, Ui, vec2};

use crate::theme::{self, Palette};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    LineUp,
    LineDown,
    HalfUp,
    HalfDown,
    ScreenUp,
    ScreenDown,
    PrevPage,
    NextPage,
    ScrollLeft,
    ScrollRight,
    Top,
    End,
    PrevSection,
    NextSection,
    PrevChapter,
    NextChapter,
    GotoPage,
    FindContents,
    Find,
    FindNext,
    FindPrev,
    Copy,
    Back,
    GotoMarker(u8),
    SetMarker(u8),
    Open,
    /// The system's file dialog.
    Browse,
    Recent,
    Save,
    SaveCopy,
    /// Save if needed, then close (WordStar ^K D: "done").
    SaveClose,
    /// Close without saving (WordStar ^K Q: "abandon").
    Abandon,
    CloseTab,
    Quit,
    Undo,
    Redo,
    ToolSelect,
    ToolHighlight,
    ToolPen,
    ToolEraser,
    ShowMarkup,
    Merge,
    Split,
    Print,
    NextTab,
    PrevTab,
    ZoomIn,
    ZoomOut,
    ActualSize,
    FitWidth,
    FitPage,
    RotateCw,
    RotateCcw,
    RotateAllCw,
    RotateAllCcw,
    /// Apply pending view rotation to the PDF and save.
    SaveRotation,
    ToggleSidebar,
    ToggleTabs,
    ToggleTheme,
    ShowContents,
    ShowInfo,
    Preferences,
    Help,
}

impl Cmd {
    /// Motion keys repeat while held; everything else fires once per press.
    fn repeats(self) -> bool {
        matches!(
            self,
            Cmd::LineUp
                | Cmd::LineDown
                | Cmd::HalfUp
                | Cmd::HalfDown
                | Cmd::ScreenUp
                | Cmd::ScreenDown
                | Cmd::PrevPage
                | Cmd::NextPage
                | Cmd::ScrollLeft
                | Cmd::ScrollRight
        )
    }

    /// The command as listed in [`COMMANDS`] (markers without their digit).
    fn base(self) -> Cmd {
        match self {
            Cmd::GotoMarker(_) => Cmd::GotoMarker(0),
            Cmd::SetMarker(_) => Cmd::SetMarker(0),
            c => c,
        }
    }

    fn index(self) -> usize {
        let base = self.base();
        COMMANDS.iter().position(|c| c.cmd == base).expect("every command is listed")
    }

    pub fn info(self) -> &'static CmdInfo {
        &COMMANDS[self.index()]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Scroll,
    Quick,
    File,
    View,
    Tabs,
    Markup,
    Help,
}

impl Group {
    pub const ALL: [Group; 7] = [Group::Scroll, Group::Quick, Group::File, Group::Tabs, Group::View, Group::Markup, Group::Help];
    pub fn title(self) -> &'static str {
        match self {
            Group::Scroll => "Scroll & turn pages",
            Group::Quick => "Move through the document",
            Group::File => "Files & markers",
            Group::View => "Onscreen",
            Group::Tabs => "Tabs",
            Group::Markup => "Highlight & draw",
            Group::Help => "Help",
        }
    }
}

pub struct CmdInfo {
    pub cmd: Cmd,
    /// Its name in `keys.toml`.
    pub name: &'static str,
    pub label: &'static str,
    pub group: Group,
    /// Default key sequences; the first is shown in menus and help.
    pub keys: &'static [&'static str],
}

const fn c(cmd: Cmd, name: &'static str, label: &'static str, group: Group, keys: &'static [&'static str]) -> CmdInfo {
    CmdInfo { cmd, name, label, group, keys }
}

use Cmd as C;
use Group as G;

/// Every command, in menu and help order, with its default keys.
pub static COMMANDS: &[CmdInfo] = &[
    // --- The diamond and its neighbours: scrolling and page turning.
    c(C::LineUp, "line_up", "Scroll up a line", G::Scroll, &["ctrl+e", "up"]),
    c(C::LineDown, "line_down", "Scroll down a line", G::Scroll, &["ctrl+x", "down"]),
    c(C::HalfUp, "half_screen_up", "Up half a screen", G::Scroll, &["ctrl+w"]),
    c(C::HalfDown, "half_screen_down", "Down half a screen", G::Scroll, &["ctrl+z"]),
    c(C::ScreenUp, "screen_up", "Up a screen", G::Scroll, &["ctrl+r", "pageup", "shift+space"]),
    c(C::ScreenDown, "screen_down", "Down a screen", G::Scroll, &["ctrl+c", "pagedown", "space"]),
    c(C::PrevPage, "previous_page", "Previous page", G::Scroll, &["ctrl+a", "left"]),
    c(C::NextPage, "next_page", "Next page", G::Scroll, &["ctrl+f", "right"]),
    c(C::ScrollLeft, "scroll_left", "Scroll left", G::Scroll, &["ctrl+s"]),
    c(C::ScrollRight, "scroll_right", "Scroll right", G::Scroll, &["ctrl+d"]),
    // --- ^Q quick movement.
    c(C::Top, "start_of_document", "Start of document", G::Quick, &["ctrl+q r", "home"]),
    c(C::End, "end_of_document", "End of document", G::Quick, &["ctrl+q c", "end"]),
    c(C::PrevSection, "previous_section", "Previous section", G::Quick, &["ctrl+q e"]),
    c(C::NextSection, "next_section", "Next section", G::Quick, &["ctrl+q x"]),
    c(C::PrevChapter, "previous_chapter", "Previous chapter", G::Quick, &["ctrl+q s"]),
    c(C::NextChapter, "next_chapter", "Next chapter", G::Quick, &["ctrl+q d"]),
    c(C::GotoPage, "go_to_page", "Go to page…", G::Quick, &["ctrl+q i"]),
    c(C::Find, "find", "Search the text…", G::Quick, &["ctrl+q f", "cmd+f"]),
    c(C::FindNext, "find_next", "Next match", G::Quick, &["ctrl+l", "cmd+g"]),
    c(C::FindPrev, "find_previous", "Previous match", G::Quick, &["cmd+shift+g"]),
    c(C::FindContents, "find_in_contents", "Find in contents…", G::Quick, &["ctrl+q t"]),
    c(C::Back, "back", "Back to previous position", G::Quick, &["ctrl+q p", "cmd+["]),
    c(C::GotoMarker(0), "go_to_marker", "Go to marker 0–9", G::Quick, &["ctrl+q digit"]),
    // --- ^K files & markers.
    c(C::Open, "open", "Find & open a PDF…", G::File, &["ctrl+k o", "cmd+o"]),
    c(C::Browse, "browse", "Browse files…", G::File, &["ctrl+k l", "cmd+alt+o"]),
    c(C::Recent, "recent_files", "Recent files…", G::File, &["ctrl+k f", "cmd+shift+o"]),
    c(C::Save, "save", "Save", G::File, &["ctrl+k s", "cmd+s"]),
    c(C::SaveCopy, "save_copy", "Save a copy…", G::File, &["ctrl+k a", "cmd+shift+s"]),
    c(C::SaveClose, "save_and_close", "Save & close", G::File, &["ctrl+k d"]),
    c(C::Abandon, "close_without_saving", "Close without saving", G::File, &["ctrl+k q"]),
    c(C::Merge, "merge", "Merge PDFs (read in)…", G::File, &["ctrl+k r"]),
    c(C::Split, "split", "Split pages (write out)…", G::File, &["ctrl+k w"]),
    c(C::Print, "print", "Print…", G::File, &["ctrl+k p", "cmd+p"]),
    c(C::Quit, "quit", "Quit Bookmark", G::File, &["ctrl+k x"]),
    c(C::SetMarker(0), "set_marker", "Set marker 0–9 here", G::File, &["ctrl+k digit"]),
    c(C::Copy, "copy", "Copy selected text", G::File, &["ctrl+k c", "cmd+c"]),
    c(C::CloseTab, "close", "Close document", G::File, &["cmd+w"]),
    // --- Tabs.
    c(C::NextTab, "next_tab", "Next tab", G::Tabs, &["ctrl+n", "ctrl+tab", "cmd+shift+]"]),
    c(C::PrevTab, "previous_tab", "Previous tab", G::Tabs, &["ctrl+p", "ctrl+shift+tab", "cmd+shift+["]),
    // --- ^O onscreen.
    c(C::ZoomIn, "zoom_in", "Zoom in", G::View, &["ctrl+o =", "cmd+=", "cmd+plus"]),
    c(C::ZoomOut, "zoom_out", "Zoom out", G::View, &["ctrl+o -", "cmd+-"]),
    c(C::ActualSize, "actual_size", "Actual size (100%)", G::View, &["ctrl+o 1"]),
    c(C::FitWidth, "fit_width", "Fit width", G::View, &["ctrl+o w", "cmd+0"]),
    c(C::FitPage, "fit_page", "Fit page", G::View, &["ctrl+o f"]),
    c(C::RotateCw, "rotate_cw", "Rotate page clockwise", G::View, &["ctrl+o r", "cmd+r"]),
    c(C::RotateCcw, "rotate_ccw", "Rotate page counter-clockwise", G::View, &["ctrl+o l", "cmd+l"]),
    c(C::RotateAllCw, "rotate_all_cw", "Rotate all pages clockwise", G::View, &["ctrl+o ]", "cmd+shift+r"]),
    c(C::RotateAllCcw, "rotate_all_ccw", "Rotate all pages counter-clockwise", G::View, &["ctrl+o [", "cmd+shift+l"]),
    c(C::SaveRotation, "save_rotation", "Apply rotation & save", G::View, &["ctrl+o s"]),
    c(C::ToggleSidebar, "toggle_sidebar", "Show / hide sidebar", G::View, &["ctrl+o b", "cmd+b"]),
    c(C::ToggleTabs, "toggle_tabs", "Show / hide tabs", G::View, &["ctrl+o t", "cmd+shift+b"]),
    c(C::ShowContents, "show_contents", "Contents", G::View, &["ctrl+o c"]),
    c(C::ShowInfo, "show_info", "Document info", G::View, &["ctrl+o i"]),
    c(C::ShowMarkup, "show_markup", "Highlight & draw panel", G::View, &["ctrl+o m"]),
    c(C::ToggleTheme, "toggle_theme", "Dark / light", G::View, &["ctrl+o d"]),
    c(C::Preferences, "preferences", "Preferences…", G::View, &["ctrl+o p", "cmd+,"]),
    // --- Highlight & draw.
    c(C::ToolSelect, "select_tool", "Select tool", G::Markup, &["v"]),
    c(C::ToolHighlight, "highlight_tool", "Highlight tool", G::Markup, &["h"]),
    c(C::ToolPen, "draw_tool", "Draw tool", G::Markup, &["p"]),
    c(C::ToolEraser, "eraser", "Eraser", G::Markup, &["e"]),
    c(C::Undo, "undo", "Undo", G::Markup, &["ctrl+u", "cmd+z"]),
    c(C::Redo, "redo", "Redo", G::Markup, &["cmd+shift+z"]),
    // --- Help.
    c(C::Help, "help", "Keyboard shortcuts", G::Help, &["ctrl+j", "cmd+/", "f1"]),
];

// ---------------------------------------------------------------- key sequences

/// One key with modifiers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    pub key: Key,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// ⌘ on macOS (Ctrl elsewhere).
    pub cmd: bool,
}

/// The second key of a sequence. Ctrl may be held or not.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Then {
    Key(Key),
    /// Any digit 0–9; the digit is passed to the command (markers).
    Digit,
}

/// A shortcut: a chord, or a prefix chord and a second key (`^K S`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Seq {
    pub first: Chord,
    pub then: Option<Then>,
}

impl Chord {
    pub fn new(key: Key, m: Modifiers) -> Self {
        let mac = cfg!(target_os = "macos");
        Self { key, ctrl: m.ctrl && (mac || !m.command), alt: m.alt, shift: m.shift, cmd: m.command && (mac || !m.ctrl) }
    }

    fn mods_match(&self, m: Modifiers) -> bool {
        if m.alt != self.alt || m.shift != self.shift {
            return false;
        }
        if cfg!(target_os = "macos") {
            m.command == self.cmd && m.ctrl == self.ctrl
        } else {
            // Ctrl and "command" are the same key here.
            (m.ctrl || m.command) == (self.ctrl || self.cmd)
        }
    }

    /// `^E`, `⌘⇧O`, `⇧Space`, `↑`.
    pub fn label(&self) -> String {
        let mut s = String::new();
        for (on, sym) in [(self.ctrl, "^"), (self.alt, "⌥"), (self.cmd, "⌘"), (self.shift, "⇧")] {
            if on {
                s += sym;
            }
        }
        s + key_label(self.key)
    }

    /// `ctrl+e`, `cmd+shift+o`: the form used in `keys.toml`.
    fn text(&self) -> String {
        let mut s = String::new();
        for (on, m) in [(self.ctrl, "ctrl+"), (self.alt, "alt+"), (self.shift, "shift+"), (self.cmd, "cmd+")] {
            if on {
                s += m;
            }
        }
        s + &key_name(self.key)
    }

    /// Chords that work even while typing in a text box.
    fn global(&self) -> bool {
        self.cmd || is_fkey(self.key)
    }
}

impl Seq {
    /// WordStar style, for menus and help: `^K S`, `^Q 0–9`, `⌘⇧O`.
    pub fn label(&self) -> String {
        match self.then {
            None => self.first.label(),
            Some(Then::Key(k)) => format!("{} {}", self.first.label(), key_label(k)),
            Some(Then::Digit) => format!("{} 0–9", self.first.label()),
        }
    }

    /// `ctrl+k s`, `ctrl+q digit`, `cmd+shift+o`.
    pub fn text(&self) -> String {
        match self.then {
            None => self.first.text(),
            Some(Then::Key(k)) => format!("{} {}", self.first.text(), key_name(k)),
            Some(Then::Digit) => format!("{} digit", self.first.text()),
        }
    }

    /// Read `ctrl+k s`, `^K S`, `cmd+shift+o`, `⌘O`, `shift+space`, `ctrl+q digit`.
    pub fn parse(s: &str) -> Result<Seq, String> {
        let mut parts = s.split_whitespace();
        let first = parts.next().ok_or("empty shortcut")?;
        let first = parse_chord(first)?;
        let then = match parts.next() {
            None => None,
            Some(t) if matches!(t.to_lowercase().as_str(), "digit" | "0-9" | "0–9") => Some(Then::Digit),
            // Modifiers on the second key are allowed (`^K ^S`) but don't matter.
            Some(t) => Some(Then::Key(parse_chord(t)?.key)),
        };
        if parts.next().is_some() {
            return Err(format!("\"{s}\": at most two keys (a prefix and a key)"));
        }
        if then.is_some() && !(first.ctrl || first.cmd || first.alt) {
            return Err(format!("\"{s}\": a prefix needs Ctrl, Alt or Cmd"));
        }
        Ok(Seq { first, then })
    }
}

fn parse_chord(s: &str) -> Result<Chord, String> {
    let mut rest = s;
    let mut c = Chord { key: Key::A, ctrl: false, alt: false, shift: false, cmd: false };
    // Modifiers: `ctrl+`, `^`, `cmd+`, `⌘`, `shift+`, `⇧`, `alt+`, `opt+`, `⌥`.
    loop {
        let lower = rest.to_lowercase();
        let strip = |prefixes: &[&str]| prefixes.iter().find(|p| lower.starts_with(**p) && rest.len() > p.len()).map(|p| p.len());
        if let Some(n) = strip(&["ctrl+", "control+", "^"]) {
            c.ctrl = true;
            rest = &rest[n..];
        } else if let Some(n) = strip(&["cmd+", "command+", "super+", "⌘"]) {
            c.cmd = true;
            rest = &rest[n..];
        } else if let Some(n) = strip(&["shift+", "⇧"]) {
            c.shift = true;
            rest = &rest[n..];
        } else if let Some(n) = strip(&["alt+", "opt+", "option+", "⌥"]) {
            c.alt = true;
            rest = &rest[n..];
        } else {
            break;
        }
    }
    c.key = key_from_name(rest).ok_or_else(|| format!("\"{s}\": unknown key \"{rest}\""))?;
    Ok(c)
}

/// Keys by their names in `keys.toml`, lowercase. Letters, digits and F-keys
/// are handled separately.
const KEY_NAMES: &[(&str, Key)] = &[
    ("up", Key::ArrowUp),
    ("down", Key::ArrowDown),
    ("left", Key::ArrowLeft),
    ("right", Key::ArrowRight),
    ("pageup", Key::PageUp),
    ("pagedown", Key::PageDown),
    ("home", Key::Home),
    ("end", Key::End),
    ("space", Key::Space),
    ("tab", Key::Tab),
    ("enter", Key::Enter),
    ("escape", Key::Escape),
    ("backspace", Key::Backspace),
    ("delete", Key::Delete),
    ("insert", Key::Insert),
    ("=", Key::Equals),
    ("plus", Key::Plus),
    ("+", Key::Plus),
    ("-", Key::Minus),
    ("[", Key::OpenBracket),
    ("]", Key::CloseBracket),
    ("/", Key::Slash),
    ("\\", Key::Backslash),
    (",", Key::Comma),
    (".", Key::Period),
    (";", Key::Semicolon),
    ("'", Key::Quote),
    ("`", Key::Backtick),
];
const KEY_ALIASES: &[(&str, Key)] = &[
    ("pgup", Key::PageUp),
    ("pgdn", Key::PageDown),
    ("return", Key::Enter),
    ("esc", Key::Escape),
    ("del", Key::Delete),
    ("equals", Key::Equals),
    ("minus", Key::Minus),
    ("comma", Key::Comma),
    ("period", Key::Period),
    ("slash", Key::Slash),
    ("↑", Key::ArrowUp),
    ("↓", Key::ArrowDown),
    ("←", Key::ArrowLeft),
    ("→", Key::ArrowRight),
    ("−", Key::Minus),
];

fn key_from_name(name: &str) -> Option<Key> {
    let lower = name.to_lowercase();
    if let Some((_, k)) = KEY_NAMES.iter().chain(KEY_ALIASES).find(|(n, _)| *n == lower) {
        return Some(*k);
    }
    // Letters, digits, F-keys: egui's own names ("A", "1", "F1").
    Key::from_name(&name.to_uppercase()).or_else(|| Key::from_name(name))
}

fn key_name(k: Key) -> String {
    match KEY_NAMES.iter().find(|(_, key)| *key == k) {
        Some((n, _)) => (*n).to_owned(),
        None => k.name().to_lowercase(),
    }
}

fn is_fkey(k: Key) -> bool {
    let n = k.name();
    n.len() >= 2 && n.starts_with('F') && n[1..].bytes().all(|b| b.is_ascii_digit())
}

fn key_label(k: Key) -> &'static str {
    match k {
        Key::Equals => "=",
        Key::Plus => "+",
        Key::Minus => "−",
        Key::ArrowUp => "↑",
        Key::ArrowDown => "↓",
        Key::ArrowLeft => "←",
        Key::ArrowRight => "→",
        Key::PageUp => "PgUp",
        Key::PageDown => "PgDn",
        Key::Space => "Space",
        Key::Tab => "Tab",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Slash => "/",
        Key::Comma => ",",
        other => other.symbol_or_name(),
    }
}

// ----------------------------------------------------------------------- keymap

/// Which key sequences run which command.
#[derive(Clone, PartialEq, Debug)]
pub struct Keymap {
    /// Parallel to [`COMMANDS`].
    binds: Vec<Vec<Seq>>,
    /// Chords that start a two-key sequence.
    prefixes: Vec<Chord>,
}

static DEFAULTS: LazyLock<Keymap> = LazyLock::new(|| {
    Keymap::new(COMMANDS.iter().map(|c| c.keys.iter().map(|k| Seq::parse(k).expect("default key parses")).collect()).collect())
});

static ACTIVE: RwLock<Option<Arc<Keymap>>> = RwLock::new(None);

/// The keymap in use.
pub fn keymap() -> Arc<Keymap> {
    ACTIVE.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| Arc::new(DEFAULTS.clone()))
}

pub fn set_keymap(map: Keymap) {
    *ACTIVE.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(map));
}

impl Default for Keymap {
    fn default() -> Self {
        DEFAULTS.clone()
    }
}

impl Keymap {
    fn new(binds: Vec<Vec<Seq>>) -> Self {
        let mut prefixes: Vec<Chord> = Vec::new();
        for s in binds.iter().flatten() {
            if s.then.is_some() && !prefixes.contains(&s.first) {
                prefixes.push(s.first);
            }
        }
        Self { binds, prefixes }
    }

    pub fn seqs(&self, cmd: Cmd) -> &[Seq] {
        &self.binds[cmd.index()]
    }

    pub fn is_default(&self, cmd: Cmd) -> bool {
        self.seqs(cmd) == DEFAULTS.seqs(cmd)
    }

    pub fn defaults_of(cmd: Cmd) -> Vec<Seq> {
        DEFAULTS.seqs(cmd).to_vec()
    }

    pub fn is_prefix(&self, chord: &Chord) -> bool {
        self.prefixes.contains(chord)
    }

    pub fn set(&mut self, cmd: Cmd, seqs: Vec<Seq>) {
        let mut binds = std::mem::take(&mut self.binds);
        binds[cmd.index()] = seqs;
        *self = Self::new(binds);
    }

    /// The command `seq` already runs, if any (another command than `except`).
    /// A chord that is a prefix, or that starts with another command's
    /// single-chord shortcut, also counts.
    pub fn conflict(&self, seq: &Seq, except: Cmd) -> Option<Cmd> {
        let except = except.index();
        COMMANDS.iter().enumerate().filter(|(i, _)| *i != except).find_map(|(i, info)| {
            self.binds[i]
                .iter()
                .any(|s| s == seq || (s.first == seq.first && (s.then.is_none() || seq.then.is_none())))
                .then_some(info.cmd)
        })
    }

    /// Read `keys.toml`. Commands it lists replace their defaults; mistakes are
    /// reported and skipped, so one typo doesn't lose the rest.
    pub fn from_toml(text: &str) -> Result<(Keymap, Vec<String>), String> {
        let doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
        let mut binds = DEFAULTS.binds.clone();
        let mut warnings = Vec::new();
        for (name, item) in doc.iter() {
            let Some(i) = COMMANDS.iter().position(|c| c.name == name) else {
                warnings.push(format!("unknown command `{name}`"));
                continue;
            };
            let texts: Vec<&str> = match item.as_value() {
                Some(toml_edit::Value::String(s)) => vec![s.value().as_str()],
                Some(toml_edit::Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).collect(),
                _ => {
                    warnings.push(format!("`{name}` should be a list of shortcuts, like [\"ctrl+k s\"]"));
                    continue;
                }
            };
            binds[i] = texts
                .into_iter()
                .filter_map(|t| Seq::parse(t).map_err(|e| warnings.push(format!("`{name}`: {e}"))).ok())
                .collect();
        }
        let map = Keymap::new(binds);
        for (i, info) in COMMANDS.iter().enumerate() {
            for s in &map.binds[i] {
                if let Some(other) = map.conflict(s, info.cmd)
                    && other.index() > i
                {
                    warnings.push(format!("{} runs both `{}` and `{}`", s.text(), info.name, other.info().name));
                }
            }
        }
        Ok((map, warnings))
    }

    /// The text of `keys.toml`. Every command is listed (a complete reference
    /// to edit); an `existing` file keeps its comments and layout.
    pub fn to_toml(&self, existing: Option<&str>) -> String {
        let mut doc = existing.and_then(|t| t.parse::<toml_edit::DocumentMut>().ok()).unwrap_or_else(|| keys_template().parse().unwrap());
        for (i, info) in COMMANDS.iter().enumerate() {
            let list: toml_edit::Array = self.binds[i].iter().map(|s| s.text()).collect();
            crate::config::set_value(doc.as_table_mut(), info.name, toml_edit::Value::Array(list));
        }
        doc.to_string()
    }
}

/// A fresh `keys.toml`: a header explaining the syntax, then every command,
/// grouped, with its label.
fn keys_template() -> String {
    let mut s = String::from(
        "# Bookmark keyboard shortcuts.\n\
         #\n\
         # Each command takes a list of shortcuts. A shortcut is a chord, like \"ctrl+e\",\n\
         # \"cmd+shift+o\" or \"shift+space\", or a prefix chord and a key, like \"ctrl+k s\"\n\
         # (WordStar style: press ^K, then S, with or without Ctrl). \"ctrl+q digit\" means\n\
         # ^Q followed by any of 0–9. Any chord that starts a two-key shortcut becomes a\n\
         # prefix with its own menu. An empty list [] turns a command off.\n\
         #\n\
         # Modifiers: ctrl, alt, shift, cmd (⌘ on a Mac, Ctrl elsewhere). Keys: a–z, 0–9,\n\
         # f1–f20, up, down, left, right, pageup, pagedown, home, end, space, tab, enter,\n\
         # escape, backspace, delete, = - plus [ ] / \\ , . ; ' `\n\
         #\n\
         # Changes apply as soon as the file is saved.\n",
    );
    for g in Group::ALL {
        s += &format!("\n# --- {}\n", g.title());
        for info in COMMANDS.iter().filter(|c| c.group == g) {
            let list = info.keys.iter().map(|k| format!("{k:?}")).collect::<Vec<_>>().join(", ");
            s += &format!("{} = [{list}]  # {}\n", info.name, info.label);
        }
    }
    s
}

/// All key sequences bound to `cmd`, primary first. For tooltips.
pub fn hint(cmd: Cmd) -> String {
    keymap().seqs(cmd).iter().map(Seq::label).collect::<Vec<_>>().join("  ·  ")
}

/// The first (primary) shortcut of `cmd`, for text like "⌘O to open".
pub fn primary(cmd: Cmd) -> Option<String> {
    keymap().seqs(cmd).first().map(Seq::label)
}

/// The handiest shortcut for `cmd` in running text ("⌘O to open"): a
/// single chord if there is one, else the primary sequence.
pub fn quick(cmd: Cmd) -> Option<String> {
    let map = keymap();
    let seqs = map.seqs(cmd);
    seqs.iter().find(|s| s.then.is_none() && s.first.cmd).or(seqs.first()).map(Seq::label)
}

/// Whether one of `cmd`'s single-chord shortcuts was pressed this frame.
/// The key press is consumed. (For dialogs that close with their own shortcut.)
pub fn take(ctx: &egui::Context, cmd: Cmd) -> bool {
    let map = keymap();
    let chords: Vec<Chord> = map.seqs(cmd).iter().filter(|s| s.then.is_none()).map(|s| s.first).collect();
    ctx.input_mut(|i| {
        let before = i.events.len();
        i.events.retain(|e| {
            !matches!(e, Event::Key { key, pressed: true, modifiers, .. } if chords.iter().any(|c| c.key == *key && c.mods_match(*modifiers)))
        });
        i.events.len() != before
    })
}

// --------------------------------------------------------------------- dispatch

/// Keyboard state: the pending prefix, if any.
#[derive(Default)]
pub struct Keys {
    pending: Option<(Chord, f64)>,
    /// A prefix sequence that didn't match, shown briefly.
    pub miss: Option<(String, f64)>,
    /// Tests use their own keymap instead of the process-wide one.
    map: Option<Arc<Keymap>>,
}

/// Fade-and-rise time of the prefix menu. Short enough to feel instant,
/// long enough not to pop.
const MENU_IN: f64 = 0.12;
/// How long a "not a command" notice stays, and how long it takes to fade out.
const MISS_SECS: f64 = 1.6;
const MISS_FADE: f64 = 0.3;

impl Keys {
    /// For the screenshot harness: start with a prefix already pending.
    pub fn set_pending(&mut self, p: Chord) {
        self.pending = Some((p, -10.0));
    }

    /// Turn this frame's key presses into commands. Handled key events are
    /// removed so widgets don't see them too.
    ///
    /// `typing`: a text field has focus; only ⌘ chords and F-keys apply.
    /// `blocked`: a dialog is open; nothing applies (it handles its own keys).
    pub fn process(&mut self, ctx: &egui::Context, typing: bool, blocked: bool) -> Vec<Cmd> {
        let mut out = Vec::new();
        if blocked {
            self.pending = None;
            return out;
        }
        let map = self.map.clone().unwrap_or_else(keymap);
        ctx.input_mut(|i| {
            let now = i.time;
            let mut handled = vec![false; i.events.len()];
            for (n, ev) in i.events.iter().enumerate() {
                let (key, physical_key, repeat, modifiers) = match *ev {
                    Event::Key { key, physical_key, pressed: true, repeat, modifiers } => (key, physical_key, repeat, modifiers),
                    // The platform turns ⌘C into a Copy event; outside text boxes it's the ⌘C chord.
                    Event::Copy if !typing && self.pending.is_none() => (Key::C, None, false, Modifiers::COMMAND),
                    _ => continue,
                };
                let keys = [Some(key), physical_key];
                let is = |k: Key| keys.contains(&Some(k));

                // Second key of a prefix sequence.
                if let Some((prefix, _)) = self.pending {
                    if matches!(key, Key::Escape) {
                        self.pending = None;
                        handled[n] = true;
                        continue;
                    }
                    let digit = digit_of(key).or(physical_key.and_then(digit_of));
                    let hit = COMMANDS.iter().zip(&map.binds).find_map(|(info, seqs)| {
                        seqs.iter().filter(|s| s.first == prefix).find_map(|s| match s.then? {
                            Then::Key(k) if is(k) || (k == Key::Equals && is(Key::Plus)) => Some(info.cmd),
                            Then::Digit => digit.map(|d| with_digit(info.cmd, d)),
                            Then::Key(_) => None,
                        })
                    });
                    match hit {
                        Some(cmd) => out.push(cmd),
                        None => self.miss = Some((format!("{} {} isn't a command", prefix.label(), key_label(key)), now)),
                    }
                    self.pending = None;
                    handled[n] = true;
                    continue;
                }

                // Prefix keys.
                if let Some(p) = map.prefixes.iter().find(|p| is(p.key) && p.mods_match(modifiers))
                    && (!typing || p.global())
                {
                    if !repeat {
                        self.pending = Some((*p, now));
                    }
                    handled[n] = true;
                    continue;
                }

                // Direct chords.
                let hit = COMMANDS.iter().zip(&map.binds).find_map(|(info, seqs)| {
                    seqs.iter()
                        .find(|s| s.then.is_none() && is(s.first.key) && s.first.mods_match(modifiers) && (!typing || s.first.global()))
                        .map(|_| info.cmd)
                });
                if let Some(cmd) = hit {
                    if !repeat || cmd.repeats() {
                        out.push(cmd);
                    }
                    handled[n] = true;
                }
            }
            let mut n = 0;
            i.events.retain(|_| {
                let keep = !handled[n];
                n += 1;
                keep
            });
        });

        out
    }

    /// The menu of the pending prefix's commands (or a brief "not a command" notice).
    ///
    /// Drawn directly with a painter at a size computed up front, rather than
    /// as an egui Area/Grid: those size themselves from the previous frame, so
    /// the first frame would be drawn at the wrong size and then jump.
    pub fn overlay(&mut self, ctx: &egui::Context, p: &Palette, anchor: egui::Pos2) {
        let now = ctx.input(|i| i.time);
        let map = keymap();
        let (title, title_color, rows, since, fade_out) = match (&self.pending, &self.miss) {
            (Some((prefix, t)), _) => {
                let mut group = None;
                let rows: Vec<(String, &str)> = COMMANDS
                    .iter()
                    .zip(&map.binds)
                    .flat_map(|(info, seqs)| seqs.iter().filter(|s| s.first == *prefix).map(move |s| (info, s)))
                    .map(|(info, s)| {
                        group.get_or_insert(info.group);
                        let k = match s.then {
                            Some(Then::Key(k)) => key_label(k).to_owned(),
                            _ => "0–9".to_owned(),
                        };
                        (k, info.label)
                    })
                    .collect();
                (format!("{}  {}", prefix.label(), group.map_or("", Group::title)), p.text, rows, *t, 1.0)
            }
            (None, Some((msg, t))) => {
                let left = MISS_SECS - (now - t);
                if left <= 0.0 {
                    self.miss = None;
                    return;
                }
                (msg.clone(), p.danger, Vec::new(), *t, (left / MISS_FADE).min(1.0) as f32)
            }
            (None, None) => return,
        };

        // Ease-out cubic fade and 6px rise.
        let a = ((now - since) / theme::anim(MENU_IN).max(1e-6)).clamp(0.0, 1.0) as f32;
        let ease = 1.0 - (1.0 - a).powi(3);
        let opacity = ease * fade_out;
        if a < 1.0 || fade_out < 1.0 {
            ctx.request_repaint(); // animate at display rate, only while animating
        } else if self.pending.is_none() {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64((MISS_SECS - MISS_FADE - (now - since)).max(0.0)));
        }

        // Lay everything out first, so the panel has its final size from frame one.
        let fonts = |text: &str, font: egui::FontId, color| ctx.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font, color));
        let title_g = fonts(&title, theme::medium(12.0), title_color);
        let rows: Vec<_> = rows
            .iter()
            .map(|(k, label)| (fonts(k, theme::medium(11.0), p.text), fonts(label, theme::mono(12.0), p.muted)))
            .collect();
        let footer = (!rows.is_empty()).then(|| fonts("esc to cancel", theme::mono(10.5), p.faint));

        const PAD: egui::Vec2 = vec2(14.0, 12.0);
        let row_h = 24.0f32.max(rows.first().map_or(0.0, |(_, l)| l.size().y + 8.0));
        let cap_h = 20.0f32.max(rows.first().map_or(0.0, |(k, _)| k.size().y + 4.0));
        let cap_w = rows.iter().map(|(k, _)| k.size().x + 10.0).fold(20.0, f32::max);
        let label_w = rows.iter().map(|(_, l)| l.size().x).fold(0.0, f32::max);
        let width = title_g.size().x.max(cap_w + 12.0 + label_w);
        let mut height = title_g.size().y;
        if let Some(f) = &footer {
            height += 8.0 + rows.len() as f32 * row_h + 6.0 + f.size().y;
        }
        let size = vec2(width, height) + PAD * 2.0;
        let rect = egui::Rect::from_min_size(anchor - vec2(0.0, size.y - (1.0 - ease) * 6.0), size);

        let mut painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("keys-overlay")));
        painter.set_opacity(opacity);
        let shadow = egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: p.shadow };
        painter.add(shadow.as_shape(rect, p.r(12)));
        painter.rect(rect, p.r(12), p.pane, egui::Stroke::new(1.0, p.border), egui::StrokeKind::Inside);

        let mut y = rect.min.y + PAD.y;
        painter.galley(egui::pos2(rect.min.x + PAD.x, y), title_g.clone(), title_color);
        y += title_g.size().y + 8.0;
        for (key, label) in rows {
            let cap = egui::Rect::from_min_size(egui::pos2(rect.min.x + PAD.x, y + (row_h - cap_h) / 2.0), vec2(cap_w, cap_h));
            painter.rect(cap, p.r(5), p.hover, egui::Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
            painter.galley(cap.center() - key.size() / 2.0, key, p.text);
            painter.galley(egui::pos2(cap.max.x + 12.0, cap.center().y - label.size().y / 2.0), label, p.muted);
            y += row_h;
        }
        if let Some(f) = footer {
            painter.galley(egui::pos2(rect.min.x + PAD.x, y + 6.0), f, p.faint);
        }
    }
}

fn digit_of(k: Key) -> Option<u8> {
    use Key::*;
    [Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9].iter().position(|&d| d == k).map(|d| d as u8)
}

fn with_digit(cmd: Cmd, d: u8) -> Cmd {
    match cmd {
        Cmd::GotoMarker(_) => Cmd::GotoMarker(d),
        Cmd::SetMarker(_) => Cmd::SetMarker(d),
        other => other,
    }
}

/// A key drawn as a small rounded key cap.
pub fn key_cap(ui: &mut Ui, p: &Palette, text: &str) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::medium(11.0), p.text);
    let size = vec2((galley.size().x + 10.0).max(20.0), (galley.size().y + 4.0).max(20.0));
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect(rect, p.r(5), p.hover, egui::Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, p.text);
    resp
}

/// The keyboard shortcut sheet (^J).
pub fn help_ui(ui: &mut Ui, p: &Palette) {
    let map = keymap();
    // A group's heading names its prefix when all its sequences share one (`Onscreen  ^O`).
    let heading = |g: Group| {
        let firsts: Vec<Chord> =
            COMMANDS.iter().zip(&map.binds).filter(|(i, _)| i.group == g).filter_map(|(_, s)| s.first()).filter(|s| s.then.is_some()).map(|s| s.first).collect();
        match firsts.first() {
            Some(f) if firsts.iter().all(|x| x == f) => format!("{}  {}", g.title(), f.label()),
            _ => g.title().to_owned(),
        }
    };

    // Three balanced columns: movement · document navigation · files and view.
    let columns: [&[Group]; 3] = [&[Group::Scroll, Group::Tabs, Group::Help], &[Group::Quick, Group::Markup], &[Group::File, Group::View]];
    let max_h = ui.ctx().content_rect().height() - 200.0;
    egui::ScrollArea::vertical().max_height(max_h).min_scrolled_height(max_h).show(ui, |ui| {
        ui.columns(3, |cols| {
            for (c, col_groups) in columns.iter().enumerate() {
                let ui = &mut cols[c];
                for (n, &group) in col_groups.iter().enumerate() {
                    if n > 0 {
                        ui.add_space(16.0);
                    }
                    ui.label(RichText::new(heading(group).to_uppercase()).font(theme::medium(10.5)).color(p.faint));
                    ui.add_space(4.0);
                    egui::Grid::new(("help", c, n)).num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
                        for (info, seqs) in COMMANDS.iter().zip(&map.binds).filter(|(i, s)| i.group == group && !s.is_empty()) {
                            key_cap(ui, p, &seqs[0].label());
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(RichText::new(info.label).color(p.text));
                                // Alternates (arrows, ⌘ chords) next to the primary shortcut.
                                let alt = seqs[1..].iter().map(Seq::label).collect::<Vec<_>>().join("  ");
                                if !alt.is_empty() {
                                    ui.label(RichText::new(alt).font(theme::mono(10.5)).color(p.faint));
                                }
                            });
                            ui.end_row();
                        }
                    });
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Context, RawInput};

    /// Feed one key press through a real egui pass and return the commands.
    fn press(keys: &mut Keys, ctx: &Context, key: Key, modifiers: Modifiers) -> Vec<Cmd> {
        let input = RawInput {
            events: vec![
                Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers },
                Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers },
            ],
            ..Default::default()
        };
        ctx.begin_pass(input);
        let out = keys.process(ctx, false, false);
        ctx.end_pass().textures_delta.clear(); // headless: nothing to upload
        out
    }

    fn ctrl() -> Modifiers {
        Modifiers { ctrl: true, command: !cfg!(target_os = "macos"), ..Default::default() }
    }

    #[test]
    fn diamond_scrolls() {
        let (ctx, mut k) = (Context::default(), Keys::default());
        assert_eq!(press(&mut k, &ctx, Key::X, ctrl()), vec![Cmd::LineDown]);
        assert_eq!(press(&mut k, &ctx, Key::C, ctrl()), vec![Cmd::ScreenDown]);
        assert_eq!(press(&mut k, &ctx, Key::F, ctrl()), vec![Cmd::NextPage]);
    }

    #[test]
    fn prefix_with_or_without_ctrl() {
        let (ctx, mut k) = (Context::default(), Keys::default());
        assert!(press(&mut k, &ctx, Key::Q, ctrl()).is_empty());
        assert_eq!(press(&mut k, &ctx, Key::C, Modifiers::NONE), vec![Cmd::End]);
        assert!(press(&mut k, &ctx, Key::Q, ctrl()).is_empty());
        assert_eq!(press(&mut k, &ctx, Key::C, ctrl()), vec![Cmd::End], "^Q ^C works too");
        assert!(press(&mut k, &ctx, Key::K, ctrl()).is_empty());
        assert_eq!(press(&mut k, &ctx, Key::Num3, Modifiers::NONE), vec![Cmd::SetMarker(3)]);
        assert!(press(&mut k, &ctx, Key::Q, ctrl()).is_empty());
        assert_eq!(press(&mut k, &ctx, Key::Num3, Modifiers::NONE), vec![Cmd::GotoMarker(3)]);
    }

    #[test]
    fn escape_and_unknown_cancel_prefix() {
        let (ctx, mut k) = (Context::default(), Keys::default());
        press(&mut k, &ctx, Key::K, ctrl());
        assert!(press(&mut k, &ctx, Key::Escape, Modifiers::NONE).is_empty());
        // Back to normal: ^X scrolls again rather than being read as ^K X (quit).
        assert_eq!(press(&mut k, &ctx, Key::X, ctrl()), vec![Cmd::LineDown]);
        press(&mut k, &ctx, Key::K, ctrl());
        assert!(press(&mut k, &ctx, Key::Z, Modifiers::NONE).is_empty());
        assert!(k.miss.is_some());
    }

    #[test]
    fn typing_ignores_ctrl_keys_but_not_cmd() {
        let (ctx, mut k) = (Context::default(), Keys::default());
        ctx.begin_pass(RawInput {
            events: vec![
                Event::Key { key: Key::X, physical_key: None, pressed: true, repeat: false, modifiers: ctrl() },
                Event::Key { key: Key::O, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND },
            ],
            ..Default::default()
        });
        let out = k.process(&ctx, true, false);
        ctx.end_pass().textures_delta.clear();
        if cfg!(target_os = "macos") {
            assert_eq!(out, vec![Cmd::Open]);
        }
    }

    #[test]
    fn defaults_have_no_conflicts() {
        let map = Keymap::default();
        for info in COMMANDS {
            for s in map.seqs(info.cmd) {
                assert_eq!(map.conflict(s, info.cmd), None, "{} ({})", s.text(), info.name);
            }
        }
    }

    #[test]
    fn shortcuts_parse_in_both_notations() {
        let k = Seq::parse("ctrl+k s").unwrap();
        assert_eq!(k, Seq::parse("^K S").unwrap());
        assert_eq!(k, Seq::parse("^K ^S").unwrap(), "modifiers on the second key don't matter");
        assert_eq!(k.label(), "^K S");
        assert_eq!(Seq::parse("⌘⇧O").unwrap(), Seq::parse("cmd+shift+o").unwrap());
        assert_eq!(Seq::parse("cmd+shift+o").unwrap().label(), "⌘⇧O");
        assert_eq!(Seq::parse("cmd++").unwrap().first.key, Key::Plus);
        assert_eq!(Seq::parse("ctrl+q 0-9").unwrap().then, Some(Then::Digit));
        assert!(Seq::parse("ctrl+q a b").is_err());
        assert!(Seq::parse("k s").is_err(), "a plain key can't be a prefix");
        assert!(Seq::parse("ctrl+banana").is_err());
        for info in COMMANDS {
            for s in Keymap::default().seqs(info.cmd) {
                assert_eq!(Seq::parse(&s.text()).as_ref(), Ok(s), "{} round-trips", s.text());
            }
        }
    }

    #[test]
    fn keys_file_overrides_and_reports() {
        let (map, warnings) = Keymap::from_toml("save = [\"ctrl+g\"]\nquit = []\nhelp = [\"ctrl+🍌\"]\nfrobnicate = [\"x\"]\n").unwrap();
        assert_eq!(map.seqs(Cmd::Save), &[Seq::parse("ctrl+g").unwrap()]);
        assert!(map.seqs(Cmd::Quit).is_empty(), "[] unbinds");
        assert!(map.seqs(Cmd::Help).is_empty(), "the bad shortcut is skipped");
        assert_eq!(map.seqs(Cmd::Open), Keymap::default().seqs(Cmd::Open), "unlisted commands keep their defaults");
        assert_eq!(warnings.len(), 2, "{warnings:?}");

        // Written back, with comments kept and every command listed.
        let text = map.to_toml(Some("# mine\nsave = [\"ctrl+g\"] # my save\n"));
        assert!(text.starts_with("# mine\nsave = [\"ctrl+g\"] # my save\n"), "{text}");
        let (again, w) = Keymap::from_toml(&text).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(again, map);
        // A fresh file documents every command.
        let fresh = Keymap::default().to_toml(None);
        assert!(fresh.contains("save = [\"ctrl+k s\", \"cmd+s\"]  # Save"), "{fresh}");
        assert_eq!(Keymap::from_toml(&fresh).unwrap().0, Keymap::default());
    }

    #[test]
    fn custom_prefixes_work() {
        let (map, _) = Keymap::from_toml("save = [\"ctrl+g s\"]\n").unwrap();
        let (ctx, mut k) = (Context::default(), Keys { map: Some(Arc::new(map)), ..Default::default() });
        assert!(press(&mut k, &ctx, Key::G, ctrl()).is_empty());
        assert_eq!(press(&mut k, &ctx, Key::S, Modifiers::NONE), vec![Cmd::Save]);
    }
}
