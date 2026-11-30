//! Bookmark's visual system: palettes loaded from theme files, a monospace type
//! hierarchy, and the egui style derived from them.
//!
//! Design principles: low contrast between neighboring surfaces, one muted accent,
//! rounded corners everywhere, hierarchy through weight and tone rather than size.
//!
//! A theme is a small TOML file (see `assets/themes/`). Only `appearance` is
//! required: any color omitted is derived from `background`, `text`, and `accent`,
//! so three colors make a complete theme:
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
//! The active [`Look`] (both palettes, text scale, and motion multiplier) is stored
//! process-wide so any widget can call [`palette`] without threading settings through.

use std::path::PathBuf;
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
/// Horizontal room reserved for macOS traffic lights at the left of the title bar.
pub const TRAFFIC_LIGHTS_W: f32 = 78.0;
/// Body text size that all other interface sizes scale relative to.
pub const BASE_FONT_SIZE: f32 = 12.5;

pub const MEDIUM_FONT_FAMILY: &str = "mono-medium";

/// Semantic UI colors. Widgets ask for roles like `palette.muted`, never raw hex values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub dark: bool,
    /// Window background and title bar.
    pub base: Color32,
    /// Sidebar pane, dialogs, and floating controls.
    pub pane: Color32,
    /// Canvas pane behind the PDF pages.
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
    /// Multiplied into page textures; slightly softens white paper in dark mode.
    pub page_tint: Color32,
    /// Target paper and ink colors when page recoloring is enabled.
    pub recolor_paper: Color32,
    pub recolor_ink: Color32,
    /// Corner roundness multiplier (`1.0` = as designed, `0.0` = square).
    pub roundness: f32,
}

impl Palette {
    /// Scale a design-grid corner radius by the user's roundness setting.
    pub fn radius(&self, base_radius: u8) -> u8 {
        (base_radius as f32 * self.roundness).round().clamp(0.0, 255.0) as u8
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
    roundness: 1.0,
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
    roundness: 1.0,
};

// ------------------------------------------------------------------ theme files

/// One color slot a theme file can override: its TOML key, human label, and field accessors.
pub struct Slot {
    pub key: &'static str,
    pub label: &'static str,
    get: fn(&Palette) -> Color32,
    set: fn(&mut Palette, Color32),
}

macro_rules! define_slots {
    ($($field:ident $key:literal $label:literal),* $(,)?) => {
        pub const SLOTS: &[Slot] = &[$(Slot { key: $key, label: $label, get: |p| p.$field, set: |p, c| p.$field = c }),*];
    };
}

// Order here determines both the generated TOML layout and the theme editor rows.
define_slots! {
    base          "background"    "Window background",
    pane          "surface"       "Panels & dialogs",
    canvas        "canvas"        "Behind the pages",
    border        "border"        "Borders",
    hover         "hover"         "Hover",
    selected      "selected"      "Selected",
    text          "text"          "Text",
    muted         "muted"         "Secondary text",
    faint         "faint"         "Faint text",
    accent        "accent"        "Accent",
    accent_text   "accent_text"   "Text on accent",
    danger        "danger"        "Errors",
    shadow        "shadow"        "Shadows",
    scrim         "scrim"         "Form spotlight dim",
    page_tint     "paper"         "Paper tint",
    recolor_paper "recolor_paper" "Recoloured paper",
    recolor_ink   "recolor_ink"   "Recoloured ink",
}

impl Slot {
    pub fn get(&self, palette: &Palette) -> Color32 {
        (self.get)(palette)
    }
}

/// A parsed theme definition: name, appearance mode, and any explicitly set color slots
/// (`None` means derived from background, text, and accent).
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeSpec {
    pub name: String,
    pub dark: bool,
    /// Parallel to [`SLOTS`].
    pub colors: Vec<Option<Color32>>,
    /// Path on disk for user themes, or `None` for built-in themes.
    pub file: Option<PathBuf>,
}

/// Built-in themes embedded in the binary (also serve as starter examples).
const BUILTIN_THEME_TOMLS: &[&str] = &[
    include_str!("../../../assets/themes/bookmark-light.toml"),
    include_str!("../../../assets/themes/bookmark-dark.toml"),
    include_str!("../../../assets/themes/paper.toml"),
    include_str!("../../../assets/themes/mist.toml"),
    include_str!("../../../assets/themes/ink.toml"),
    include_str!("../../../assets/themes/ember.toml"),
];

pub fn builtin_themes() -> Vec<ThemeSpec> {
    BUILTIN_THEME_TOMLS
        .iter()
        .map(|toml| ThemeSpec::parse(toml, None).expect("built-in theme must parse"))
        .collect()
}

impl ThemeSpec {
    pub fn is_builtin(&self) -> bool {
        self.file.is_none()
    }

