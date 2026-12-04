//! Window chrome: title bar, breadcrumb trail, update pill, toast notifications,
//! tab strip dispatch, unsaved-changes confirmation modal, and keyboard help modal.

use eframe::egui::{self, Align, Align2, Id, Key, Layout, Margin, Order, Rect, RichText, Sense, vec2};

use crate::icons::{self, Icon};
use crate::keys::{self, Cmd};
use crate::tabs::{self, TabAction};
use crate::theme::{self, Palette, TRAFFIC_LIGHTS_W};
use crate::updater::{self, UpdateState};
use crate::widgets::{self, cmd_button};
use crate::worker::DocId;

use super::{ConfirmAction, TOAST_FADE_SECS, TOAST_LIFETIME_SECS, Viewer};

impl Viewer {
    pub(super) fn titlebar(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let ctx = ui.ctx().clone();
        let bar = ui.max_rect();
        let drag = ui.interact(bar, Id::unique("titlebar-drag"), Sense::CLICK | Sense::DRAG);
        if drag.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if drag.double_clicked() {
            let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
        }

        // Title bar buttons dispatch through the same command pipeline as keyboard shortcuts.
        let mut clicked = None;
        let mut update_clicked = false;
        let mut button = |ui: &mut egui::Ui, icon, label, cmd| {
            if cmd_button(ui, icon, label, cmd, false).clicked() {
                clicked = Some(cmd);
            }
        };

        ui.horizontal_centered(|ui| {
            let is_fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            ui.add_space(titlebar_left_inset(cfg!(target_os = "macos"), is_fullscreen));
            button(ui, Icon::Sidebar, "Toggle sidebar", Cmd::ToggleSidebar);
            ui.add_space(6.0);

            // Lay out right-side action buttons first so the breadcrumb fills the remaining width.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                button(ui, Icon::SidebarRight, "Toggle tabs", Cmd::ToggleTabs);
                button(ui, Icon::Gear, "Preferences", Cmd::Preferences);
                button(ui, Icon::Theme, if p.dark { "Light theme" } else { "Dark theme" }, Cmd::ToggleTheme);
                button(ui, Icon::Keyboard, "Keyboard shortcuts", Cmd::Help);
                let has_doc = self.tab().is_some_and(|t| t.doc().is_some());
                ui.add_enabled_ui(has_doc, |ui| button(ui, Icon::Print, "Print…", Cmd::Print));
                ui.add_enabled_ui(has_doc, |ui| button(ui, Icon::Split, "Split…", Cmd::Split));
                button(ui, Icon::Merge, "Merge…", Cmd::Merge);
                button(ui, Icon::Open, "Open…", Cmd::Open);
                if self.update_pill(ui) {
                    update_clicked = true;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| self.breadcrumb(ui, p));
            });
        });

        if let Some(cmd) = clicked {
            self.execute(&ctx, cmd);
        }
        if update_clicked {
            self.trigger_update(&ctx);
        }
    }

    /// Compact "Update available" pill button in the title bar; hidden when up to date.
    fn update_pill(&self, ui: &mut egui::Ui) -> bool {
        let (label, spinning, tip, clickable) = match self.updater.state() {
            UpdateState::Available(release) => {
                let current = updater::current_version_str();
                let action = if release.asset.is_some() {
                    "Click to download and update"
                } else {
                    "Click to open the release page"
                };
                let tip = format!("Bookmark {} is available (you have {current})\n{action}", release.version);
                ("Update available".to_owned(), false, tip, true)
            }
            UpdateState::Downloading { release, downloaded, total } => {
                let label = match updater::progress_pct(*downloaded, *total) {
                    Some(pct) => format!("Updating {pct}%…"),
                    None => "Updating…".to_owned(),
                };
                (label, true, format!("Downloading Bookmark {}…", release.version), false)
            }
            UpdateState::Installing { release } => {
                ("Installing…".to_owned(), true, format!("Preparing Bookmark {}…", release.version), false)
            }
            UpdateState::ReadyToRestart { release, .. } => (
                "Restart to update".to_owned(),
                false,
                format!("Bookmark {} is ready. Click to restart and install.", release.version),
                true,
            ),
            UpdateState::Idle | UpdateState::Checking | UpdateState::UpToDate | UpdateState::Error(_) => return false,
        };
        ui.add_space(4.0);
        let resp = widgets::update_button(ui, &label, spinning, &tip);
        ui.add_space(4.0);
        clickable && resp.clicked()
    }

    fn breadcrumb(&self, ui: &mut egui::Ui, p: &Palette) {
        ui.spacing_mut().item_spacing.x = 4.0;
        let Some(tab) = self.tab() else {
            ui.label(RichText::new("Bookmark").font(theme::medium(12.5)).color(p.muted));
            return;
        };
        let chevron = |ui: &mut egui::Ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
            icons::paint(ui.painter(), Icon::ChevronRight, rect, p.faint);
        };
        ui.add(egui::Label::new(RichText::new(tab.name()).font(theme::medium(12.5)).color(p.text)).truncate().selectable(false));
        if let (Some(doc), Some(active)) = (tab.doc(), tab.active_outline()) {
            if let Some(chapter) = doc.ancestors(active).last() {
                chevron(ui);
                ui.add(egui::Label::new(RichText::new(&doc.outline[chapter].title).color(p.muted)).truncate().selectable(false));
            }
            chevron(ui);
            ui.add(egui::Label::new(RichText::new(&doc.outline[active].title).color(p.muted)).truncate().selectable(false));
        }
    }

    pub(super) fn toasts_ui(&mut self, ctx: &egui::Context, p: &Palette, canvas: Rect) {
        let now = ctx.input(|i| i.time);
        self.toasts.retain(|t| now - t.created_at < TOAST_LIFETIME_SECS);
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(Id::unique("toasts"))
            .order(Order::Foreground)
            .pivot(Align2::RIGHT_TOP)
            .fixed_pos(canvas.right_top() + vec2(-12.0, 12.0))
            .show(ctx, |ui| {
                for toast in &self.toasts {
                    let age = now - toast.created_at;
                    let alpha = ((TOAST_LIFETIME_SECS - age) / TOAST_FADE_SECS).clamp(0.0, 1.0) as f32;
                    widgets::floating_frame(p)
                        .inner_margin(Margin::symmetric(12, 8))
                        .multiply_with_opacity(alpha)
                        .show(ui, |ui| {
                            ui.set_max_width(360.0);
                            let color = if toast.is_error { p.danger } else { p.text };
                            ui.add(egui::Label::new(RichText::new(&toast.text).color(color.gamma_multiply(alpha))).wrap());
                        });
                    ui.add_space(6.0);
                }
            });

        // Wake when the oldest toast begins fading, then animate each frame until gone.
        let until_fade = self
            .toasts
            .iter()
            .map(|t| TOAST_LIFETIME_SECS - TOAST_FADE_SECS - (now - t.created_at))
            .fold(f64::MAX, f64::min);
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(until_fade.max(0.0)));
    }

    pub(super) fn tab_strip_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        match tabs::strip(ui, p, &self.tabs, self.active) {
            Some(TabAction::Activate(id)) => self.active = Some(id),
            Some(TabAction::Close(id)) => self.request_close(id),
            Some(TabAction::Move { from, to }) => {
                let moved = self.tabs.remove(from);
                self.tabs.insert(to, moved);
            }
            Some(TabAction::Open) => self.execute(ui.ctx(), Cmd::Open),
            None => {}
        }
    }

    /// Confirmation prompt before closing a tab, quitting, or restarting with unsaved edits.
    pub(super) fn confirm_ui(&mut self, ctx: &egui::Context, p: &Palette) {
        let Some(confirm) = &self.confirm else { return };
        let dirty: Vec<DocId> = self.tabs.iter().filter(|t| self.is_tab_dirty(t)).map(|t| t.id).collect();
        let plural_subject = |count: usize| {
            if count == 1 {
                "1 document has".to_owned()
            } else {
                format!("{count} documents have")
            }
        };

        let (title, body, save_label, discard_label) = match confirm {
            ConfirmAction::Close(id) => {
                let name = self.tabs.iter().find(|t| t.id == *id).map(|t| t.name()).unwrap_or_default();
                (
                    format!("Save changes to {name}?"),
                    "Your edits will be lost if you don't save them.".to_owned(),
                    "Save",
                    "Don't save",
                )
            }
            ConfirmAction::Quit => (
                format!("{} unsaved changes", plural_subject(dirty.len())),
                "Save them before quitting?".to_owned(),
                "Save & quit",
                "Quit without saving",
            ),
            ConfirmAction::Update => {
                let version_note = self
                    .updater
                    .state()
                    .release()
                    .map(|r| format!("Bookmark {} is ready to install. ", r.version))
                    .unwrap_or_default();
                (
                    format!("{} unsaved changes", plural_subject(dirty.len())),
                    format!("{version_note}Save them before restarting?"),
                    "Save & restart",
                    "Restart without saving",
                )
            }
        };

        #[derive(PartialEq)]
        enum Choice {
            Save,
            Discard,
            Cancel,
        }

        let mut choice = None;
        let modal = egui::Modal::new(Id::unique("confirm"))
            .frame(widgets::modal_frame(p, 18))
            .backdrop_color(widgets::backdrop(p));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new(&title).font(theme::medium(14.0)).color(p.text));
            ui.add_space(4.0);
            ui.label(RichText::new(&body).color(p.muted));
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                if widgets::button(ui, discard_label, false).clicked() {
                    choice = Some(Choice::Discard);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::button(ui, save_label, true).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                        choice = Some(Choice::Save);
                    }
                    if widgets::button(ui, "Cancel", false).clicked() {
                        choice = Some(Choice::Cancel);
                    }
                });
            });
        });
        if resp.should_close() && choice.is_none() {
            choice = Some(Choice::Cancel);
        }

        let Some(choice) = choice else { return };
        match (self.confirm.take().unwrap(), choice) {
            (_, Choice::Cancel) => {}
            (ConfirmAction::Close(id), Choice::Save) => {
                let committed = self.leave_fill_for(id, true);
                if committed || !self.close_after_save.contains(&id) {
                    self.close_after_save.push(id);
                    self.save(id);
                }
            }
            (ConfirmAction::Close(id), Choice::Discard) => self.close_tab(id),
            (ConfirmAction::Quit, Choice::Save) => {
                self.leave_fill(true);
                if dirty.is_empty() {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    for &id in &dirty {
                        self.save(id);
                    }
                    self.quit_after_save = Some(dirty);
                }
            }
            (ConfirmAction::Quit, Choice::Discard) => {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            (ConfirmAction::Update, Choice::Save) => {
                self.leave_fill(true);
                if dirty.is_empty() {
                    self.finish_update_restart(ctx);
                } else {
                    for &id in &dirty {
                        self.save(id);
                    }
                    self.restart_on_quit = true;
                    self.quit_after_save = Some(dirty);
                }
            }
            (ConfirmAction::Update, Choice::Discard) => {
                self.finish_update_restart(ctx);
            }
        }
    }
}

