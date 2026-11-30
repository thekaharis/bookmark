//! Keyboard shortcuts page and interactive key-sequence recorder in Preferences.

use eframe::egui::{self, Align, CursorIcon, Event, Key, Layout, RichText, Sense, Stroke, StrokeKind, Ui, vec2};

use crate::config::Config;
use crate::icons::Icon;
use crate::keys::{COMMANDS, Chord, Cmd, CmdInfo, Group, Keymap, Seq, Then, key_cap};
use crate::theme::{self, Palette};
use crate::widgets;

use super::layout::group;
use super::{Change, Prefs, Recording};

impl Prefs {
    pub(super) fn shortcuts_page(&mut self, ui: &mut Ui, p: &Palette, cfg: &mut Config, changes: &mut Vec<Change>, now: f64) {
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let mut left = ui.new_child(egui::UiBuilder::new().max_rect(bar.with_max_x(bar.max.x - 130.0)).layout(Layout::left_to_right(Align::Center)));
        left.vertical(|ui| widgets::search_field(ui, &mut self.filter, "Filter shortcuts"));

        {
            let right_ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(Layout::right_to_left(Align::Center)));
            let all_default = COMMANDS.iter().all(|c| cfg.keymap.is_default(c.cmd));
            right_ui.add_enabled_ui(!all_default, |ui| {
                if self.confirm_button(ui, "reset-keys", "Reset all", "Reset all?", now) {
                    cfg.keymap = Keymap::default();
                    changes.push(Change::Keys);
                }
            });
        }

        ui.label(
            RichText::new("Click + and press the keys; click a shortcut to remove it.")
                .font(theme::mono(11.0))
                .color(p.faint),
        );

        let filter = self.filter.trim().to_lowercase();
        let matches_filter = |info: &CmdInfo, map: &Keymap| {
            filter.is_empty()
                || info.label.to_lowercase().contains(&filter)
                || info.name.contains(&filter)
                || map.seqs(info.cmd).iter().any(|s| s.label().to_lowercase().contains(&filter) || s.text().contains(&filter))
        };

        for grp in Group::ALL {
            let cmds: Vec<&CmdInfo> = COMMANDS.iter().filter(|c| c.group == grp && matches_filter(c, &cfg.keymap)).collect();
            if cmds.is_empty() {
                continue;
            }
            group(ui, p, grp.title(), |rows| {
                for info in cmds {
                    rows.row_wide(info.label, |ui| {
                        let cmd = info.cmd;
                        if !cfg.keymap.is_default(cmd) && widgets::icon_button(ui, Icon::Reset, "Back to the default").clicked() {
                            cfg.keymap.set(cmd, Keymap::defaults_of(cmd));
                            changes.push(Change::Keys);
                        }

                        match self.recording.as_ref().filter(|rec| rec.cmd == cmd) {
                            Some(rec) => {
                                let prompt = match rec.first {
                                    Some(prefix) => format!("{} …", prefix.label()),
                                    None => "Press keys…".into(),
                                };
                                recording_cap(ui, p, &prompt);
                                if widgets::icon_button(ui, Icon::Close, "Cancel  esc").clicked() {
                                    self.recording = None;
                                }
                            }
                            None => {
                                if widgets::icon_button(ui, Icon::Plus, "Add a shortcut").clicked() {
                                    self.recording = Some(Recording { cmd, first: None });
                                    self.note = None;
                                }
                            }
                        }

                        let seqs = cfg.keymap.seqs(cmd).to_vec();
                        for seq in seqs.iter().rev() {
                            if removable_cap(ui, p, &seq.label()).clicked() {
                                let remaining: Vec<Seq> = seqs.iter().filter(|existing| *existing != seq).copied().collect();
                                cfg.keymap.set(cmd, remaining);
                                changes.push(Change::Keys);
                            }
                        }
                        if seqs.is_empty() && self.recording.as_ref().is_none_or(|rec| rec.cmd != cmd) {
                            ui.label(RichText::new("none").font(theme::mono(11.0)).color(p.faint));
                        }
                    });
                }
            });
        }
    }

    /// Capture raw key presses for the active shortcut recorder and consume them.
    pub(super) fn record_shortcut(&mut self, ctx: &egui::Context, map: &mut Keymap, changes: &mut Vec<Change>, now: f64) {
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            let Event::Key { key, pressed: true, repeat: false, modifiers, .. } = ev else { continue };
            let Some(rec) = &mut self.recording else { break };
            if key == Key::Escape {
                self.recording = None;
                break;
            }
            let chord = Chord::new(key, modifiers);
            let seq = match rec.first {
                None if map.is_prefix(&chord) => {
                    rec.first = Some(chord); // wait for the second key in the sequence
                    continue;
                }
                None => Seq { first: chord, then: None },
                Some(first) => {
                    let is_marker = matches!(rec.cmd, Cmd::GotoMarker(_) | Cmd::SetMarker(_));
                    let is_digit = matches!(
                        key,
                        Key::Num0 | Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 | Key::Num6 | Key::Num7 | Key::Num8 | Key::Num9
                    );
                    Seq { first, then: Some(if is_marker && is_digit { Then::Digit } else { Then::Key(key) }) }
                }
            };
            let cmd = rec.cmd;
            self.recording = None;
            let (msg, is_error) = match assign_shortcut(map, cmd, seq) {
                Ok(msg) => (msg, false),
                Err(err) => (err, true),
            };
            self.note = Some((msg, is_error, now));
            changes.push(Change::Keys);
            break;
        }
        // Swallow all key/text input while recording so nothing else reacts.
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Key { .. } | Event::Text(_))));
    }
}

