//! Runtime keyboard dispatch, floating prefix-key menu overlay, and the `^J` help sheet.

use std::sync::Arc;

use eframe::egui::{self, Event, Key, Modifiers, RichText, Ui, vec2};

use crate::theme::{self, Palette};
use crate::widgets;

use super::chord::{Chord, Then, digit_of, key_label};
use super::keymap::{Keymap, keymap};
use super::{COMMANDS, Cmd, Group};

/// Fade-and-rise animation duration for the prefix menu.
const MENU_FADE_SECS: f64 = 0.12;
/// How long an unrecognized-shortcut notice remains visible, and its fade-out tail.
const MISS_VISIBLE_SECS: f64 = 1.6;
const MISS_FADE_SECS: f64 = 0.3;

/// Runtime keyboard state: tracks a pending WordStar prefix and brief unrecognized-key notices.
#[derive(Default)]
pub struct Keys {
    /// Active prefix chord and the timestamp when it was pressed.
    pending: Option<(Chord, f64)>,
    /// Brief notice shown when a prefix is followed by an unbound key: `(message, timestamp)`.
    pub miss: Option<(String, f64)>,
    /// Optional keymap override used by unit tests.
    test_map: Option<Arc<Keymap>>,
}

impl Keys {
    /// Pre-seed a pending prefix chord (used by the dev screenshot harness).
    pub fn set_pending(&mut self, prefix: Chord) {
        self.pending = Some((prefix, -10.0));
    }

    /// Translate this frame's key events into [`Cmd`]s, removing consumed events so
    /// widgets underneath do not also react to them.
    ///
    /// - `typing`: a text field has focus; only global shortcuts (`⌘` chords and F-keys) fire.
    /// - `blocked`: a modal dialog is open and owns all keyboard input.
    pub fn process(&mut self, ctx: &egui::Context, typing: bool, blocked: bool) -> Vec<Cmd> {
        let mut commands = Vec::new();
        if blocked {
            self.pending = None;
            if ctx.text_edit_focused() {
                translate_ctrl_clipboard(ctx);
            }
            return commands;
        }
        if typing && self.pending.is_none() {
            translate_ctrl_clipboard(ctx);
        }
        let map = self.test_map.clone().unwrap_or_else(keymap);

        ctx.input_mut(|input| {
            let now = input.time;
            let mut consumed = vec![false; input.events.len()];

            for (idx, event) in input.events.iter().enumerate() {
                let (key, physical_key, repeat, modifiers) = match *event {
                    Event::Key { key, physical_key, pressed: true, repeat, modifiers } => (key, physical_key, repeat, modifiers),
                    // Platforms convert ⌘C into `Event::Copy`; outside text boxes treat it as the ⌘C chord.
                    // Elsewhere ^C and ^X arrive as Copy and Cut too, also as the second key of `^Q ^C`.
                    Event::Copy if !typing && (self.pending.is_none() || !cfg!(target_os = "macos")) => {
                        (Key::C, None, false, Modifiers::COMMAND)
                    }
                    Event::Cut if !typing && !cfg!(target_os = "macos") => (Key::X, None, false, Modifiers::COMMAND),
                    _ => continue,
                };
                let matches_key = |target: Key| key == target || physical_key == Some(target);

                // 1. Completing a two-key prefix sequence.
                if let Some((prefix, _)) = self.pending {
                    if key == Key::Escape {
                        self.pending = None;
                        consumed[idx] = true;
                        continue;
                    }
                    let digit = digit_of(key).or_else(|| physical_key.and_then(digit_of));
                    let matched_cmd = COMMANDS.iter().zip(&map.bindings).find_map(|(info, seqs)| {
                        seqs.iter().filter(|seq| seq.first == prefix).find_map(|seq| match seq.then? {
                            Then::Key(k) if matches_key(k) || (k == Key::Equals && matches_key(Key::Plus)) => Some(info.cmd),
                            Then::Digit => digit.map(|d| apply_marker_digit(info.cmd, d)),
                            Then::Key(_) => None,
                        })
                    });
                    match matched_cmd {
                        Some(cmd) => commands.push(cmd),
                        None => self.miss = Some((format!("{} {} isn't a command", prefix.label(), key_label(key)), now)),
                    }
                    self.pending = None;
                    consumed[idx] = true;
                    continue;
                }

                // 2. Starting a prefix sequence.
                if let Some(prefix) = map.prefixes.iter().find(|p| matches_key(p.key) && p.matches_modifiers(modifiers))
                    && (!typing || prefix.is_global())
                {
                    if !repeat {
                        self.pending = Some((*prefix, now));
                    }
                    consumed[idx] = true;
                    continue;
                }

                // 3. Direct single-chord command.
                let matched_cmd = COMMANDS.iter().zip(&map.bindings).find_map(|(info, seqs)| {
                    seqs.iter()
                        .find(|seq| {
                            seq.then.is_none()
                                && matches_key(seq.first.key)
                                && seq.first.matches_modifiers(modifiers)
                                && (!typing || seq.first.is_global())
                        })
                        .map(|_| info.cmd)
                });
                if let Some(cmd) = matched_cmd {
                    if !repeat || cmd.repeats() {
                        commands.push(cmd);
                    }
                    consumed[idx] = true;
                }
            }

            let mut consumed_iter = consumed.into_iter();
            input.events.retain(|_| !consumed_iter.next().unwrap_or(false));
        });

        commands
    }

