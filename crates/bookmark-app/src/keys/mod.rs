//! WordStar-style keyboard control, rebindable via `keys.toml`.
//!
//! The left hand stays on the home row: Ctrl plus the "diamond" (`E S D X`) and
//! its neighbors moves through the document, and three prefix keys open families
//! of commands:
//!
//! ```text
//!   ^Q  quick movement   (top/end, sections, chapters, go to page, markers, back)
//!   ^K  files & blocks   (open, recent, save, close, merge, split, set markers)
//!   ^O  onscreen         (zoom, fit, sidebar, tabs, theme, preferences)
//! ```
//!
//! After a prefix, the second key may be pressed with or without Ctrl.
//! Hesitate and a menu of the prefix's commands appears.
//!
//! Every command and its default shortcuts live in one table ([`COMMANDS`]).
//! The [`Keymap`] built from it drives dispatch, prefix menus, tooltips, and
//! the help sheet so they can never drift apart.

mod chord;
mod dispatch;
mod keymap;

pub use chord::{Chord, Seq, Then};
pub use dispatch::{Keys, help_ui, key_cap};
pub use keymap::{Keymap, hint, keymap, primary, quick, set_keymap, take};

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
    /// System file dialog.
    Browse,
    Recent,
    Save,
    SaveCopy,
    /// Save if needed, then close (WordStar `^K D`: "done").
    SaveClose,
    /// Close without saving (WordStar `^K Q`: "abandon").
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
    /// Motion commands repeat while held; all other commands fire once per key press.
    pub(crate) fn repeats(self) -> bool {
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

    /// Normalize parameterized marker commands to their canonical table entry.
    pub(crate) fn base(self) -> Cmd {
        match self {
            Cmd::GotoMarker(_) => Cmd::GotoMarker(0),
            Cmd::SetMarker(_) => Cmd::SetMarker(0),
            other => other,
        }
    }

    pub(crate) fn index(self) -> usize {
        let base = self.base();
        COMMANDS.iter().position(|entry| entry.cmd == base).expect("every command is listed in COMMANDS")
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
    pub const ALL: [Group; 7] = [
        Group::Scroll,
        Group::Quick,
        Group::File,
        Group::Tabs,
        Group::View,
        Group::Markup,
        Group::Help,
    ];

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
    /// Key name in `keys.toml`.
    pub name: &'static str,
    pub label: &'static str,
    pub group: Group,
    /// Default key sequences; the first is shown as the primary shortcut in menus and help.
    pub keys: &'static [&'static str],
}

const fn cmd_info(cmd: Cmd, name: &'static str, label: &'static str, group: Group, keys: &'static [&'static str]) -> CmdInfo {
    CmdInfo { cmd, name, label, group, keys }
}

use Cmd as C;
use Group as G;

