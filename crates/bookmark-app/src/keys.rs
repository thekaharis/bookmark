//! WordStar-style keyboard control.
//!
//! The left hand never leaves the home row: Ctrl plus the "diamond"
//! (E S D X) and its neighbours moves through the document, and three
//! prefix keys open families of commands, as in WordStar:
//!
//! ```text
//!   ^Q  quick movement   (top/end, sections, chapters, go to page, markers, back)
//!   ^K  files & blocks   (open, recent, save, close, merge, split, set markers)
//!   ^O  onscreen         (zoom, fit, sidebar, tabs, theme)
//! ```
//!
//! After a prefix the second key may be pressed with or without Ctrl.
//! Hesitate and a menu of the prefix's commands appears.
//!
//! Every binding lives in one table, [`BINDINGS`], which drives dispatch,
//! the prefix menu and the help sheet, so they can't drift apart.

use eframe::egui::{self, Event, Key, Modifiers, RichText, Ui, vec2};

use crate::theme::{self, Palette};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Prefix {
    K,
    Q,
    O,
}

impl Prefix {
    fn key(self) -> Key {
        match self {
            Prefix::K => Key::K,
            Prefix::Q => Key::Q,
            Prefix::O => Key::O,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Prefix::K => "^K",
            Prefix::Q => "^Q",
            Prefix::O => "^O",
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Prefix::K => "Files & markers",
            Prefix::Q => "Quick movement",
            Prefix::O => "Onscreen",
        }
    }
}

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
    Back,
    GotoMarker(u8),
    SetMarker(u8),
    Open,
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
    NextTab,
    PrevTab,
    ZoomIn,
    ZoomOut,
    ActualSize,
    FitWidth,
    ToggleSidebar,
    ToggleTabs,
    ToggleTheme,
    ShowContents,
    ShowInfo,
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mods {
    None,
    Shift,
    Ctrl,
    CtrlShift,
    Cmd,
    CmdShift,
}