    /// Draw the floating prefix-command menu (or brief "not a command" notice) at `anchor`.
    ///
    /// Painted directly with measured galleys rather than an `egui::Area`/`Grid`,
    /// because Areas size from the previous frame and would visibly jump on frame 1.
    pub fn overlay(&mut self, ctx: &egui::Context, palette: &Palette, anchor: egui::Pos2) {
        let now = ctx.input(|i| i.time);
        let map = keymap();
        let (title, title_color, rows, started_at, fade_out) = match (&self.pending, &self.miss) {
            (Some((prefix, started)), _) => {
                let mut group = None;
                let rows: Vec<(String, &str)> = COMMANDS
                    .iter()
                    .zip(&map.bindings)
                    .flat_map(|(info, seqs)| seqs.iter().filter(|s| s.first == *prefix).map(move |s| (info, s)))
                    .map(|(info, seq)| {
                        group.get_or_insert(info.group);
                        let second_key = match seq.then {
                            Some(Then::Key(k)) => key_label(k).to_owned(),
                            _ => "0–9".to_owned(),
                        };
                        (second_key, info.label)
                    })
                    .collect();
                (format!("{}  {}", prefix.label(), group.map_or("", Group::title)), palette.text, rows, *started, 1.0)
            }
            (None, Some((msg, started))) => {
                let remaining = MISS_VISIBLE_SECS - (now - started);
                if remaining <= 0.0 {
                    self.miss = None;
                    return;
                }
                (msg.clone(), palette.danger, Vec::new(), *started, (remaining / MISS_FADE_SECS).min(1.0) as f32)
            }
            (None, None) => return,
        };

        // Ease-out cubic fade and 6 px upward rise.
        let fade_in = ((now - started_at) / theme::animation_duration(MENU_FADE_SECS).max(1e-6)).clamp(0.0, 1.0) as f32;
        let ease = 1.0 - (1.0 - fade_in).powi(3);
        let opacity = ease * fade_out;
        if fade_in < 1.0 || fade_out < 1.0 {
            ctx.request_repaint();
        } else if self.pending.is_none() {
            let until_fade = (MISS_VISIBLE_SECS - MISS_FADE_SECS - (now - started_at)).max(0.0);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(until_fade));
        }

