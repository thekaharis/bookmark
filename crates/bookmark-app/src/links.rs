//! Clickable links on the page: hover feedback, click detection, and safe external URL opening.
//!
//! This module knows only about geometry and targets; the viewer decides what a
//! click means (jump inside the document, or hand a URI to the OS). It creates
//! one small click-only widget per link instead of a canvas-wide widget so
//! dragging across linked text still reaches the Select tool's text selection.

use std::process::Command;

use bookmark_core::{Link, LinkTarget, Point};
use eframe::egui::{CursorIcon, Id, Sense, Stroke, Ui};

use crate::markup::PageGeom;
use crate::theme::Palette;

#[derive(Debug, Clone, PartialEq)]
pub enum LinkClick {
    Internal { page: usize, top: Option<f32> },
    External(String),
}

/// URL schemes Bookmark is willing to hand off to the operating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowedScheme {
    Http,
    Https,
    Mailto,
}

fn allowed_scheme(url: &str) -> Option<AllowedScheme> {
    let bytes = url.as_bytes();
    let starts_with_ci = |prefix: &[u8]| bytes.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix));
    if starts_with_ci(b"http://") {
        Some(AllowedScheme::Http)
    } else if starts_with_ci(b"https://") {
        Some(AllowedScheme::Https)
    } else if starts_with_ci(b"mailto:") {
        Some(AllowedScheme::Mailto)
    } else {
        None
    }
}

/// Validate that `url` uses an allowed scheme and return the trimmed URL.
fn validate_url(url: &str) -> Result<&str, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("this link has no address".to_owned());
    }
    if allowed_scheme(url).is_none() {
        return Err(format!("blocked unsafe link: only http, https and mailto addresses can be opened ({url})"));
    }
    Ok(url)
}

/// Open an external link in the user's browser or mail client.
///
/// Only `http://`, `https://`, and `mailto:` are allowed; anything else
/// (`file://`, `javascript:`, etc.) is refused. No shell is invoked, so a URL
/// can never be interpreted as a command.
pub fn open_external(url: &str) -> Result<(), String> {
    let url = validate_url(url)?;
    let mut cmd;
    #[cfg(target_os = "macos")]
    {
        cmd = Command::new("open");
        cmd.arg(url);
    }
    #[cfg(target_os = "windows")]
    {
        cmd = Command::new("rundll32");
        cmd.arg("url.dll,FileProtocolHandler").arg(url);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        cmd = Command::new("xdg-open");
        cmd.arg(url);
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("couldn't open the link: {e}"))
}

/// Find the smallest link on `page` whose rectangle contains `(x, y)` in page space.
pub fn hit(links: &[Link], page: usize, (x, y): Point) -> Option<&Link> {
    links
        .iter()
        .filter(|link| link.page == page && x >= link.rect[0] && x <= link.rect[2] && y >= link.rect[1] && y <= link.rect[3])
        .min_by(|a, b| rect_area(a.rect).total_cmp(&rect_area(b.rect)))
}

fn rect_area(r: [f32; 4]) -> f32 {
    (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0)
}

/// Hover tooltip text describing where a link leads.
pub fn tooltip(target: &LinkTarget) -> String {
    match target {
        LinkTarget::Internal { page, .. } => format!("Go to page {}", page + 1),
        LinkTarget::External(url) => url.clone(),
    }
}

fn to_link_click(link: &Link) -> LinkClick {
    match &link.target {
        LinkTarget::Internal { page, top } => LinkClick::Internal { page: *page, top: *top },
        LinkTarget::External(url) => LinkClick::External(url.clone()),
    }
}