impl Mods {
    fn matches(self, m: Modifiers) -> bool {
        // `command` is ⌘ on macOS and Ctrl elsewhere.
        let (cmd, ctrl) = (m.command, m.ctrl);
        match self {
            Mods::None => !cmd && !ctrl && !m.alt && !m.shift,
            Mods::Shift => !cmd && !ctrl && !m.alt && m.shift,
            Mods::Ctrl => ctrl && !m.alt && !m.shift && (cfg!(not(target_os = "macos")) || !cmd),
            Mods::CtrlShift => ctrl && !m.alt && m.shift && (cfg!(not(target_os = "macos")) || !cmd),
            Mods::Cmd => cmd && !m.alt && !m.shift,
            Mods::CmdShift => cmd && !m.alt && m.shift,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Mods::None => "",
            Mods::Shift => "⇧",
            Mods::Ctrl => "^",
            Mods::CtrlShift => "^⇧",
            Mods::Cmd => "⌘",
            Mods::CmdShift => "⌘⇧",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeySpec {
    One(Key),
    /// Any digit 0–9; the digit is passed to the command (markers).
    Digit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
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
            Group::Quick => "Move through the document  ^Q",
            Group::File => "Files & markers  ^K",
            Group::View => "Onscreen  ^O",
            Group::Tabs => "Tabs",
            Group::Markup => "Highlight & draw",
            Group::Help => "Help",
        }
    }
}

pub struct Binding {
    /// `Some(prefix)`: second key of a prefix sequence (Ctrl optional).
    /// `None`: a direct chord using `mods`.
    pub prefix: Option<Prefix>,
    pub mods: Mods,
    pub key: KeySpec,
    pub cmd: Cmd,
    pub label: &'static str,
    pub group: Group,
    /// Shown in menus and help. Alternates (arrows, ⌘ keys) are hidden from the prefix menu.
    pub primary: bool,
}

const fn b(prefix: Option<Prefix>, mods: Mods, key: Key, cmd: Cmd, label: &'static str, group: Group, primary: bool) -> Binding {
    Binding { prefix, mods, key: KeySpec::One(key), cmd, label, group, primary }
}
const fn ctrl(key: Key, cmd: Cmd, label: &'static str, group: Group) -> Binding {
    b(None, Mods::Ctrl, key, cmd, label, group, true)
}
const fn alt(mods: Mods, key: Key, cmd: Cmd, label: &'static str, group: Group) -> Binding {
    b(None, mods, key, cmd, label, group, false)
}
const fn pk(p: Prefix, key: Key, cmd: Cmd, label: &'static str, group: Group) -> Binding {
    b(Some(p), Mods::None, key, cmd, label, group, true)
}

use Cmd as C;
use Group as G;
use Prefix as P;

pub static BINDINGS: &[Binding] = &[
    // --- The diamond and its neighbours: scrolling and page turning.
    ctrl(Key::E, C::LineUp, "Scroll up a line", G::Scroll),
    ctrl(Key::X, C::LineDown, "Scroll down a line", G::Scroll),
    ctrl(Key::W, C::HalfUp, "Up half a screen", G::Scroll),
    ctrl(Key::Z, C::HalfDown, "Down half a screen", G::Scroll),
    ctrl(Key::R, C::ScreenUp, "Up a screen", G::Scroll),
    ctrl(Key::C, C::ScreenDown, "Down a screen", G::Scroll),
    ctrl(Key::A, C::PrevPage, "Previous page", G::Scroll),
    ctrl(Key::F, C::NextPage, "Next page", G::Scroll),
    ctrl(Key::S, C::ScrollLeft, "Scroll left", G::Scroll),
    ctrl(Key::D, C::ScrollRight, "Scroll right", G::Scroll),
    alt(Mods::None, Key::ArrowUp, C::LineUp, "Scroll up a line", G::Scroll),
    alt(Mods::None, Key::ArrowDown, C::LineDown, "Scroll down a line", G::Scroll),
    alt(Mods::None, Key::ArrowLeft, C::PrevPage, "Previous page", G::Scroll),
    alt(Mods::None, Key::ArrowRight, C::NextPage, "Next page", G::Scroll),
    alt(Mods::None, Key::PageUp, C::ScreenUp, "Up a screen", G::Scroll),
    alt(Mods::None, Key::PageDown, C::ScreenDown, "Down a screen", G::Scroll),
    alt(Mods::Shift, Key::Space, C::ScreenUp, "Up a screen", G::Scroll),
    alt(Mods::None, Key::Space, C::ScreenDown, "Down a screen", G::Scroll),
    alt(Mods::None, Key::Home, C::Top, "Start of document", G::Quick),
    alt(Mods::None, Key::End, C::End, "End of document", G::Quick),
    // --- ^Q quick movement.
    pk(P::Q, Key::R, C::Top, "Start of document", G::Quick),
    pk(P::Q, Key::C, C::End, "End of document", G::Quick),
    pk(P::Q, Key::E, C::PrevSection, "Previous section", G::Quick),
    pk(P::Q, Key::X, C::NextSection, "Next section", G::Quick),
    pk(P::Q, Key::S, C::PrevChapter, "Previous chapter", G::Quick),
    pk(P::Q, Key::D, C::NextChapter, "Next chapter", G::Quick),
    pk(P::Q, Key::I, C::GotoPage, "Go to page…", G::Quick),
    pk(P::Q, Key::F, C::FindContents, "Find in contents…", G::Quick),
    pk(P::Q, Key::P, C::Back, "Back to previous position", G::Quick),
    Binding { prefix: Some(P::Q), mods: Mods::None, key: KeySpec::Digit, cmd: C::GotoMarker(0), label: "Go to marker 0–9", group: G::Quick, primary: true },
    alt(Mods::Cmd, Key::OpenBracket, C::Back, "Back to previous position", G::Quick),
    // --- ^K files & markers.
    pk(P::K, Key::O, C::Open, "Find & open a PDF…", G::File),
    pk(P::K, Key::F, C::Recent, "Recent files…", G::File),
    pk(P::K, Key::S, C::Save, "Save", G::File),
    pk(P::K, Key::A, C::SaveCopy, "Save a copy…", G::File),
    pk(P::K, Key::D, C::SaveClose, "Save & close", G::File),
    pk(P::K, Key::Q, C::Abandon, "Close without saving", G::File),
    pk(P::K, Key::R, C::Merge, "Merge PDFs (read in)…", G::File),
    pk(P::K, Key::W, C::Split, "Split pages (write out)…", G::File),
    pk(P::K, Key::X, C::Quit, "Quit Bookmark", G::File),
    Binding { prefix: Some(P::K), mods: Mods::None, key: KeySpec::Digit, cmd: C::SetMarker(0), label: "Set marker 0–9 here", group: G::File, primary: true },
    alt(Mods::Cmd, Key::O, C::Open, "Find & open a PDF…", G::File),
    alt(Mods::CmdShift, Key::O, C::Recent, "Recent files…", G::File),
    alt(Mods::Cmd, Key::S, C::Save, "Save", G::File),
    alt(Mods::CmdShift, Key::S, C::SaveCopy, "Save a copy…", G::File),
    alt(Mods::Cmd, Key::W, C::CloseTab, "Close document", G::File),
    // --- Tabs.
    ctrl(Key::N, C::NextTab, "Next tab", G::Tabs),
    ctrl(Key::P, C::PrevTab, "Previous tab", G::Tabs),
    alt(Mods::Ctrl, Key::Tab, C::NextTab, "Next tab", G::Tabs),
    alt(Mods::CtrlShift, Key::Tab, C::PrevTab, "Previous tab", G::Tabs),
    alt(Mods::CmdShift, Key::CloseBracket, C::NextTab, "Next tab", G::Tabs),
    alt(Mods::CmdShift, Key::OpenBracket, C::PrevTab, "Previous tab", G::Tabs),
    // --- ^O onscreen.
    pk(P::O, Key::Equals, C::ZoomIn, "Zoom in", G::View),
    pk(P::O, Key::Minus, C::ZoomOut, "Zoom out", G::View),
    pk(P::O, Key::Num1, C::ActualSize, "Actual size (100%)", G::View),
    pk(P::O, Key::W, C::FitWidth, "Fit width", G::View),
    pk(P::O, Key::B, C::ToggleSidebar, "Show / hide sidebar", G::View),
    pk(P::O, Key::T, C::ToggleTabs, "Show / hide tabs", G::View),
    pk(P::O, Key::C, C::ShowContents, "Contents", G::View),
    pk(P::O, Key::I, C::ShowInfo, "Document info", G::View),
    pk(P::O, Key::D, C::ToggleTheme, "Dark / light", G::View),
    alt(Mods::Cmd, Key::Equals, C::ZoomIn, "Zoom in", G::View),
    alt(Mods::Cmd, Key::Plus, C::ZoomIn, "Zoom in", G::View),
    alt(Mods::Cmd, Key::Minus, C::ZoomOut, "Zoom out", G::View),
    alt(Mods::Cmd, Key::Num0, C::FitWidth, "Fit width", G::View),
    alt(Mods::Cmd, Key::B, C::ToggleSidebar, "Show / hide sidebar", G::View),
    alt(Mods::CmdShift, Key::B, C::ToggleTabs, "Show / hide tabs", G::View),
    // --- Highlight & draw.
    b(None, Mods::None, Key::V, C::ToolSelect, "Select tool", G::Markup, true),
    b(None, Mods::None, Key::H, C::ToolHighlight, "Highlight tool", G::Markup, true),
    b(None, Mods::None, Key::P, C::ToolPen, "Draw tool", G::Markup, true),
    b(None, Mods::None, Key::E, C::ToolEraser, "Eraser", G::Markup, true),
    ctrl(Key::U, C::Undo, "Undo", G::Markup),
    alt(Mods::Cmd, Key::Z, C::Undo, "Undo", G::Markup),
    b(None, Mods::CmdShift, Key::Z, C::Redo, "Redo", G::Markup, true),
    pk(P::O, Key::M, C::ShowMarkup, "Highlight & draw panel", G::View),
    // --- Help.
    ctrl(Key::J, C::Help, "Keyboard shortcuts", G::Help),
    alt(Mods::Cmd, Key::Slash, C::Help, "Keyboard shortcuts", G::Help),
    alt(Mods::None, Key::F1, C::Help, "Keyboard shortcuts", G::Help),
];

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
        other => other.symbol_or_name(),
    }
}

