//! Dev screenshot harness integration (driven by `BOOKMARK_*` environment variables;
//! see `devshot.rs`). Isolated here so screenshot-only setup does not clutter the viewer.

use bookmark_core::FieldKind;
use eframe::egui;

use crate::devshot::DevShot;
use crate::finder::Scope;
use crate::tabs::DocState;

use super::Viewer;

impl Viewer {
    /// Advance the screenshot harness by one frame and trigger its configured UI state.
    pub(super) fn drive_shot(&mut self, ctx: &egui::Context, mut shot: DevShot) -> DevShot {
        let loading = self.tabs.iter().any(|t| matches!(t.state, DocState::Loading));
        let ready = self.tab().is_some_and(|t| t.doc().is_some_and(|d| d.layout_zoom == t.zoom));

        if let Some(tab_num) = shot.active.take() {
            if let Some(tab) = self.tabs.get(tab_num.saturating_sub(1)) {
                self.active = Some(tab.id);
            }
            return shot;
        }
        if ready && let Some(page_num) = shot.page.take() {
            if let Some(tab) = self.tab_mut() {
                tab.jump_to(page_num.saturating_sub(1), None);
            }
            return shot;
        }

        if ready
            && std::env::var_os("BOOKMARK_DIRTY").is_some()
            && let Some(tab) = self.tab_mut()
        {
            tab.edit.dirty = true;
            tab.edit.can_undo = true;
        }

        if ready
            && let Ok(field_name) = std::env::var("BOOKMARK_FIELD")
            && let Some(index) = self.active_idx()
            && let Some(field) = self.tabs[index].fields.iter().find(|f| f.name == field_name).cloned()
            && !self.fill_shot_done
        {
            self.fill_shot_done = true;
            self.fill.focus(&field, self.tabs[index].id, &mut Vec::new());
            if matches!(field.kind, FieldKind::Choice { .. }) {
                self.fill.open_choices();
            }
            if let Ok(text) = std::env::var("BOOKMARK_TYPE") {
                self.fill.type_text(&text);
            }
        }

        // BOOKMARK_FIND=query opens the search bar; BOOKMARK_SELECT=page:x:y:page:x:y selects text.
        if ready && !self.fill_shot_done && std::env::var_os("BOOKMARK_FIELD").is_none() {
            self.fill_shot_done = true;
            if let Ok(query) = std::env::var("BOOKMARK_FIND") {
                self.search.show(Some(&query));
            }
            let coords: Vec<f32> = std::env::var("BOOKMARK_SELECT")
                .unwrap_or_default()
                .split(':')
                .filter_map(|v| v.parse().ok())
                .collect();
            if let (&[p0, x0, y0, p1, x1, y1], Some(tab)) = (coords.as_slice(), self.tab()) {
                let req = crate::worker::SelectRequest {
                    doc: tab.id,
                    from: (p0 as usize, (x0, y0)),
                    to: (p1 as usize, (x1, y1)),
                    snap: bookmark_core::Snap::Chars,
                };
                self.markup.expect_text(req);
                self.worker.select(req);
            }
        }

        if ready && let Some(dialog_name) = shot.dialog.take() {
            match dialog_name.as_str() {
                "merge" => {
                    self.merge.open = true;
                    self.merge.files = self.tabs.iter().map(|t| t.path.clone()).collect();
                }
                "split" => {
                    self.split.open = true;
                    self.split.ranges = "1-18; 19-120; 121-end".into();
                }
                "print" => {
                    self.print.begin(ctx);
                    self.print.options.page_mode = crate::print::PageMode::Range;
                    self.print.options.range_text = "1-2, 3".into();
                }
                "recent" => self.finder.show_scope(Scope::Recent, &self.recent, ctx),
                "find" => {
                    self.finder.show_scope(Scope::All, &self.recent, ctx);
                    self.finder.set_query(&std::env::var("BOOKMARK_QUERY").unwrap_or_default());
                }
                "help" => self.help_open = true,
                "prefs" => {
                    let section = std::env::var("BOOKMARK_PREFS").ok().and_then(|s| crate::prefs::Section::parse(&s));
                    self.prefs.show_section(section.unwrap_or(crate::prefs::Section::Appearance));
                }
                _ => {}
            }
        }

        if shot.page.is_none() {
            shot.tick(ctx, self.idle && !loading);
        }
        shot
    }
}