/// Render hover feedback and sense clicks for links on the visible `pages`.
///
/// Only call when the Select tool is active and no form field is focused.
/// Returns `Some` if a link was clicked this frame. Each link senses clicks
/// only (not drags), so dragging across linked text still selects text.
pub fn canvas(ui: &Ui, pages: &[PageGeom], links: &[Link], palette: &Palette) -> Option<LinkClick> {
    if links.is_empty() {
        return None;
    }

    // Identify the single smallest link under the pointer for hover styling.
    let hovered_link = ui.ctx().pointer_hover_pos().and_then(|pos| {
        let geom = pages.iter().find(|g| g.rect.contains(pos))?;
        hit(links, geom.page, geom.to_page(pos))
    });

    let mut clicked = None;
    for geom in pages {
        // Place smaller links last so they win overlapping click hit-tests.
        let mut page_links: Vec<(usize, &Link)> = links.iter().enumerate().filter(|(_, l)| l.page == geom.page).collect();
        if page_links.is_empty() {
            continue;
        }
        page_links.sort_by(|(_, a), (_, b)| rect_area(b.rect).total_cmp(&rect_area(a.rect)));

        for (idx, link) in page_links {
            let rect = geom.rect_to_screen(link.rect);
            if !rect.is_positive() {
                continue;
            }
            let resp = ui.interact(rect, Id::unique(("page-link", link.page, idx)), Sense::CLICK);
            if resp.clicked() {
                clicked = Some(to_link_click(link));
            }
            if resp.hovered() && hovered_link.is_some_and(|h| std::ptr::eq(h, link)) {
                let painter = ui.painter();
                painter.rect_filled(rect.expand(1.5), 3.0, palette.accent.gamma_multiply(0.14));
                painter.hline(rect.x_range(), rect.max.y + 1.5, Stroke::new(1.0, palette.accent.gamma_multiply(0.85)));
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                resp.on_hover_text(tooltip(&link.target));
            }
        }
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;
    use bookmark_core::LinkTarget;

    fn link(page: usize, rect: [f32; 4], target: LinkTarget) -> Link {
        Link { page, rect, target }
    }

    fn internal(page: usize) -> LinkTarget {
        LinkTarget::Internal { page, top: Some(10.0) }
    }

    #[test]
    fn hit_prefers_the_smallest_overlapping_link() {
        let links = [
            link(0, [0.0, 0.0, 200.0, 200.0], internal(1)),
            link(0, [20.0, 20.0, 60.0, 40.0], internal(2)),
            link(1, [0.0, 0.0, 200.0, 200.0], internal(3)),
        ];
        assert_eq!(hit(&links, 0, (30.0, 30.0)).map(to_link_click), Some(LinkClick::Internal { page: 2, top: Some(10.0) }));
        assert_eq!(hit(&links, 0, (150.0, 150.0)).map(to_link_click), Some(LinkClick::Internal { page: 1, top: Some(10.0) }));
        assert_eq!(hit(&links, 1, (30.0, 30.0)).map(to_link_click), Some(LinkClick::Internal { page: 3, top: Some(10.0) }));
        assert!(hit(&links, 2, (30.0, 30.0)).is_none());
        assert!(hit(&links, 0, (500.0, 500.0)).is_none());
    }

    #[test]
    fn allowed_url_schemes() {
        for url in ["https://example.com", "http://example.com/path?q=1", "mailto:someone@example.com", "HTTPS://EXAMPLE.COM", "MailTo:a@b.c"] {
            assert!(validate_url(url).is_ok(), "{url} should be allowed");
        }
        for url in ["file:///etc/passwd", "javascript:alert(1)", "ftp://example.com", "", "   ", "example.com"] {
            let err = validate_url(url).expect_err(url);
            assert!(!err.is_empty(), "{url} must be refused with a message");
        }
        assert!(validate_url("javascript:alert(1)").unwrap_err().contains("blocked"));
        assert_eq!(validate_url("  https://example.com  "), Ok("https://example.com"));
    }

    #[test]
    fn tooltips_say_where_a_link_goes() {
        assert_eq!(tooltip(&LinkTarget::Internal { page: 11, top: None }), "Go to page 12");
        assert_eq!(tooltip(&LinkTarget::Internal { page: 0, top: Some(20.0) }), "Go to page 1");
        assert_eq!(tooltip(&LinkTarget::External("https://example.com".into())), "https://example.com");
    }
}