        // Measure all text up front so the box has its exact final size on frame 1.
        let layout_text = |text: &str, font: egui::FontId, color| ctx.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font, color));
        let title_galley = layout_text(&title, theme::medium(12.0), title_color);
        let row_galleys: Vec<_> = rows
            .iter()
            .map(|(k, label)| (layout_text(k, theme::medium(11.0), palette.text), layout_text(label, theme::mono(12.0), palette.muted)))
            .collect();
        let footer = (!row_galleys.is_empty()).then(|| layout_text("esc to cancel", theme::mono(10.5), palette.faint));

        const PAD: egui::Vec2 = vec2(14.0, 12.0);
        let row_h = 24.0f32.max(row_galleys.first().map_or(0.0, |(_, l)| l.size().y + 8.0));
        let cap_h = 20.0f32.max(row_galleys.first().map_or(0.0, |(k, _)| k.size().y + 4.0));
        let cap_w = row_galleys.iter().map(|(k, _)| k.size().x + 10.0).fold(20.0, f32::max);
        let label_w = row_galleys.iter().map(|(_, l)| l.size().x).fold(0.0, f32::max);
        let content_w = title_galley.size().x.max(cap_w + 12.0 + label_w);
        let mut content_h = title_galley.size().y;
        if let Some(footer_galley) = &footer {
            content_h += 8.0 + row_galleys.len() as f32 * row_h + 6.0 + footer_galley.size().y;
        }
        let panel_size = vec2(content_w, content_h) + PAD * 2.0;
        let rect = egui::Rect::from_min_size(anchor - vec2(0.0, panel_size.y - (1.0 - ease) * 6.0), panel_size);

        let mut painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("keys-overlay")));
        painter.set_opacity(opacity);
        let shadow = egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: palette.shadow };
        painter.add(shadow.as_shape(rect, palette.radius(12)));
        painter.rect(rect, palette.radius(12), palette.pane, egui::Stroke::new(1.0, palette.border), egui::StrokeKind::Inside);

        let mut y = rect.min.y + PAD.y;
        painter.galley(egui::pos2(rect.min.x + PAD.x, y), title_galley.clone(), title_color);
        y += title_galley.size().y + 8.0;
        for (key_galley, label_galley) in row_galleys {
            let cap = egui::Rect::from_min_size(egui::pos2(rect.min.x + PAD.x, y + (row_h - cap_h) / 2.0), vec2(cap_w, cap_h));
            painter.rect(cap, palette.radius(5), palette.hover, egui::Stroke::new(1.0, palette.border), egui::StrokeKind::Inside);
            painter.galley(cap.center() - key_galley.size() / 2.0, key_galley, palette.text);
            painter.galley(egui::pos2(cap.max.x + 12.0, cap.center().y - label_galley.size().y / 2.0), label_galley, palette.muted);
            y += row_h;
        }
        if let Some(footer_galley) = footer {
            painter.galley(egui::pos2(rect.min.x + PAD.x, y + 6.0), footer_galley, palette.faint);
        }
    }
}

/// macOS only turns ⌘C/⌘X/⌘V into clipboard events; inside a text box let ^C/^X/^V
/// work as copy/cut/paste too, matching other platforms.
fn translate_ctrl_clipboard(ctx: &egui::Context) {
    let mut request_paste = false;
    ctx.input_mut(|input| {
        input.events.retain_mut(|event| {
            let Event::Key { key, pressed: true, modifiers, .. } = *event else {
                return true;
            };
            if !modifiers.ctrl || modifiers.alt || modifiers.shift || modifiers.mac_cmd {
                return true;
            }
            match key {
                Key::C => {
                    *event = Event::Copy;
                    true
                }
                Key::X => {
                    *event = Event::Cut;
                    true
                }
                Key::V => {
                    request_paste = true;
                    false
                }
                _ => true,
            }
        });
    });
    if request_paste {
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        ctx.request_repaint();
    }
}

fn apply_marker_digit(cmd: Cmd, digit: u8) -> Cmd {
    match cmd {
        Cmd::GotoMarker(_) => Cmd::GotoMarker(digit),
        Cmd::SetMarker(_) => Cmd::SetMarker(digit),
        other => other,
    }
}

/// Draw a shortcut label inside a small rounded key cap.
pub fn key_cap(ui: &mut Ui, palette: &Palette, text: &str) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::medium(11.0), palette.text);
    let size = vec2((galley.size().x + 10.0).max(20.0), (galley.size().y + 4.0).max(20.0));
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect(rect, palette.radius(5), palette.hover, egui::Stroke::new(1.0, palette.border), egui::StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, palette.text);
    resp
}