    pub fn color(&self, key: &str) -> Option<Color32> {
        SLOTS.iter().position(|slot| slot.key == key).and_then(|idx| self.colors[idx])
    }

    /// Parse a theme TOML file. Errors identify the offending key.
    pub fn parse(text: &str, file: Option<PathBuf>) -> Result<Self, String> {
        let doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
        let name = doc
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                file.as_ref()
                    .and_then(|path| path.file_stem())
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        let dark = match doc.get("appearance").and_then(|v| v.as_str()) {
            Some("dark") => true,
            Some("light") => false,
            Some(other) => return Err(format!("appearance must be \"light\" or \"dark\", not \"{other}\"")),
            None => return Err("missing appearance = \"light\" or \"dark\"".into()),
        };

        let mut spec = Self { name, dark, colors: vec![None; SLOTS.len()], file };
        if let Some(colors_table) = doc.get("colors").and_then(|item| item.as_table_like()) {
            for (key, value) in colors_table.iter() {
                let slot_idx = SLOTS
                    .iter()
                    .position(|slot| slot.key == key)
                    .ok_or_else(|| format!("unknown colour `{key}`"))?;
                let hex = value.as_str().ok_or_else(|| format!("`{key}` should be a \"#rrggbb\" string"))?;
                let parsed = parse_hex(hex)
                    .ok_or_else(|| format!("`{key}`: \"{hex}\" isn't a #rrggbb or #rrggbbaa colour"))?;
                spec.colors[slot_idx] = Some(parsed);
            }
        }
        Ok(spec)
    }

    /// Serialize to TOML. Derived colors are included as comments so every available
    /// slot is discoverable when editing the file by hand.
    pub fn to_toml(&self) -> String {
        let resolved = self.palette();
        let mut out = format!(
            "# A Bookmark theme. Colours are \"#rrggbb\" or \"#rrggbbaa\".\n\
             # Leave a colour out (or commented) and it is derived from background, text and accent.\n\n\
             name = {}\nappearance = \"{}\"\n\n[colors]\n",
            toml_edit::Value::from(self.name.as_str()),
            if self.dark { "dark" } else { "light" }
        );
        for (slot, explicit) in SLOTS.iter().zip(&self.colors) {
            match explicit {
                Some(color) => out.push_str(&format!("{} = \"{}\"\n", slot.key, to_hex(*color))),
                None => out.push_str(&format!("# {} = \"{}\"\n", slot.key, to_hex(slot.get(&resolved)))),
            }
        }
        out
    }

    /// Build the complete [`Palette`]: explicitly set colors override derived ones.
    pub fn palette(&self) -> Palette {
        let defaults = if self.dark { DARK } else { LIGHT };
        let bg = self.color("background").unwrap_or(defaults.base);
        let text = self.color("text").unwrap_or(defaults.text);
        let accent = self.color("accent").unwrap_or(defaults.accent);

        let mut palette = derive_palette(self.dark, bg, text, accent);
        for (slot, explicit) in SLOTS.iter().zip(&self.colors) {
            if let Some(color) = explicit {
                (slot.set)(&mut palette, *color);
            }
        }
        palette
    }
}

/// Derive a complete [`Palette`] from three seed colors.
/// Surfaces step gently away from `bg`; secondary text steps toward `bg`.
pub fn derive_palette(dark: bool, bg: Color32, text: Color32, accent: Color32) -> Palette {
    // Light themes lift surfaces toward white; dark themes lift toward the text color.
    let lift_target = if dark { text } else { Color32::WHITE };
    let (pane, canvas) = if dark {
        (mix(bg, lift_target, 0.04), mix(bg, lift_target, 0.026))
    } else {
        (mix(bg, lift_target, 0.63), mix(bg, lift_target, 0.32))
    };
    let (border, hover, selected) = if dark {
        (mix(bg, text, 0.10), mix(bg, text, 0.09), mix(bg, text, 0.12))
    } else {
        (mix(bg, text, 0.068), bg, mix(bg, text, 0.045))
    };
    let defaults = if dark { DARK } else { LIGHT };

    Palette {
        dark,
        base: bg,
        pane,
        canvas,
        border,
        hover,
        selected,
        text,
        muted: mix(text, bg, 0.40),
        faint: mix(text, bg, if dark { 0.64 } else { 0.68 }),
        accent,
        accent_text: contrast_text_on(accent),
        danger: defaults.danger,
        shadow: defaults.shadow,
        scrim: defaults.scrim,
        page_tint: defaults.page_tint,
        recolor_paper: if dark { mix(bg, text, 0.06) } else { mix(bg, Color32::WHITE, 0.5) },
        recolor_ink: mix(text, bg, 0.06),
        roundness: 1.0,
    }
}

/// Pick readable foreground text on a filled background: near-black on light fills,
/// near-white on dark fills (using Rec. 709 relative luminance).
pub fn contrast_text_on(bg: Color32) -> Color32 {
    let luma = 0.2126 * bg.r() as f32 + 0.7152 * bg.g() as f32 + 0.0722 * bg.b() as f32;
    if luma > 140.0 {
        mix(Color32::from_rgb(0x10, 0x12, 0x14), bg, 0.08)
    } else {
        mix(Color32::from_rgb(0xfa, 0xfa, 0xf8), bg, 0.02)
    }
}

/// Linearly interpolate `a` toward `b` by fraction `t` (including alpha).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let lerp_u8 = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        lerp_u8(a.r(), b.r()),
        lerp_u8(a.g(), b.g()),
        lerp_u8(a.b(), b.b()),
        lerp_u8(a.a(), b.a()),
    )
}

