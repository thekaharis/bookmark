//! Input handling and command execution for the viewer and active tab.

use std::path::PathBuf;

use eframe::egui;

use crate::config::Mode;
use crate::finder::Scope;
use crate::keys::{self, Cmd};
use crate::markup::Tool;
use crate::prefs::Change;
use crate::print::PrintRequest;
use crate::search;
use crate::tabs::{Fit, Tab};
use crate::theme;
use crate::worker::Edit;

use super::{SideTab, Viewer};

impl Viewer {
    /// Process dropped files, keyboard commands, and pinch/⌘-scroll zoom.
    pub(super) fn handle_input(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() {
            self.open_paths(dropped);
        }

        let dialog_open = self.dialog_open();
        // A focused form field also captures plain keys (Space, arrows, letters).
        let typing = ctx.text_edit_focused() || self.fill.active();
        for cmd in self.keys.process(ctx, typing, dialog_open) {
            self.execute(ctx, cmd);
        }

        // Pinch / ⌘-scroll zoom.
        let zoom_delta = ctx.input(|i| i.zoom_delta());
        if (zoom_delta - 1.0).abs() > 1e-4 && !dialog_open {
            // Suppress any concurrent scroll delta on the same frame as a pinch zoom.
            ctx.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
            if let Some(tab) = self.tab_mut() {
                tab.zoom_by(zoom_delta);
            }
        }
    }

    /// Execute one command, whether triggered by keyboard or toolbar button.
    pub(super) fn execute(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let scroll_step = self.cfg.settings.view.scroll_step;
        let canvas_height = self.canvas_height;
        match cmd {
            Cmd::Open => self.finder.show_scope(Scope::All, &self.recent, ctx),
            Cmd::Recent => self.finder.show_scope(Scope::Recent, &self.recent, ctx),
            Cmd::Browse => self.browse(),
            Cmd::SaveCopy => {
                self.flush_fill();
                self.save_copy();
            }
            Cmd::Save | Cmd::SaveClose | Cmd::Abandon | Cmd::CloseTab | Cmd::Undo | Cmd::Redo => {
                self.execute_document_command(ctx, cmd);
            }
            Cmd::Quit => self.request_quit(ctx),
            Cmd::ToolSelect => self.markup.tool = Tool::Select,
            Cmd::ToolHighlight => {
                self.leave_fill(true);
                self.markup.tool = Tool::Highlight;
            }
            Cmd::ToolPen => {
                self.leave_fill(true);
                self.markup.tool = Tool::Pen;
            }
            Cmd::ToolEraser => {
                self.leave_fill(true);
                self.markup.tool = Tool::Eraser;
            }
            Cmd::ShowMarkup => {
                self.sidebar_open = true;
                self.side_tab = SideTab::Markup;
            }
            Cmd::Merge => self.open_merge(),
            Cmd::Split => self.split.open = self.tab().is_some_and(|t| t.doc().is_some()),
            Cmd::Print => self.open_print(ctx),
            Cmd::NextTab => self.cycle_tab(1),
            Cmd::PrevTab => self.cycle_tab(-1),
            Cmd::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Cmd::ToggleTabs => self.tabs_open = !self.tabs_open,
            Cmd::ToggleTheme => {
                // Flip the currently displayed appearance and persist the choice.
                self.cfg.settings.appearance.mode = if theme::palette(ctx).dark { Mode::Light } else { Mode::Dark };
                self.prefs_changed(ctx, vec![Change::Settings]);
            }
            Cmd::Preferences => self.prefs.open = !self.prefs.open,
            Cmd::ShowContents | Cmd::FindContents => {
                self.sidebar_open = true;
                self.side_tab = SideTab::Contents;
                self.focus_filter = cmd == Cmd::FindContents;
            }
            Cmd::ShowInfo => {
                self.sidebar_open = true;
                self.side_tab = SideTab::Info;
            }
            Cmd::Help => self.help_open = !self.help_open,
            Cmd::GotoPage => self.focus_page_input = true,
            Cmd::Copy => self.copy_selection(ctx),
            Cmd::Find => {
                // Seed the search bar with the current selection when it is a short single-line phrase.
                let picked = self
                    .tab()
                    .and_then(|t| self.markup.selected_text(t.id))
                    .filter(|text| !text.contains('\n') && text.len() <= 120)
                    .map(str::to_owned);
                self.search.show(picked.as_deref());
            }
            Cmd::FindNext | Cmd::FindPrev => {
                if self.search.query.trim().is_empty() {
                    self.search.show(None);
                } else {
                    self.search.open = true;
                    let reading_pos = self.reading_position();
                    let direction = if cmd == Cmd::FindNext { 1 } else { -1 };
                    if let Some(action) = self.search.step(direction, reading_pos) {
                        self.search_action(action);
                    }
                }
            }
            Cmd::RotateCw | Cmd::RotateCcw | Cmd::RotateAllCw | Cmd::RotateAllCcw => {
                let delta = if matches!(cmd, Cmd::RotateCw | Cmd::RotateAllCw) { 90 } else { -90 };
                let rotate_all = matches!(cmd, Cmd::RotateAllCw | Cmd::RotateAllCcw);
                let Some(tab) = self.tab_mut() else { return };
                let page = tab.current_page;
                if let Some(doc) = tab.doc_mut() {
                    if rotate_all {
                        doc.rotate_view_all(delta);
                    } else {
                        doc.rotate_view_page(page, delta);
                    }
                }
            }
            Cmd::SaveRotation => {
                let Some(index) = self.active_idx() else { return };
                if !self.commit_view_rotation(index, true) {
                    self.toast(ctx, "No view rotation to save — rotate a page first".into());
                }
            }
            _ => {
                let msg = self.tab_mut().and_then(|tab| tab_command(tab, cmd, scroll_step, canvas_height));
                if let Some(msg) = msg {
                    self.toast(ctx, msg);
                }
            }
        }
    }

