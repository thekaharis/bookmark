//! Bookmark's look: palettes from theme files, a monospace type system, and
//! the egui style derived from them.
//!
//! Design rules: low contrast between neighbouring surfaces, one muted accent,
//! rounded everything, hierarchy through weight and tone rather than size.
//!
//! A theme is a small TOML file (see `assets/themes/`). Only `appearance` is
//! required: every colour it leaves out is derived from its background, text
//! and accent, so a three-line theme is already complete:
//!
//! ```toml
//! name = "Moss"
//! appearance = "dark"
//! [colors]
//! background = "#141613"
//! text = "#d4d8cc"
//! accent = "#9bb87a"
//! ```
//!
//! The active look (both palettes, text scale, motion) is process-wide, so
//! any widget can ask for `palette(ctx)` without threading settings through.

use std::sync::{Arc, RwLock};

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
/// The body text size everything else is designed against.
pub const BASE_FONT_SIZE: f32 = 12.5;

pub const MEDIUM: &str = "mono-medium";

/// Semantic colours. Code asks for `p.muted`, never for a hex value.
#[derive(Clone, Copy, Debug, PartialEq)]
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
    /// Recoloured pages: what white paper and black ink become.
    pub recolor_paper: Color32,
    pub recolor_ink: Color32,
    /// Corner roundness multiplier (1 = as designed, 0 = square).
    pub round: f32,
}

impl Palette {
    /// A corner radius scaled by the roundness setting.
    pub fn r(&self, radius: u8) -> u8 {
        (radius as f32 * self.round).round().clamp(0.0, 255.0) as u8
    }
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
    recolor_paper: Color32::from_rgb(0x1f, 0x1f, 0x20),
    recolor_ink: Color32::from_rgb(0xcc, 0xcc, 0xc8),
    round: 1.0,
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
    recolor_paper: Color32::from_rgb(0xf6, 0xf1, 0xe6),
    recolor_ink: Color32::from_rgb(0x3b, 0x3a, 0x37),
    round: 1.0,
};

// ------------------------------------------------------------------ theme files

/// One colour a theme can set: its key in the theme file, and what it's for.
pub struct Slot {
    pub key: &'static str,
    pub label: &'static str,
    get: fn(&Palette) -> Color32,
    set: fn(&mut Palette, Color32),
}

macro_rules! slots {
    ($($field:ident $key:literal $label:literal),* $(,)?) => {
        pub const SLOTS: &[Slot] = &[$(Slot { key: $key, label: $label, get: |p| p.$field, set: |p, c| p.$field = c }),*];
    };
}

// The order here is the order in theme files and in the theme editor.
slots! {
    base "background" "Window background",
    pane "surface" "Panels & dialogs",
    canvas "canvas" "Behind the pages",
    border "border" "Borders",
    hover "hover" "Hover",
    selected "selected" "Selected",
    text "text" "Text",
    muted "muted" "Secondary text",
    faint "faint" "Faint text",
    accent "accent" "Accent",
    accent_text "accent_text" "Text on accent",
    danger "danger" "Errors",
    shadow "shadow" "Shadows",
    scrim "scrim" "Form spotlight dim",
    page_tint "paper" "Paper tint",
    recolor_paper "recolor_paper" "Recoloured paper",
    recolor_ink "recolor_ink" "Recoloured ink",
}

impl Slot {
    pub fn get(&self, p: &Palette) -> Color32 {
        (self.get)(p)
    }
}

/// A theme as written in its file: a name, light or dark, and whichever
/// colours it sets (`None` = derived).
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeSpec {
    pub name: String,
    pub dark: bool,
    pub colors: Vec<Option<Color32>>, // parallel to SLOTS
    /// Where it was loaded from; `None` for built-ins.
    pub file: Option<std::path::PathBuf>,
}

/// Themes that ship with Bookmark. They double as examples to copy.
const BUILTIN: &[&str] = &[
    include_str!("../../../assets/themes/bookmark-light.toml"),
    include_str!("../../../assets/themes/bookmark-dark.toml"),
    include_str!("../../../assets/themes/paper.toml"),
    include_str!("../../../assets/themes/mist.toml"),
    include_str!("../../../assets/themes/ink.toml"),
    include_str!("../../../assets/themes/ember.toml"),
];

pub fn builtin_themes() -> Vec<ThemeSpec> {
    BUILTIN.iter().map(|s| ThemeSpec::parse(s, None).expect("built-in theme parses")).collect()
}

impl ThemeSpec {
    pub fn builtin(&self) -> bool {
        self.file.is_none()
    }

    pub fn color(&self, key: &str) -> Option<Color32> {
        SLOTS.iter().position(|s| s.key == key).and_then(|i| self.colors[i])
    }