/// Bind `seq` to `cmd`, stealing it from any conflicting command.
/// Returns a status message describing what happened.
fn assign_shortcut(map: &mut Keymap, cmd: Cmd, seq: Seq) -> Result<String, String> {
    let label = seq.label();
    if seq.then.is_none() && map.is_prefix(&seq.first) {
        return Err(format!("{label} starts other shortcuts, so it can't be one on its own"));
    }
    if map.seqs(cmd).contains(&seq) {
        return Ok(format!("{label} already runs {}", cmd.info().label));
    }
    let mut msg = format!("{label} now runs {}", cmd.info().label);
    if let Some(other) = map.conflict(&seq, cmd) {
        let kept: Vec<Seq> = map
            .seqs(other)
            .iter()
            .filter(|existing| **existing != seq && !(existing.first == seq.first && existing.then.is_none()))
            .copied()
            .collect();
        map.set(other, kept);
        msg.push_str(&format!(" (no longer {})", other.info().label));
    }
    let mut seqs = map.seqs(cmd).to_vec();
    seqs.push(seq);
    map.set(cmd, seqs);
    Ok(msg)
}

/// Key cap that highlights in danger tint on hover and removes the shortcut when clicked.
fn removable_cap(ui: &mut Ui, p: &Palette, text: &str) -> egui::Response {
    let resp = key_cap(ui, p, text)
        .interact(Sense::CLICK)
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text("Remove");
    if resp.hovered() {
        let rect = resp.rect;
        ui.painter().rect(rect, p.radius(5), p.selected, Stroke::new(1.0, p.danger.gamma_multiply(0.6)), StrokeKind::Inside);
        let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::medium(11.0), p.danger);
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, p.danger);
    }
    resp
}

/// Pulsing accent pill shown while recording a shortcut.
fn recording_cap(ui: &mut Ui, p: &Palette, text: &str) {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::medium(11.0), p.accent);
    let size = vec2(galley.size().x + 14.0, (galley.size().y + 4.0).max(20.0));
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let pulse = (ui.input(|i| i.time) * 3.0).sin() as f32 * 0.25 + 0.75;
    ui.painter().rect(
        rect,
        p.radius(5),
        p.accent.gamma_multiply(0.12),
        Stroke::new(1.0, p.accent.gamma_multiply(pulse)),
        StrokeKind::Inside,
    );
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, p.accent);
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigning_moves_a_shortcut_between_commands() {
        let mut map = Keymap::default();
        let cmd_s = Seq::parse("cmd+s").unwrap();
        let msg = assign_shortcut(&mut map, Cmd::Help, cmd_s).unwrap();
        assert!(msg.contains("no longer Save"), "{msg}");
        assert!(map.seqs(Cmd::Help).contains(&cmd_s));
        assert!(!map.seqs(Cmd::Save).contains(&cmd_s));
        assert!(assign_shortcut(&mut map, Cmd::Help, Seq::parse("ctrl+k").unwrap()).is_err(), "a prefix can't stand alone");
        assert!(assign_shortcut(&mut map, Cmd::Help, cmd_s).unwrap().contains("already"));
    }
}