/// Parse `#rgb`, `#rrggbb`, or `#rrggbbaa`.
pub fn parse_hex(s: &str) -> Option<Color32> {
    let hex = s.trim().strip_prefix('#')?;
    let byte = |offset: usize| u8::from_str_radix(hex.get(offset..offset + 2)?, 16).ok();
    match hex.len() {
        6 => Some(Color32::from_rgb(byte(0)?, byte(2)?, byte(4)?)),
        8 => Some(Color32::from_rgba_unmultiplied(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
        3 => {
            let nibble = |offset: usize| u8::from_str_radix(hex.get(offset..offset + 1)?, 16).ok().map(|v| v * 17);
            Some(Color32::from_rgb(nibble(0)?, nibble(1)?, nibble(2)?))
        }
        _ => None,
    }
}

pub fn to_hex(color: Color32) -> String {
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

// --------------------------------------------------------------- active look

/// Runtime appearance state shared across all widgets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub light: Palette,
    pub dark: Palette,
    /// UI text scale relative to [`BASE_FONT_SIZE`].
    pub scale: f32,
    /// Animation speed multiplier: `1.0`, or `0.0` with reduced motion.
    pub motion: f32,
}

impl Default for Look {
    fn default() -> Self {
        Self { light: LIGHT, dark: DARK, scale: 1.0, motion: 1.0 }
    }
}

static ACTIVE_LOOK: RwLock<Look> = RwLock::new(Look { light: LIGHT, dark: DARK, scale: 1.0, motion: 1.0 });

fn active_look() -> Look {
    *ACTIVE_LOOK.read().unwrap_or_else(|err| err.into_inner())
}

pub fn palette(ctx: &egui::Context) -> Palette {
    let look = active_look();
    match ctx.theme() {
        Theme::Dark => look.dark,
        Theme::Light => look.light,
    }
}

/// Scale an animation duration in seconds (`0.0` when reduced motion is enabled).
pub fn animation_duration(secs: f64) -> f64 {
    secs * active_look().motion as f64
}

/// Install `look` into egui: both light and dark palettes, scaled text styles, and animation timing.
pub fn apply(ctx: &egui::Context, look: Look) {
    *ACTIVE_LOOK.write().unwrap_or_else(|err| err.into_inner()) = look;
    ctx.set_visuals_of(Theme::Dark, build_visuals(&look.dark));
    ctx.set_visuals_of(Theme::Light, build_visuals(&look.light));

    let scale = look.scale;
    for theme_mode in [Theme::Dark, Theme::Light] {
        ctx.style_mut_of(theme_mode, |style| {
            style.text_styles = [
                (TextStyle::Small, FontId::new(11.0 * scale, FontFamily::Monospace)),
                (TextStyle::Body, FontId::new(12.5 * scale, FontFamily::Monospace)),
                (TextStyle::Button, FontId::new(12.5 * scale, FontFamily::Monospace)),
                (TextStyle::Monospace, FontId::new(12.5 * scale, FontFamily::Monospace)),
                (TextStyle::Heading, FontId::new(13.5 * scale, FontFamily::Name(MEDIUM_FONT_FAMILY.into()))),
            ]
            .into();
            style.animation_time = 1.0 / 12.0 * look.motion;

            let spacing = &mut style.spacing;
            spacing.item_spacing = egui::vec2(6.0, 4.0);
            spacing.button_padding = egui::vec2(10.0, 5.0);
            spacing.interact_size.y = 26.0;
            spacing.window_margin = Margin::same(16);
            spacing.menu_margin = Margin::same(6);
            spacing.scroll = egui::style::ScrollStyle::floating();
            spacing.scroll.bar_width = 6.0;
            spacing.scroll.floating_width = 3.0;
        });
    }
    ctx.request_repaint();
}

fn build_visuals(palette: &Palette) -> Visuals {
    let mut visuals = if palette.dark { Visuals::dark() } else { Visuals::light() };
    // macOS fonts are designed for unhinted rendering; TrueType hinting distorts
    // curves (e.g. `r`, `n`) on Retina displays.
    #[cfg(target_os = "macos")]
    {
        visuals.text_options.font_hinting = false;
    }

    visuals.override_text_color = Some(palette.text);
    visuals.weak_text_color = Some(palette.muted);
    visuals.hyperlink_color = palette.accent;
    visuals.panel_fill = palette.base;
    visuals.window_fill = palette.pane;
    visuals.faint_bg_color = palette.hover;
    visuals.extreme_bg_color = palette.canvas;
    visuals.text_edit_bg_color = Some(palette.canvas);
    visuals.code_bg_color = palette.hover;
    visuals.error_fg_color = palette.danger;
    visuals.warn_fg_color = palette.danger;
    visuals.window_stroke = Stroke::new(1.0, palette.border);
    visuals.window_corner_radius = CornerRadius::same(palette.radius(12));
    visuals.menu_corner_radius = CornerRadius::same(palette.radius(8));
    visuals.window_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: palette.shadow };
    visuals.popup_shadow = Shadow { offset: [0, 4], blur: 16, spread: 0, color: palette.shadow };
    visuals.selection.bg_fill = palette.accent.gamma_multiply(0.28);
    visuals.selection.stroke = Stroke::new(1.0, palette.accent);
    visuals.text_cursor.stroke = Stroke::new(1.5, palette.accent);
    visuals.striped = false;
    visuals.indent_has_left_vline = false;
    visuals.collapsing_header_frame = false;

    let ctrl_radius = CornerRadius::same(palette.radius(RADIUS_CTRL));
    let widgets = &mut visuals.widgets;

    widgets.noninteractive.bg_fill = palette.pane;
    widgets.noninteractive.weak_bg_fill = palette.pane;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.border);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text);
    widgets.noninteractive.corner_radius = ctrl_radius;

    widgets.inactive.bg_fill = palette.hover;
    widgets.inactive.weak_bg_fill = Color32::TRANSPARENT; // flat buttons by default
    widgets.inactive.bg_stroke = Stroke::NONE;
    widgets.inactive.fg_stroke = Stroke::new(1.0, palette.muted);
    widgets.inactive.corner_radius = ctrl_radius;

    widgets.hovered.bg_fill = palette.hover;
    widgets.hovered.weak_bg_fill = palette.hover;
    widgets.hovered.bg_stroke = Stroke::NONE;
    widgets.hovered.fg_stroke = Stroke::new(1.0, palette.text);
    widgets.hovered.corner_radius = ctrl_radius;
    widgets.hovered.expansion = 0.0;

    widgets.active.bg_fill = palette.selected;
    widgets.active.weak_bg_fill = palette.selected;
    widgets.active.bg_stroke = Stroke::NONE;
    widgets.active.fg_stroke = Stroke::new(1.0, palette.text);
    widgets.active.corner_radius = ctrl_radius;
    widgets.active.expansion = 0.0;

    widgets.open = widgets.active;
    visuals
}

