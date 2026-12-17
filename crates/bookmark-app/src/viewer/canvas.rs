//! Central document canvas: page stack rendering, texture prefetch/eviction,
//! floating page/zoom pill, password unlock prompt, and empty state.

use std::path::PathBuf;

use eframe::egui::emath::GuiRounding;
use eframe::egui::{
    self, Align, Align2, Color32, Frame, Id, Key, Layout, Margin, Order, Rect, RichText, Sense, Shadow, Stroke,
    TextEdit, Vec2, epaint::RectShape, pos2, vec2,
};

use crate::config::Recolor;
use crate::icons::{self, Icon};
use crate::keys::{self, Cmd};
use crate::links::{self, LinkClick};
use crate::markup::{PageGeom, Request, Tool};
use crate::tabs::{DocState, Fit};
use crate::theme::{self, Palette, RADIUS_PAGE};
use crate::widgets::{self, cmd_button};
use crate::worker::{DocId, Job};

use super::Viewer;

/// Skip prefetching/retaining off-screen pages when one texture exceeds this size (deep zoom).
const PREFETCH_MAX_BYTES: usize = 24 << 20;
/// Maximum rendered texture edge in pixels (beyond this, deep zoom would require tiling).
const MAX_TEX_SIDE: f32 = 8192.0;
/// Resolution multiplier for the page just behind the reading direction.
const BEHIND_SCALE: f32 = 0.5;
/// Documents whose pages take longer than this to render (scans, comics) prefetch
/// two pages ahead, and keep the page behind as it is instead of re-rendering it smaller.
const SLOW_RENDER_MS: f32 = 60.0;
/// Most pages a slow document prefetches ahead while scrolling fast.
const MAX_AHEAD: usize = 5;

/// Which resolution a wanted page should be rendered at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScaleKind {
    /// Full device resolution: visible pages and the neighbour ahead.
    Full,
    /// Half resolution: the neighbour behind the reading direction.
    Behind,
}

/// Choose the pages that want textures this frame, in render-priority order.
///
/// Visible pages come first (nearest `center_page` first), followed by `ahead`
/// pages in `direction` (+1 forward/down, -1 up) at full resolution, then the
/// neighbour behind at half resolution. When `prefetch_allowed` is false (deep
/// zoom), only visible pages are wanted.
fn wanted_pages(
    first_page: usize,
    last_page: usize,
    center_page: usize,
    page_count: usize,
    direction: i8,
    prefetch_allowed: bool,
    ahead: usize,
) -> Vec<(usize, ScaleKind)> {
    if page_count == 0 {
        return Vec::new();
    }
    let first_page = first_page.min(page_count - 1);
    let last_page = last_page.min(page_count - 1);

    let mut wanted: Vec<(usize, ScaleKind)> = (first_page..=last_page).map(|pg| (pg, ScaleKind::Full)).collect();
    wanted.sort_by_key(|&(pg, _)| pg.abs_diff(center_page));

    if prefetch_allowed {
        let after = |n: usize| last_page.checked_add(n).filter(|&pg| pg < page_count);
        let before = |n: usize| first_page.checked_sub(n);
        let (ahead_page, behind): (&dyn Fn(usize) -> Option<usize>, _) =
            if direction >= 0 { (&after, before(1)) } else { (&before, after(1)) };
        wanted.extend((1..=ahead).filter_map(ahead_page).map(|pg| (pg, ScaleKind::Full)));
        if let Some(pg) = behind {
            wanted.push((pg, ScaleKind::Behind));
        }
    }
    wanted
}

impl Viewer {
    pub(super) fn canvas_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let canvas = ui.max_rect();
        self.canvas_height = canvas.height();

        let locked = self.tab().and_then(|t| match &t.state {
            DocState::Locked { .. } => Some((t.id, t.path.clone(), t.name())),
            _ => None,
        });
        if let Some((id, path, name)) = locked {
            self.locked_ui(ui, p, id, path, name);
            return;
        }

