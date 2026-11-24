//! Clickable links on the page: hover feedback and click handling.
//!
//! This module only knows about geometry and the target; the viewer decides
//! what a click means (jump inside the document, or hand a URI to the OS).
//! It deliberately creates one small click-sensing widget per link instead of
//! a canvas-wide one, so dragging across linked text still reaches the Select
//! tool's text selection.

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

/// The links the user can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scheme {
    Http,
    Https,
    Mail,
}

/// The scheme of `url`, case-insensitively; `None` for anything else.
fn scheme(url: &str) -> Option<Scheme> {
    let bytes = url.as_bytes();
    let starts = |prefix: &[u8]| bytes.get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix));
    if starts(b"http://") {
        Some(Scheme::Http)
    } else if starts(b"https://") {
        Some(Scheme::Https)
    } else if starts(b"mailto:") {
        Some(Scheme::Mail)
    } else {
        None
    }
}

/// Check that `url` uses one of the schemes we are willing to hand to the OS.
/// Returns the trimmed URL on success.
fn validate_url(url: &str) -> Result<&str, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("this link has no address".to_owned());
    }
    if scheme(url).is_none() {
        return Err(format!("blocked unsafe link: only http, https and mailto addresses can be opened ({url})"));
    }
    Ok(url)
}

/// Open an external link in the user's browser or mail client.
///
/// Only `http://`, `https://` and `mailto:` are allowed; anything else (for
/// example `file://` or `javascript:`) is refused. No shell is involved, so a
/// URL can never be interpreted as a command.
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

/// The smallest link on `page` whose rectangle contains `pt` (page space).
pub fn hit<'a>(links: &'a [Link], page: usize, (x, y): Point) -> Option<&'a Link> {
    links
        .iter()
        .filter(|l| l.page == page && x >= l.rect[0] && x <= l.rect[2] && y >= l.rect[1] && y <= l.rect[3])
        .min_by(|a, b| area(a.rect).total_cmp(&area(b.rect)))
}

fn area(r: [f32; 4]) -> f32 {
    (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0)
}

/// Text for the hover tooltip: where an internal link goes, or the URL.
pub fn tooltip(target: &LinkTarget) -> String {
    match target {
        LinkTarget::Internal { page, .. } => format!("Go to page {}", page + 1),
        LinkTarget::External(url) => url.clone(),
    }
}

fn click_of(link: &Link) -> LinkClick {
    match &link.target {
        LinkTarget::Internal { page, top } => LinkClick::Internal { page: *page, top: *top },
        LinkTarget::External(url) => LinkClick::External(url.clone()),
    }
}

/// Hover feedback and clicks for the links on the visible `pages`.
///
/// Only call this with the Select tool active and no form field being edited;
/// `None` means nothing was clicked this frame. A drag never counts as a
/// click (each link is a click-only widget), so selecting text that happens to
/// be linked still works.
pub fn canvas(ui: &Ui, pages: &[PageGeom], links: &[Link], p: &Palette) -> Option<LinkClick> {
    if links.is_empty() {
        return None;
    }
    // The smallest link under the pointer, for hover feedback. (Clicks are
    // handled per link below; a drag never becomes a click.)
    let hover = ui.ctx().pointer_hover_pos().and_then(|pos| {
        let geom = pages.iter().find(|g| g.rect.contains(pos))?;
        hit(links, geom.page, geom.to_page(pos))
    });
    let mut click = None;
    for geom in pages {
        if !links.iter().any(|l| l.page == geom.page) {
            continue;
        }
        // Smaller links are added last, so they win overlapping clicks.
        let mut on_page: Vec<(usize, &Link)> = links.iter().enumerate().filter(|(_, l)| l.page == geom.page).collect();
        on_page.sort_by(|(_, a), (_, b)| area(b.rect).total_cmp(&area(a.rect)));
        for (i, link) in on_page {
            let rect = geom.rect_to_screen(link.rect);
            if !rect.is_positive() {
                continue;
            }
            let resp = ui.interact(rect, Id::unique(("page-link", link.page, i)), Sense::CLICK);
            if resp.clicked() {
                click = Some(click_of(link));
            }
            if resp.hovered() && hover.is_some_and(|h| std::ptr::eq(h, link)) {
                let painter = ui.painter();
                painter.rect_filled(rect.expand(1.5), 3.0, p.accent.gamma_multiply(0.14));
                painter.hline(rect.x_range(), rect.max.y + 1.5, Stroke::new(1.0, p.accent.gamma_multiply(0.85)));
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                resp.on_hover_text(tooltip(&link.target));
            }
        }
    }
    click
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
        assert_eq!(hit(&links, 0, (30.0, 30.0)).map(click_of), Some(LinkClick::Internal { page: 2, top: Some(10.0) }), "smaller link wins");
        assert_eq!(hit(&links, 0, (150.0, 150.0)).map(click_of), Some(LinkClick::Internal { page: 1, top: Some(10.0) }));
        assert_eq!(hit(&links, 1, (30.0, 30.0)).map(click_of), Some(LinkClick::Internal { page: 3, top: Some(10.0) }), "page filter");
        assert!(hit(&links, 2, (30.0, 30.0)).is_none(), "no links on page 2");
        assert!(hit(&links, 0, (500.0, 500.0)).is_none(), "outside every rect");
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
        assert_eq!(validate_url("  https://example.com  "), Ok("https://example.com"), "trimmed");
    }

    #[test]
    fn tooltips_say_where_a_link_goes() {
        assert_eq!(tooltip(&LinkTarget::Internal { page: 11, top: None }), "Go to page 12");
        assert_eq!(tooltip(&LinkTarget::Internal { page: 0, top: Some(20.0) }), "Go to page 1");
        assert_eq!(tooltip(&LinkTarget::External("https://example.com".into())), "https://example.com");
    }
}
