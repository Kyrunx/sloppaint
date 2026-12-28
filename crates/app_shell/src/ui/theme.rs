//! Studio color tokens, typography, theme resolution, and HSV color helpers.

#![allow(unused_imports)]

use ::rulers_3d::{GuideKind, Mesh3D, PerspectiveMode, SymmetryMode};
use anim_timeline::{OnionStepMode, PlaybackLoopMode, SpriteSheetLayout, Timeline};
use brush_io::{BrushSourceFormat, SmoothingMode};
use glam::Vec3;
use layer_psd::{BlendMode, Document, Layer, LayerId, LayerKind, ValueCorrection};
use paint_core::TileGrid;
use paint_pigment::{LinearRgba, MixMode};

use crate::native_dialog::{DialogKind, DialogMode};
use crate::profiling::ProfilerSnapshot;
use std::collections::{HashMap, HashSet};
use std::f32::consts::TAU;
use std::path::PathBuf;
use tools_engine::{
    LiquifyMode, SelectShape, SelectionMask, SelectionOp, SmudgeMixMode, TextAlign, ToolKind,
};

// ── Design Tokens (sloppaint dark glassmorphism) ─────────────────────────────────────────────────

use super::*;

pub(super) const RADIUS_CARD: u8 = 16;
pub(super) const RADIUS_DOCK: u8 = 14;
pub(super) const RADIUS_TOAST: u8 = 10;
pub(super) const RADIUS_INNER: u8 = 8;
pub(super) const CARD_PADDING: i8 = 8;
pub(super) const RADIUS_SWATCH_SM: f32 = 3.0;
pub(super) const CARD_SHADOW: egui::epaint::Shadow = egui::epaint::Shadow {
    offset: [0, 8],
    blur: 20,
    spread: 0,
    color: egui::Color32::from_black_alpha(130),
};

pub(super) const BG_TOP_BAR: egui::Color32 = egui::Color32::from_rgb(20, 24, 40);
pub(super) const BG_CARD: egui::Color32 = egui::Color32::from_rgba_premultiplied(24, 29, 46, 242);
pub(super) const BG_CARD_ALT: egui::Color32 = egui::Color32::from_rgb(31, 37, 58);
pub(super) const BG_WELL: egui::Color32 = egui::Color32::from_rgb(16, 20, 34);
pub(super) const BORDER_CARD: egui::Color32 =
    egui::Color32::from_rgba_premultiplied(64, 75, 112, 130);
pub(super) const ACCENT_VIOLET: egui::Color32 = egui::Color32::from_rgb(138, 108, 255);
pub(super) const ACCENT_VIOLET_BRIGHT: egui::Color32 = egui::Color32::from_rgb(164, 128, 255);
pub(super) const ACCENT_VIOLET_DEEP: egui::Color32 = egui::Color32::from_rgb(142, 106, 255);
pub(super) const ACCENT_INDIGO: egui::Color32 = egui::Color32::from_rgb(104, 126, 255);
pub(super) const ACCENT_SOFT: egui::Color32 =
    egui::Color32::from_rgba_premultiplied(128, 106, 255, 58);
pub(super) const BUTTON_BORDER_GLOW: egui::Color32 =
    egui::Color32::from_rgba_premultiplied(220, 210, 255, 70);
pub(super) const DOCK_ACTIVE_BORDER: egui::Color32 =
    egui::Color32::from_rgba_premultiplied(240, 232, 255, 110);
pub(super) const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(234, 238, 249);
pub(super) const TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(142, 152, 180);
pub(super) const DIM_SLATE: egui::Color32 = egui::Color32::from_rgb(86, 94, 122);

