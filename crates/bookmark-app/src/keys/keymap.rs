//! Keymap storage, conflict detection, TOML persistence, and global shortcut helpers.

use std::sync::{Arc, LazyLock, RwLock};

use eframe::egui::{self, Event};

use super::chord::{Chord, Seq};
use super::{COMMANDS, Cmd, Group};

/// Maps every command in [`COMMANDS`] to its bound key sequences.
#[derive(Clone, PartialEq, Debug)]
pub struct Keymap {
    /// Parallel to [`COMMANDS`].
    pub(crate) bindings: Vec<Vec<Seq>>,
    /// Distinct chords that start at least one two-key sequence.
    pub(crate) prefixes: Vec<Chord>,
}

static DEFAULT_KEYMAP: LazyLock<Keymap> = LazyLock::new(|| {
    let bindings = COMMANDS
        .iter()
        .map(|info| info.keys.iter().map(|raw| Seq::parse(raw).expect("default shortcut parses")).collect())
        .collect();
    Keymap::new(bindings)
});

static ACTIVE_KEYMAP: RwLock<Option<Arc<Keymap>>> = RwLock::new(None);

/// Return the currently active keymap (falling back to defaults if not set yet).
pub fn keymap() -> Arc<Keymap> {
    ACTIVE_KEYMAP
        .read()
        .unwrap_or_else(|err| err.into_inner())
        .clone()
        .unwrap_or_else(|| Arc::new(DEFAULT_KEYMAP.clone()))
}

pub fn set_keymap(map: Keymap) {
    *ACTIVE_KEYMAP.write().unwrap_or_else(|err| err.into_inner()) = Some(Arc::new(map));
}

impl Default for Keymap {
    fn default() -> Self {
        DEFAULT_KEYMAP.clone()
    }
}

impl Keymap {
    fn new(bindings: Vec<Vec<Seq>>) -> Self {
        let mut prefixes: Vec<Chord> = Vec::new();
        for seq in bindings.iter().flatten() {
            if seq.then.is_some() && !prefixes.contains(&seq.first) {
                prefixes.push(seq.first);
            }
        }
        Self { bindings, prefixes }
    }

    pub fn seqs(&self, cmd: Cmd) -> &[Seq] {
        &self.bindings[cmd.index()]
    }

    /// The shortcuts of `cmd` worth showing. Off macOS `cmd+o` and `ctrl+o` are the same
    /// keys and the Ctrl one wins, so the `cmd` one is left out where both exist.
    pub fn shown(&self, cmd: Cmd) -> Vec<&Seq> {
        let shadowed = |seq: &Seq| {
            let as_ctrl = Chord { ctrl: true, cmd: false, ..seq.first };
            !cfg!(target_os = "macos")
                && seq.first.cmd
                && self.bindings.iter().flatten().any(|other| other.first == as_ctrl)
        };
        self.seqs(cmd).iter().filter(|seq| !shadowed(seq)).collect()
    }

    pub fn is_default(&self, cmd: Cmd) -> bool {
        self.seqs(cmd) == DEFAULT_KEYMAP.seqs(cmd)
    }

    pub fn defaults_of(cmd: Cmd) -> Vec<Seq> {
        DEFAULT_KEYMAP.seqs(cmd).to_vec()
    }

    pub fn is_prefix(&self, chord: &Chord) -> bool {
        self.prefixes.contains(chord)
    }

    pub fn set(&mut self, cmd: Cmd, seqs: Vec<Seq>) {
        let mut bindings = std::mem::take(&mut self.bindings);
        bindings[cmd.index()] = seqs;
        *self = Self::new(bindings);
    }

    /// Return another command (besides `except`) that conflicts with `seq`.
    /// Conflicts include identical sequences and prefix/single-chord collisions on the same first chord.
    pub fn conflict(&self, seq: &Seq, except: Cmd) -> Option<Cmd> {
        let except_idx = except.index();
        COMMANDS.iter().enumerate().filter(|(idx, _)| *idx != except_idx).find_map(|(idx, info)| {
            self.bindings[idx]
                .iter()
                .any(|existing| existing == seq || (existing.first == seq.first && (existing.then.is_none() || seq.then.is_none())))
                .then_some(info.cmd)
        })
    }

