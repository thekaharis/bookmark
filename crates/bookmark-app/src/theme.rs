//! Bookmark's look: two soft palettes (dark and light), a monospace type
//! system, and the egui style derived from them.
//!
//! Design rules: low contrast between neighbouring surfaces, one muted accent,
//! rounded everything, hierarchy through weight and tone rather than size.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle,
    Theme, Visuals,
};

pub const RADIUS_PANE: u8 = 10;
pub const RADIUS_CTRL: u8 = 6;
pub const RADIUS_PAGE: u8 = 3;
/// Gap between the window edge and panes, and between panes.
pub const GUTTER: i8 = 6;
pub const TITLEBAR_H: f32 = 38.0;
/// Room for the macOS traffic lights at the left of the title bar.
pub const TRAFFIC_LIGHTS_W: f32 = 78.0;

pub const MEDIUM: &str = "mono-medium";

/// Semantic colours. Code asks for `p.muted`, never for a hex value.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    /// Window background, title bar.
    pub base: Color32,
    /// Sidebar pane, dialogs, floating controls.
    pub pane: Color32,
    /// Canvas pane behind the pages.
    pub canvas: Color32,
    /// Hairline borders between surfaces.
    pub border: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub danger: Color32,
    pub shadow: Color32,
    /// Dims the page around a spotlighted form field.
    pub scrim: Color32,
    /// Multiplied into page textures; slightly dims white paper in dark mode.
    pub page_tint: Color32,
}

pub const DARK: Palette = Palette {
    dark: true,
    base: Color32::from_rgb(0x13, 0x13, 0x14),
    pane: Color32::from_rgb(0x1b, 0x1b, 0x1c),
    canvas: Color32::from_rgb(0x18, 0x18, 0x19),
    border: Color32::from_rgb(0x27, 0x27, 0x29),
    hover: Color32::from_rgb(0x25, 0x25, 0x27),
    selected: Color32::from_rgb(0x2b, 0x2b, 0x2e),
    text: Color32::from_rgb(0xd6, 0xd6, 0xd3),
    muted: Color32::from_rgb(0x8a, 0x8a, 0x87),
    faint: Color32::from_rgb(0x5a, 0x5a, 0x58),
    accent: Color32::from_rgb(0x8f, 0xab, 0xc7),
    accent_text: Color32::from_rgb(0x13, 0x16, 0x1a),
    danger: Color32::from_rgb(0xd8, 0x8c, 0x84),
    shadow: Color32::from_black_alpha(110),
    scrim: Color32::from_black_alpha(58),
    page_tint: Color32::from_rgb(0xe6, 0xe5, 0xe2),
};

pub const LIGHT: Palette = Palette {
    dark: false,
    base: Color32::from_rgb(0xec, 0xeb, 0xe8),
    pane: Color32::from_rgb(0xf8, 0xf7, 0xf5),
    canvas: Color32::from_rgb(0xf2, 0xf1, 0xee),
    border: Color32::from_rgb(0xe0, 0xde, 0xda),
    hover: Color32::from_rgb(0xec, 0xeb, 0xe7),
    selected: Color32::from_rgb(0xe4, 0xe3, 0xde),
    text: Color32::from_rgb(0x3b, 0x3a, 0x37),
    muted: Color32::from_rgb(0x85, 0x83, 0x7e),
    faint: Color32::from_rgb(0xb3, 0xb1, 0xab),
    accent: Color32::from_rgb(0x5d, 0x7c, 0x9c),
    accent_text: Color32::from_rgb(0xfa, 0xfa, 0xf8),
    danger: Color32::from_rgb(0xb5, 0x5d, 0x55),
    shadow: Color32::from_black_alpha(28),
    scrim: Color32::from_black_alpha(46),
    page_tint: Color32::WHITE,
};

pub fn palette(ctx: &egui::Context) -> Palette {
    match ctx.theme() {
        Theme::Dark => DARK,
        Theme::Light => LIGHT,
    }
}

pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);
    ctx.set_visuals_of(Theme::Dark, visuals(&DARK));
    ctx.set_visuals_of(Theme::Light, visuals(&LIGHT));
    for theme in [Theme::Dark, Theme::Light] {
        ctx.style_mut_of(theme, |s| {
            s.text_styles = [
                (TextStyle::Small, FontId::new(11.0, FontFamily::Monospace)),
                (TextStyle::Body, FontId::new(12.5, FontFamily::Monospace)),
                (TextStyle::Button, FontId::new(12.5, FontFamily::Monospace)),
                (TextStyle::Monospace, FontId::new(12.5, FontFamily::Monospace)),
                (TextStyle::Heading, FontId::new(13.5, FontFamily::Name(MEDIUM.into()))),
            ]
            .into();
            let sp = &mut s.spacing;
            sp.item_spacing = egui::vec2(6.0, 4.0);
            sp.button_padding = egui::vec2(10.0, 5.0);
            sp.interact_size.y = 26.0;
            sp.window_margin = Margin::same(16);
            sp.menu_margin = Margin::same(6);
            sp.scroll = egui::style::ScrollStyle::floating();
            sp.scroll.bar_width = 6.0;
            sp.scroll.floating_width = 3.0;
        });
    }
}