/// Single hover fill for every widget role (theme, icon buttons, dock tiles).
pub(super) const HOVER_FILL: egui::Color32 = egui::Color32::from_rgb(46, 54, 84);
/// Warm gold of the lopsided brand star (matches the app icon).
pub(super) const STAR_GOLD: egui::Color32 = egui::Color32::from_rgb(248, 198, 132);
pub(super) const GOLD_HILIGHT: egui::Color32 = egui::Color32::from_rgb(250, 210, 100);
pub(super) const GOLD_STROKE: egui::Color32 = egui::Color32::from_rgb(250, 210, 90);
/// Wordmark lavender shared by the top bar and launcher title.
pub(super) const BRAND_WORDMARK: egui::Color32 = egui::Color32::from_rgb(198, 180, 255);
/// Dark ink drawn on top of bright accent fills (gradient CTAs, dock tiles).
pub(super) const INK_ON_ACCENT: egui::Color32 = egui::Color32::from_rgb(20, 22, 36);
/// Error / status / overlay treatments contained cleanly inside the token block.
pub(super) const ERROR_TEXT: egui::Color32 = egui::Color32::from_rgb(255, 196, 200);
pub(super) const ERROR_STROKE: egui::Color32 = egui::Color32::from_rgb(240, 100, 110);
pub(super) const STATUS_ERR_SOFT: egui::Color32 = egui::Color32::from_rgb(245, 115, 115);
pub(super) const STATUS_WARN: egui::Color32 = egui::Color32::from_rgb(245, 110, 110);
pub(super) const STATUS_OK: egui::Color32 = egui::Color32::from_rgb(100, 220, 155);
pub(super) const TOAST_FILL: egui::Color32 =
    egui::Color32::from_rgba_premultiplied(20, 24, 38, 240);

/// Live resolved color palette derived from [`StudioTheme`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ResolvedTheme {
    pub(super) bg_top_bar: egui::Color32,
    pub(super) bg_card: egui::Color32,
    pub(super) bg_card_alt: egui::Color32,
    pub(super) bg_well: egui::Color32,
    pub(super) border_card: egui::Color32,
    pub(super) hover_fill: egui::Color32,
    pub(super) accent_primary: egui::Color32,
    pub(super) accent_bright: egui::Color32,
    pub(super) accent_deep: egui::Color32,
    pub(super) accent_secondary: egui::Color32,
    pub(super) text_primary: egui::Color32,
    pub(super) text_muted: egui::Color32,
    pub(super) brand_wordmark: egui::Color32,
    pub(super) ink_on_accent: egui::Color32,
    pub(super) toast_fill: egui::Color32,
}

pub(super) fn color_rel_luminance(c: egui::Color32) -> f32 {
    let [r, g, b, _] = c.to_srgba_unmultiplied();
    0.2126 * paint_pigment::srgb_to_linear(f32::from(r) / 255.0)
        + 0.7152 * paint_pigment::srgb_to_linear(f32::from(g) / 255.0)
        + 0.0722 * paint_pigment::srgb_to_linear(f32::from(b) / 255.0)
}