    fn execute_document_command(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let Some(tab) = self.tab() else { return };
        let (id, state) = (tab.id, tab.edit);
        match cmd {
            Cmd::Save => {
                let committed = self.flush_fill_for(id);
                if state.dirty || committed {
                    self.save(id);
                } else {
                    self.toast(ctx, "No unsaved changes".into());
                }
            }
            Cmd::SaveClose => {
                let committed = self.leave_fill_for(id, true);
                if state.dirty || committed {
                    if committed || !self.close_after_save.contains(&id) {
                        self.close_after_save.push(id);
                        self.save(id);
                    }
                } else {
                    self.close_tab(id);
                }
            }
            Cmd::Abandon => self.close_tab(id),
            Cmd::CloseTab => self.request_close(id),
            Cmd::Undo if state.can_undo => self.worker.edit(id, Edit::Undo),
            Cmd::Redo if state.can_redo => self.worker.edit(id, Edit::Redo),
            _ => {}
        }
    }

    fn copy_selection(&mut self, ctx: &egui::Context) {
        let text = self.tab().and_then(|t| self.markup.selected_text(t.id)).map(str::to_owned);
        match text {
            Some(text) => {
                let word_count = text.split_whitespace().count();
                ctx.copy_text(text);
                let suffix = if word_count == 1 { "" } else { "s" };
                self.toast(ctx, format!("Copied {word_count} word{suffix}"));
            }
            None => self.toast(ctx, "Select some text first: drag across it with the Select tool".into()),
        }
    }

    /// Convert pending viewer-only rotations on `tabs[index]` into a real undoable PDF edit
    /// (and optionally save immediately). Returns `false` if there were no pending rotations.
    pub(super) fn commit_view_rotation(&mut self, index: usize, save: bool) -> bool {
        let id = self.tabs[index].id;
        self.flush_fill_for(id);
        let changes = self.tabs[index].doc().map(|d| d.pending_rotations()).unwrap_or_default();
        if changes.is_empty() {
            return false;
        }
        if let Some(doc) = self.tabs[index].doc_mut() {
            doc.reset_view_rotation();
        }
        self.worker.edit(id, Edit::RotatePages(changes));
        if save {
            self.worker.edit(id, Edit::Save);
        }
        true
    }

    /// Where the reader currently is: the page at the top of the viewport and offset into it.
    pub(super) fn reading_position(&self) -> (usize, f32) {
        self.tab().map_or((0, 0.0), |t| t.position().unwrap_or((t.current_page, 0.0)))
    }

    pub(super) fn search_action(&mut self, action: search::Action) {
        match action {
            search::Action::Close => self.search.close(&self.worker),
            search::Action::Show(match_idx) => {
                let (page, (top, bottom)) = (self.search.matches[match_idx].page, self.search.matches[match_idx].span());
                let canvas_height = self.canvas_height;
                if let Some(tab) = self.tab_mut() {
                    reveal_span(tab, page, top, bottom, canvas_height);
                }
            }
        }
    }

    pub(super) fn open_merge(&mut self) {
        self.merge.open = true;
        if self.merge.files.is_empty() {
            // Seed the merge list with currently open documents, in tab order.
            self.merge.files = self.tabs.iter().filter(|t| t.doc().is_some()).map(|t| t.path.clone()).collect();
        }
    }

    /// Show the Print dialog for the active document (discovering printers in the background).
    pub(super) fn open_print(&mut self, ctx: &egui::Context) {
        if self.tab().and_then(|t| t.doc()).is_none() {
            return;
        }
        self.print.begin(ctx);
    }

    /// Export the selected pages to a temp PDF, then hand it to the printer off the UI thread.
    /// Flushing form text first ensures it lands ahead of the export in the worker's queue.
    pub(super) fn start_print(&mut self, request: PrintRequest) {
        let Some(tab) = self.tab() else { return };
        let id = tab.id;
        let rotations = tab.doc().map_or_else(Vec::new, |d| d.pending_rotations());
        self.flush_fill_for(id);

        let request_id = self.next_print_id;
        self.next_print_id += 1;
        let dst = crate::print::temp_pdf_path(request_id);
        self.pending_prints.insert(request_id, (request.options, request.job_title));
        self.worker.edit(id, Edit::ExportPrint { pages: request.pages, rotations, dst, request_id });
    }