    /// Parse `keys.toml`. Listed commands override their defaults; invalid entries
    /// are reported as warnings and skipped so one typo doesn't break the rest.
    pub fn from_toml(text: &str) -> Result<(Keymap, Vec<String>), String> {
        let doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
        let mut bindings = DEFAULT_KEYMAP.bindings.clone();
        let mut warnings = Vec::new();

        for (name, item) in doc.iter() {
            let Some(cmd_idx) = COMMANDS.iter().position(|c| c.name == name) else {
                warnings.push(format!("unknown command `{name}`"));
                continue;
            };
            let raw_seqs: Vec<&str> = match item.as_value() {
                Some(toml_edit::Value::String(s)) => vec![s.value().as_str()],
                Some(toml_edit::Value::Array(arr)) => arr.iter().filter_map(|v| v.as_str()).collect(),
                _ => {
                    warnings.push(format!("`{name}` should be a list of shortcuts, like [\"ctrl+k s\"]"));
                    continue;
                }
            };
            bindings[cmd_idx] = raw_seqs
                .into_iter()
                .filter_map(|raw| Seq::parse(raw).map_err(|err| warnings.push(format!("`{name}`: {err}"))).ok())
                .collect();
        }

        let map = Keymap::new(bindings);
        for (idx, info) in COMMANDS.iter().enumerate() {
            for seq in &map.bindings[idx] {
                if let Some(other) = map.conflict(seq, info.cmd)
                    && other.index() > idx
                {
                    warnings.push(format!("{} runs both `{}` and `{}`", seq.text(), info.name, other.info().name));
                }
            }
        }
        Ok((map, warnings))
    }

    /// Serialize to `keys.toml`, listing every command and preserving comments from `existing`.
    pub fn to_toml(&self, existing: Option<&str>) -> String {
        let mut doc = existing
            .and_then(|text| text.parse::<toml_edit::DocumentMut>().ok())
            .unwrap_or_else(|| keys_template().parse().expect("keys template parses"));
        for (idx, info) in COMMANDS.iter().enumerate() {
            let list: toml_edit::Array = self.bindings[idx].iter().map(Seq::text).collect();
            crate::config::set_value_preserving_decor(doc.as_table_mut(), info.name, toml_edit::Value::Array(list));
        }
        doc.to_string()
    }
}

/// Build a freshly commented `keys.toml` listing every command grouped by category.
fn keys_template() -> String {
    let mut out = String::from(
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
    for group in Group::ALL {
        out.push_str(&format!("\n# --- {}\n", group.title()));
        for info in COMMANDS.iter().filter(|c| c.group == group) {
            let list = info.keys.iter().map(|k| format!("{k:?}")).collect::<Vec<_>>().join(", ");
            out.push_str(&format!("{} = [{list}]  # {}\n", info.name, info.label));
        }
    }
    out
}

/// All shortcuts bound to `cmd`, separated by `·`, for tooltips.
pub fn hint(cmd: Cmd) -> String {
    keymap().shown(cmd).iter().map(|seq| seq.label()).collect::<Vec<_>>().join("  ·  ")
}

/// Primary shortcut of `cmd` (e.g. for help text).
pub fn primary(cmd: Cmd) -> Option<String> {
    keymap().shown(cmd).first().map(|seq| seq.label())
}

/// Handiest shortcut for running text ("⌘O to open"): prefers a single ⌘-chord if available.
pub fn quick(cmd: Cmd) -> Option<String> {
    let map = keymap();
    let seqs = map.shown(cmd);
    seqs.iter().find(|s| s.then.is_none() && s.first.cmd).or(seqs.first()).map(|seq| seq.label())
}

/// Consume and return `true` if any single-chord shortcut for `cmd` was pressed this frame.
/// Used by modals that toggle closed with their own shortcut (e.g. `^J`, `⌘O`).
pub fn take(ctx: &egui::Context, cmd: Cmd) -> bool {
    let map = keymap();
    let chords: Vec<Chord> = map.seqs(cmd).iter().filter(|s| s.then.is_none()).map(|s| s.first).collect();
    ctx.input_mut(|input| {
        let before = input.events.len();
        input.events.retain(|ev| {
            !matches!(
                ev,
                Event::Key { key, pressed: true, modifiers, .. }
                if chords.iter().any(|chord| chord.key == *key && chord.matches_modifiers(*modifiers))
            )
        });
        input.events.len() != before
    })
}