/// Three-column keyboard shortcut reference sheet (`^J`).
pub fn help_ui(ui: &mut Ui, palette: &Palette) {
    let map = keymap();
    // Append the shared prefix to a group's heading when all its two-key commands use the same prefix.
    let group_heading = |group: Group| {
        let prefixes: Vec<Chord> = COMMANDS
            .iter()
            .zip(&map.bindings)
            .filter(|(info, _)| info.group == group)
            .filter_map(|(_, seqs)| seqs.first())
            .filter(|seq| seq.then.is_some())
            .map(|seq| seq.first)
            .collect();
        match prefixes.first() {
            Some(first) if prefixes.iter().all(|p| p == first) => format!("{}  {}", group.title(), first.label()),
            _ => group.title().to_owned(),
        }
    };

    // Three balanced columns: movement · document navigation · files and view.
    let columns: [&[Group]; 3] = [
        &[Group::Scroll, Group::Tabs, Group::Help],
        &[Group::Quick, Group::Markup],
        &[Group::File, Group::View],
    ];
    let max_h = ui.ctx().content_rect().height() - 200.0;
    egui::ScrollArea::vertical().max_height(max_h).min_scrolled_height(max_h).show(ui, |ui| {
        ui.columns(3, |cols| {
            for (col_idx, col_groups) in columns.iter().enumerate() {
                let ui = &mut cols[col_idx];
                for (group_idx, &group) in col_groups.iter().enumerate() {
                    if group_idx > 0 {
                        ui.add_space(16.0);
                    }
                    widgets::section_heading(ui, palette, &group_heading(group));
                    ui.add_space(4.0);
                    egui::Grid::new(("help", col_idx, group_idx)).num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
                        let in_group = COMMANDS.iter().filter(|info| info.group == group);
                        for (info, seqs) in in_group.map(|info| (info, map.shown(info.cmd))).filter(|(_, s)| !s.is_empty()) {
                            key_cap(ui, palette, &seqs[0].label());
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(RichText::new(info.label).color(palette.text));
                                let alternates = seqs[1..].iter().map(|seq| seq.label()).collect::<Vec<_>>().join("  ");
                                if !alternates.is_empty() {
                                    ui.label(RichText::new(alternates).font(theme::mono(10.5)).color(palette.faint));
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
    use super::super::Seq;
    use super::*;
    use eframe::egui::{Context, RawInput};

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
        ctx.end_pass().textures_delta.clear();
        out
    }

    fn ctrl() -> Modifiers {
        Modifiers { ctrl: true, command: !cfg!(target_os = "macos"), ..Default::default() }
    }

    #[test]
    fn ctrl_clipboard_keys_work_inside_text_boxes() {
        let ctx = Context::default();
        let mut k = Keys::default();
        let key_ev = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: ctrl() };

        ctx.begin_pass(RawInput { events: vec![key_ev(Key::C), key_ev(Key::X), key_ev(Key::V)], ..Default::default() });
        assert!(k.process(&ctx, true, false).is_empty());
        assert!(ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Copy))));
        assert!(ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Cut))));
        assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Key { key: Key::V, .. }))));
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
        let pasted = out
            .viewport_output
            .values()
            .flat_map(|v| &v.commands)
            .any(|c| matches!(c, egui::ViewportCommand::RequestPaste));
        assert!(pasted, "Ctrl+V should send ViewportCommand::RequestPaste");
    }

    #[test]
    fn diamond_scrolls() {
        let (ctx, mut k) = (Context::default(), Keys::default());
        assert_eq!(press(&mut k, &ctx, Key::X, ctrl()), vec![Cmd::LineDown]);
        assert_eq!(press(&mut k, &ctx, Key::C, ctrl()), vec![Cmd::ScreenDown]);
        assert_eq!(press(&mut k, &ctx, Key::F, ctrl()), vec![Cmd::NextPage]);
    }

    /// egui-winit turns Ctrl+X and Ctrl+C into clipboard events off macOS.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn clipboard_events_still_run_wordstar_keys() {
        let (ctx, mut k) = (Context::default(), Keys::default());
        let send = |k: &mut Keys, event| {
            ctx.begin_pass(RawInput { events: vec![event], ..Default::default() });
            let out = k.process(&ctx, false, false);
            ctx.end_pass().textures_delta.clear();
            out
        };
        assert_eq!(send(&mut k, Event::Cut), vec![Cmd::LineDown]);
        assert_eq!(send(&mut k, Event::Copy), vec![Cmd::ScreenDown]);
        assert!(press(&mut k, &ctx, Key::Q, ctrl()).is_empty());
        assert_eq!(send(&mut k, Event::Copy), vec![Cmd::End]);
        assert!(press(&mut k, &ctx, Key::Q, ctrl()).is_empty());
        assert_eq!(send(&mut k, Event::Cut), vec![Cmd::NextSection]);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn hints_leave_out_cmd_chords_that_ctrl_shadows() {
        let map = Keymap::default();
        let labels = |cmd| map.shown(cmd).iter().map(|s| s.label()).collect::<Vec<_>>();
        assert_eq!(labels(Cmd::Open), ["^K O"], "^O is a prefix");
        assert_eq!(labels(Cmd::Undo), ["^U"], "^Z scrolls");
        assert_eq!(labels(Cmd::ToggleSidebar), ["^O B", "^B"]);
        assert_eq!(Chord::new(Key::E, ctrl()), Seq::parse("ctrl+e").unwrap().first, "recording a shortcut");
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
            for seq in map.seqs(info.cmd) {
                assert_eq!(map.conflict(seq, info.cmd), None, "{} ({})", seq.text(), info.name);
            }
        }
    }

    #[test]
    fn shortcuts_parse_in_both_notations() {
        let seq = Seq::parse("ctrl+k s").unwrap();
        assert_eq!(seq, Seq::parse("^K S").unwrap());
        assert_eq!(seq, Seq::parse("^K ^S").unwrap(), "modifiers on the second key don't matter");
        assert_eq!(seq.label(), "^K S");
        assert_eq!(Seq::parse("⌘⇧O").unwrap(), Seq::parse("cmd+shift+o").unwrap());
        let expected = if cfg!(target_os = "macos") { "⌘⇧O" } else { "^⇧O" };
        assert_eq!(Seq::parse("cmd+shift+o").unwrap().label(), expected);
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
        let (map, warnings) =
            Keymap::from_toml("save = [\"ctrl+g\"]\nquit = []\nhelp = [\"ctrl+🍌\"]\nfrobnicate = [\"x\"]\n").unwrap();
        assert_eq!(map.seqs(Cmd::Save), &[Seq::parse("ctrl+g").unwrap()]);
        assert!(map.seqs(Cmd::Quit).is_empty(), "[] unbinds");
        assert!(map.seqs(Cmd::Help).is_empty(), "the bad shortcut is skipped");
        assert_eq!(map.seqs(Cmd::Open), Keymap::default().seqs(Cmd::Open), "unlisted commands keep their defaults");
        assert_eq!(warnings.len(), 2, "{warnings:?}");

        let text = map.to_toml(Some("# mine\nsave = [\"ctrl+g\"] # my save\n"));
        assert!(text.starts_with("# mine\nsave = [\"ctrl+g\"] # my save\n"), "{text}");
        let (again, w) = Keymap::from_toml(&text).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(again, map);

        let fresh = Keymap::default().to_toml(None);
        assert!(fresh.contains("save = [\"ctrl+k s\", \"cmd+s\"]  # Save"), "{fresh}");
        assert_eq!(Keymap::from_toml(&fresh).unwrap().0, Keymap::default());
    }

    #[test]
    fn custom_prefixes_work() {
        let (map, _) = Keymap::from_toml("save = [\"ctrl+g s\"]\n").unwrap();
        let (ctx, mut k) = (Context::default(), Keys { test_map: Some(Arc::new(map)), ..Default::default() });
        assert!(press(&mut k, &ctx, Key::G, ctrl()).is_empty());
        assert_eq!(press(&mut k, &ctx, Key::S, Modifiers::NONE), vec![Cmd::Save]);
    }
}