    /// Prompt for a destination path and write the document (including edits) to a new file.
    pub(super) fn save_copy(&mut self) {
        let Some(tab) = self.tab() else { return };
        let stem = tab.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let id = tab.id;
        let mut dialog = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .set_file_name(format!("{stem} copy.pdf"));
        if let Some(dir) = tab.path.parent() {
            dialog = dialog.set_directory(dir);
        }
        if let Some(dst) = dialog.save_file() {
            self.worker.edit(id, Edit::SaveCopy(dst));
        }
    }
}

/// Commands that act solely on the active tab. Returns an optional toast message.
fn tab_command(tab: &mut Tab, cmd: Cmd, scroll_step: f32, view_height: f32) -> Option<String> {
    let page_count = tab.page_count()?;
    let (page, offset) = tab.position().unwrap_or((tab.current_page, 0.0));
    match cmd {
        Cmd::LineUp => tab.scroll_by(0.0, -scroll_step),
        Cmd::LineDown => tab.scroll_by(0.0, scroll_step),
        Cmd::HalfUp => tab.scroll_by(0.0, -view_height * 0.5),
        Cmd::HalfDown => tab.scroll_by(0.0, view_height * 0.5),
        Cmd::ScreenUp => tab.scroll_by(0.0, -view_height * 0.9),
        Cmd::ScreenDown => tab.scroll_by(0.0, view_height * 0.9),
        Cmd::ScrollLeft => tab.scroll_by(-scroll_step * 2.0, 0.0),
        Cmd::ScrollRight => tab.scroll_by(scroll_step * 2.0, 0.0),
        // Previous page: return to the top of the current page first if partway down it.
        Cmd::PrevPage => tab.jump_to(if offset > 24.0 { page } else { page.saturating_sub(1) }, None),
        Cmd::NextPage => tab.jump_to((page + 1).min(page_count - 1), None),
        Cmd::Top => tab.leap_to(0, None),
        Cmd::End => tab.leap_to(page_count - 1, None),
        Cmd::PrevSection | Cmd::NextSection | Cmd::PrevChapter | Cmd::NextChapter => {
            let forward = matches!(cmd, Cmd::NextSection | Cmd::NextChapter);
            let chapters = matches!(cmd, Cmd::PrevChapter | Cmd::NextChapter);
            match tab.section_target(forward, chapters) {
                Some((target_page, top)) => tab.leap_to(target_page, top),
                None if tab.doc().is_some_and(|d| d.outline.is_empty()) => {
                    return Some("This document has no outline".into());
                }
                None => {
                    let noun = if chapters { "chapter" } else { "section" };
                    let direction = if forward { "next" } else { "previous" };
                    return Some(format!("No {direction} {noun}"));
                }
            }
        }
        Cmd::Back => {
            if !tab.go_back() {
                return Some("No earlier position".into());
            }
        }
        Cmd::GotoMarker(digit) => match tab.markers[digit as usize] {
            Some((target_page, target_offset)) => tab.leap_to(target_page, Some(target_offset)),
            None => {
                let hint = keys::keymap()
                    .seqs(Cmd::SetMarker(0))
                    .first()
                    .map(|seq| format!(". {} sets it", seq.label().replace("0–9", &digit.to_string())));
                return Some(format!("Marker {digit} isn't set{}", hint.unwrap_or_default()));
            }
        },
        Cmd::SetMarker(digit) => {
            tab.markers[digit as usize] = Some((page, offset));
            return Some(format!("Marker {digit} set on p. {}", page + 1));
        }
        Cmd::ZoomIn => tab.zoom_by(1.25),
        Cmd::ZoomOut => tab.zoom_by(1.0 / 1.25),
        Cmd::ActualSize => tab.set_zoom(1.0),
        Cmd::FitWidth => tab.toggle_fit(Fit::Width),
        Cmd::FitPage => tab.toggle_fit(Fit::Page),
        _ => {}
    }
    None
}

/// Scroll so the vertical span `top..bottom` (in page space) of `page` is visible,
/// unless it already lies clear of the search bar above and page pill below.
fn reveal_span(tab: &mut Tab, page: usize, top: f32, bottom: f32, view_height: f32) {
    let Some(doc) = tab.doc() else { return };
    let (Some(size), Some(&page_top)) = (doc.sizes.get(page), doc.page_tops.get(page)) else { return };
    let page_zoom = doc.page_zoom(page, tab.zoom);
    let content_y = |page_y: f32| page_top + (page_y - size.y0) * page_zoom;
    let already_visible = content_y(top) >= tab.scroll.y + 56.0 && content_y(bottom) <= tab.scroll.y + view_height - 72.0;
    if !already_visible {
        tab.jump_to(page, Some((top - size.y0 - view_height * 0.35 / page_zoom).max(0.0)));
    }
}