fn visuals(p: &Palette) -> Visuals {
    let mut v = if p.dark { Visuals::dark() } else { Visuals::light() };
    v.override_text_color = Some(p.text);
    v.weak_text_color = Some(p.muted);
    v.hyperlink_color = p.accent;
    v.panel_fill = p.base;
    v.window_fill = p.pane;
    v.faint_bg_color = p.hover;
    v.extreme_bg_color = p.canvas;
    v.text_edit_bg_color = Some(p.canvas);
    v.code_bg_color = p.hover;
    v.error_fg_color = p.danger;
    v.warn_fg_color = p.danger;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: p.shadow };
    v.popup_shadow = Shadow { offset: [0, 4], blur: 16, spread: 0, color: p.shadow };
    v.selection.bg_fill = p.accent.gamma_multiply(0.28);
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.text_cursor.stroke = Stroke::new(1.5, p.accent);
    v.striped = false;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;

    let ctrl = CornerRadius::same(RADIUS_CTRL);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.pane;
    w.noninteractive.weak_bg_fill = p.pane;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.noninteractive.corner_radius = ctrl;

    w.inactive.bg_fill = p.hover;
    w.inactive.weak_bg_fill = Color32::TRANSPARENT; // flat buttons by default
    w.inactive.bg_stroke = Stroke::NONE;
    w.inactive.fg_stroke = Stroke::new(1.0, p.muted);
    w.inactive.corner_radius = ctrl;

    w.hovered.bg_fill = p.hover;
    w.hovered.weak_bg_fill = p.hover;
    w.hovered.bg_stroke = Stroke::NONE;
    w.hovered.fg_stroke = Stroke::new(1.0, p.text);
    w.hovered.corner_radius = ctrl;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = p.selected;
    w.active.weak_bg_fill = p.selected;
    w.active.bg_stroke = Stroke::NONE;
    w.active.fg_stroke = Stroke::new(1.0, p.text);
    w.active.corner_radius = ctrl;
    w.active.expansion = 0.0;

    w.open = w.active;
    v
}

/// Load SF Mono from the system at runtime (nothing is bundled, so the binary
/// stays small), falling back to Menlo, then to egui's built-in Hack.
fn install_fonts(ctx: &egui::Context) {
    const SF_MONO_DIR: &str = "/System/Applications/Utilities/Terminal.app/Contents/Resources/Fonts";
    let read = |p: &str| std::fs::read(p).ok();

    let regular = read(&format!("{SF_MONO_DIR}/SF-Mono-Regular.otf"))
        .map(|b| (b, 0))
        .or_else(|| read("/System/Library/Fonts/SFNSMono.ttf").map(|b| (b, 0)))
        .or_else(|| read("/System/Library/Fonts/Menlo.ttc").map(|b| (b, 0)));
    let medium = read(&format!("{SF_MONO_DIR}/SF-Mono-Medium.otf")).map(|b| (b, 0));

    let mut fonts = FontDefinitions::default();
    let fallbacks = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();

    let mut mono = Vec::new();
    if let Some((bytes, index)) = regular {
        let mut data = FontData::from_owned(bytes);
        data.index = index;
        fonts.font_data.insert("ui-mono".into(), Arc::new(data));
        mono.push("ui-mono".to_owned());
    }
    mono.extend(fallbacks.iter().cloned());

    let mut med = Vec::new();
    if let Some((bytes, _)) = medium {
        fonts.font_data.insert("ui-mono-medium".into(), Arc::new(FontData::from_owned(bytes)));
        med.push("ui-mono-medium".to_owned());
    }
    med.extend(mono.iter().cloned());

    // Everything is monospace: the proportional family points at the same fonts.
    fonts.families.insert(FontFamily::Monospace, mono.clone());
    fonts.families.insert(FontFamily::Proportional, mono);
    fonts.families.insert(FontFamily::Name(MEDIUM.into()), med);
    ctx.set_fonts(fonts);
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MEDIUM.into()))
}

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}
