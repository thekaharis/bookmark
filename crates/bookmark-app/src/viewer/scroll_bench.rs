//! Development aid: `BOOKMARK_SCROLL_BENCH=<points per second>` scrolls the opened
//! document from the top at a constant speed, measures how much of the visible
//! page area had no rendered page yet (blank) or only a lower-resolution one
//! (soft), prints the result and quits. `BOOKMARK_SCROLL_BENCH_SECS` stops it
//! earlier; `BOOKMARK_SCROLL_BENCH_WAIT` (seconds, default 1) is how long the first
//! screen settles before scrolling starts. `BOOKMARK_DEBUG_BLANK` logs each frame that
//! showed a blank page, with the textures held and the renders wanted at the time.
//! Inert unless `BOOKMARK_SCROLL_BENCH` is set.

use eframe::egui::{self, vec2};

use crate::tabs::DocState;

use super::Viewer;

pub(super) struct ScrollBench {
    speed: f32,
    max_secs: f64,
    wait_secs: f64,
    started: Option<f64>,
    frames: u32,
    blank_frames: u32,
    visible_area: f64,
    blank_area: f64,
    soft_area: f64,
}

impl ScrollBench {
    pub(super) fn from_env() -> Option<Self> {
        let speed = std::env::var("BOOKMARK_SCROLL_BENCH").ok()?.parse().ok()?;
        let max_secs = std::env::var("BOOKMARK_SCROLL_BENCH_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(f64::INFINITY);
        let wait_secs = std::env::var("BOOKMARK_SCROLL_BENCH_WAIT").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0);
        Some(Self { speed, max_secs, wait_secs, started: None, frames: 0, blank_frames: 0, visible_area: 0.0, blank_area: 0.0, soft_area: 0.0 })
    }
}

impl Viewer {
    /// Advance the scroll benchmark by one frame (after the canvas was drawn).
    pub(super) fn drive_scroll_bench(&mut self, ctx: &egui::Context, mut bench: ScrollBench) -> ScrollBench {
        ctx.request_repaint();
        let now = ctx.input(|i| i.time);
        let ppp = ctx.pixels_per_point();
        let view_h = self.canvas_height;
        let Some(index) = self.active_idx() else { return bench };
        let tab = &mut self.tabs[index];
        let DocState::Ready(doc) = &tab.state else { return bench };
        if doc.layout_zoom != tab.zoom || doc.page_tops.is_empty() {
            return bench;
        }
        // Give the first screen a moment to render, as a reader would see it on opening.
        let started = *bench.started.get_or_insert(now + bench.wait_secs);
        if now < started {
            return bench;
        }

        // Measure what the frame just drawn showed.
        let top = tab.scroll.y;
        let (mut blank, mut soft, mut visible) = (0.0f64, 0.0f64, 0.0f64);
        for page in doc.page_at(top)..=doc.page_at(top + view_h) {
            let page_zoom = doc.page_zoom(page, tab.zoom);
            let size = doc.sizes[page];
            let (y0, y1) = (doc.page_tops[page], doc.page_tops[page] + size.height * page_zoom);
            let shown = (y1.min(top + view_h) - y0.max(top)).max(0.0) as f64 * (size.width * page_zoom) as f64;
            visible += shown;
            match self.textures.get(&page) {
                None => {
                    blank += shown;
                    if shown > 0.0 && std::env::var_os("BOOKMARK_DEBUG_BLANK").is_some() {
                        let held: Vec<_> = self.textures.keys().collect();
                        let wanted: Vec<_> = self.wanted_jobs.iter().map(|job| job.page).collect();
                        eprintln!("blank t={:.2} page={page} textures={held:?} wanted={wanted:?}", now - started);
                    }
                }
                Some(tex) if tex.scale + 0.01 < page_zoom * ppp => soft += shown,
                Some(_) => {}
            }
        }
        bench.frames += 1;
        bench.blank_frames += u32::from(blank > 0.0);
        bench.visible_area += visible;
        bench.blank_area += blank;
        bench.soft_area += soft;

        let max_y = (doc.content_size.y - view_h).max(0.0);
        if (top >= max_y - 1.0 && now - started > 1.0) || now - started > bench.max_secs {
            let pct = |a: f64| 100.0 * a / bench.visible_area.max(1.0);
            eprintln!(
                "scroll bench: {:.0} pt/s, {} frames, blank in {:.1}% of frames, blank area {:.2}%, soft area {:.2}%",
                bench.speed,
                bench.frames,
                100.0 * bench.blank_frames as f64 / bench.frames.max(1) as f64,
                pct(bench.blank_area),
                pct(bench.soft_area),
            );
            std::process::exit(0);
        }
        tab.pending_scroll = Some(vec2(tab.scroll.x, ((now - started) as f32 * bench.speed).min(max_y)));
        bench
    }
}