pub(super) fn resolve_studio_theme(theme: &StudioTheme) -> ResolvedTheme {
    if *theme == StudioTheme::default() {
        return ResolvedTheme {
            bg_top_bar: BG_TOP_BAR,
            bg_card: BG_CARD,
            bg_card_alt: BG_CARD_ALT,
            bg_well: BG_WELL,
            border_card: BORDER_CARD,
            hover_fill: HOVER_FILL,
            accent_primary: ACCENT_VIOLET,
            accent_bright: ACCENT_VIOLET_BRIGHT,
            accent_deep: ACCENT_VIOLET_DEEP,
            accent_secondary: ACCENT_INDIGO,
            text_primary: TEXT_PRIMARY,
            text_muted: TEXT_MUTED,
            brand_wordmark: BRAND_WORDMARK,
            ink_on_accent: INK_ON_ACCENT,
            toast_fill: TOAST_FILL,
        };
    }
    let sc = egui::Color32::from_rgb(
        theme.surface_card[0],
        theme.surface_card[1],
        theme.surface_card[2],
    );
    let ap = egui::Color32::from_rgb(
        theme.accent_primary[0],
        theme.accent_primary[1],
        theme.accent_primary[2],
    );
    let as_col = egui::Color32::from_rgb(
        theme.accent_secondary[0],
        theme.accent_secondary[1],
        theme.accent_secondary[2],
    );
    let tp = egui::Color32::from_rgb(
        theme.text_primary[0],
        theme.text_primary[1],
        theme.text_primary[2],
    );
    let bg_top_bar = shift_color_brightness(sc, -5);
    let alpha = theme.card_opacity.clamp(180, 255);
    let bg_card = egui::Color32::from_rgba_unmultiplied(
        theme.surface_card[0],
        theme.surface_card[1],
        theme.surface_card[2],
        alpha,
    );
    let bg_card_alt = shift_color_brightness(sc, 9);
    let bg_well = shift_color_brightness(sc, -9);
    let hover_fill = shift_color_brightness(sc, 24).lerp_to_gamma(ap, 0.14);
    let border_rgb = shift_color_brightness(sc, 38).lerp_to_gamma(ap, 0.22);
    let border_card =
        egui::Color32::from_rgba_unmultiplied(border_rgb.r(), border_rgb.g(), border_rgb.b(), 145);
    let accent_bright = shift_color_brightness(ap, 24);
    let accent_deep = shift_color_brightness(ap, -6);
    let text_muted = tp.lerp_to_gamma(sc, 0.42);
    let brand_wordmark = tp.lerp_to_gamma(accent_bright, 0.52);
    // Pick dark or crisp white ink against the accent gradient midpoint to preserve >= 4.5:1 contrast.
    let mid_accent = as_col.lerp_to_gamma(ap, 0.5);
    let lum_mid = color_rel_luminance(mid_accent);
    let lum_dark = color_rel_luminance(INK_ON_ACCENT);
    let contrast_dark = (lum_mid.max(lum_dark) + 0.05) / (lum_mid.min(lum_dark) + 0.05);
    let contrast_white = (1.0 + 0.05) / (lum_mid + 0.05);
    let ink_on_accent = if contrast_dark >= contrast_white {
        INK_ON_ACCENT
    } else {
        egui::Color32::WHITE
    };
    let toast_fill =
        egui::Color32::from_rgba_unmultiplied(bg_top_bar.r(), bg_top_bar.g(), bg_top_bar.b(), 242);

    ResolvedTheme {
        bg_top_bar,
        bg_card,
        bg_card_alt,
        bg_well,
        border_card,
        hover_fill,
        accent_primary: ap,
        accent_bright,
        accent_deep,
        accent_secondary: as_col,
        text_primary: tp,
        text_muted,
        brand_wordmark,
        ink_on_accent,
        toast_fill,
    }
}

thread_local! {
    static ACTIVE_THEME: std::cell::Cell<ResolvedTheme> =
        std::cell::Cell::new(resolve_studio_theme(&StudioTheme::default()));
}

#[inline]
pub(super) fn active_theme() -> ResolvedTheme {
    ACTIVE_THEME.with(std::cell::Cell::get)
}

pub(super) fn set_active_theme(theme: &StudioTheme) {
    let resolved = resolve_studio_theme(theme);
    ACTIVE_THEME.with(|cell| cell.set(resolved));
}

#[inline]
pub(super) fn drop_highlight_fill() -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(110, 95, 240, 48)
}

#[inline]
pub(super) fn backdrop_deep() -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(12, 15, 28, 224)
}

#[inline]
pub(super) fn text_box_stroke() -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(138, 108, 255, 140)
}

#[inline]
pub(super) fn brush_ring_stroke() -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(235, 240, 255, 165)
}