    /// Parse a theme file. Errors name the offending key.
    pub fn parse(text: &str, file: Option<std::path::PathBuf>) -> Result<Self, String> {
        let doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
        let name = doc.get("name").and_then(|v| v.as_str()).map(str::to_owned).unwrap_or_else(|| {
            file.as_ref().and_then(|f| f.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
        });
        let dark = match doc.get("appearance").and_then(|v| v.as_str()) {
            Some("dark") => true,
            Some("light") => false,
            Some(other) => return Err(format!("appearance must be \"light\" or \"dark\", not \"{other}\"")),
            None => return Err("missing appearance = \"light\" or \"dark\"".into()),
        };
        let mut spec = Self { name, dark, colors: vec![None; SLOTS.len()], file };
        if let Some(colors) = doc.get("colors").and_then(|c| c.as_table_like()) {
            for (key, value) in colors.iter() {
                let i = SLOTS.iter().position(|s| s.key == key).ok_or_else(|| format!("unknown colour `{key}`"))?;
                let hex = value.as_str().ok_or_else(|| format!("`{key}` should be a \"#rrggbb\" string"))?;
                spec.colors[i] = Some(parse_hex(hex).ok_or_else(|| format!("`{key}`: \"{hex}\" isn't a #rrggbb or #rrggbbaa colour"))?);
            }
        }
        Ok(spec)
    }

    /// The theme file's text. Colours that are derived are listed as comments,
    /// so the file shows what can be set.
    pub fn to_toml(&self) -> String {
        let derived = self.palette();
        let mut out = format!(
            "# A Bookmark theme. Colours are \"#rrggbb\" or \"#rrggbbaa\".\n\
             # Leave a colour out (or commented) and it is derived from background, text and accent.\n\n\
             name = {}\nappearance = \"{}\"\n\n[colors]\n",
            toml_edit::Value::from(self.name.as_str()),
            if self.dark { "dark" } else { "light" }
        );
        for (slot, c) in SLOTS.iter().zip(&self.colors) {
            match c {
                Some(c) => out += &format!("{} = \"{}\"\n", slot.key, to_hex(*c)),
                None => out += &format!("# {} = \"{}\"\n", slot.key, to_hex(slot.get(&derived))),
            }
        }
        out
    }

    /// The full palette: the colours the theme sets, the rest derived.
    pub fn palette(&self) -> Palette {
        let base = if self.dark { DARK } else { LIGHT };
        let get = |key| self.color(key);
        let bg = get("background").unwrap_or(base.base);
        let text = get("text").unwrap_or(base.text);
        let accent = get("accent").unwrap_or(base.accent);
        let mut p = derive(self.dark, bg, text, accent);
        for (slot, c) in SLOTS.iter().zip(&self.colors) {
            if let Some(c) = c {
                (slot.set)(&mut p, *c);
            }
        }
        p
    }
}

/// A whole palette from three colours. The ratios reproduce Bookmark's own
/// palettes: surfaces step gently away from the background, secondary text
/// steps toward it.
pub fn derive(dark: bool, bg: Color32, text: Color32, accent: Color32) -> Palette {
    let toward = |a, b, t| mix(a, b, t);
    // Light themes lift surfaces toward white, dark ones toward the text colour.
    let lift = if dark { text } else { Color32::WHITE };
    let (pane, canvas) = if dark { (toward(bg, lift, 0.04), toward(bg, lift, 0.026)) } else { (toward(bg, lift, 0.63), toward(bg, lift, 0.32)) };
    let (border, hover, selected) = if dark {
        (toward(bg, text, 0.10), toward(bg, text, 0.09), toward(bg, text, 0.12))
    } else {
        (toward(bg, text, 0.068), bg, toward(bg, text, 0.045))
    };
    let base = if dark { DARK } else { LIGHT };
    Palette {
        dark,
        base: bg,
        pane,
        canvas,
        border,
        hover,
        selected,
        text,
        muted: toward(text, bg, 0.40),
        faint: toward(text, bg, if dark { 0.64 } else { 0.68 }),
        accent,
        accent_text: on(accent),
        danger: base.danger,
        shadow: base.shadow,
        scrim: base.scrim,
        page_tint: base.page_tint,
        recolor_paper: if dark { toward(bg, text, 0.06) } else { toward(bg, Color32::WHITE, 0.5) },
        recolor_ink: toward(text, bg, 0.06),
        round: 1.0,
    }
}

/// Readable text on a filled `bg`: near-black on light fills, near-white on dark.
pub fn on(bg: Color32) -> Color32 {
    let luma = 0.2126 * bg.r() as f32 + 0.7152 * bg.g() as f32 + 0.0722 * bg.b() as f32;
    if luma > 140.0 { mix(Color32::from_rgb(0x10, 0x12, 0x14), bg, 0.08) } else { mix(Color32::from_rgb(0xfa, 0xfa, 0xf8), bg, 0.02) }
}

/// `a` moved `t` of the way to `b` (alpha too).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

pub fn parse_hex(s: &str) -> Option<Color32> {
    let h = s.trim().strip_prefix('#')?;
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        6 => Some(Color32::from_rgb(byte(0)?, byte(2)?, byte(4)?)),
        8 => Some(Color32::from_rgba_unmultiplied(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
        3 => {
            let n = |i: usize| u8::from_str_radix(h.get(i..i + 1)?, 16).ok().map(|v| v * 17);
            Some(Color32::from_rgb(n(0)?, n(1)?, n(2)?))
        }
        _ => None,
    }
}

pub fn to_hex(c: Color32) -> String {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    if a == 255 { format!("#{r:02x}{g:02x}{b:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") }
}

// --------------------------------------------------------------- the active look

/// Everything about the look that changes at runtime.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub light: Palette,
    pub dark: Palette,
    /// Text size relative to [`BASE_FONT_SIZE`].
    pub scale: f32,
    /// Animation speed multiplier: 1, or 0 with reduced motion.
    pub motion: f32,
}

impl Default for Look {
    fn default() -> Self {
        Self { light: LIGHT, dark: DARK, scale: 1.0, motion: 1.0 }
    }
}

static LOOK: RwLock<Look> = RwLock::new(Look { light: LIGHT, dark: DARK, scale: 1.0, motion: 1.0 });

fn look() -> Look {
    *LOOK.read().unwrap_or_else(|e| e.into_inner())
}

pub fn palette(ctx: &egui::Context) -> Palette {
    let l = look();
    match ctx.theme() {
        Theme::Dark => l.dark,
        Theme::Light => l.light,
    }
}

/// Scale an animation's duration (0 with reduced motion).
pub fn anim(secs: f64) -> f64 {
    secs * look().motion as f64
}

/// Install the look into egui: both palettes, text sizes, animation time.
pub fn apply(ctx: &egui::Context, l: Look) {
    *LOOK.write().unwrap_or_else(|e| e.into_inner()) = l;
    ctx.set_visuals_of(Theme::Dark, visuals(&l.dark));
    ctx.set_visuals_of(Theme::Light, visuals(&l.light));
    let s = l.scale;
    for theme in [Theme::Dark, Theme::Light] {
        ctx.style_mut_of(theme, |st| {
            st.text_styles = [
                (TextStyle::Small, FontId::new(11.0 * s, FontFamily::Monospace)),
                (TextStyle::Body, FontId::new(12.5 * s, FontFamily::Monospace)),
                (TextStyle::Button, FontId::new(12.5 * s, FontFamily::Monospace)),
                (TextStyle::Monospace, FontId::new(12.5 * s, FontFamily::Monospace)),
                (TextStyle::Heading, FontId::new(13.5 * s, FontFamily::Name(MEDIUM.into()))),
            ]
            .into();
            st.animation_time = 1.0 / 12.0 * l.motion;
            let sp = &mut st.spacing;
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
    ctx.request_repaint();
}

fn visuals(p: &Palette) -> Visuals {
    let mut v = if p.dark { Visuals::dark() } else { Visuals::light() };
    // macOS fonts (like Helvetica Neue) are designed for unhinted rendering;
    // TrueType hinting distorts curves (e.g. `r`, `n`) on Retina displays.
    #[cfg(target_os = "macos")]
    {
        v.text_options.font_hinting = false;
    }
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
    v.window_corner_radius = CornerRadius::same(p.r(12));
    v.menu_corner_radius = CornerRadius::same(p.r(8));
    v.window_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: p.shadow };
    v.popup_shadow = Shadow { offset: [0, 4], blur: 16, spread: 0, color: p.shadow };
    v.selection.bg_fill = p.accent.gamma_multiply(0.28);
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.text_cursor.stroke = Stroke::new(1.5, p.accent);
    v.striped = false;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;

    let ctrl = CornerRadius::same(p.r(RADIUS_CTRL));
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

// ----------------------------------------------------------------------- fonts

/// Font bytes and the face index inside the file (for `.ttc` collections).
pub type FontBytes = (Vec<u8>, u32);

/// SF Mono from the system (nothing is bundled, so the binary stays small),
/// falling back to Menlo, then to egui's built-in Hack.
pub fn default_fonts() -> (Option<FontBytes>, Option<FontBytes>) {
    const SF_MONO_DIR: &str = "/System/Applications/Utilities/Terminal.app/Contents/Resources/Fonts";
    let read = |p: &str| std::fs::read(p).ok().map(|b| (b, 0));
    let regular = read(&format!("{SF_MONO_DIR}/SF-Mono-Regular.otf"))
        .or_else(|| read("/System/Library/Fonts/SFNSMono.ttf"))
        .or_else(|| read("/System/Library/Fonts/Menlo.ttc"));
    let medium = read(&format!("{SF_MONO_DIR}/SF-Mono-Medium.otf"));
    (regular, medium)
}

/// Fonts behind a custom font, for the glyphs it lacks: key symbols (⌘ ⌥ ⇧ ⌃ ↵),
/// arrows and the like, which Bookmark's shortcut hints use everywhere. SF Mono
/// (or Menlo) has most of them; Apple Symbols has the rest.
pub fn symbol_fallbacks() -> Vec<FontBytes> {
    let symbols = std::fs::read("/System/Library/Fonts/Apple Symbols.ttf").ok().map(|b| (b, 0));
    default_fonts().0.into_iter().chain(symbols).collect()
}

/// Use these fonts for all text. Without a medium weight, headings use the
/// regular one. `fallbacks` fill in glyphs the regular font doesn't have.
pub fn set_fonts(ctx: &egui::Context, regular: Option<FontBytes>, medium: Option<FontBytes>, fallbacks: Vec<FontBytes>) {
    let mut fonts = FontDefinitions::default();
    let fallbacks_egui = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    let mut add = |name: &str, f: Option<FontBytes>| {
        f.map(|(bytes, index)| {
            let mut data = FontData::from_owned(bytes);
            data.index = index;
            fonts.font_data.insert(name.into(), Arc::new(data));
            name.to_owned()
        })
    };
    let regular = add("ui-font", regular);
    let medium = add("ui-font-medium", medium);
    let extra: Vec<String> = fallbacks.into_iter().enumerate().filter_map(|(i, f)| add(&format!("ui-fallback-{i}"), Some(f))).collect();

    let mono: Vec<String> = regular.into_iter().chain(extra).chain(fallbacks_egui).collect();
    let med: Vec<String> = medium.into_iter().chain(mono.iter().cloned()).collect();
    // One family for everything: the proportional family points at the same fonts.
    fonts.families.insert(FontFamily::Monospace, mono.clone());
    fonts.families.insert(FontFamily::Proportional, mono);
    fonts.families.insert(FontFamily::Name(MEDIUM.into()), med);
    ctx.set_fonts(fonts);
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size * look().scale, FontFamily::Name(MEDIUM.into()))
}

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size * look().scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_bookmark_themes_match_the_designed_palettes() {
        let themes = builtin_themes();
        let get = |n: &str| themes.iter().find(|t| t.name == n).unwrap().palette();
        assert_eq!(get("Bookmark Light"), LIGHT);
        assert_eq!(get("Bookmark Dark"), DARK);
        assert!(themes.iter().all(|t| !t.name.is_empty()));
    }

    #[test]
    fn three_colours_make_a_theme() {
        let t = ThemeSpec::parse("appearance = \"dark\"\n[colors]\nbackground = \"#141613\"\ntext = \"#d4d8cc\"\naccent = \"#9bb87a\"\n", None).unwrap();
        let p = t.palette();
        assert!(p.dark);
        assert_eq!(p.base, Color32::from_rgb(0x14, 0x16, 0x13));
        // Derived surfaces sit just above the background, secondary text between.
        assert!(p.pane.r() > p.base.r() && p.pane.r() < p.muted.r() && p.muted.r() < p.text.r());
        assert_eq!(p.accent_text, on(p.accent));
    }

    #[test]
    fn theme_files_round_trip_and_report_errors() {
        for t in builtin_themes() {
            let back = ThemeSpec::parse(&t.to_toml(), None).unwrap();
            assert_eq!(back.palette(), t.palette(), "{}", t.name);
        }
        let err = ThemeSpec::parse("appearance = \"dark\"\n[colors]\nbakground = \"#000\"", None).unwrap_err();
        assert!(err.contains("bakground"), "{err}");
        assert!(ThemeSpec::parse("appearance = \"dark\"\n[colors]\ntext = \"blue\"", None).is_err());
        assert!(ThemeSpec::parse("name = \"x\"", None).is_err(), "appearance is required");
    }

    #[test]
    fn hex_colours() {
        assert_eq!(parse_hex("#5d7c9c"), Some(Color32::from_rgb(0x5d, 0x7c, 0x9c)));
        assert_eq!(parse_hex("#fff"), Some(Color32::WHITE));
        assert_eq!(to_hex(parse_hex("#0000001c").unwrap()), "#0000001c");
        assert_eq!(parse_hex("5d7c9c"), None);
    }
}