/// Leading inset before the title bar's first button.
///
/// On macOS, windowed frames reserve room for the floating traffic lights; in
/// fullscreen (and on other platforms) no traffic lights sit inside the title
/// bar, so the standard `8.0` inset aligns the top-left icon with the sidebar
/// content below it and mirrors the right edge.
fn titlebar_left_inset(is_macos: bool, is_fullscreen: bool) -> f32 {
    if is_macos && !is_fullscreen { TRAFFIC_LIGHTS_W } else { 8.0 }
}

/// Keyboard shortcuts cheat-sheet modal. Returns `true` while it remains open.
pub(super) fn help_modal(ctx: &egui::Context) -> bool {
    let width = (ctx.content_rect().width() - 100.0).clamp(640.0, 1120.0);
    let closed = widgets::titled_modal(
        ctx,
        "help",
        "Keyboard shortcuts",
        "WordStar style: hold Ctrl (^), or press a prefix (^K ^Q ^O) and then a key.",
        width,
        20,
        |ui, p| {
            keys::help_ui(ui, p);
            false
        },
    );
    !(closed || keys::take(ctx, Cmd::Help))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titlebar_inset_collapses_in_macos_fullscreen() {
        assert_eq!(titlebar_left_inset(true, false), TRAFFIC_LIGHTS_W);
        assert_eq!(titlebar_left_inset(true, true), 8.0);
        assert_eq!(titlebar_left_inset(false, false), 8.0);
        assert_eq!(titlebar_left_inset(false, true), 8.0);
    }
}