        let Some(tab) = self.tab() else {
            self.empty_state(ui, p);
            return;
        };

        match &tab.state {
            DocState::Loading => {
                let center = canvas.center() - vec2(0.0, 20.0);
                let time = ui.input(|i| i.time);
                icons::spinner(ui.painter(), center - vec2(0.0, 22.0), 9.0, time, p.muted);
                ui.painter().text(
                    center + vec2(0.0, 8.0),
                    Align2::CENTER_CENTER,
                    format!("Opening {}…", tab.name()),
                    theme::mono(12.0),
                    p.muted,
                );
                ui.ctx().request_repaint(); // keep the spinner animating while opening
            }
            DocState::Failed(err) => {
                let center = canvas.center() - vec2(0.0, 20.0);
                ui.painter().text(center, Align2::CENTER_CENTER, format!("Couldn't open {}", tab.name()), theme::medium(13.5), p.text);
                ui.painter().text(center + vec2(0.0, 24.0), Align2::CENTER_CENTER, err, theme::mono(11.5), p.danger);
            }
            DocState::Locked { .. } => {}
            DocState::Ready(_) => {
                self.pages_ui(ui, p);
                if !self.dialog_open() {
                    self.page_pill(ui, p, canvas);
                }
            }
        }
    }

    /// Password prompt displayed for an encrypted PDF.
    fn locked_ui(&mut self, ui: &mut egui::Ui, p: &Palette, id: DocId, path: PathBuf, name: String) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else { return };
        let DocState::Locked { wrong, input, focus, reveal } = &mut tab.state else { return };
        let mut input = std::mem::take(input);
        let mut reveal = *reveal;
        let wrong = *wrong;
        let focus = *focus;
        let mut unlock = false;
        let mut close = false;

        let modal = egui::Modal::new(Id::unique(("password", id)))
            .frame(widgets::modal_frame(p, 20))
            .backdrop_color(widgets::backdrop(p));
        let resp = modal.show(ui.ctx(), |ui| {
            ui.set_width(360.0);
            ui.vertical_centered(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Lock, rect, p.accent);
            });
            ui.add_space(10.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(&name).font(theme::medium(14.0)).color(p.text));
                ui.add_space(3.0);
                ui.label(RichText::new("This document is password-protected.").color(p.muted));
            });
            ui.add_space(14.0);

            widgets::inset_well(p).inner_margin(Margin::symmetric(10, 5)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let edit = ui.add(
                        TextEdit::singleline(&mut input)
                            .password(!reveal)
                            .hint_text(RichText::new("Password").color(p.faint))
                            .frame(Frame::NONE)
                            .desired_width((ui.available_width() - 58.0).max(80.0)),
                    );
                    if focus {
                        edit.request_focus();
                    }
                    if widgets::small_button(ui, if reveal { "Hide" } else { "Show" }, false).clicked() {
                        reveal = !reveal;
                    }
                });
            });
            ui.add_space(6.0);

            // Reserve space for the error line so the dialog does not jump if unlocking fails.
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
            if wrong {
                ui.painter().text(row.left_center(), Align2::LEFT_CENTER, "Incorrect password. Try again.", theme::mono(11.0), p.danger);
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if widgets::button(ui, "Close", false).clicked() {
                    close = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let enabled = !input.is_empty();
                    if ui.add_enabled_ui(enabled, |ui| widgets::button(ui, "Unlock", true)).inner.clicked() {
                        unlock = true;
                    }
                });
            });
            if ui.input(|i| i.key_pressed(Key::Enter)) && !input.is_empty() {
                unlock = true;
            }
        });

        if unlock && !input.is_empty() {
            tab.password = Some(input.clone());
            tab.state = DocState::Loading;
            self.worker.open_with_password(id, path, input);
        } else if close || resp.should_close() {
            self.close_tab(id);
        } else {
            tab.state = DocState::Locked { wrong, input, focus: false, reveal };
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let rect = ui.max_rect();
        let center = rect.center() - vec2(0.0, 30.0);
        icons::paint(ui.painter(), Icon::Document, icons::square(center - vec2(0.0, 44.0), 44.0), p.faint);
        ui.painter().text(center + vec2(0.0, 6.0), Align2::CENTER_CENTER, "No document open", theme::medium(14.0), p.text);
        let open_hint = keys::quick(Cmd::Open).map_or_else(|| "Open a PDF".to_owned(), |k| format!("{k} to open"));
        ui.painter().text(
            center + vec2(0.0, 28.0),
            Align2::CENTER_CENTER,
            format!("{open_hint}, or drop PDFs anywhere"),
            theme::mono(12.0),
            p.muted,
        );
        let btn_rect = Rect::from_center_size(center + vec2(0.0, 70.0), vec2(120.0, 30.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(btn_rect).layout(Layout::top_down(Align::Center)), |ui| {
            if widgets::button(ui, "Open file", true).clicked() {
                self.execute(ui.ctx(), Cmd::Open);
            }
        });
    }

    fn pages_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let ppp = ui.ctx().pixels_per_point();
        let avail = ui.available_size();
        let Some(index) = self.active_idx() else { return };
        let view = &self.cfg.settings.view;
        let (page_gap, recolor_mode) = (view.page_gap, view.recolor);

        let Viewer {
            tabs,
            textures,
            textures_for,
            scroll_direction,
            last_scroll_y,
            wanted_jobs,
            render_ms,
            scroll_speed,
            worker,
            idle,
            markup,
            fill,
            search,
            ..
        } = self;
        let tab = &mut tabs[index];

        // Recoloured pages arrive from the worker already tinted; others use the theme's paper tint.
        let recolor = match recolor_mode {
            Recolor::Always => true,
            Recolor::Dark => p.dark,
            Recolor::Off => false,
        }
        .then(|| [p.recolor_paper, p.recolor_ink].map(|c| [c.r(), c.g(), c.b()]));
        let paper_tint = if recolor.is_some() { Color32::WHITE } else { p.page_tint };

        if *textures_for != Some(tab.id) {
            // Free the previous tab's textures on tab switch and start reading forward.
            textures.clear();
            *textures_for = Some(tab.id);
            *scroll_direction = 1;
            *last_scroll_y = None;
            *render_ms = 0.0;
            *scroll_speed = 0.0;
        }
        tab.layout(avail, page_gap);
        let (zoom, markers) = (tab.zoom, tab.markers);
        let DocState::Ready(doc) = &tab.state else { return };
        let page_count = doc.sizes.len();

        // Per-tab scroll state: egui persists each tab's offset under its own salt.
        let pending_scroll = tab.pending_scroll.take();

        let shadow = Shadow { offset: [0, 2], blur: 14, spread: 0, color: p.shadow };
        let tex_ref = &*textures;
        let (tab_id, annots, fields, tab_links) = (tab.id, &tab.annots, &tab.fields, &tab.links);

        // Scroll sideways only when some page is wider than the canvas (zoomed past fit width).
        let scroll_x = doc.content_size.x > avail.x + 0.5;
        let out = show_page_scroll_area(ui, tab_id, pending_scroll, scroll_x, |ui, viewport| {
            let mut geoms = Vec::new();
            let content = vec2(doc.content_size.x.max(viewport.width()), doc.content_size.y);
            ui.set_min_size(content);
            let origin = ui.max_rect().min;
            let painter = ui.painter();

            let first_page = doc.page_at(viewport.min.y);
            let last_page = doc.page_at(viewport.max.y);
            for page_idx in first_page..=last_page {
                let page_size = doc.sizes[page_idx];
                let page_zoom = doc.page_zoom(page_idx, zoom);
                let display_size = vec2(page_size.width * page_zoom, page_size.height * page_zoom);
                let rect = Rect::from_min_size(
                    origin + vec2((content.x - display_size.x) / 2.0, doc.page_tops[page_idx]),
                    display_size,
                )
                .round_to_pixels(ppp);

                painter.add(shadow.as_shape(rect, p.radius(RADIUS_PAGE)));
                let paper = RectShape::filled(rect, p.radius(RADIUS_PAGE), paper_tint);
                match tex_ref.get(&page_idx) {
                    // Stretch any stale-resolution texture until the sharp render arrives.
                    Some(tex) => painter.add(paper.with_texture(tex.tex.id(), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)))),
                    None => painter.add(paper),
                };

                // Draw place markers as margin ribbons next to their marked position.
                for (digit, marker) in markers.iter().enumerate() {
                    if let Some((marked_page, offset)) = marker
                        && *marked_page == page_idx
                    {
                        let y = rect.min.y + offset * page_zoom;
                        let badge = Rect::from_min_size(pos2(rect.min.x - 24.0, y), vec2(16.0, 20.0));
                        marker_badge(painter, badge, digit, p);
                    }
                }

                let base = doc.base_sizes[page_idx];
                geoms.push(PageGeom {
                    page: page_idx,
                    rect,
                    origin: (base.x0, base.y0),
                    zoom: page_zoom,
                    base_size: (base.width, base.height),
                    view_rotation: doc.view_rotation(page_idx),
                });
            }

            // Paint and interact with annotations, search highlights, and form fields.
            let mut requests = markup.canvas(ui, ui.clip_rect(), &geoms, tab_id, annots, tab_links, !fill.active(), p);
            search.paint(ui, &geoms, tab_id);
            // Form fields are filled with the Select tool; drawing tools dismiss the spotlight.
            if markup.tool == Tool::Select {
                requests.extend(fill.canvas(ui, ui.clip_rect(), &geoms, tab_id, fields, p));
            } else if fill.active()
                && let Some((doc_id, edit)) = fill.leave_now(true)
            {
                requests.push(Request::Edit(doc_id, edit));
            }
            (first_page, last_page, viewport, requests)
        });

        let (first_page, last_page, viewport, requests) = out.inner;
        let mut reveal = None;
        let mut scroll_delta = 0.0;
        let mut link_click = None;
        for req in requests {
            match req {
                Request::Select(sel) => worker.select(sel),
                Request::Edit(doc_id, edit) => worker.edit(doc_id, edit),
                // Land about a third of the way down the viewport, measured from the page box.
                Request::Reveal { page, top } => {
                    reveal = Some((page, (top - doc.sizes[page].y0 - avail.y * 0.35 / doc.page_zoom(page, zoom)).max(0.0)))
                }
                Request::Scroll(dy) => scroll_delta += dy,
                Request::Link(click) => link_click = Some(click),
            }
        }
        tab.scroll = out.state.clamped_offset();
        tab.max_scroll = (out.content_size - out.inner_rect.size()).max(Vec2::ZERO);
        tab.current_page = doc.page_at(viewport.min.y + viewport.height() * 0.3);

        // Track reading direction from the vertical scroll delta, ignoring tiny jitter.
        // Zooming rescales the offset without the reader moving, so it never flips direction.
        if let Some((prev_y, prev_zoom)) = *last_scroll_y
            && prev_zoom == zoom
        {
            let dy = tab.scroll.y - prev_y;
            if dy.abs() >= 0.5 {
                *scroll_direction = if dy > 0.0 { 1 } else { -1 };
            }
            // Smoothed speed (decays while still), for how far ahead slow documents render.
            let dt = ui.input(|i| i.unstable_dt).clamp(1e-3, 0.25);
            *scroll_speed = 0.8 * *scroll_speed + 0.2 * dy.abs() / dt;
        }
        *last_scroll_y = Some((tab.scroll.y, zoom));

        // Device pixels per point for a page, capped so textures stay within MAX_TEX_SIDE.
        let scale_of = |page: usize| {
            let size = doc.sizes[page];
            let page_zoom = doc.page_zoom(page, zoom);
            let scale = page_zoom * ppp * (MAX_TEX_SIDE / (size.width.max(size.height) * page_zoom * ppp)).min(1.0);
            (scale * 100.0).round() / 100.0 // quantized to prevent tiny zoom jitter from re-rendering
        };
        let bytes_of = |page: usize| {
            let scale = scale_of(page);
            (doc.sizes[page].width * scale) as usize * (doc.sizes[page].height * scale) as usize * 4
        };
        // Only prefetch off-screen pages while their textures are reasonably cheap.
        let prefetch_allowed = bytes_of(first_page) <= PREFETCH_MAX_BYTES;
        let desired_scale = |page: usize, kind: ScaleKind| {
            let scale = scale_of(page);
            match kind {
                ScaleKind::Full => scale,
                ScaleKind::Behind => (scale * BEHIND_SCALE * 100.0).round() / 100.0,
            }
        };

        // Visible pages nearest the viewport center, then ahead at full scale, then behind at half.
        let center_page = doc.page_at(viewport.center().y);
        let slow = *render_ms > SLOW_RENDER_MS;
        // Slow documents stay two pages ahead at rest, and further while scrolling fast,
        // so a page has been rendering for at least ~1.5 render times before it comes into view.
        let ahead = if slow {
            let page_height = (doc.content_size.y / page_count.max(1) as f32).max(1.0);
            let pages_per_render = *scroll_speed / page_height * (*render_ms / 1000.0);
            (2 + (1.5 * pages_per_render).ceil() as usize).min(MAX_AHEAD)
        } else {
            1
        };
        let wanted =
            wanted_pages(first_page, last_page, center_page, doc.sizes.len(), *scroll_direction, prefetch_allowed, ahead);

        let jobs: Vec<Job> = wanted
            .iter()
            .filter(|&&(pg, _)| !tab.failed_pages.contains(&pg))
            .filter_map(|&(pg, kind)| {
                let job = Job { doc: tab.id, page: pg, scale: desired_scale(pg, kind), recolor, rotation: doc.view_rotation(pg) };
                let Some(t) = textures.get(&pg) else { return Some(job) };
                let same_look = t.recolor == job.recolor && t.rotation == job.rotation;
                // On slow documents, re-rendering a page just to shrink it costs a full decode
                // that would hold up the pages coming into view; keep what is there.
                let keep = same_look && ((t.scale - job.scale).abs() < 0.01 || (slow && kind == ScaleKind::Behind));
                (!keep).then_some(job)
            })
            .collect();
        *idle = jobs.is_empty();
        wanted_jobs.clone_from(&jobs);
        worker.want(jobs);

        // Keep only textures the policy still wants (visible + ahead + behind; no slack).
        textures.retain(|pg, _| wanted.iter().any(|&(wanted_pg, _)| wanted_pg == *pg));

        if let Some((page, top)) = reveal {
            tab.jump_to(page, Some(top));
        }
        if scroll_delta != 0.0 {
            tab.scroll_by(0.0, scroll_delta);
        }

        // Apply link clicks last so they can override a reveal from the same frame.
        let mut link_error = None;
        if let Some(click) = link_click {
            match click {
                LinkClick::Internal { page, top } => {
                    let clamped_page = page.min(page_count.saturating_sub(1));
                    tab.leap_to(clamped_page, top);
                }
                LinkClick::External(url) => link_error = links::open_external(&url).err(),
            }
        }
        if let Some(err) = link_error {
            self.toast(ui.ctx(), format!("Error: {err}"));
        }
    }

    /// Floating page/zoom/rotation bar at the bottom center of the canvas.
    fn page_pill(&mut self, ui: &mut egui::Ui, p: &Palette, canvas: Rect) {
        let Some(index) = self.active_idx() else { return };
        let Viewer { tabs, focus_page_input, .. } = self;
        let tab = &mut tabs[index];
        let Some(page_count) = tab.page_count() else { return };

        let mut clicked = None;
        egui::Area::new(Id::unique("page-pill"))
            .order(Order::Middle) // above rendered pages, below modal dialogs
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(pos2(canvas.center().x, canvas.max.y - 14.0))
            .show(ui.ctx(), |ui| {
                widgets::floating_frame(p).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let mut button = |ui: &mut egui::Ui, icon, label, cmd, active| {
                            if cmd_button(ui, icon, label, cmd, active).clicked() {
                                clicked = Some(cmd);
                            }
                        };

                        button(ui, Icon::ChevronLeft, "Previous page", Cmd::PrevPage, false);
                        let digits = page_count.to_string().len().max(2) as f32;
                        let field = ui.add(
                            TextEdit::singleline(&mut tab.page_input)
                                .id_salt(("page-input", tab.id))
                                .font(theme::medium(12.5))
                                .text_color(p.text)
                                .frame(Frame::NONE)
                                .align(Align2::RIGHT_CENTER)
                                .desired_width(digits * 7.8),
                        );
                        if std::mem::take(focus_page_input) {
                            field.request_focus();
                            tab.page_input.clear();
                        }
                        if field.lost_focus()
                            && ui.input(|i| i.key_pressed(Key::Enter))
                            && let Ok(page_num) = tab.page_input.trim().parse::<usize>()
                        {
                            tab.leap_to(page_num.saturating_sub(1), None);
                        }
                        if !field.has_focus() {
                            tab.page_input = (tab.current_page + 1).to_string();
                        }
                        ui.label(RichText::new(format!(" / {page_count}")).color(p.muted));
                        button(ui, Icon::ChevronRight, "Next page", Cmd::NextPage, false);

                        widgets::vertical_separator(ui);
                        button(ui, Icon::Minus, "Zoom out", Cmd::ZoomOut, false);
                        ui.add_sized(
                            vec2(44.0, 24.0),
                            egui::Label::new(RichText::new(format!("{:.0}%", tab.zoom * 100.0)).color(p.text)).selectable(false),
                        );
                        button(ui, Icon::Plus, "Zoom in", Cmd::ZoomIn, false);
                        button(ui, Icon::FitWidth, "Fit width", Cmd::FitWidth, tab.fit == Fit::Width);

                        widgets::vertical_separator(ui);
                        button(ui, Icon::RotateCcw, "Rotate page counter-clockwise", Cmd::RotateCcw, false);
                        button(ui, Icon::RotateCw, "Rotate page clockwise", Cmd::RotateCw, false);
                        if tab.doc().is_some_and(|d| d.has_view_rotation()) {
                            widgets::vertical_separator(ui);
                            let tip = format!("Apply view rotation to PDF and save  {}", keys::hint(Cmd::SaveRotation));
                            if widgets::small_button(ui, "Save rot.", true).on_hover_text(tip).clicked() {
                                clicked = Some(Cmd::SaveRotation);
                            }
                        }
                    });
                });
            });

        if let Some(cmd) = clicked {
            self.execute(ui.ctx(), cmd);
        }
    }
}