#[inline]
pub(super) fn guide_stroke_color(kind: GuideKind) -> egui::Color32 {
    match kind {
        GuideKind::Horizon => egui::Color32::from_rgba_unmultiplied(255, 200, 96, 175),
        GuideKind::VanishingRay(0) => egui::Color32::from_rgba_unmultiplied(120, 210, 255, 110),
        GuideKind::VanishingRay(1) => egui::Color32::from_rgba_unmultiplied(186, 134, 255, 110),
        GuideKind::VanishingRay(_) => egui::Color32::from_rgba_unmultiplied(255, 148, 210, 110),
        GuideKind::CurvilinearArc => egui::Color32::from_rgba_unmultiplied(130, 165, 255, 120),
        GuideKind::SymmetryAxis => egui::Color32::from_rgba_unmultiplied(90, 245, 180, 175),
    }
}

/// Named font family of the bundled brand display font (Mango Fill, CC0),
/// registered by `sloppaint_egui_context`. Used for the wordmark and headings.
pub const BRAND_FONT_NAME: &str = "MangoFill";

/// The brand display font family (wordmark + headings only; body text keeps
/// the default proportional font for readability at small sizes).
#[must_use]
pub fn brand_font() -> egui::FontFamily {
    egui::FontFamily::Name(BRAND_FONT_NAME.into())
}

/// Brand-font rich text at `size`, for wordmarks and section headings.
#[must_use]
pub fn brand_rich(text: impl Into<String>, size: f32) -> egui::RichText {
    egui::RichText::new(text).family(brand_font()).size(size)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct AppliedThemeKey {
    compact_ui: bool,
    theme: StudioTheme,
    font_scale_milli: u32,
}

pub(super) fn apply_sloppaint_theme(
    ctx: &egui::Context,
    compact_ui: bool,
    prefs: &StudioPreferences,
) {
    let font_scale = prefs.ui_font_scale.clamp(0.85, 1.35);
    let key = AppliedThemeKey {
        compact_ui,
        theme: prefs.theme,
        font_scale_milli: (font_scale * 1000.0).round() as u32,
    };
    let applied_id = egui::Id::unique("sloppaint_theme_mode_v2");
    let prev: Option<AppliedThemeKey> = ctx.data(|d| d.get_temp(applied_id));
    if prev == Some(key) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(applied_id, key));

    let t = active_theme();
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::proportional(13.5 * font_scale),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::proportional(13.0 * font_scale),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::proportional(11.5 * font_scale),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        egui::FontId::monospace(12.2 * font_scale),
    );
    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::new(16.5 * font_scale, brand_font()),
    );

    if compact_ui {
        style.spacing.item_spacing = egui::vec2(4.5, 4.5);
        style.spacing.button_padding = egui::vec2(6.0, 3.5);
        style.spacing.interact_size = egui::vec2(26.0, 22.0);
        style.spacing.slider_width = 96.0;
        style.spacing.scroll.bar_width = 10.0;
        style.spacing.scroll.bar_outer_margin = 3.0;
    } else {
        style.spacing.item_spacing = egui::vec2(6.5, 6.0);
        style.spacing.button_padding = egui::vec2(9.0, 4.5);
        style.spacing.interact_size = egui::vec2(30.0, 22.0);
        style.spacing.slider_width = 136.0;
    }

    let mut v = egui::Visuals::dark();
    v.panel_fill = t.bg_top_bar;
    v.window_fill = t.bg_card;
    v.window_stroke = egui::Stroke::new(1.0, t.border_card);
    // Concentric with the RADIUS_INNER widgets + CARD_PADDING (RADIUS_CARD == RADIUS_INNER + CARD_PADDING).
    v.window_corner_radius = egui::CornerRadius::same(RADIUS_CARD);
    v.window_shadow = CARD_SHADOW;
    v.menu_corner_radius = egui::CornerRadius::same(RADIUS_INNER);
    v.popup_shadow = v.window_shadow;
    v.selection.bg_fill = t.accent_primary;
    v.selection.stroke = egui::Stroke::new(1.0, t.ink_on_accent);
    v.extreme_bg_color = t.bg_well;

    v.widgets.noninteractive.bg_fill = t.bg_card;
    v.widgets.noninteractive.weak_bg_fill = t.bg_card_alt;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, t.border_card);
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, t.text_primary);
    v.widgets.noninteractive.corner_radius = egui::CornerRadius::same(RADIUS_INNER);

    v.widgets.inactive.bg_fill = t.bg_card_alt;
    v.widgets.inactive.weak_bg_fill = t.bg_card_alt;
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, t.border_card);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, t.text_primary);
    v.widgets.inactive.corner_radius = egui::CornerRadius::same(RADIUS_INNER);

    v.widgets.hovered.bg_fill = t.hover_fill;
    v.widgets.hovered.weak_bg_fill = t.hover_fill;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, t.accent_primary);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    v.widgets.hovered.corner_radius = egui::CornerRadius::same(RADIUS_INNER);

    v.widgets.active.bg_fill = t.accent_primary;
    v.widgets.active.weak_bg_fill = t.accent_primary;
    // No white outline: selected toggles/tabs read as calm accent pills instead
    // of a wall of outlined blocks next to the single gradient primary action.
    v.widgets.active.bg_stroke = egui::Stroke::NONE;
    v.widgets.active.fg_stroke = egui::Stroke::new(1.0, t.ink_on_accent);
    v.widgets.active.corner_radius = egui::CornerRadius::same(RADIUS_INNER);

    v.override_text_color = Some(t.text_primary);
    style.visuals = v;
    ctx.set_style_of(egui::Theme::Dark, style);
}