impl Binding {
    /// Human form, WordStar style: `^E`, `^K S`, `^Q 0–9`, `⌘⇧O`.
    pub fn keys(&self) -> String {
        let k = match self.key {
            KeySpec::One(k) => key_label(k),
            KeySpec::Digit => "0–9",
        };
        match self.prefix {
            Some(p) => format!("{} {k}", p.label()),
            None => format!("{}{k}", self.mods.label()),
        }
    }
}

/// All key sequences bound to `cmd`, primary first. For tooltips.
pub fn hint(cmd: Cmd) -> String {
    let mut v: Vec<&Binding> = BINDINGS.iter().filter(|b| b.cmd == cmd).collect();
    v.sort_by_key(|b| !b.primary);
    v.iter().map(|b| b.keys()).collect::<Vec<_>>().join("  ·  ")
}

/// Keyboard state: the pending prefix, if any.
#[derive(Default)]
pub struct Keys {
    pending: Option<(Prefix, f64)>,
    /// A prefix sequence that didn't match, shown briefly.
    pub miss: Option<(String, f64)>,
}

/// Fade-and-rise time of the prefix menu. Short enough to feel instant,
/// long enough not to pop.
const MENU_IN: f64 = 0.12;
/// How long a "not a command" notice stays, and how long it takes to fade out.
const MISS_SECS: f64 = 1.6;
const MISS_FADE: f64 = 0.3;