/// Draw a small ribbon badge with the marker's digit in the left page margin.
fn marker_badge(painter: &egui::Painter, rect: Rect, digit: usize, p: &Palette) {
    let notch = 5.0;
    let points = vec![
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        pos2(rect.center().x, rect.max.y - notch),
        rect.left_bottom(),
    ];
    painter.add(egui::Shape::convex_polygon(points, p.accent, Stroke::NONE));
    painter.text(pos2(rect.center().x, rect.min.y + 7.5), Align2::CENTER_CENTER, digit.to_string(), theme::medium(10.5), p.accent_text);
}

/// Show the page canvas `ScrollArea`, guarding explicit scroll offsets against egui's
/// stale-bounds rubber-band spring.
///
/// `egui::ScrollArea::begin` runs kinetic physics against the *previous* frame's
/// `max_offset`. When zooming in or jumping sets a new `scroll_offset` past the old
/// `max_offset` (e.g. near the bottom of a document or on a short PDF), the rubber-band
/// spring mistakes the new offset for overscroll and injects a negative (upward) velocity
/// that keeps coasting upwards on subsequent frames. Disabling rubber-banding and zeroing
/// `decay_time` on frames with an explicit offset keeps the scroll anchored and clears any
/// lingering momentum while leaving normal trackpad scrolling untouched.
fn show_page_scroll_area<R>(
    ui: &mut egui::Ui,
    tab_id: DocId,
    pending_scroll: Option<Vec2>,
    scroll_x: bool,
    add_contents: impl FnOnce(&mut egui::Ui, Rect) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    let mut area = egui::ScrollArea::new([scroll_x, true]).auto_shrink(false).id_salt(("pages", tab_id));
    let saved_kinetic = ui.spacing().scroll.kinetic;
    if let Some(scroll_offset) = pending_scroll {
        area = area.scroll_offset(scroll_offset);
        let kinetic = &mut ui.spacing_mut().scroll.kinetic;
        kinetic.rubber_band = false;
        kinetic.decay_time = 0.0;
    }
    let out = area.show_viewport(ui, add_contents);
    if pending_scroll.is_some() {
        ui.spacing_mut().scroll.kinetic = saved_kinetic;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Zoom;
    use crate::tabs::{DocState, OpenDoc, Tab};
    use bookmark_core::{Metadata, PageSize};

    #[test]
    fn wanted_pages_prioritizes_visible_ahead_then_behind() {
        // Scrolling forward through the middle of the document: three visible pages,
        // centre page first, then the next page ahead at full scale, then the page behind at half.
        let wanted = wanted_pages(10, 12, 11, 100, 1, true, 1);
        assert_eq!(
            wanted,
            vec![
                (11, ScaleKind::Full),
                (10, ScaleKind::Full),
                (12, ScaleKind::Full),
                (13, ScaleKind::Full),
                (9, ScaleKind::Behind),
            ]
        );
    }

    #[test]
    fn wanted_pages_edges_skip_missing_neighbours() {
        // At the first page there is no behind page when reading forward.
        let wanted = wanted_pages(0, 1, 0, 10, 1, true, 1);
        assert_eq!(
            wanted,
            vec![(0, ScaleKind::Full), (1, ScaleKind::Full), (2, ScaleKind::Full)]
        );

        // At the last page there is no ahead page.
        let wanted = wanted_pages(8, 9, 9, 10, 1, true, 1);
        assert_eq!(
            wanted,
            vec![
                (9, ScaleKind::Full),
                (8, ScaleKind::Full),
                (7, ScaleKind::Behind),
            ]
        );

        // Single-page document: nothing to prefetch either way.
        assert_eq!(wanted_pages(0, 0, 0, 1, 1, true, 1), vec![(0, ScaleKind::Full)]);
    }

    #[test]
    fn wanted_pages_swaps_ahead_and_behind_when_reading_up() {
        let wanted = wanted_pages(10, 12, 10, 100, -1, true, 1);
        assert_eq!(
            wanted,
            vec![
                (10, ScaleKind::Full),
                (11, ScaleKind::Full),
                (12, ScaleKind::Full),
                (9, ScaleKind::Full),
                (13, ScaleKind::Behind),
            ]
        );

        // First page while reading up: nothing ahead.
        let wanted = wanted_pages(0, 1, 1, 10, -1, true, 1);
        assert_eq!(
            wanted,
            vec![
                (1, ScaleKind::Full),
                (0, ScaleKind::Full),
                (2, ScaleKind::Behind),
            ]
        );

        // Last page while reading up: nothing behind.
        let wanted = wanted_pages(8, 9, 8, 10, -1, true, 1);
        assert_eq!(
            wanted,
            vec![
                (8, ScaleKind::Full),
                (9, ScaleKind::Full),
                (7, ScaleKind::Full),
            ]
        );
    }

    #[test]
    fn slow_documents_prefetch_two_pages_ahead() {
        assert_eq!(
            wanted_pages(10, 11, 10, 100, 1, true, 2),
            vec![(10, ScaleKind::Full), (11, ScaleKind::Full), (12, ScaleKind::Full), (13, ScaleKind::Full), (9, ScaleKind::Behind)]
        );
        // Near the end only the pages that exist; reading up, ahead is above.
        assert_eq!(wanted_pages(98, 99, 99, 100, 1, true, 2), vec![(99, ScaleKind::Full), (98, ScaleKind::Full), (97, ScaleKind::Behind)]);
        assert_eq!(
            wanted_pages(10, 10, 10, 100, -1, true, 2),
            vec![(10, ScaleKind::Full), (9, ScaleKind::Full), (8, ScaleKind::Full), (11, ScaleKind::Behind)]
        );
    }

    #[test]
    fn wanted_pages_without_prefetch_only_keeps_visible() {
        let wanted = wanted_pages(10, 12, 11, 100, 1, false, 1);
        assert_eq!(
            wanted,
            vec![
                (11, ScaleKind::Full),
                (10, ScaleKind::Full),
                (12, ScaleKind::Full),
            ]
        );
        assert!(wanted_pages(0, 0, 0, 0, 1, true, 1).is_empty());
    }

    #[test]
    fn zooming_in_near_bottom_does_not_coast_upwards() {
        let ctx = egui::Context::default();
        let area_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 700.0));
        let mut tab = Tab::new(1, "doc.pdf".into(), Zoom::Scale(1.0));
        tab.state = DocState::Ready(OpenDoc::new(
            vec![PageSize { width: 600.0, height: 800.0, ..Default::default() }],
            Vec::new(),
            Metadata::default(),
        ));

        let mut time = 0.0;
        let mut step = |tab: &mut Tab| {
            time += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(area_rect),
                time: Some(time),
                predicted_dt: 1.0 / 60.0,
                ..Default::default()
            };
            let mut vel = Vec2::ZERO;
            let mut full = ctx.run_ui(input, |ui| {
                let avail = ui.available_size();
                tab.layout(avail, 16.0);
                let content_size = tab.doc().unwrap().content_size;
                let out = show_page_scroll_area(ui, tab.id, tab.pending_scroll.take(), true, |ui, viewport| {
                    ui.set_min_size(vec2(content_size.x.max(viewport.width()), content_size.y));
                });
                tab.scroll = out.state.clamped_offset();
                tab.max_scroll = (out.content_size - out.inner_rect.size()).max(Vec2::ZERO);
                vel = out.state.velocity();
            });
            full.textures_delta.clear();
            vel
        };

        // Establish initial layout and scroll to the bottom of the page.
        step(&mut tab);
        tab.pending_scroll = Some(vec2(0.0, tab.max_scroll.y));
        step(&mut tab);
        assert!(tab.scroll.y > 100.0, "should be scrolled to bottom: {}", tab.scroll.y);

        // Repeatedly pinch-zoom in (growing content_size and moving scroll past the previous max_scroll).
        for _ in 0..10 {
            tab.zoom_by(1.06);
            let vel = step(&mut tab);
            assert_eq!(vel, Vec2::ZERO, "zooming in must not inject upward rubber-band velocity");
        }
        let settled_y = tab.scroll.y;

        // Subsequent idle frames must stay put instead of coasting upwards.
        for _ in 0..15 {
            let vel = step(&mut tab);
            assert_eq!(vel, Vec2::ZERO);
        }
        assert!((tab.scroll.y - settled_y).abs() < 0.5, "scroll drifted from {settled_y} to {}", tab.scroll.y);
    }
}