// ----------------------------------------------------------------------- fonts

/// Raw font file bytes and the face index inside the file (for `.ttc` collections).
pub struct FontSource {
    pub bytes: Vec<u8>,
    pub face_index: u32,
}

impl FontSource {
    pub fn new(bytes: Vec<u8>, face_index: u32) -> Self {
        Self { bytes, face_index }
    }
}

/// Load SF Mono from macOS (avoiding bundling fonts so the binary stays lean),
/// falling back to Menlo, then to egui's built-in Hack.
pub fn default_fonts() -> (Option<FontSource>, Option<FontSource>) {
    const SF_MONO_DIR: &str = "/System/Applications/Utilities/Terminal.app/Contents/Resources/Fonts";
    let load = |path: &str| std::fs::read(path).ok().map(|bytes| FontSource::new(bytes, 0));
    let regular = load(&format!("{SF_MONO_DIR}/SF-Mono-Regular.otf"))
        .or_else(|| load("/System/Library/Fonts/SFNSMono.ttf"))
        .or_else(|| load("/System/Library/Fonts/Menlo.ttc"));
    let medium = load(&format!("{SF_MONO_DIR}/SF-Mono-Medium.otf"));
    (regular, medium)
}

/// Fallback fonts placed behind a custom UI font so key symbols (`⌘ ⌥ ⇧ ⌃ ↵`)
/// and arrows always render cleanly in shortcut hints.
pub fn symbol_fallbacks() -> Vec<FontSource> {
    let apple_symbols = std::fs::read("/System/Library/Fonts/Apple Symbols.ttf")
        .ok()
        .map(|bytes| FontSource::new(bytes, 0));
    default_fonts().0.into_iter().chain(apple_symbols).collect()
}

