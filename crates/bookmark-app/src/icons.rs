//! Line icons drawn with the painter: crisp at any scale, no icon font or
//! image assets to ship. Each icon is drawn into a square `rect` with a thin
//! stroke, in the style of modern editor chrome.

use std::f32::consts::{PI, TAU};

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2, pos2, vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Sidebar,
    SidebarRight,
    ChevronLeft,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    Plus,
    Minus,
    FitWidth,
    Search,
    Open,
    Merge,
    Split,
    Print,
    Theme,
    Close,
    Document,
    Lock,
    Keyboard,
    Pointer,
    Marker,
    Pen,
    Eraser,
    Undo,
    Redo,
    RotateCw,
    RotateCcw,
    Gear,
    Palette,
    Reset,
    Update,
}

pub fn paint(p: &Painter, icon: Icon, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let u = s / 16.0; // design grid: 16×16
    let at = |x: f32, y: f32| pos2(c.x + (x - 8.0) * u, c.y + (y - 8.0) * u);
    let stroke = Stroke::new((1.25 * u).max(1.0), color);
    let line = |pts: &[Pos2]| p.add(Shape::line(pts.to_vec(), stroke));

    match icon {
        Icon::Sidebar => {
            p.rect_stroke(Rect::from_min_max(at(2.0, 3.0), at(14.0, 13.0)), 2.0 * u, stroke, StrokeKind::Middle);
            line(&[at(6.0, 3.0), at(6.0, 13.0)]);
        }
        Icon::SidebarRight => {
            p.rect_stroke(Rect::from_min_max(at(2.0, 3.0), at(14.0, 13.0)), 2.0 * u, stroke, StrokeKind::Middle);
            line(&[at(10.0, 3.0), at(10.0, 13.0)]);
        }
        Icon::ChevronLeft => {
            line(&[at(10.0, 4.0), at(6.0, 8.0), at(10.0, 12.0)]);
        }
        Icon::ChevronRight => {
            line(&[at(6.0, 4.0), at(10.0, 8.0), at(6.0, 12.0)]);
        }
        Icon::ChevronDown => {
            line(&[at(4.5, 6.5), at(8.0, 10.0), at(11.5, 6.5)]);
        }
        Icon::ChevronUp => {
            line(&[at(4.5, 9.5), at(8.0, 6.0), at(11.5, 9.5)]);
        }
        Icon::Plus => {
            line(&[at(8.0, 3.5), at(8.0, 12.5)]);
            line(&[at(3.5, 8.0), at(12.5, 8.0)]);
        }
        Icon::Minus => {
            line(&[at(3.5, 8.0), at(12.5, 8.0)]);
        }
        Icon::FitWidth => {
            line(&[at(2.5, 4.0), at(2.5, 12.0)]);
            line(&[at(13.5, 4.0), at(13.5, 12.0)]);
            line(&[at(5.0, 8.0), at(11.0, 8.0)]);
            line(&[at(7.0, 6.0), at(5.0, 8.0), at(7.0, 10.0)]);
            line(&[at(9.0, 6.0), at(11.0, 8.0), at(9.0, 10.0)]);
        }
        Icon::Search => {
            p.circle_stroke(at(7.0, 7.0), 4.0 * u, stroke);
            line(&[at(10.0, 10.0), at(13.0, 13.0)]);
        }
        Icon::Open => {
            // folder
            line(&[at(2.0, 12.5), at(2.0, 3.5), at(6.0, 3.5), at(7.5, 5.0), at(14.0, 5.0), at(14.0, 12.5), at(2.0, 12.5)]);
        }
        Icon::Merge => {
            // two stacked sheets
            p.rect_stroke(Rect::from_min_max(at(5.0, 2.0), at(13.0, 11.0)), 1.5 * u, stroke, StrokeKind::Middle);
            line(&[at(3.0, 5.0), at(3.0, 14.0), at(10.0, 14.0)]);
        }
        Icon::Split => {
            // a sheet cut in two
            p.rect_stroke(Rect::from_min_max(at(2.0, 3.0), at(7.0, 13.0)), 1.5 * u, stroke, StrokeKind::Middle);
            p.rect_stroke(Rect::from_min_max(at(9.0, 3.0), at(14.0, 13.0)), 1.5 * u, stroke, StrokeKind::Middle);
        }
        Icon::Print => {
            // a printer: paper in at the top, body, paper out at the bottom
            p.rect_stroke(Rect::from_min_max(at(5.0, 2.0), at(11.0, 6.5)), 1.0 * u, stroke, StrokeKind::Middle);
            p.rect_stroke(Rect::from_min_max(at(2.5, 6.5), at(13.5, 11.5)), 1.5 * u, stroke, StrokeKind::Middle);
            line(&[at(5.0, 11.5), at(5.0, 14.0), at(11.0, 14.0), at(11.0, 11.5)]);
            line(&[at(5.5, 9.2), at(10.5, 9.2)]);
            p.circle_filled(at(11.4, 8.0), 0.7 * u, color);
        }
        Icon::Theme => {
            // half-filled circle
            let r = 5.5 * u;
            p.circle_stroke(c, r, stroke);
            let n = 24;
            let pts: Vec<Pos2> = (0..=n)
                .map(|i| {
                    let a = -PI / 2.0 + PI * i as f32 / n as f32;
                    c + Vec2::angled(a) * r
                })
                .collect();
            p.add(Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        Icon::Close => {
            line(&[at(4.5, 4.5), at(11.5, 11.5)]);
            line(&[at(11.5, 4.5), at(4.5, 11.5)]);
        }
        Icon::Keyboard => {
            p.rect_stroke(Rect::from_min_max(at(1.5, 4.0), at(14.5, 12.5)), 2.0 * u, stroke, StrokeKind::Middle);
            for x in [4.5, 7.0, 9.5, 12.0] {
                p.circle_filled(at(x, 6.8), 0.7 * u, color);
            }
            line(&[at(5.0, 9.8), at(11.0, 9.8)]);
        }
        Icon::Pointer => {
            // arrow cursor
            let pts = vec![at(4.0, 2.5), at(4.0, 13.0), at(6.8, 10.4), at(8.8, 14.2), at(10.4, 13.4), at(8.5, 9.8), at(12.0, 9.6)];
            p.add(Shape::closed_line(pts, stroke));
        }
        Icon::Marker => {
            // a chisel-tip highlighter, tilted
            let body = vec![at(9.5, 2.0), at(14.0, 6.5), at(8.0, 12.5), at(3.5, 8.0)];
            p.add(Shape::closed_line(body, stroke));
            line(&[at(3.5, 8.0), at(2.0, 12.0), at(4.0, 14.0), at(8.0, 12.5)]);
            line(&[at(1.5, 14.8), at(6.0, 14.8)]);
        }
        Icon::Pen => {
            let body = vec![at(11.0, 2.0), at(14.0, 5.0), at(5.5, 13.5), at(2.0, 14.0), at(2.5, 10.5)];
            p.add(Shape::closed_line(body, stroke));
            line(&[at(9.5, 3.5), at(12.5, 6.5)]);
        }
        Icon::Eraser => {
            let body = vec![at(9.0, 2.5), at(14.5, 8.0), at(8.5, 14.0), at(5.0, 14.0), at(1.5, 10.5)];
            p.add(Shape::closed_line(body, stroke));
            line(&[at(5.0, 6.5), at(11.0, 12.5)]);
            line(&[at(8.5, 14.0), at(14.5, 14.0)]);
        }
        Icon::Undo | Icon::Redo => {
            // ↶: a half circle over the top, arrowhead on the left (mirrored for redo).
            let flip = |x: f32| if icon == Icon::Redo { 16.0 - x } else { x };
            let arc: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let a = PI * i as f32 / 16.0;
                    at(flip(8.0 + 4.5 * a.cos()), 9.5 - 4.5 * a.sin())
                })
                .collect();
            p.add(Shape::line(arc, stroke));
            line(&[at(flip(12.5), 9.5), at(flip(12.5), 12.5)]);
            line(&[at(flip(1.5), 7.5), at(flip(3.5), 9.8), at(flip(5.5), 7.5)]);
        }
        Icon::RotateCw | Icon::RotateCcw => {
            // A circular arrow with a small gap at the top and an arrowhead in
            // the direction of turn. RotateCcw is the mirror image.
            let flip = |x: f32| if icon == Icon::RotateCcw { 16.0 - x } else { x };
            let pt = |x: f32, y: f32| at(flip(x), y);
            let r = 5.1;
            let gap = 0.62;
            let start = -PI / 2.0 + gap; // just clockwise of twelve o'clock
            let sweep = TAU - 2.0 * gap;
            let arc: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let a = start + sweep * i as f32 / 20.0;
                    pt(8.0 + r * a.cos(), 8.0 + r * a.sin())
                })
                .collect();
            p.add(Shape::line(arc, stroke));

            // Arrowhead at the arc's start, pointing along the tangent (clockwise).
            let (sin, cos) = (start.sin(), start.cos());
            let tip = (8.0 + r * cos, 8.0 + r * sin);
            let tangent = (-sin, cos);
            let back = 2.7;
            let side = 1.5;
            let base = (tip.0 - tangent.0 * back, tip.1 - tangent.1 * back);
            let perp = (-tangent.1, tangent.0);
            line(&[pt(tip.0, tip.1), pt(base.0 + perp.0 * side, base.1 + perp.1 * side)]);
            line(&[pt(tip.0, tip.1), pt(base.0 - perp.0 * side, base.1 - perp.1 * side)]);
        }
        Icon::Gear => {
            // A cog: eight short teeth around a ring with a hole.
            p.circle_stroke(c, 4.2 * u, stroke);
            p.circle_stroke(c, 1.6 * u, stroke);
            for i in 0..8 {
                let d = Vec2::angled(TAU * i as f32 / 8.0);
                line(&[c + d * 4.2 * u, c + d * 6.4 * u]);
            }
        }
        Icon::Palette => {
            // A painter's palette: a round board with a thumb notch and three dabs.
            let pts: Vec<Pos2> = (0..=28)
                .map(|i| {
                    let a = 0.55 + (TAU - 1.1) * i as f32 / 28.0;
                    c + Vec2::angled(a) * 6.2 * u
                })
                .chain([at(11.2, 10.6), at(10.4, 9.6)])
                .collect();
            p.add(Shape::closed_line(pts, stroke));
            for (x, y) in [(5.2, 6.4), (8.2, 4.6), (11.2, 6.2)] {
                p.circle_filled(at(x, y), 1.05 * u, color);
            }
        }
        Icon::Reset => {
            // ↺: most of a circle with an arrowhead at its open end.
            let arc: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let a = -PI * 0.5 + (TAU * 0.78) * i as f32 / 20.0;
                    c + Vec2::angled(a) * 5.0 * u
                })
                .collect();
            p.add(Shape::line(arc, stroke));
            line(&[at(8.0, 3.0), at(5.6, 1.4)]);
            line(&[at(8.0, 3.0), at(5.8, 5.0)]);
        }
        Icon::Document => {
            line(&[at(10.0, 1.5), at(3.5, 1.5), at(3.5, 14.5), at(12.5, 14.5), at(12.5, 4.0), at(10.0, 1.5)]);
            line(&[at(10.0, 1.5), at(10.0, 4.0), at(12.5, 4.0)]);
            line(&[at(6.0, 8.0), at(10.0, 8.0)]);
            line(&[at(6.0, 10.5), at(10.0, 10.5)]);
        }
        Icon::Lock => {
            // A padlock: rounded body, a half-circle shackle and a keyhole.
            p.rect_stroke(Rect::from_min_max(at(3.5, 7.0), at(12.5, 14.0)), 1.5 * u, stroke, StrokeKind::Middle);
            let arc: Vec<Pos2> = (0..=14)
                .map(|i| {
                    let a = PI + PI * i as f32 / 14.0;
                    at(8.0 + 2.6 * a.cos(), 7.0 + 2.6 * a.sin())
                })
                .collect();
            p.add(Shape::line(arc, stroke));
            p.circle_filled(at(8.0, 10.1), 1.1 * u, color);
            line(&[at(8.0, 10.8), at(8.0, 12.2)]);
        }
        Icon::Update => {
            // Downward arrow into a tray.
            line(&[at(8.0, 2.5), at(8.0, 10.0)]);
            line(&[at(5.0, 7.2), at(8.0, 10.2), at(11.0, 7.2)]);
            line(&[at(3.0, 11.0), at(3.0, 13.5), at(13.0, 13.5), at(13.0, 11.0)]);
        }
    }
}

/// A small spinner arc, for "opening…" states.
pub fn spinner(p: &Painter, centre: Pos2, r: f32, t: f64, color: Color32) {
    let start = (t * 4.0) as f32 % TAU;
    let pts: Vec<Pos2> = (0..=20).map(|i| centre + Vec2::angled(start + i as f32 / 20.0 * 4.0) * r).collect();
    p.add(Shape::line(pts, Stroke::new(1.5, color)));
}

pub fn square(centre: Pos2, size: f32) -> Rect {
    Rect::from_center_size(centre, vec2(size, size))
}