/// Every command, in menu and help order, with its default shortcuts.
pub static COMMANDS: &[CmdInfo] = &[
    // --- The WordStar diamond and neighbors: scrolling and page turning.
    cmd_info(C::LineUp, "line_up", "Scroll up a line", G::Scroll, &["ctrl+e", "up"]),
    cmd_info(C::LineDown, "line_down", "Scroll down a line", G::Scroll, &["ctrl+x", "down"]),
    cmd_info(C::HalfUp, "half_screen_up", "Up half a screen", G::Scroll, &["ctrl+w"]),
    cmd_info(C::HalfDown, "half_screen_down", "Down half a screen", G::Scroll, &["ctrl+z"]),
    cmd_info(C::ScreenUp, "screen_up", "Up a screen", G::Scroll, &["ctrl+r", "pageup", "shift+space"]),
    cmd_info(C::ScreenDown, "screen_down", "Down a screen", G::Scroll, &["ctrl+c", "pagedown", "space"]),
    cmd_info(C::PrevPage, "previous_page", "Previous page", G::Scroll, &["ctrl+a", "left"]),
    cmd_info(C::NextPage, "next_page", "Next page", G::Scroll, &["ctrl+f", "right"]),
    cmd_info(C::ScrollLeft, "scroll_left", "Scroll left", G::Scroll, &["ctrl+s"]),
    cmd_info(C::ScrollRight, "scroll_right", "Scroll right", G::Scroll, &["ctrl+d"]),
    // --- ^Q quick movement.
    cmd_info(C::Top, "start_of_document", "Start of document", G::Quick, &["ctrl+q r", "home"]),
    cmd_info(C::End, "end_of_document", "End of document", G::Quick, &["ctrl+q c", "end"]),
    cmd_info(C::PrevSection, "previous_section", "Previous section", G::Quick, &["ctrl+q e"]),
    cmd_info(C::NextSection, "next_section", "Next section", G::Quick, &["ctrl+q x"]),
    cmd_info(C::PrevChapter, "previous_chapter", "Previous chapter", G::Quick, &["ctrl+q s"]),
    cmd_info(C::NextChapter, "next_chapter", "Next chapter", G::Quick, &["ctrl+q d"]),
    cmd_info(C::GotoPage, "go_to_page", "Go to page…", G::Quick, &["ctrl+q i"]),
    cmd_info(C::Find, "find", "Search the text…", G::Quick, &["ctrl+q f", "cmd+f"]),
    cmd_info(C::FindNext, "find_next", "Next match", G::Quick, &["ctrl+l", "cmd+g"]),
    cmd_info(C::FindPrev, "find_previous", "Previous match", G::Quick, &["cmd+shift+g"]),
    cmd_info(C::FindContents, "find_in_contents", "Find in contents…", G::Quick, &["ctrl+q t"]),
    cmd_info(C::Back, "back", "Back to previous position", G::Quick, &["ctrl+q p", "cmd+["]),
    cmd_info(C::GotoMarker(0), "go_to_marker", "Go to marker 0–9", G::Quick, &["ctrl+q digit"]),
    // --- ^K files & markers.
    cmd_info(C::Open, "open", "Find & open a PDF…", G::File, &["ctrl+k o", "cmd+o"]),
    cmd_info(C::Browse, "browse", "Browse files…", G::File, &["ctrl+k l", "cmd+alt+o"]),
    cmd_info(C::Recent, "recent_files", "Recent files…", G::File, &["ctrl+k f", "cmd+shift+o"]),
    cmd_info(C::Save, "save", "Save", G::File, &["ctrl+k s", "cmd+s"]),
    cmd_info(C::SaveCopy, "save_copy", "Save a copy…", G::File, &["ctrl+k a", "cmd+shift+s"]),
    cmd_info(C::SaveClose, "save_and_close", "Save & close", G::File, &["ctrl+k d"]),
    cmd_info(C::Abandon, "close_without_saving", "Close without saving", G::File, &["ctrl+k q"]),
    cmd_info(C::Merge, "merge", "Merge PDFs (read in)…", G::File, &["ctrl+k r"]),
    cmd_info(C::Split, "split", "Split pages (write out)…", G::File, &["ctrl+k w"]),
    cmd_info(C::Print, "print", "Print…", G::File, &["ctrl+k p", "cmd+p"]),
    cmd_info(C::Quit, "quit", "Quit Bookmark", G::File, &["ctrl+k x"]),
    cmd_info(C::SetMarker(0), "set_marker", "Set marker 0–9 here", G::File, &["ctrl+k digit"]),
    cmd_info(C::Copy, "copy", "Copy selected text", G::File, &["ctrl+k c", "cmd+c"]),
    cmd_info(C::CloseTab, "close", "Close document", G::File, &["cmd+w"]),
    // --- Tabs.
    cmd_info(C::NextTab, "next_tab", "Next tab", G::Tabs, &["ctrl+n", "ctrl+tab", "cmd+shift+]"]),
    cmd_info(C::PrevTab, "previous_tab", "Previous tab", G::Tabs, &["ctrl+p", "ctrl+shift+tab", "cmd+shift+["]),
    // --- ^O onscreen.
    cmd_info(C::ZoomIn, "zoom_in", "Zoom in", G::View, &["ctrl+o =", "cmd+=", "cmd+plus"]),
    cmd_info(C::ZoomOut, "zoom_out", "Zoom out", G::View, &["ctrl+o -", "cmd+-"]),
    cmd_info(C::ActualSize, "actual_size", "Actual size (100%)", G::View, &["ctrl+o 1"]),
    cmd_info(C::FitWidth, "fit_width", "Fit width", G::View, &["ctrl+o w", "cmd+0"]),
    cmd_info(C::FitPage, "fit_page", "Fit page", G::View, &["ctrl+o f"]),
    cmd_info(C::RotateCw, "rotate_cw", "Rotate page clockwise", G::View, &["ctrl+o r", "cmd+r"]),
    cmd_info(C::RotateCcw, "rotate_ccw", "Rotate page counter-clockwise", G::View, &["ctrl+o l", "cmd+l"]),
    cmd_info(C::RotateAllCw, "rotate_all_cw", "Rotate all pages clockwise", G::View, &["ctrl+o ]", "cmd+shift+r"]),
    cmd_info(C::RotateAllCcw, "rotate_all_ccw", "Rotate all pages counter-clockwise", G::View, &["ctrl+o [", "cmd+shift+l"]),
    cmd_info(C::SaveRotation, "save_rotation", "Apply rotation & save", G::View, &["ctrl+o s"]),
    cmd_info(C::ToggleSidebar, "toggle_sidebar", "Show / hide sidebar", G::View, &["ctrl+o b", "cmd+b"]),
    cmd_info(C::ToggleTabs, "toggle_tabs", "Show / hide tabs", G::View, &["ctrl+o t", "cmd+shift+b"]),
    cmd_info(C::ShowContents, "show_contents", "Contents", G::View, &["ctrl+o c"]),
    cmd_info(C::ShowInfo, "show_info", "Document info", G::View, &["ctrl+o i"]),
    cmd_info(C::ShowMarkup, "show_markup", "Highlight & draw panel", G::View, &["ctrl+o m"]),
    cmd_info(C::ToggleTheme, "toggle_theme", "Dark / light", G::View, &["ctrl+o d"]),
    cmd_info(C::Preferences, "preferences", "Preferences…", G::View, &["ctrl+o p", "cmd+,"]),
    // --- Highlight & draw.
    cmd_info(C::ToolSelect, "select_tool", "Select tool", G::Markup, &["v"]),
    cmd_info(C::ToolHighlight, "highlight_tool", "Highlight tool", G::Markup, &["h"]),
    cmd_info(C::ToolPen, "draw_tool", "Draw tool", G::Markup, &["p"]),
    cmd_info(C::ToolEraser, "eraser", "Eraser", G::Markup, &["e"]),
    cmd_info(C::Undo, "undo", "Undo", G::Markup, &["ctrl+u", "cmd+z"]),
    cmd_info(C::Redo, "redo", "Redo", G::Markup, &["cmd+shift+z"]),
    // --- Help.
    cmd_info(C::Help, "help", "Keyboard shortcuts", G::Help, &["ctrl+j", "cmd+/", "f1"]),
];