/// Install `regular`, optional `medium`, and symbol `fallbacks` into egui.
/// Without a medium weight, headings fall back to the regular weight.
pub fn set_fonts(
    ctx: &egui::Context,
    regular: Option<FontSource>,
    medium: Option<FontSource>,
    fallbacks: Vec<FontSource>,
) {
    let mut defs = FontDefinitions::default();
    let egui_fallbacks = defs.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();

    let mut register = |name: &str, source: Option<FontSource>| {
        source.map(|src| {
            let mut data = FontData::from_owned(src.bytes);
            data.index = src.face_index;
            defs.font_data.insert(name.into(), Arc::new(data));
            name.to_owned()
        })
    };

    let regular_name = register("ui-font", regular);
    let medium_name = register("ui-font-medium", medium);
    let fallback_names: Vec<String> = fallbacks
        .into_iter()
        .enumerate()
        .filter_map(|(idx, src)| register(&format!("ui-fallback-{idx}"), Some(src)))
        .collect();

    let mono_chain: Vec<String> = regular_name.into_iter().chain(fallback_names).chain(egui_fallbacks).collect();
    let medium_chain: Vec<String> = medium_name.into_iter().chain(mono_chain.iter().cloned()).collect();

    // Bookmark uses one monospace family across the entire UI.
    defs.families.insert(FontFamily::Monospace, mono_chain.clone());
    defs.families.insert(FontFamily::Proportional, mono_chain);
    defs.families.insert(FontFamily::Name(MEDIUM_FONT_FAMILY.into()), medium_chain);
    ctx.set_fonts(defs);
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size * active_look().scale, FontFamily::Name(MEDIUM_FONT_FAMILY.into()))
}

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size * active_look().scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_bookmark_themes_match_the_designed_palettes() {
        let themes = builtin_themes();
        let get = |name: &str| themes.iter().find(|t| t.name == name).unwrap().palette();
        assert_eq!(get("Bookmark Light"), LIGHT);
        assert_eq!(get("Bookmark Dark"), DARK);
        assert!(themes.iter().all(|t| !t.name.is_empty()));
    }

    #[test]
    fn three_colours_make_a_theme() {
        let spec = ThemeSpec::parse(
            "appearance = \"dark\"\n[colors]\nbackground = \"#141613\"\ntext = \"#d4d8cc\"\naccent = \"#9bb87a\"\n",
            None,
        )
        .unwrap();
        let pal = spec.palette();
        assert!(pal.dark);
        assert_eq!(pal.base, Color32::from_rgb(0x14, 0x16, 0x13));
        // Derived surfaces sit just above the background, secondary text between.
        assert!(pal.pane.r() > pal.base.r() && pal.pane.r() < pal.muted.r() && pal.muted.r() < pal.text.r());
        assert_eq!(pal.accent_text, contrast_text_on(pal.accent));
    }

    #[test]
    fn theme_files_round_trip_and_report_errors() {
        for spec in builtin_themes() {
            let round_tripped = ThemeSpec::parse(&spec.to_toml(), None).unwrap();
            assert_eq!(round_tripped.palette(), spec.palette(), "{}", spec.name);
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
