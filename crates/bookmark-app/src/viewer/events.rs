//! Background event drainage: worker replies, status notifications, update checks,
//! and window title synchronization.

use std::path::PathBuf;

use eframe::egui::{self, TextureOptions, Vec2};

use crate::tabs::{self, DocState, OpenDoc};
use crate::updater::UpdateNotice;
use crate::worker::{DocId, Event};

use super::{PageTex, Viewer};

impl Viewer {
    /// Drain background events from the PDF worker, print/tool status channel, and updater.
    pub(super) fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.worker.events.try_recv() {
            self.handle_worker_event(ctx, event);
        }
        while let Ok(msg) = self.status_rx.try_recv() {
            self.toast(ctx, msg);
        }
        if let Some(notice) = self.updater.poll() {
            match notice {
                UpdateNotice::ReadyToRestart => self.request_update_restart(ctx),
                UpdateNotice::Failed(err) => self.toast(ctx, format!("Error: couldn't update: {err}")),
            }
        }

        let title = self.tab().map_or_else(|| "Bookmark".to_owned(), |t| format!("{} — Bookmark", t.name()));
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    fn handle_worker_event(&mut self, ctx: &egui::Context, event: Event) {
        match event {
            Event::Opened { doc, info, outline, meta } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == doc) {
                    let page_count = info.sizes.len();
                    tab.annots = info.annots;
                    tab.fields = info.fields;
                    tab.links = info.links;
                    tab.state = DocState::Ready(OpenDoc::new(info.sizes, outline, meta));
                    tab.pending_scroll = Some(Vec2::ZERO);

                    // Restore the last reading position and markers for this file.
                    let restore_position = self.cfg.settings.files.restore_position;
                    if let Some(entry) = self.recent.get(&tab.path) {
                        tab.markers = entry.markers;
                        if restore_position && entry.page > 0 && entry.page < page_count {
                            tab.jump_to(entry.page, None);
                            // Keep the tab strip accurate before the tab is first painted.
                            tab.current_page = entry.page;
                        }
                    }
                    self.recent.touch(&tab.path, page_count);
                    self.recent.save();
                }
            }
            Event::OpenFailed { doc, error } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == doc) {
                    let name = tab.name();
                    tab.state = DocState::Failed(error.clone());
                    self.toast(ctx, format!("Error: couldn't open {name}: {error}"));
                }
            }
            Event::PasswordRequired { doc, wrong } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == doc) {
                    tab.password = None;
                    tab.state = DocState::Locked { wrong, input: String::new(), focus: true, reveal: false };
                }
            }
            Event::Rendered { job, image, render_ms } => {
                if self.active != Some(job.doc) || self.textures_for != Some(job.doc) {
                    return; // user switched tabs while this page was rendering
                }
                // Smoothed render cost of the active document; slow documents prefetch further.
                self.render_ms = if self.render_ms == 0.0 { render_ms } else { 0.7 * self.render_ms + 0.3 * render_ms };
                // Pages render in parallel, so a result can arrive after the view moved on
                // (a superseded zoom, or a half-size page that is visible again). Don't let
                // it replace a texture; the wanted render is on its way.
                if !self.wanted_jobs.contains(&job) && self.textures.contains_key(&job.page) {
                    return;
                }
                let bytes = image.pixels.len() * 4;
                match self.textures.get_mut(&job.page) {
                    Some(existing) => {
                        existing.tex.set(image, TextureOptions::LINEAR);
                        existing.scale = job.scale;
                        existing.recolor = job.recolor;
                        existing.rotation = job.rotation;
                        existing.bytes = bytes;
                    }
                    None => {
                        let tex = ctx.load_texture(format!("page-{}", job.page), image, TextureOptions::LINEAR);
                        self.textures.insert(
                            job.page,
                            PageTex { tex, scale: job.scale, recolor: job.recolor, rotation: job.rotation, bytes },
                        );
                    }
                }
            }
            Event::PageChanged { doc, page, annots, fields, links, size } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == doc) {
                    tab.annots.retain(|a| a.page != page);
                    tab.annots.extend(annots);
                    tab.fields.retain(|f| f.page != page);
                    tab.fields.extend(fields);
                    tab.links.retain(|l| l.page != page);
                    tab.links.extend(links);
                    // A permanent rotation updates this page's dimensions and coordinate space.
                    if let DocState::Ready(open_doc) = &mut tab.state {
                        open_doc.set_base_size(page, size);
                    }
                }
                if self.textures_for == Some(doc)
                    && let Some(tex) = self.textures.get_mut(&page)
                {
                    tex.scale = -1.0; // mark stale so it re-renders while showing old pixels
                }
            }
            Event::DocReloaded { doc, annots, fields, links, sizes, file_size } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == doc) {
                    tab.annots = annots;
                    tab.fields = fields;
                    tab.links = links;
                    if let DocState::Ready(open_doc) = &mut tab.state {
                        open_doc.meta.file_size = file_size;
                        open_doc.set_base_sizes(sizes);
                    }
                    if let Some((selected_doc, annot_id)) = self.markup.selected
                        && selected_doc == doc
                        && !tab.annots.iter().any(|a| a.id == annot_id)
                    {
                        self.markup.selected = None;
                    }
                    self.fill.rebind_after_reload(doc, &tab.fields);
                }
            }
            Event::Selection { request, selection } => self.markup.selection_arrived(request, selection),
            Event::SearchHits { doc, generation, hits, searched, done } => {
                self.search.arrived(doc, generation, hits, searched, done);
                let reading_pos = self.reading_position();
                if let Some(action) = self.search.pending_step(reading_pos) {
                    self.search_action(action);
                }
            }
            Event::Edited { doc, state } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == doc) {
                    tab.edit = state;
                }
            }
            Event::Saved { doc, result, copy, file_size } => {
                self.handle_saved_event(ctx, doc, result, copy, file_size);
            }
            Event::PrintExported { doc, request_id, dst, page_count, result } => {
                self.handle_print_exported(ctx, doc, request_id, dst, page_count, result);
            }
            Event::EditFailed { error } => self.toast(ctx, format!("Error: {error}")),
            Event::RenderFailed { job, error } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == job.doc) {
                    tab.failed_pages.insert(job.page);
                }
                self.toast(ctx, format!("Error: page {}: {error}", job.page + 1));
            }
        }
    }

    fn handle_saved_event(
        &mut self,
        ctx: &egui::Context,
        doc: DocId,
        result: Result<(), String>,
        copy: Option<PathBuf>,
        file_size: Option<u64>,
    ) {
        match (result, copy) {
            (Ok(()), Some(dst)) => self.toast(ctx, format!("Saved a copy as {}", tabs::file_name(&dst))),
            (Ok(()), None) => {
                if let Some(size) = file_size
                    && let Some(tab) = self.tabs.iter_mut().find(|t| t.id == doc)
                    && let DocState::Ready(open_doc) = &mut tab.state
                {
                    open_doc.meta.file_size = size;
                }
                if let Some(pos) = self.close_after_save.iter().position(|&d| d == doc) {
                    self.close_after_save.remove(pos);
                    if !self.close_after_save.contains(&doc) {
                        self.close_tab(doc);
                    }
                }
                if let Some(waiting) = &mut self.quit_after_save {
                    waiting.retain(|&d| d != doc);
                    if waiting.is_empty() {
                        self.quit_after_save = None;
                        if self.restart_on_quit {
                            self.finish_update_restart(ctx);
                        } else {
                            self.quitting = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                }
            }
            (Err(err), copy) => {
                // Keep the tab/window open if an in-place save failed so edits aren't lost.
                if copy.is_none() {
                    self.close_after_save.retain(|&d| d != doc);
                    self.quit_after_save = None;
                    self.restart_on_quit = false;
                }
                self.toast(ctx, format!("Error: couldn't save: {err}"));
            }
        }
    }

    fn handle_print_exported(
        &mut self,
        ctx: &egui::Context,
        doc: DocId,
        request_id: u64,
        dst: PathBuf,
        page_count: usize,
        result: Result<(), String>,
    ) {
        let Some((options, title)) = self.pending_prints.remove(&request_id) else { return };
        match result {
            Ok(()) if page_count > 0 => {
                let tx = self.status_tx.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let msg = match crate::print::submit_print_job(&dst, &options, &title) {
                        Ok(msg) => msg,
                        Err(err) => format!("Error: couldn't print: {err:#}"),
                    };
                    let _ = tx.send(msg);
                    ctx.request_repaint();
                });
            }
            Ok(()) => {
                let _ = std::fs::remove_file(&dst);
                self.toast(ctx, "Error: the print copy had no pages".into());
            }
            Err(err) => {
                let _ = std::fs::remove_file(&dst);
                let doc_name = self.tabs.iter().find(|t| t.id == doc).map(|t| t.name());
                let subject = doc_name.unwrap_or_else(|| "this document".to_owned());
                self.toast(ctx, format!("Error: couldn't prepare {subject} for printing: {err}"));
            }
        }
    }
}
