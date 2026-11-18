//! Development aid: render one settled frame to an image and quit.
//!
//! ```text
//! BOOKMARK_SHOT=out.ppm BOOKMARK_THEME=light BOOKMARK_PAGE=20 \
//! BOOKMARK_TAB=info|markup BOOKMARK_TOOL=highlight|pen|eraser BOOKMARK_DIALOG=merge|split|recent|help BOOKMARK_PREFIX=K|Q|O \
//! BOOKMARK_DIRTY=1 BOOKMARK_FIELD=email BOOKMARK_TYPE=Test BOOKMARK_ACTIVE=2 BOOKMARK_DATA_DIR=/tmp/x bookmark a.pdf b.pdf
//! ```
//! Used to review the UI without driving it by hand. Inert unless
//! `BOOKMARK_SHOT` is set.

use std::path::PathBuf;

use eframe::egui::{self, Theme};

use crate::markup::Tool;
use crate::viewer::SideTab;

pub struct DevShot {
    path: PathBuf,
    pub theme: Option<Theme>,
    pub page: Option<usize>,
    /// One-based index of the tab to activate.
    pub active: Option<usize>,
    pub tab: Option<SideTab>,
    pub tool: Option<Tool>,
    pub dialog: Option<String>,
    /// Start with a WordStar prefix pending (K, Q or O) to show its menu.
    pub prefix: Option<crate::keys::Prefix>,
    settled: u32,
    requested: bool,
}

impl DevShot {
    pub fn from_env() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("BOOKMARK_SHOT")?);
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Some(Self {
            path,
            theme: var("BOOKMARK_THEME").map(|t| if t == "light" { Theme::Light } else { Theme::Dark }),
            page: var("BOOKMARK_PAGE").and_then(|p| p.parse().ok()),
            active: var("BOOKMARK_ACTIVE").and_then(|p| p.parse().ok()),
            tab: var("BOOKMARK_TAB").map(|t| match t.as_str() {
                "info" => SideTab::Info,
                "markup" => SideTab::Markup,
                _ => SideTab::Contents,
            }),
            tool: var("BOOKMARK_TOOL").map(|t| match t.as_str() {
                "highlight" => Tool::Highlight,
                "pen" => Tool::Pen,
                "eraser" => Tool::Eraser,
                _ => Tool::Select,
            }),
            dialog: var("BOOKMARK_DIALOG"),
            prefix: var("BOOKMARK_PREFIX").and_then(|p| match p.as_str() {
                "K" => Some(crate::keys::Prefix::K),
                "Q" => Some(crate::keys::Prefix::Q),
                "O" => Some(crate::keys::Prefix::O),
                _ => None,
            }),
            settled: 0,
            requested: false,
        })
    }

    /// Call once per frame. Takes the shot after rendering has been idle for a while.
    pub fn tick(&mut self, ctx: &egui::Context, idle: bool) {
        ctx.request_repaint();
        self.settled = if idle { self.settled + 1 } else { 0 };
        if self.requested || self.settled < 20 {
            return;
        }
        self.requested = true;
        let path = self.path.clone();
        ctx.request_screenshot(move |img| {
            let [w, h] = img.size;
            let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
            out.reserve(w * h * 3);
            for px in &img.pixels {
                out.extend_from_slice(&[px.r(), px.g(), px.b()]);
            }
            let _ = std::fs::write(&path, out);
            std::process::exit(0);
        });
    }
}