pub(super) fn step_color_channel(ch: u8, delta: i16) -> u8 {
    (i16::from(ch) + delta).clamp(0, 255) as u8
}

pub(super) fn shift_color_brightness(c: egui::Color32, delta: i16) -> egui::Color32 {
    egui::Color32::from_rgb(
        step_color_channel(c.r(), delta),
        step_color_channel(c.g(), delta),
        step_color_channel(c.b(), delta),
    )
}

pub(super) fn color_edit_linear(ui: &mut egui::Ui, color: &mut LinearRgba) {
    let [r, g, b, a] = color.to_srgb_u8();
    let mut srgba = [r, g, b, a];
    if ui
        .color_edit_button_srgba_unmultiplied(&mut srgba)
        .changed()
    {
        *color = LinearRgba::from_srgb_u8(srgba[0], srgba[1], srgba[2], srgba[3]);
    }
}

pub(crate) fn linear_to_hsv(c: LinearRgba) -> [f32; 3] {
    let r = paint_pigment::linear_to_srgb(c.r);
    let g = paint_pigment::linear_to_srgb(c.g);
    let b = paint_pigment::linear_to_srgb(c.b);
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let delta = max_c - min_c;
    let h = if delta <= 1e-6 {
        0.0
    } else if (max_c - r).abs() <= 1e-6 {
        ((g - b) / delta).rem_euclid(6.0) / 6.0
    } else if (max_c - g).abs() <= 1e-6 {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };
    let s = if max_c <= 1e-6 { 0.0 } else { delta / max_c };
    [h, s, max_c]
}

pub(super) fn hsv_to_srgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h.rem_euclid(1.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let i = (h * 6.0).floor() as i32;
    let f = h * 6.0 - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match i.rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

pub(super) fn hsv_to_linear(h: f32, s: f32, v: f32) -> LinearRgba {
    let [sr, sg, sb] = hsv_to_srgb(h, s, v);
    LinearRgba {
        r: paint_pigment::srgb_to_linear(sr),
        g: paint_pigment::srgb_to_linear(sg),
        b: paint_pigment::srgb_to_linear(sb),
        a: 1.0,
    }
}

pub(super) fn hsv_to_color32(h: f32, s: f32, v: f32) -> egui::Color32 {
    let [sr, sg, sb] = hsv_to_srgb(h, s, v);
    egui::Color32::from_rgb(
        (sr * 255.0).round().clamp(0.0, 255.0) as u8,
        (sg * 255.0).round().clamp(0.0, 255.0) as u8,
        (sb * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}