impl Keys {
    /// For the screenshot harness: start with a prefix already pending.
    pub fn set_pending(&mut self, p: Prefix) {
        self.pending = Some((p, -10.0));
    }

    /// Turn this frame's key presses into commands. Handled key events are
    /// removed so widgets don't see them too.
    ///
    /// `typing`: a text field has focus; only ⌘ chords and F1 apply.
    /// `blocked`: a dialog is open; nothing applies (it handles its own keys).
    pub fn process(&mut self, ctx: &egui::Context, typing: bool, blocked: bool) -> Vec<Cmd> {
        let mut out = Vec::new();
        if blocked {
            self.pending = None;
            return out;
        }
        ctx.input_mut(|i| {
            let now = i.time;
            let mut handled = vec![false; i.events.len()];
            for (n, ev) in i.events.iter().enumerate() {
                let Event::Key { key, physical_key, pressed: true, repeat, modifiers } = *ev else { continue };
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
                    let hit = BINDINGS.iter().filter(|b| b.prefix == Some(prefix)).find_map(|b| match b.key {
                        KeySpec::One(k) if is(k) || (k == Key::Equals && is(Key::Plus)) => Some(b.cmd),
                        KeySpec::Digit => digit.map(|d| with_digit(b.cmd, d)),
                        _ => None,
                    });
                    match hit {
                        Some(cmd) => out.push(cmd),
                        None => self.miss = Some((format!("{} {} isn't a command", prefix.label(), key_label(key)), now)),
                    }
                    self.pending = None;
                    handled[n] = true;
                    continue;
                }

                if typing && !modifiers.command && !is(Key::F1) {
                    continue;
                }

                // Prefix keys.
                if Mods::Ctrl.matches(modifiers)
                    && let Some(p) = [Prefix::K, Prefix::Q, Prefix::O].into_iter().find(|p| is(p.key()))
                {
                    if !repeat {
                        self.pending = Some((p, now));
                    }
                    handled[n] = true;
                    continue;
                }

                // Direct chords.
                if let Some(bind) = BINDINGS
                    .iter()
                    .filter(|b| b.prefix.is_none() && b.mods.matches(modifiers))
                    .find(|b| matches!(b.key, KeySpec::One(k) if is(k)))
                {
                    if !repeat || bind.cmd.repeats() {
                        out.push(bind.cmd);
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
        let (title, title_color, rows, since, fade_out) = match (&self.pending, &self.miss) {
            (Some((prefix, t)), _) => {
                let rows: Vec<(String, &str)> = BINDINGS
                    .iter()
                    .filter(|b| b.prefix == Some(*prefix) && b.primary)
                    .map(|b| {
                        let k = match b.key {
                            KeySpec::One(k) => key_label(k).to_owned(),
                            KeySpec::Digit => "0–9".to_owned(),
                        };
                        (k, b.label)
                    })
                    .collect();
                (format!("{}  {}", prefix.label(), prefix.title()), p.text, rows, *t, 1.0)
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
        let a = ((now - since) / MENU_IN).clamp(0.0, 1.0) as f32;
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
        const ROW_H: f32 = 24.0;
        let cap_w = rows.iter().map(|(k, _)| k.size().x + 10.0).fold(20.0, f32::max);
        let label_w = rows.iter().map(|(_, l)| l.size().x).fold(0.0, f32::max);
        let width = title_g.size().x.max(cap_w + 12.0 + label_w);
        let mut height = title_g.size().y;
        if let Some(f) = &footer {
            height += 8.0 + rows.len() as f32 * ROW_H + 6.0 + f.size().y;
        }
        let size = vec2(width, height) + PAD * 2.0;
        let rect = egui::Rect::from_min_size(anchor - vec2(0.0, size.y - (1.0 - ease) * 6.0), size);

        let mut painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("keys-overlay")));
        painter.set_opacity(opacity);
        let shadow = egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: p.shadow };
        painter.add(shadow.as_shape(rect, 12));
        painter.rect(rect, 12, p.pane, egui::Stroke::new(1.0, p.border), egui::StrokeKind::Inside);

        let mut y = rect.min.y + PAD.y;
        painter.galley(egui::pos2(rect.min.x + PAD.x, y), title_g.clone(), title_color);
        y += title_g.size().y + 8.0;
        for (key, label) in rows {
            let cap = egui::Rect::from_min_size(egui::pos2(rect.min.x + PAD.x, y + 2.0), vec2(cap_w, 20.0));
            painter.rect(cap, 5, p.hover, egui::Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
            painter.galley(cap.center() - key.size() / 2.0, key, p.text);
            painter.galley(egui::pos2(cap.max.x + 12.0, cap.center().y - label.size().y / 2.0), label, p.muted);
            y += ROW_H;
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
pub fn key_cap(ui: &mut Ui, p: &Palette, text: &str) {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::medium(11.0), p.text);
    let size = vec2((galley.size().x + 10.0).max(20.0), 20.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect(rect, 5, p.hover, egui::Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, p.text);
}

/// The keyboard shortcut sheet (^J).
pub fn help_ui(ui: &mut Ui, p: &Palette) {
    let groups: Vec<(Group, Vec<&Binding>)> =
        Group::ALL.iter().map(|&g| (g, BINDINGS.iter().filter(|b| b.group == g && b.primary).collect())).collect();

    // Alternates (arrows, ⌘ chords) listed next to the primary binding of the same command.
    let alternates = |cmd: Cmd| -> String {
        let mut seen = Vec::new();
        for b in BINDINGS.iter().filter(|b| b.cmd == cmd && !b.primary) {
            let k = b.keys();
            if !seen.contains(&k) {
                seen.push(k);
            }
        }
        seen.join("  ")
    };

    // Three balanced columns: movement · document navigation · files and view.
    let columns: [&[Group]; 3] = [&[Group::Scroll, Group::Tabs, Group::Help], &[Group::Quick, Group::Markup], &[Group::File, Group::View]];
    let max_h = ui.ctx().content_rect().height() - 200.0;
    egui::ScrollArea::vertical().max_height(max_h).min_scrolled_height(max_h).show(ui, |ui| {
        ui.columns(3, |cols| {
            for (c, col_groups) in columns.iter().enumerate() {
                let ui = &mut cols[c];
                for (n, group) in col_groups.iter().enumerate() {
                    let binds = &groups.iter().find(|(g, _)| g == group).unwrap().1;
                    if n > 0 {
                        ui.add_space(16.0);
                    }
                    ui.label(RichText::new(group.title().to_uppercase()).font(theme::medium(10.5)).color(p.faint));
                    ui.add_space(4.0);
                    egui::Grid::new(("help", c, n)).num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
                        for b in binds.iter() {
                            key_cap(ui, p, &b.keys());
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(RichText::new(b.label).color(p.text));
                                let alt = alternates(b.cmd);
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
    fn every_prefix_key_is_unique() {
        for p in [Prefix::K, Prefix::Q, Prefix::O] {
            let mut seen = Vec::new();
            for b in BINDINGS.iter().filter(|b| b.prefix == Some(p)) {
                let k = b.keys();
                assert!(!seen.contains(&k), "duplicate binding {k}");
                seen.push(k);
            }
        }
    }
}
