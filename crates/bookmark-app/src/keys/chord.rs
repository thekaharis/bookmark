//! Key chords and two-key WordStar sequences: parsing, formatting, and matching.

use eframe::egui::{Key, Modifiers};

/// One key combined with modifier flags.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    pub key: Key,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// `⌘` on macOS (`Ctrl` on Windows and Linux).
    pub cmd: bool,
}

/// The second key of a two-key sequence (Ctrl may be held or released).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Then {
    Key(Key),
    /// Any digit `0–9`, forwarded to parameterized commands like markers.
    Digit,
}

/// A shortcut: either a single chord, or a prefix chord followed by a second key (`^K S`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Seq {
    pub first: Chord,
    pub then: Option<Then>,
}

impl Chord {
    pub fn new(key: Key, mods: Modifiers) -> Self {
        let is_mac = cfg!(target_os = "macos");
        Self {
            key,
            // Elsewhere egui sets both flags for the one Ctrl key.
            ctrl: mods.ctrl || (!is_mac && mods.command),
            alt: mods.alt,
            shift: mods.shift,
            cmd: is_mac && mods.command,
        }
    }

    pub(crate) fn matches_modifiers(&self, mods: Modifiers) -> bool {
        if mods.alt != self.alt || mods.shift != self.shift {
            return false;
        }
        if cfg!(target_os = "macos") {
            mods.command == self.cmd && mods.ctrl == self.ctrl
        } else {
            // On non-macOS platforms, Ctrl and Command are the same physical modifier.
            (mods.ctrl || mods.command) == (self.ctrl || self.cmd)
        }
    }

    /// Human-readable symbol notation: `^E`, `⌘⇧O`, `⇧Space`, `↑`. Off macOS `cmd` is
    /// the Ctrl key, so it reads `^` (and most fonts there have no `⌘` or `⌥`).
    pub fn label(&self) -> String {
        let symbols = if cfg!(target_os = "macos") {
            [(self.ctrl, "^"), (self.alt, "⌥"), (self.cmd, "⌘"), (self.shift, "⇧")]
        } else {
            [(self.ctrl || self.cmd, "^"), (self.alt, "Alt+"), (false, ""), (self.shift, "⇧")]
        };
        let mut out = String::new();
        for (active, symbol) in symbols {
            if active {
                out.push_str(symbol);
            }
        }
        out.push_str(key_label(self.key));
        out
    }

    /// Config-file notation: `ctrl+e`, `cmd+shift+o`.
    pub(crate) fn text(&self) -> String {
        let mut out = String::new();
        for (active, prefix) in [(self.ctrl, "ctrl+"), (self.alt, "alt+"), (self.shift, "shift+"), (self.cmd, "cmd+")] {
            if active {
                out.push_str(prefix);
            }
        }
        out.push_str(&key_name(self.key));
        out
    }

    /// Whether this chord fires even while a text input has keyboard focus.
    pub(crate) fn is_global(&self) -> bool {
        self.cmd || is_function_key(self.key)
    }
}

impl Seq {
    /// Display notation for menus and help: `^K S`, `^Q 0–9`, `⌘⇧O`.
    pub fn label(&self) -> String {
        match self.then {
            None => self.first.label(),
            Some(Then::Key(key)) => format!("{} {}", self.first.label(), key_label(key)),
            Some(Then::Digit) => format!("{} 0–9", self.first.label()),
        }
    }

    /// Config-file notation: `ctrl+k s`, `ctrl+q digit`, `cmd+shift+o`.
    pub fn text(&self) -> String {
        match self.then {
            None => self.first.text(),
            Some(Then::Key(key)) => format!("{} {}", self.first.text(), key_name(key)),
            Some(Then::Digit) => format!("{} digit", self.first.text()),
        }
    }

    /// Parse either config notation (`ctrl+k s`, `cmd+shift+o`, `ctrl+q digit`)
    /// or display notation (`^K S`, `⌘⇧O`, `^Q 0-9`).
    pub fn parse(raw: &str) -> Result<Seq, String> {
        let mut tokens = raw.split_whitespace();
        let first_token = tokens.next().ok_or("empty shortcut")?;
        let first = parse_chord(first_token)?;
        let then = match tokens.next() {
            None => None,
            Some(tok) if matches!(tok.to_lowercase().as_str(), "digit" | "0-9" | "0–9") => Some(Then::Digit),
            // Modifiers on the second key (`^K ^S`) are accepted and ignored.
            Some(tok) => Some(Then::Key(parse_chord(tok)?.key)),
        };
        if tokens.next().is_some() {
            return Err(format!("\"{raw}\": at most two keys (a prefix and a key)"));
        }
        if then.is_some() && !(first.ctrl || first.cmd || first.alt) {
            return Err(format!("\"{raw}\": a prefix needs Ctrl, Alt or Cmd"));
        }
        Ok(Seq { first, then })
    }
}

fn parse_chord(raw: &str) -> Result<Chord, String> {
    let mut rest = raw;
    let mut chord = Chord { key: Key::A, ctrl: false, alt: false, shift: false, cmd: false };

    loop {
        let lower = rest.to_lowercase();
        let strip_prefix = |prefixes: &[&str]| {
            prefixes.iter().find(|p| lower.starts_with(**p) && rest.len() > p.len()).map(|p| p.len())
        };
        if let Some(len) = strip_prefix(&["ctrl+", "control+", "^"]) {
            chord.ctrl = true;
            rest = &rest[len..];
        } else if let Some(len) = strip_prefix(&["cmd+", "command+", "super+", "⌘"]) {
            chord.cmd = true;
            rest = &rest[len..];
        } else if let Some(len) = strip_prefix(&["shift+", "⇧"]) {
            chord.shift = true;
            rest = &rest[len..];
        } else if let Some(len) = strip_prefix(&["alt+", "opt+", "option+", "⌥"]) {
            chord.alt = true;
            rest = &rest[len..];
        } else {
            break;
        }
    }

    chord.key = key_from_name(rest).ok_or_else(|| format!("\"{raw}\": unknown key \"{rest}\""))?;
    Ok(chord)
}

/// Canonical lowercase key names used in `keys.toml` (letters, digits, and F-keys are handled by egui).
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

/// Alternate spellings accepted when parsing `keys.toml`.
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
    if let Some((_, key)) = KEY_NAMES.iter().chain(KEY_ALIASES).find(|(n, _)| *n == lower) {
        return Some(*key);
    }
    // Letters, digits, and F-keys use egui's own names ("A", "1", "F1").
    Key::from_name(&name.to_uppercase()).or_else(|| Key::from_name(name))
}

fn key_name(key: Key) -> String {
    match KEY_NAMES.iter().find(|(_, k)| *k == key) {
        Some((name, _)) => (*name).to_owned(),
        None => key.name().to_lowercase(),
    }
}

fn is_function_key(key: Key) -> bool {
    let name = key.name();
    name.len() >= 2 && name.starts_with('F') && name[1..].bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn key_label(key: Key) -> &'static str {
    match key {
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

pub(crate) fn digit_of(key: Key) -> Option<u8> {
    use Key::*;
    [Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9]
        .iter()
        .position(|&digit| digit == key)
        .map(|idx| idx as u8)
}
