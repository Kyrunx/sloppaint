//! egui studio UI ("sloppaint"): dark glassmorphism theme, top menu/context bar,
//! left vertical floating tool pill, right HSV Color Wheel + Triangle + Segmented
//! Pigment Picker + Layers with live raster thumbnails, floating Tools HUD & Brush
//! Editor (toggleable, open by default), Adjustments, and Animation Timeline.

use anim_timeline::{OnionStepMode, PlaybackLoopMode, SpriteSheetLayout, Timeline};
use brush_io::{BrushSourceFormat, SmoothingMode};
use glam::Vec3;
use layer_psd::{BlendMode, Document, Layer, LayerId, LayerKind, ValueCorrection};
use paint_core::TileGrid;
use paint_pigment::{LinearRgba, MixMode};
use rulers_3d::{GuideKind, Mesh3D, PerspectiveMode, SymmetryMode};

use crate::native_dialog::{DialogKind, DialogMode};
use crate::profiling::ProfilerSnapshot;
use std::collections::{HashMap, HashSet};
use std::f32::consts::TAU;
use std::path::PathBuf;
use tools_engine::{
    LiquifyMode, SelectShape, SelectionMask, SelectionOp, SmudgeMixMode, TextAlign, ToolKind,
};

// ── Design Tokens (sloppaint dark glassmorphism) ─────────────────────────────────────────────────

const RADIUS_CARD: u8 = 16;
const RADIUS_DOCK: u8 = 14;
const RADIUS_TOAST: u8 = 10;
const RADIUS_INNER: u8 = 8;
const CARD_PADDING: i8 = 8;
const RADIUS_SWATCH_SM: f32 = 3.0;
const CARD_SHADOW: egui::epaint::Shadow = egui::epaint::Shadow {
    offset: [0, 8],
    blur: 20,
    spread: 0,
    color: egui::Color32::from_black_alpha(130),
};

const BG_TOP_BAR: egui::Color32 = egui::Color32::from_rgb(20, 24, 40);
const BG_CARD: egui::Color32 = egui::Color32::from_rgba_premultiplied(24, 29, 46, 242);
const BG_CARD_ALT: egui::Color32 = egui::Color32::from_rgb(31, 37, 58);
const BG_WELL: egui::Color32 = egui::Color32::from_rgb(16, 20, 34);
const BORDER_CARD: egui::Color32 = egui::Color32::from_rgba_premultiplied(64, 75, 112, 130);
const ACCENT_VIOLET: egui::Color32 = egui::Color32::from_rgb(138, 108, 255);
const ACCENT_VIOLET_BRIGHT: egui::Color32 = egui::Color32::from_rgb(164, 128, 255);
const ACCENT_VIOLET_DEEP: egui::Color32 = egui::Color32::from_rgb(142, 106, 255);
const ACCENT_INDIGO: egui::Color32 = egui::Color32::from_rgb(104, 126, 255);
const ACCENT_SOFT: egui::Color32 = egui::Color32::from_rgba_premultiplied(128, 106, 255, 58);
const BUTTON_BORDER_GLOW: egui::Color32 = egui::Color32::from_rgba_premultiplied(220, 210, 255, 70);
const DOCK_ACTIVE_BORDER: egui::Color32 =
    egui::Color32::from_rgba_premultiplied(240, 232, 255, 110);
const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(234, 238, 249);
const TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(142, 152, 180);
const DIM_SLATE: egui::Color32 = egui::Color32::from_rgb(86, 94, 122);

/// Single hover fill for every widget role (theme, icon buttons, dock tiles).
const HOVER_FILL: egui::Color32 = egui::Color32::from_rgb(46, 54, 84);
/// Warm gold of the lopsided brand star (matches the app icon).
const STAR_GOLD: egui::Color32 = egui::Color32::from_rgb(248, 198, 132);
const GOLD_HILIGHT: egui::Color32 = egui::Color32::from_rgb(250, 210, 100);
const GOLD_STROKE: egui::Color32 = egui::Color32::from_rgb(250, 210, 90);
/// Wordmark lavender shared by the top bar and launcher title.
const BRAND_WORDMARK: egui::Color32 = egui::Color32::from_rgb(198, 180, 255);
/// Dark ink drawn on top of bright accent fills (gradient CTAs, dock tiles).
const INK_ON_ACCENT: egui::Color32 = egui::Color32::from_rgb(20, 22, 36);
/// Error / status / overlay treatments contained cleanly inside the token block.
const ERROR_TEXT: egui::Color32 = egui::Color32::from_rgb(255, 196, 200);
const ERROR_STROKE: egui::Color32 = egui::Color32::from_rgb(240, 100, 110);
const STATUS_ERR_SOFT: egui::Color32 = egui::Color32::from_rgb(245, 115, 115);
const STATUS_WARN: egui::Color32 = egui::Color32::from_rgb(245, 110, 110);
const STATUS_OK: egui::Color32 = egui::Color32::from_rgb(100, 220, 155);
const TOAST_FILL: egui::Color32 = egui::Color32::from_rgba_premultiplied(20, 24, 38, 240);

/// Live resolved color palette derived from [`StudioTheme`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedTheme {
    bg_top_bar: egui::Color32,
    bg_card: egui::Color32,
    bg_card_alt: egui::Color32,
    bg_well: egui::Color32,
    border_card: egui::Color32,
    hover_fill: egui::Color32,
    accent_primary: egui::Color32,
    accent_bright: egui::Color32,
    accent_deep: egui::Color32,
    accent_secondary: egui::Color32,
    text_primary: egui::Color32,
    text_muted: egui::Color32,
    brand_wordmark: egui::Color32,
    ink_on_accent: egui::Color32,
    toast_fill: egui::Color32,
}

fn color_rel_luminance(c: egui::Color32) -> f32 {
    let [r, g, b, _] = c.to_srgba_unmultiplied();
    0.2126 * paint_pigment::srgb_to_linear(f32::from(r) / 255.0)
        + 0.7152 * paint_pigment::srgb_to_linear(f32::from(g) / 255.0)
        + 0.0722 * paint_pigment::srgb_to_linear(f32::from(b) / 255.0)
}

fn resolve_studio_theme(theme: &StudioTheme) -> ResolvedTheme {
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
fn active_theme() -> ResolvedTheme {
    ACTIVE_THEME.with(std::cell::Cell::get)
}

fn set_active_theme(theme: &StudioTheme) {
    let resolved = resolve_studio_theme(theme);
    ACTIVE_THEME.with(|cell| cell.set(resolved));
}

#[inline]
fn drop_highlight_fill() -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(110, 95, 240, 48)
}

#[inline]
fn backdrop_deep() -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(12, 15, 28, 224)
}

#[inline]
fn text_box_stroke() -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(138, 108, 255, 140)
}

#[inline]
fn brush_ring_stroke() -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(235, 240, 255, 165)
}

#[inline]
fn guide_stroke_color(kind: GuideKind) -> egui::Color32 {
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

pub use crate::studio_state::*;

/// Builds the complete `sloppaint` egui overlay and returns one-shot canvas/document actions.
pub fn draw_studio_ui(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    timeline: &mut Timeline,
    mesh_3d: &mut Mesh3D,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
) -> UiActions {
    let ctx = ui.ctx().clone();
    let compact_ui = state
        .view
        .mobile_compact_ui
        .unwrap_or_else(|| ctx.content_rect().width() < 900.0);
    set_active_theme(&state.preferences.theme);
    apply_sloppaint_theme(&ctx, compact_ui, &state.preferences);

    let mut actions = UiActions::default();
    if state.view.show_home_screen {
        draw_home_launcher(&ctx, state, &mut actions);
        if state.view.show_preferences_window {
            draw_preferences_window(&ctx, state, compact_ui, &mut actions);
        }
        if state.view.file_browser.is_some() {
            draw_file_browser_modal(&ctx, state, &mut actions);
        }
        state.sync_active_brush_preset();
        return actions;
    }

    draw_canvas_overlay(&ctx, overlay);
    draw_top_bar(
        ui,
        state,
        timeline,
        mesh_3d,
        selection,
        overlay,
        compact_ui,
        &mut actions,
    );
    if state.view.show_timeline_bar && state.studio_mode == StudioMode::Canvas2D {
        draw_timeline_bar(ui, state, doc, timeline, &mut actions);
    }
    if compact_ui {
        draw_mobile_compact_chrome(ui, &ctx, state, doc, selection, overlay, &mut actions);
    } else {
        draw_left_tool_dock(&ctx, state, &mut actions);
        draw_right_panels(&ctx, state, doc, &mut actions);
        if state.view.show_tools_hud {
            draw_tools_hud(&ctx, state, selection, overlay, &mut actions);
        }
        if state.view.show_brush_editor {
            draw_brush_editor_window(&ctx, state, &mut actions);
        }
    }
    if state.view.show_adjustments_window {
        draw_adjustments_window(&ctx, state, doc, &mut actions);
    }
    if state.view.show_canvas_bg_window {
        draw_canvas_background_window(&ctx, state, doc, &mut actions);
    }
    if state.view.show_rulers_3d_window {
        draw_rulers_3d_window(&ctx, state, mesh_3d, &mut actions);
    }
    if state.view.show_reference_window {
        draw_reference_image_window(&ctx, state, &mut actions);
    }
    if state.view.show_collab_window {
        draw_collab_window(&ctx, state, doc, &mut actions);
    }
    if state.view.show_timelapse_window {
        draw_timelapse_window(&ctx, state, &mut actions);
    }
    if state.view.show_profiler_hud {
        draw_profiler_hud(&ctx, state, &overlay.profiler);
    }
    if state.view.show_shortcuts_help {
        draw_shortcuts_window(&ctx, state);
    }
    if state.view.show_preferences_window {
        draw_preferences_window(&ctx, state, compact_ui, &mut actions);
    }
    if state.view.layer_context_menu.is_some() {
        draw_layer_context_menu(&ctx, state, doc, &mut actions);
    }
    if state.palettes.context_menu.is_some() {
        draw_palette_context_menu(&ctx, state, &mut actions);
    }
    if state.view.show_export_menu {
        draw_export_menu_popup(&ctx, state, &mut actions);
    }
    if state.view.show_3d_scene_panel {
        draw_3d_scene_window(&ctx, state, mesh_3d, &mut actions);
    }
    if state.view.file_browser.is_some() {
        draw_file_browser_modal(&ctx, state, &mut actions);
    }
    draw_status_toast(&ctx, state, compact_ui, &mut actions);
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("sloppaint_central_rect"),
            ui.available_rect_before_wrap(),
        );
    });
    state.sync_active_brush_preset();
    actions
}

// ── Styling Helpers ──────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
struct AppliedThemeKey {
    compact_ui: bool,
    theme: StudioTheme,
    font_scale_milli: u32,
}

fn apply_sloppaint_theme(ctx: &egui::Context, compact_ui: bool, prefs: &StudioPreferences) {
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

fn push_mesh_vtx(mesh: &mut egui::epaint::Mesh, pos: egui::Pos2, col: egui::Color32) -> u32 {
    let idx = mesh.vertices.len() as u32;
    mesh.colored_vertex(pos, col);
    idx
}

fn add_h_gradient_quad(
    p: &egui::Painter,
    rect: egui::Rect,
    left_c: egui::Color32,
    right_c: egui::Color32,
) {
    let mut mesh = egui::epaint::Mesh::default();
    let v0 = push_mesh_vtx(&mut mesh, rect.left_top(), left_c);
    let v1 = push_mesh_vtx(&mut mesh, rect.right_top(), right_c);
    let v2 = push_mesh_vtx(&mut mesh, rect.right_bottom(), right_c);
    let v3 = push_mesh_vtx(&mut mesh, rect.left_bottom(), left_c);
    mesh.add_triangle(v0, v1, v2);
    mesh.add_triangle(v0, v2, v3);
    p.add(egui::Shape::mesh(mesh));
}

fn glass_card_frame() -> egui::Frame {
    let t = active_theme();
    egui::Frame::new()
        .fill(t.bg_card)
        .stroke(egui::Stroke::new(1.0, t.border_card))
        .corner_radius(egui::CornerRadius::same(RADIUS_CARD))
        .inner_margin(egui::Margin::same(CARD_PADDING))
        .shadow(CARD_SHADOW)
}

fn inset_well_frame() -> egui::Frame {
    let t = active_theme();
    egui::Frame::new()
        .fill(t.bg_well)
        .stroke(egui::Stroke::new(1.0, t.border_card))
        .corner_radius(egui::CornerRadius::same(RADIUS_INNER))
        .inner_margin(egui::Margin::symmetric(8, 6))
}

fn dock_card_frame(margin_x: i8, margin_y: i8) -> egui::Frame {
    glass_card_frame()
        .corner_radius(egui::CornerRadius::same(RADIUS_DOCK))
        .inner_margin(egui::Margin::symmetric(margin_x, margin_y))
}

fn popup_frame(
    ctx: &egui::Context,
    id_salt: &str,
    pos: egui::Pos2,
    inner_width: f32,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> egui::InnerResponse<()> {
    egui::Area::new(egui::Id::unique(id_salt))
        .fixed_pos(pos)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            glass_card_frame().show(ui, |ui| {
                ui.set_width(inner_width);
                add_contents(ui);
            });
        })
}

struct StudioWindowSpec<'a> {
    title: &'a str,
    width: f32,
    max_width: f32,
    default_pos: Option<[f32; 2]>,
    resizable: bool,
    scroll_salt_and_height: Option<(&'a str, f32)>,
}

fn studio_window(
    ctx: &egui::Context,
    spec: StudioWindowSpec<'_>,
    open: Option<&mut bool>,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let mut win = egui::Window::new(brand_rich(spec.title, 15.0))
        .default_width(spec.width)
        .max_width(spec.max_width)
        .resizable(spec.resizable)
        .collapsible(false)
        .movable(true)
        .frame(glass_card_frame());
    if let Some(pos) = spec.default_pos {
        win = win.default_pos(pos);
    }
    if let Some((_salt, max_h)) = spec.scroll_salt_and_height {
        win = win.max_height(max_h + 36.0);
    }
    if let Some(open_flag) = open {
        win = win.open(open_flag);
    }
    win.show(ctx, |ui| {
        if let Some((salt, max_h)) = spec.scroll_salt_and_height {
            egui::ScrollArea::vertical()
                .id_salt(salt)
                .max_height(max_h)
                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                .show(ui, add_contents);
        } else {
            add_contents(ui);
        }
    });
}

fn step_color_channel(ch: u8, delta: i16) -> u8 {
    (i16::from(ch) + delta).clamp(0, 255) as u8
}

fn shift_color_brightness(c: egui::Color32, delta: i16) -> egui::Color32 {
    egui::Color32::from_rgb(
        step_color_channel(c.r(), delta),
        step_color_channel(c.g(), delta),
        step_color_channel(c.b(), delta),
    )
}

fn draw_gradient_button(
    ui: &mut egui::Ui,
    label: &str,
    size: egui::Vec2,
    rounding: u8,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let t = active_theme();
        let p = ui.painter();
        // Hover brightens, press darkens — gives the CTA a pressed state.
        let bright = if resp.is_pointer_button_down_on() {
            -16i16
        } else if resp.hovered() {
            18
        } else {
            0
        };
        let left_c = shift_color_brightness(t.accent_secondary, bright);
        let right_c = shift_color_brightness(t.accent_primary, bright);
        let cr = egui::CornerRadius::same(rounding);
        p.rect_filled(rect, cr, left_c.lerp_to_gamma(right_c, 0.5));
        add_h_gradient_quad(p, rect.shrink(1.0), left_c, right_c);
        p.rect_stroke(
            rect,
            cr,
            egui::Stroke::new(1.0, BUTTON_BORDER_GLOW),
            egui::StrokeKind::Inside,
        );
        p.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(12.8),
            t.ink_on_accent,
        );
    }
    resp
}

/// Returns `true` when running the non-mobile studio UI in a portrait window/tablet orientation.
#[must_use]
pub fn is_non_mobile_portrait(screen_w: f32, screen_h: f32, compact_ui: bool) -> bool {
    !compact_ui && screen_h > screen_w
}

// ── Top Header Bar ───────────────────────────────────────────────────────────────────────────────

fn draw_brand_star(p: &egui::Painter, c: egui::Pos2, r: f32, col: egui::Color32) {
    let pts = crate::app_icon::unit_star_points(c.x, c.y, r)
        .into_iter()
        .map(|(x, y)| egui::pos2(x, y))
        .collect();
    p.add(egui::Shape::convex_polygon(pts, col, egui::Stroke::NONE));
}

fn draw_undo_redo_glyph(p: &egui::Painter, rect: egui::Rect, fg: egui::Color32, is_redo: bool) {
    let c = rect.center();
    let dir = if is_redo { -1.0 } else { 1.0 };
    let st = egui::Stroke::new(2.0, fg);
    // Curved U-turn stem + arrowhead matching top bar icons.
    let tip = egui::pos2(c.x - 6.0 * dir, c.y - 2.5);
    let neck = egui::pos2(c.x + 2.5 * dir, c.y - 2.5);
    let arc1 = egui::pos2(c.x + 6.2 * dir, c.y - 0.2);
    let arc2 = egui::pos2(c.x + 5.8 * dir, c.y + 3.4);
    let tail = egui::pos2(c.x + 0.5 * dir, c.y + 4.5);
    p.add(egui::Shape::line(vec![tip, neck, arc1, arc2, tail], st));
    let head = vec![
        egui::pos2(tip.x - 1.8 * dir, tip.y),
        egui::pos2(tip.x + 2.6 * dir, tip.y - 3.6),
        egui::pos2(tip.x + 2.6 * dir, tip.y + 3.6),
    ];
    p.add(egui::Shape::convex_polygon(head, fg, egui::Stroke::NONE));
}

fn draw_gear_glyph(p: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
    let c = rect.center();
    for i in 0..8 {
        let a = i as f32 * (TAU / 8.0);
        let tooth = egui::pos2(c.x + a.cos() * 5.6, c.y + a.sin() * 5.6);
        p.circle_filled(tooth, 1.7, fg);
    }
    p.circle_filled(c, 4.6, fg);
    p.circle_filled(c, 2.0, BG_TOP_BAR);
}

fn icon_action_button(
    ui: &mut egui::Ui,
    enabled: bool,
    size: egui::Vec2,
    draw_fn: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if enabled && resp.hovered() {
            p.rect_filled(rect, 7.0, HOVER_FILL);
        }
        let fg = if !enabled {
            DIM_SLATE
        } else if resp.hovered() {
            egui::Color32::WHITE
        } else {
            TEXT_PRIMARY
        };
        draw_fn(p, rect, fg);
    }
    resp
}

fn draw_hamburger_glyph(p: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
    let c = rect.center();
    let st = egui::Stroke::new(2.0, fg);
    for dy in [-5.0, 0.0, 5.0] {
        p.line_segment(
            [
                egui::pos2(c.x - 7.5, c.y + dy),
                egui::pos2(c.x + 7.5, c.y + dy),
            ],
            st,
        );
    }
}

fn draw_fit_canvas_glyph(p: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
    let c = rect.center();
    let st = egui::Stroke::new(1.8, fg);
    let r = 6.8;
    let arm = 3.8;
    for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        let corner = egui::pos2(c.x + sx * r, c.y + sy * r);
        p.line_segment([egui::pos2(corner.x - sx * arm, corner.y), corner], st);
        p.line_segment([corner, egui::pos2(corner.x, corner.y - sy * arm)], st);
    }
}

fn draw_compact_export_button(ui: &mut egui::Ui, size: egui::Vec2) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let bright = if resp.is_pointer_button_down_on() {
            -14i16
        } else if resp.hovered() {
            14
        } else {
            0
        };
        let left_c = shift_color_brightness(egui::Color32::from_rgb(84, 86, 214), bright);
        let right_c = shift_color_brightness(egui::Color32::from_rgb(112, 88, 220), bright);
        let cr = egui::CornerRadius::same(10);
        p.rect_filled(rect, cr, left_c.lerp_to_gamma(right_c, 0.5));
        add_h_gradient_quad(p, rect.shrink(0.5), left_c, right_c);
        p.rect_stroke(
            rect,
            cr,
            egui::Stroke::new(1.0, BUTTON_BORDER_GLOW),
            egui::StrokeKind::Inside,
        );

        let fg = egui::Color32::WHITE;
        let icon_c = egui::pos2(rect.left() + 18.0, rect.center().y);
        let st = egui::Stroke::new(1.7, fg);
        p.line_segment(
            [
                egui::pos2(icon_c.x, icon_c.y + 3.0),
                egui::pos2(icon_c.x, icon_c.y - 5.5),
            ],
            st,
        );
        p.line_segment(
            [
                egui::pos2(icon_c.x - 3.3, icon_c.y - 2.3),
                egui::pos2(icon_c.x, icon_c.y - 5.5),
            ],
            st,
        );
        p.line_segment(
            [
                egui::pos2(icon_c.x + 3.3, icon_c.y - 2.3),
                egui::pos2(icon_c.x, icon_c.y - 5.5),
            ],
            st,
        );
        p.line_segment(
            [
                egui::pos2(icon_c.x - 4.5, icon_c.y + 5.2),
                egui::pos2(icon_c.x + 4.5, icon_c.y + 5.2),
            ],
            st,
        );
        p.text(
            egui::pos2(rect.left() + 30.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "Export",
            egui::FontId::proportional(13.0),
            fg,
        );
    }
    resp
}

fn draw_compact_tool_toggle_button(
    ui: &mut egui::Ui,
    active_tool: ToolKind,
    size: egui::Vec2,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let fill = if resp.hovered() {
            HOVER_FILL
        } else {
            BG_CARD_ALT
        };
        let stroke_col = if active_tool == ToolKind::Eraser {
            ACCENT_VIOLET
        } else {
            BORDER_CARD
        };
        p.rect_filled(rect, 9.0, fill);
        p.rect_stroke(
            rect,
            9.0,
            egui::Stroke::new(1.2, stroke_col),
            egui::StrokeKind::Inside,
        );
        draw_tool_glyph(p, rect, active_tool, TEXT_PRIMARY);
    }
    resp
}

fn draw_file_menu_contents(ui: &mut egui::Ui, state: &mut StudioState, actions: &mut UiActions) {
    if ui.button("Home / Launcher...").clicked() {
        state.view.show_home_screen = true;
        ui.close();
    }
    ui.separator();
    if state.studio_mode == StudioMode::TexturePaint3D {
        if ui.button("Save 3D Texture Project (.3dslop)...").clicked() {
            actions.save_3dslop_dialog = true;
            ui.close();
        }
        if ui.button("Open 3D Texture Project (.3dslop)...").clicked() {
            actions.open_3dslop_dialog = true;
            ui.close();
        }
        if ui.button("New .3dslop from .obj/.fbx...").clicked() {
            actions.new_3dslop_model_dialog = true;
            ui.close();
        }
    } else {
        if ui.button("Save Project (.slop)...").clicked() {
            actions.save_slop_dialog = true;
            ui.close();
        }
        if ui.button("Open Project (.slop)...").clicked() {
            actions.open_slop_dialog = true;
            ui.close();
        }
    }
    if ui.button("Export PNG...").clicked() {
        actions.save_png_dialog = true;
        ui.close();
    }
    if ui.button("Export PSD...").clicked() {
        actions.save_psd_dialog = true;
        ui.close();
    }
    if ui.button("Export Animation...").clicked() {
        state.view.show_export_menu = true;
        state.view.export_menu_anim_open = true;
        ui.close();
    }
    if ui.button("Export Layers (.zip)...").clicked() {
        actions.export_layers_zip_dialog = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Open PSD...").clicked() {
        actions.open_psd_dialog = true;
        ui.close();
    }
    if ui.button("Open Aseprite (.aseprite/.ase)...").clicked() {
        actions.open_aseprite_dialog = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Quick Save PSD").clicked() {
        actions.save_psd = Some(state.readback().psd_path().to_string());
        ui.close();
    }
    if ui.button("Quick Load PSD").clicked() {
        actions.load_psd = Some(state.readback().psd_path().to_string());
        ui.close();
    }
    ui.separator();
    if ui
        .button("Import Brush File (.slopbrush/.abr/.sut/.brush)...")
        .clicked()
    {
        actions.open_brush_dialog = true;
        ui.close();
    }
    if ui.button("Import Procreate Folder...").clicked() {
        actions.open_brush_dir_dialog = true;
        ui.close();
    }
    if ui
        .button("Export Active Brush (.slopbrush/.brush)...")
        .on_hover_text("Export active brush as lossless .slopbrush or Procreate .brush")
        .clicked()
    {
        actions.save_brush_dialog = true;
        ui.close();
    }
    if ui
        .button("Export Brush Pack (.slopbrush/.brushset)...")
        .on_hover_text("Export all loaded brushes into a portable .slopbrush or .brushset archive")
        .clicked()
    {
        actions.save_brush_pack_dialog = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Import 3D Model (.obj/.fbx)...").clicked() {
        actions.open_model_3d_dialog = true;
        ui.close();
    }
    if ui.button("Import Image to Layer...").clicked() {
        actions.open_canvas_image_dialog = true;
        ui.close();
    }
    if ui.button("Open Reference Image...").clicked() {
        actions.open_reference_image_dialog = true;
        ui.close();
    }
}

fn draw_edit_menu_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    overlay: &CanvasOverlay,
    actions: &mut UiActions,
) {
    if ui
        .add_enabled(
            overlay.undo_count > 0,
            egui::Button::new(format!("Undo ({})  Ctrl+Z", overlay.undo_count)),
        )
        .clicked()
    {
        actions.undo = true;
        ui.close();
    }
    if ui
        .add_enabled(
            overlay.redo_count > 0,
            egui::Button::new(format!("Redo ({})  Ctrl+Y", overlay.redo_count)),
        )
        .clicked()
    {
        actions.redo = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Copy  Ctrl+C").clicked() {
        actions.copy_canvas = true;
        ui.close();
    }
    if ui.button("Cut  Ctrl+X").clicked() {
        actions.cut_canvas = true;
        ui.close();
    }
    if ui
        .add_enabled(overlay.has_clipboard, egui::Button::new("Paste  Ctrl+V"))
        .clicked()
    {
        actions.paste_clipboard = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Select All  Ctrl+A").clicked() {
        actions.select_all = true;
        ui.close();
    }
    if ui.button("Invert Selection  Ctrl+Shift+I").clicked() {
        actions.invert_selection = true;
        ui.close();
    }
    if ui.button("Deselect  Ctrl+D").clicked() {
        actions.clear_selection = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Clear Active Layer").clicked() {
        actions.clear_canvas = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Preferences...  Ctrl+,").clicked() {
        state.view.show_preferences_window = true;
        ui.close();
    }
}

fn draw_view_menu_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    compact_ui: bool,
    actions: &mut UiActions,
) {
    if ui.button("Fit Canvas to Window").clicked() {
        actions.reset_view = true;
        ui.close();
    }
    ui.separator();
    ui.checkbox(&mut state.view.show_tools_hud, "Show Tools HUD");
    ui.checkbox(&mut state.view.show_brush_editor, "Show Brush Editor");
    if !compact_ui {
        draw_right_panel_view_submenu(
            ui,
            "Color & Palettes Panel",
            &mut state.view.color_panel_mode,
        );
        draw_right_panel_view_submenu(ui, "Layers Panel", &mut state.view.layers_panel_mode);
    }
    ui.checkbox(&mut state.view.show_timeline_bar, "Show Timeline Bar");
    ui.checkbox(
        &mut state.view.show_rulers_3d_window,
        "Show Rulers & 3D Reference",
    );
    ui.checkbox(
        &mut state.view.show_reference_window,
        "Show Reference Image",
    );
    ui.checkbox(&mut state.view.show_adjustments_window, "Show Adjustments");
    ui.checkbox(
        &mut state.view.show_canvas_bg_window,
        "Show Canvas Background",
    );
    ui.checkbox(&mut state.view.show_collab_window, "Show Collab Panel");
    ui.checkbox(&mut state.view.show_timelapse_window, "Show Timelapse");
    ui.separator();
    let mut m_flag = compact_ui;
    if ui.checkbox(&mut m_flag, "Mobile Compact UI").changed() {
        state.view.mobile_compact_ui = Some(m_flag);
    }
    ui.checkbox(&mut state.view.show_profiler_hud, "Show Profiler HUD");
}

fn draw_options_menu_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    timeline: &mut Timeline,
    actions: &mut UiActions,
) {
    ui.checkbox(&mut state.palm_rejection, "Palm Rejection (Stylus Only)")
        .on_hover_text("When enabled, only stylus touches draw on canvas; finger/palm touches are ignored for drawing.");
    ui.separator();
    ui.checkbox(&mut state.autosave_enabled, "Autosave (Overwrites Self)")
        .on_hover_text(
            "Periodically overwrites the single autosave .slop project file when modified.",
        );
    ui.add_enabled_ui(state.autosave_enabled, |ui| {
        ui.horizontal(|ui| {
            ui.label("Interval:");
            for (label, secs) in [("30s", 30), ("1m", 60), ("2m", 120), ("5m", 300)] {
                if ui
                    .selectable_label(state.autosave_interval_secs == secs, label)
                    .clicked()
                {
                    state.autosave_interval_secs = secs;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.add(
                egui::DragValue::new(&mut state.autosave_interval_secs)
                    .range(15..=1800)
                    .suffix("s")
                    .prefix("Custom: "),
            );
            if ui.small_button("Autosave Now").clicked() {
                actions.autosave_now = true;
                ui.close();
            }
        });
    });
    ui.separator();
    if ui.button("Dry Wet Surface Paint").clicked() {
        actions.dry_paint = true;
        ui.close();
    }
    ui.separator();
    if ui
        .checkbox(&mut timeline.onion_skin.enabled, "Onion Skin")
        .changed()
    {
        actions.sync_anim_frame = true;
    }
    ui.checkbox(&mut state.view.show_onion_settings, "Onion Settings");
    if ui.button("Export Animation...").clicked() {
        state.view.show_export_menu = true;
        state.view.export_menu_anim_open = true;
        ui.close();
    }
    ui.separator();
    if ui.button("Preferences...  Ctrl+,").clicked() {
        state.view.show_preferences_window = true;
        ui.close();
    }
    if ui.button("Home / Launcher...").clicked() {
        state.view.show_home_screen = true;
        ui.close();
    }
    if ui.button("Shortcuts & Controls").clicked() {
        state.view.show_shortcuts_help = true;
        ui.close();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_top_bar(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    timeline: &mut Timeline,
    mesh_3d: &mut Mesh3D,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
    compact_ui: bool,
    actions: &mut UiActions,
) {
    let screen = ui.ctx().content_rect();
    let portrait_non_mobile = is_non_mobile_portrait(screen.width(), screen.height(), compact_ui);
    let tight = compact_ui || portrait_non_mobile;
    let margin = if compact_ui {
        egui::Margin::symmetric(10, 6)
    } else if portrait_non_mobile {
        egui::Margin::symmetric(8, 4)
    } else {
        egui::Margin::symmetric(14, 7)
    };
    let t = active_theme();
    let frame = egui::Frame::new()
        .fill(t.bg_top_bar)
        .stroke(egui::Stroke::new(1.0, t.border_card))
        .inner_margin(margin);

    egui::Panel::top("sloppaint_top_bar")
        .frame(frame)
        .show(ui, |ui| {
            if compact_ui {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let menu_resp =
                        icon_action_button(ui, true, egui::vec2(30.0, 30.0), draw_hamburger_glyph)
                            .on_hover_text(
                                "Studio Menu (File, Edit, View, 3D, Options, Preferences)",
                            );
                    egui::Popup::menu(&menu_resp).show(|ui| {
                        ui.menu_button("File", |ui| {
                            draw_file_menu_contents(ui, state, actions);
                        });
                        ui.menu_button("Edit", |ui| {
                            draw_edit_menu_contents(ui, state, overlay, actions);
                        });
                        ui.menu_button("View", |ui| {
                            draw_view_menu_contents(ui, state, compact_ui, actions);
                        });
                        ui.menu_button("3D", |ui| {
                            draw_3d_submenu_contents(ui, state, mesh_3d, actions);
                        });
                        ui.menu_button("Options", |ui| {
                            draw_options_menu_contents(ui, state, timeline, actions);
                        });
                        ui.separator();
                        if ui.button("Preferences...").clicked() {
                            state.view.show_preferences_window = true;
                            ui.close();
                        }
                        if ui.button("Home / Launcher...").clicked() {
                            state.view.show_home_screen = true;
                            ui.close();
                        }
                        if ui.button("Shortcuts & Controls").clicked() {
                            state.view.show_shortcuts_help = true;
                            ui.close();
                        }
                    });

                    if icon_action_button(
                        ui,
                        overlay.undo_count > 0,
                        egui::vec2(30.0, 30.0),
                        |p, r, fg| draw_undo_redo_glyph(p, r, fg, false),
                    )
                    .on_hover_text("Undo")
                    .clicked()
                    {
                        actions.undo = true;
                    }
                    if icon_action_button(
                        ui,
                        overlay.redo_count > 0,
                        egui::vec2(30.0, 30.0),
                        |p, r, fg| draw_undo_redo_glyph(p, r, fg, true),
                    )
                    .on_hover_text("Redo")
                    .clicked()
                    {
                        actions.redo = true;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if draw_compact_export_button(ui, egui::vec2(82.0, 30.0))
                            .on_hover_text("Export PNG, PSD, or Animation")
                            .clicked()
                        {
                            state.view.show_export_menu = !state.view.show_export_menu;
                        }
                        if icon_action_button(
                            ui,
                            true,
                            egui::vec2(30.0, 30.0),
                            draw_fit_canvas_glyph,
                        )
                        .on_hover_text("Fit Canvas to Window")
                        .clicked()
                        {
                            actions.reset_view = true;
                        }
                        let active_tool = state.readback().active_tool();
                        if draw_compact_tool_toggle_button(ui, active_tool, egui::vec2(34.0, 30.0))
                            .on_hover_text("Toggle Brush / Eraser")
                            .clicked()
                        {
                            let next = if active_tool == ToolKind::Brush {
                                ToolKind::Eraser
                            } else {
                                ToolKind::Brush
                            };
                            actions.set_tool = Some(next);
                        }
                    });
                });
                return;
            }

            if portrait_non_mobile {
                ui.spacing_mut().item_spacing.x = 3.5;
                ui.spacing_mut().button_padding = egui::vec2(5.5, 3.0);
            } else {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.spacing_mut().button_padding = egui::vec2(8.0, 4.0);
            }
            ui.horizontal(|ui| {
                if portrait_non_mobile {
                    ui.label(brand_rich("slop", 15.0).color(t.brand_wordmark));
                    let (star_r, _) =
                        ui.allocate_exact_size(egui::vec2(14.0, 16.0), egui::Sense::hover());
                    draw_brand_star(ui.painter(), star_r.center(), 5.5, STAR_GOLD);
                } else {
                    ui.label(brand_rich("sloppaint", 16.0).color(t.brand_wordmark));
                    let (star_r, _) =
                        ui.allocate_exact_size(egui::vec2(16.0, 18.0), egui::Sense::hover());
                    draw_brand_star(ui.painter(), star_r.center(), 6.0, STAR_GOLD);
                    ui.add_space(6.0);
                }

                ui.menu_button("File", |ui| {
                    draw_file_menu_contents(ui, state, actions);
                });

                ui.menu_button("Edit", |ui| {
                    draw_edit_menu_contents(ui, state, overlay, actions);
                });

                ui.menu_button("View", |ui| {
                    draw_view_menu_contents(ui, state, compact_ui, actions);
                });

                ui.menu_button("3D", |ui| {
                    draw_3d_submenu_contents(ui, state, mesh_3d, actions);
                });

                ui.menu_button(if tight { "Opts" } else { "Options" }, |ui| {
                    draw_options_menu_contents(ui, state, timeline, actions);
                });

                if ui
                    .selectable_label(
                        state.view.show_preferences_window,
                        if tight { "Prefs" } else { "Preferences" },
                    )
                    .on_hover_text(
                        "Open Studio Preferences (Theme, Fit-to-Screen, UI Scale, Input)  Ctrl+,",
                    )
                    .clicked()
                {
                    state.view.show_preferences_window = !state.view.show_preferences_window;
                }

                if portrait_non_mobile {
                    // Compressed portrait non-mobile strip bounded inside remaining width so right actions never collide with left menus.
                    let rem_w = ui.available_width().max(40.0);
                    ui.allocate_ui(egui::vec2(rem_w, 26.0), |ui| {
                        egui::ScrollArea::horizontal()
                            .id_salt("sloppaint_portrait_right_scroll")
                            .scroll_source(egui::scroll_area::ScrollSource::ALL)
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                            )
                            .show(ui, |ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if draw_gradient_button(
                                            ui,
                                            "Export",
                                            egui::vec2(62.0, 24.0),
                                            8,
                                        )
                                        .on_hover_text("Export PNG, PSD, or Animation")
                                        .clicked()
                                        {
                                            state.view.show_export_menu =
                                                !state.view.show_export_menu;
                                        }
                                        if ui
                                            .selectable_label(state.palm_rejection, "Pen")
                                            .on_hover_text("Palm Rejection (stylus only)")
                                            .clicked()
                                        {
                                            state.palm_rejection = !state.palm_rejection;
                                        }
                                        if state.studio_mode == StudioMode::TexturePaint3D {
                                            if ui
                                                .selectable_label(
                                                    state.tex_paint_show_uv_2d,
                                                    "2D UV",
                                                )
                                                .on_hover_text("Toggle 3D Model vs 2D UV Sheet")
                                                .clicked()
                                            {
                                                state.tex_paint_show_uv_2d =
                                                    !state.tex_paint_show_uv_2d;
                                            }
                                            if ui
                                                .small_button("Save3D")
                                                .on_hover_text("Save .3dslop project")
                                                .clicked()
                                            {
                                                actions.save_3dslop_dialog = true;
                                            }
                                            if ui
                                                .small_button("Cam")
                                                .on_hover_text("Reset 3D camera")
                                                .clicked()
                                            {
                                                actions.reset_camera_3d_tex = true;
                                            }
                                            ui.menu_button("3D", |ui| {
                                                draw_3d_submenu_contents(
                                                    ui, state, mesh_3d, actions,
                                                );
                                            });
                                        } else {
                                            if ui
                                                .selectable_label(
                                                    state.view.show_rulers_3d_window,
                                                    "3D",
                                                )
                                                .on_hover_text("3D & Rulers")
                                                .clicked()
                                            {
                                                state.view.show_rulers_3d_window =
                                                    !state.view.show_rulers_3d_window;
                                            }
                                            if ui
                                                .selectable_label(
                                                    state.view.show_timeline_bar,
                                                    "Anim",
                                                )
                                                .on_hover_text("Timeline")
                                                .clicked()
                                            {
                                                state.view.show_timeline_bar =
                                                    !state.view.show_timeline_bar;
                                            }
                                        }
                                        if ui
                                            .small_button("Fit")
                                            .on_hover_text("Fit Canvas")
                                            .clicked()
                                        {
                                            actions.reset_view = true;
                                        }
                                        if icon_action_button(
                                            ui,
                                            overlay.redo_count > 0,
                                            egui::vec2(26.0, 24.0),
                                            |p, r, fg| draw_undo_redo_glyph(p, r, fg, true),
                                        )
                                        .on_hover_text("Redo (Ctrl+Y)")
                                        .clicked()
                                        {
                                            actions.redo = true;
                                        }
                                        if icon_action_button(
                                            ui,
                                            overlay.undo_count > 0,
                                            egui::vec2(26.0, 24.0),
                                            |p, r, fg| draw_undo_redo_glyph(p, r, fg, false),
                                        )
                                        .on_hover_text("Undo (Ctrl+Z)")
                                        .clicked()
                                        {
                                            actions.undo = true;
                                        }
                                        if !selection.is_empty() {
                                            if ui.small_button("Del").clicked() {
                                                actions.delete_selected = true;
                                            }
                                            if ui.small_button("Fill").clicked() {
                                                actions.fill_selection = true;
                                            }
                                        }
                                    },
                                );
                            });
                    });
                } else {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if draw_gradient_button(ui, "Export", egui::vec2(76.0, 26.0), 8)
                            .on_hover_text("Export PNG, PSD, or Animation")
                            .clicked()
                        {
                            state.view.show_export_menu = !state.view.show_export_menu;
                        }
                        if ui
                            .selectable_label(state.palm_rejection, "Palm Rej")
                            .on_hover_text("Toggle Palm Rejection (stylus-only drawing)")
                            .clicked()
                        {
                            state.palm_rejection = !state.palm_rejection;
                        }
                        if state.studio_mode == StudioMode::TexturePaint3D {
                            if ui
                                .small_button("Reset Cam")
                                .on_hover_text("Frame 3D model camera")
                                .clicked()
                            {
                                actions.reset_camera_3d_tex = true;
                            }
                            if ui
                                .selectable_label(state.tex_paint_show_uv_2d, "2D UV")
                                .on_hover_text("Switch between 3D mesh paint and flat 2D UV atlas")
                                .clicked()
                            {
                                state.tex_paint_show_uv_2d = !state.tex_paint_show_uv_2d;
                            }
                            if ui
                                .small_button("Save .3dslop")
                                .on_hover_text("Save 3D texture paint project (.3dslop)")
                                .clicked()
                            {
                                actions.save_3dslop_dialog = true;
                            }
                            if ui
                                .selectable_label(state.view.show_3d_scene_panel, "3D Panel")
                                .on_hover_text("Open floating Parts, Blendshapes, Light & AO panel")
                                .clicked()
                            {
                                state.view.show_3d_scene_panel = !state.view.show_3d_scene_panel;
                            }
                        } else {
                            if ui
                                .selectable_label(state.view.show_rulers_3d_window, "3D/Rulers")
                                .on_hover_text("Toggle Perspective Rulers, Symmetry & 3D Mannequin")
                                .clicked()
                            {
                                state.view.show_rulers_3d_window =
                                    !state.view.show_rulers_3d_window;
                            }
                            if ui
                                .selectable_label(state.view.show_timeline_bar, "Timeline")
                                .on_hover_text("Toggle bottom animation timeline bar")
                                .clicked()
                            {
                                state.view.show_timeline_bar = !state.view.show_timeline_bar;
                            }
                        }
                        if icon_action_button(
                            ui,
                            overlay.redo_count > 0,
                            egui::vec2(28.0, 24.0),
                            |p, r, fg| draw_undo_redo_glyph(p, r, fg, true),
                        )
                        .on_hover_text("Redo (Ctrl+Y)")
                        .clicked()
                        {
                            actions.redo = true;
                        }
                        if icon_action_button(
                            ui,
                            overlay.undo_count > 0,
                            egui::vec2(28.0, 24.0),
                            |p, r, fg| draw_undo_redo_glyph(p, r, fg, false),
                        )
                        .on_hover_text("Undo (Ctrl+Z)")
                        .clicked()
                        {
                            actions.undo = true;
                        }
                        ui.separator();
                        let fit_tip = match state.preferences.fit_mode {
                            FitScreenMode::Full => "Fit canvas edge-to-edge to screen",
                            FitScreenMode::Margin => "Fit canvas to screen with configured margin",
                        };
                        if ui.small_button("Fit").on_hover_text(fit_tip).clicked() {
                            actions.reset_view = true;
                        }
                        if !selection.is_empty() {
                            if ui
                                .small_button("Del Sel")
                                .on_hover_text("Delete selected pixels")
                                .clicked()
                            {
                                actions.delete_selected = true;
                            }
                            if ui
                                .small_button("Fill Sel")
                                .on_hover_text("Fill selection with active pigment")
                                .clicked()
                            {
                                actions.fill_selection = true;
                            }
                        }
                        let collab_label = if let Some(code) = &state.collab.room_code {
                            format!("● {} ({})", code, state.collab.peers.len().max(1))
                        } else {
                            "Collab".to_string()
                        };
                        let collab_btn = ui
                            .selectable_label(state.view.show_collab_window, collab_label)
                            .on_hover_text("Multiplayer / Collab room (6-hex code)");
                        if collab_btn.clicked() {
                            state.view.show_collab_window = !state.view.show_collab_window;
                        }
                        if state.timelapse.recording {
                            let rec_btn = ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("● REC")
                                            .small()
                                            .strong()
                                            .color(egui::Color32::from_rgb(255, 92, 92)),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text(format!(
                                    "Timelapse recording ({} frames) — click to open",
                                    state.timelapse.frame_count
                                ));
                            if rec_btn.clicked() {
                                state.view.show_timelapse_window = true;
                            }
                        }
                        let [dw, dh] = state.readback().document_size();
                        ui.label(
                            egui::RichText::new(format!("{dw}×{dh}"))
                                .small()
                                .color(t.text_muted),
                        );
                    });
                }
            });
        });
}

// ── Left Vertical Floating Pill Dock ─────────────────────────────────────────────────────────────

fn emit_palette_toast(actions: &mut UiActions, toast: Option<String>) {
    if let Some(t) = toast {
        actions.push_toast(t);
    }
}

fn draw_left_tool_dock(ctx: &egui::Context, state: &mut StudioState, actions: &mut UiActions) {
    egui::Area::new(egui::Id::unique("sloppaint_left_dock"))
        .fixed_pos(egui::pos2(14.0, 60.0))
        .show(ctx, |ui| {
            dock_card_frame(6, 8).show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 6.0);
                    let dock_tools = [
                        (ToolKind::Transform, "Transform (Ctrl+T)"),
                        (ToolKind::Brush, "Brush (B)"),
                        (ToolKind::LassoFill, "Lasso Fill (L)"),
                        (ToolKind::Eyedropper, "Eyedropper (I)"),
                        (ToolKind::Eraser, "Eraser (E)"),
                        (ToolKind::Smudge, "Smudge (S)"),
                        (ToolKind::Liquify, "Liquify (Q)"),
                        (ToolKind::BucketFill, "Bucket Fill (G)"),
                        (ToolKind::Blur, "Blur (U)"),
                        (ToolKind::Select, "Select (M)"),
                        (ToolKind::Text, "Text (T)"),
                    ];

                    for (kind, tip) in dock_tools {
                        let active = state.readback().active_tool() == kind;
                        if dock_icon_button(ui, active, |p, rect, fg| {
                            draw_tool_glyph(p, rect, kind, fg);
                        })
                        .on_hover_text(tip)
                        .clicked()
                        {
                            actions.set_tool = Some(kind);
                        }
                    }

                    ui.add_space(2.0);
                    ui.separator();
                    ui.add_space(2.0);

                    if dock_icon_button(ui, state.view.show_tools_hud, |p, r, fg| {
                        p.rect_stroke(
                            r.shrink(9.0),
                            2.0,
                            egui::Stroke::new(1.5, fg),
                            egui::StrokeKind::Inside,
                        );
                        p.line_segment(
                            [
                                egui::pos2(r.center().x - 5.0, r.center().y),
                                egui::pos2(r.center().x + 5.0, r.center().y),
                            ],
                            egui::Stroke::new(1.5, fg),
                        );
                    })
                    .on_hover_text("Toggle Tools mini-HUD")
                    .clicked()
                    {
                        state.view.show_tools_hud = !state.view.show_tools_hud;
                    }

                    if dock_icon_button(ui, state.view.show_brush_editor, |p, r, fg| {
                        let c = r.center();
                        let wave: Vec<egui::Pos2> = (0..=8)
                            .map(|i| {
                                let t = i as f32 / 8.0;
                                egui::pos2(c.x - 8.0 + t * 16.0, c.y - (t * TAU).sin() * 4.5)
                            })
                            .collect();
                        p.add(egui::Shape::line(wave, egui::Stroke::new(2.0, fg)));
                    })
                    .on_hover_text("Toggle Brush Editor")
                    .clicked()
                    {
                        state.view.show_brush_editor = !state.view.show_brush_editor;
                    }

                    if dock_icon_button(ui, state.view.show_adjustments_window, |p, r, fg| {
                        draw_gear_glyph(p, r, fg);
                    })
                    .on_hover_text("Toggle Adjustments & Filters")
                    .clicked()
                    {
                        state.view.show_adjustments_window = !state.view.show_adjustments_window;
                    }
                });
            });
        });
}

fn dock_icon_button(
    ui: &mut egui::Ui,
    active: bool,
    draw_glyph: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let size = egui::vec2(34.0, 34.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let t = active_theme();
        let p = ui.painter();
        if active {
            p.rect_filled(rect, 9.0, t.accent_bright);
            add_h_gradient_quad(p, rect.shrink(1.0), t.accent_bright, t.accent_deep);
            p.rect_stroke(
                rect,
                9.0,
                egui::Stroke::new(1.0, DOCK_ACTIVE_BORDER),
                egui::StrokeKind::Inside,
            );
        } else if resp.hovered() {
            p.rect_filled(rect, 9.0, t.hover_fill);
        }
        let fg = if active {
            t.ink_on_accent
        } else if resp.hovered() {
            egui::Color32::WHITE
        } else {
            t.text_primary
        };
        draw_glyph(p, rect, fg);
    }
    resp
}

fn draw_tool_glyph(p: &egui::Painter, rect: egui::Rect, kind: ToolKind, fg: egui::Color32) {
    let c = rect.center();
    let s = egui::Stroke::new(1.8, fg);
    match kind {
        ToolKind::Transform => {
            // Filled crisp slanted pointer arrow matching mockup aesthetic.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 4.5, c.y - 7.5),
                    egui::pos2(c.x + 5.5, c.y + 1.5),
                    egui::pos2(c.x + 0.5, c.y + 2.2),
                    egui::pos2(c.x - 3.5, c.y + 6.5),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.line_segment(
                [
                    egui::pos2(c.x - 0.2, c.y + 2.2),
                    egui::pos2(c.x + 3.0, c.y + 7.8),
                ],
                egui::Stroke::new(2.2, fg),
            );
        }
        ToolKind::Brush => {
            // Chunky angled filled brush handle + rounded teardrop bristle tip.
            p.line_segment(
                [
                    egui::pos2(c.x - 2.2, c.y + 2.2),
                    egui::pos2(c.x + 6.8, c.y - 6.8),
                ],
                egui::Stroke::new(3.2, fg),
            );
            p.circle_filled(egui::pos2(c.x + 6.8, c.y - 6.8), 1.4, fg);
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 1.5, c.y - 0.5),
                    egui::pos2(c.x + 0.8, c.y + 1.8),
                    egui::pos2(c.x - 4.0, c.y + 6.5),
                    egui::pos2(c.x - 7.5, c.y + 7.2),
                    egui::pos2(c.x - 6.5, c.y + 3.5),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        ToolKind::LassoFill => {
            p.add(egui::Shape::closed_line(
                vec![
                    egui::pos2(c.x - 6.5, c.y - 1.8),
                    egui::pos2(c.x - 1.5, c.y - 6.8),
                    egui::pos2(c.x + 6.5, c.y - 2.5),
                    egui::pos2(c.x + 4.8, c.y + 4.5),
                    egui::pos2(c.x - 2.8, c.y + 5.2),
                ],
                egui::Stroke::new(2.0, fg),
            ));
            p.circle_filled(egui::pos2(c.x - 2.5, c.y + 7.2), 2.1, fg);
        }
        ToolKind::Eyedropper => {
            // Filled pipette dropper silhouette: tapered needle + collar bar + plump bulb.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 7.2, c.y + 7.0),
                    egui::pos2(c.x - 4.8, c.y + 1.5),
                    egui::pos2(c.x + 2.2, c.y - 3.2),
                    egui::pos2(c.x + 3.5, c.y - 1.8),
                    egui::pos2(c.x - 1.8, c.y + 5.0),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.line_segment(
                [
                    egui::pos2(c.x - 0.2, c.y - 4.8),
                    egui::pos2(c.x + 4.8, c.y + 0.2),
                ],
                egui::Stroke::new(2.2, fg),
            );
            p.circle_filled(egui::pos2(c.x + 4.8, c.y - 4.8), 3.1, fg);
        }
        ToolKind::Eraser => {
            // Chunky tilted two-tone filled eraser block matching #2 in mockup.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 7.2, c.y + 2.4),
                    egui::pos2(c.x + 1.2, c.y - 6.0),
                    egui::pos2(c.x + 7.0, c.y - 0.2),
                    egui::pos2(c.x - 1.4, c.y + 7.2),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.line_segment(
                [
                    egui::pos2(c.x - 3.5, c.y + 4.8),
                    egui::pos2(c.x + 4.8, c.y + 4.8),
                ],
                egui::Stroke::new(1.8, fg),
            );
        }
        ToolKind::Smudge => {
            // Smooth S-curve fingertip smudge + two tapered trail dots.
            let curve = vec![
                egui::pos2(c.x - 6.5, c.y + 5.5),
                egui::pos2(c.x - 2.0, c.y - 2.5),
                egui::pos2(c.x + 1.8, c.y + 2.5),
                egui::pos2(c.x + 5.5, c.y - 4.5),
            ];
            p.add(egui::Shape::line(curve, egui::Stroke::new(2.4, fg)));
            p.circle_filled(egui::pos2(c.x + 5.6, c.y - 4.6), 2.3, fg);
        }
        ToolKind::Liquify => {
            // Glossy multi-lobed liquid puddle + splash droplet.
            let pool_pts: Vec<egui::Pos2> = (0..24)
                .map(|i| {
                    let a = (i as f32 / 24.0) * TAU;
                    egui::pos2(c.x - 0.5 + a.cos() * 6.2, c.y + 3.2 + a.sin() * 2.8)
                })
                .collect();
            p.add(egui::Shape::convex_polygon(
                pool_pts,
                fg,
                egui::Stroke::NONE,
            ));
            p.circle_filled(egui::pos2(c.x - 4.5, c.y + 2.8), 2.5, fg);
            p.circle_filled(egui::pos2(c.x + 3.8, c.y + 2.0), 2.4, fg);
            p.circle_filled(egui::pos2(c.x + 0.2, c.y + 1.0), 2.1, fg);
            // Tiny separate droplet above right.
            p.circle_filled(egui::pos2(c.x + 5.6, c.y - 3.6), 1.4, fg);
            // Subtle glossy specular crescent inside the puddle.
            let sheen = vec![
                egui::pos2(c.x - 4.0, c.y + 2.5),
                egui::pos2(c.x - 1.6, c.y + 1.9),
                egui::pos2(c.x + 1.2, c.y + 2.1),
            ];
            p.add(egui::Shape::line(sheen, egui::Stroke::new(1.3, BG_WELL)));
        }
        ToolKind::BucketFill => {
            // Tilted filled paint bucket + cozy droplet matching #4 in mockup.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 6.8, c.y - 0.2),
                    egui::pos2(c.x - 0.2, c.y - 6.4),
                    egui::pos2(c.x + 5.4, c.y - 0.6),
                    egui::pos2(c.x - 1.2, c.y + 5.6),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.circle_stroke(egui::pos2(c.x - 0.4, c.y - 5.2), 2.8, s);
            p.circle_filled(egui::pos2(c.x + 5.6, c.y + 5.2), 2.2, fg);
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x + 5.6, c.y + 1.2),
                    egui::pos2(c.x + 7.5, c.y + 5.2),
                    egui::pos2(c.x + 3.7, c.y + 5.2),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        ToolKind::Blur => {
            // Filled smooth waterdrop matching soft blur silhouette.
            p.circle_filled(egui::pos2(c.x, c.y + 2.4), 4.8, fg);
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x, c.y - 7.0),
                    egui::pos2(c.x + 4.6, c.y + 1.8),
                    egui::pos2(c.x - 4.6, c.y + 1.8),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        ToolKind::Select => {
            // Dashed rounded square matching #3 in mockup.
            let half = 6.2;
            let len = 3.2;
            let ds = egui::Stroke::new(2.0, fg);
            for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let cx = c.x + sx * half;
                let cy = c.y + sy * half;
                p.line_segment([egui::pos2(cx, cy), egui::pos2(cx - sx * len, cy)], ds);
                p.line_segment([egui::pos2(cx, cy), egui::pos2(cx, cy - sy * len)], ds);
            }
        }
        ToolKind::Text => {
            // D.1 stub: simple "T" glyph; the interactive text tool UI lands in D.2.
            p.line_segment(
                [
                    egui::pos2(c.x - 5.0, c.y - 5.5),
                    egui::pos2(c.x + 5.0, c.y - 5.5),
                ],
                s,
            );
            p.line_segment([egui::pos2(c.x, c.y - 5.5), egui::pos2(c.x, c.y + 6.0)], s);
        }
    }
}

// ── Right Column: Color Wheel Card & Layers Card ─────────────────────────────────────────────────

fn draw_right_panel_view_submenu(ui: &mut egui::Ui, label: &str, mode: &mut RightPanelMode) {
    ui.menu_button(label, |ui| {
        if ui
            .selectable_label(*mode == RightPanelMode::Docked, "Docked (Right Column)")
            .clicked()
        {
            *mode = RightPanelMode::Docked;
            ui.close();
        }
        if ui
            .selectable_label(*mode == RightPanelMode::Floating, "Floating Window")
            .clicked()
        {
            *mode = RightPanelMode::Floating;
            ui.close();
        }
        if ui
            .selectable_label(*mode == RightPanelMode::Collapsed, "Collapsed (Edge Dock)")
            .clicked()
        {
            *mode = RightPanelMode::Collapsed;
            ui.close();
        }
    });
}

fn panel_chrome_icon_button(
    ui: &mut egui::Ui,
    tip: &str,
    draw_glyph: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let size = egui::vec2(18.0, 18.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if resp.hovered() {
            p.rect_filled(rect, 4.0, HOVER_FILL);
            p.rect_stroke(
                rect,
                4.0,
                egui::Stroke::new(1.0, BORDER_CARD),
                egui::StrokeKind::Inside,
            );
        }
        let fg = if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        draw_glyph(p, rect, fg);
    }
    resp.on_hover_text(tip)
}

fn draw_panel_dock_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let inner = r.shrink(3.5);
    p.rect_stroke(
        inner,
        1.5,
        egui::Stroke::new(1.2, fg),
        egui::StrokeKind::Inside,
    );
    let bar = egui::Rect::from_min_max(
        egui::pos2(inner.right() - 4.0, inner.top() + 1.0),
        egui::pos2(inner.right() - 1.0, inner.bottom() - 1.0),
    );
    p.rect_filled(bar, 0.5, fg);
}

fn draw_panel_float_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let back = egui::Rect::from_min_size(r.min + egui::vec2(3.5, 5.5), egui::vec2(7.5, 7.5));
    let front = egui::Rect::from_min_size(r.min + egui::vec2(6.5, 3.5), egui::vec2(7.5, 7.5));
    p.rect_stroke(
        back,
        1.0,
        egui::Stroke::new(1.1, fg),
        egui::StrokeKind::Inside,
    );
    p.rect_filled(front, 1.0, BG_WELL);
    p.rect_stroke(
        front,
        1.0,
        egui::Stroke::new(1.2, fg),
        egui::StrokeKind::Inside,
    );
}

fn draw_panel_collapse_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let c = r.center();
    p.line_segment(
        [egui::pos2(c.x - 3.5, c.y - 3.5), egui::pos2(c.x, c.y)],
        egui::Stroke::new(1.4, fg),
    );
    p.line_segment(
        [egui::pos2(c.x, c.y), egui::pos2(c.x - 3.5, c.y + 3.5)],
        egui::Stroke::new(1.4, fg),
    );
    p.line_segment(
        [
            egui::pos2(c.x + 3.0, c.y - 4.0),
            egui::pos2(c.x + 3.0, c.y + 4.0),
        ],
        egui::Stroke::new(1.4, fg),
    );
}

fn draw_color_dock_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let c = r.center();
    p.circle_stroke(c, 7.0, egui::Stroke::new(1.8, fg));
    p.circle_filled(c, 2.4, fg);
}

fn draw_layers_dock_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let c = r.center();
    for dy in [-3.5f32, 0.0, 3.5] {
        let pts = vec![
            egui::pos2(c.x, c.y + dy - 2.5),
            egui::pos2(c.x + 7.0, c.y + dy),
            egui::pos2(c.x, c.y + dy + 2.5),
            egui::pos2(c.x - 7.0, c.y + dy),
        ];
        p.add(egui::Shape::closed_line(pts, egui::Stroke::new(1.3, fg)));
    }
}

/// Draws Dock / Float / Collapse header controls in `right_to_left` layout.
fn draw_right_panel_mode_controls(ui: &mut egui::Ui, mode: &mut RightPanelMode, panel_label: &str) {
    if panel_chrome_icon_button(
        ui,
        &format!("Collapse {panel_label} into right-edge dock"),
        draw_panel_collapse_glyph,
    )
    .clicked()
    {
        *mode = RightPanelMode::Collapsed;
        return;
    }
    match *mode {
        RightPanelMode::Docked => {
            if panel_chrome_icon_button(
                ui,
                &format!("Undock {panel_label} into floating window"),
                draw_panel_float_glyph,
            )
            .clicked()
            {
                *mode = RightPanelMode::Floating;
            }
        }
        RightPanelMode::Floating => {
            if panel_chrome_icon_button(
                ui,
                &format!("Dock {panel_label} into right column"),
                draw_panel_dock_glyph,
            )
            .clicked()
            {
                *mode = RightPanelMode::Docked;
            }
        }
        RightPanelMode::Collapsed => {}
    }
}

fn draw_collapsed_rail_entry(
    ui: &mut egui::Ui,
    mode: &mut RightPanelMode,
    label: &str,
    glyph: fn(&egui::Painter, egui::Rect, egui::Color32),
) {
    let resp = dock_icon_button(ui, false, glyph).on_hover_text(format!(
        "Dock {label} into right column (right-click to float)"
    ));
    if resp.clicked() {
        *mode = RightPanelMode::Docked;
    } else if resp.secondary_clicked() {
        *mode = RightPanelMode::Floating;
    }
    if panel_chrome_icon_button(ui, &format!("Float {label} window"), draw_panel_float_glyph)
        .clicked()
    {
        *mode = RightPanelMode::Floating;
    }
}

fn draw_right_dock_rail(ctx: &egui::Context, state: &mut StudioState) {
    egui::Area::new(egui::Id::unique("sloppaint_right_dock_rail"))
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-10.0, 46.0))
        .show(ctx, |ui| {
            dock_card_frame(5, 7).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 4.0);
                    if state.view.color_panel_mode == RightPanelMode::Collapsed {
                        draw_collapsed_rail_entry(
                            ui,
                            &mut state.view.color_panel_mode,
                            "Color & Palettes",
                            draw_color_dock_glyph,
                        );
                    }
                    if state.view.color_panel_mode == RightPanelMode::Collapsed
                        && state.view.layers_panel_mode == RightPanelMode::Collapsed
                    {
                        ui.separator();
                    }
                    if state.view.layers_panel_mode == RightPanelMode::Collapsed {
                        draw_collapsed_rail_entry(
                            ui,
                            &mut state.view.layers_panel_mode,
                            "Layers",
                            draw_layers_dock_glyph,
                        );
                    }
                });
            });
        });
}

fn draw_right_panels(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let bottom_reserved =
        if state.view.show_timeline_bar && state.studio_mode == StudioMode::Canvas2D {
            176.0
        } else {
            14.0
        };
    let max_h = (screen.height() - 56.0 - bottom_reserved).max(260.0);
    let compact_right = max_h < 680.0;

    let any_collapsed = state.view.color_panel_mode == RightPanelMode::Collapsed
        || state.view.layers_panel_mode == RightPanelMode::Collapsed;
    let any_docked = state.view.color_panel_mode == RightPanelMode::Docked
        || state.view.layers_panel_mode == RightPanelMode::Docked;

    if any_collapsed {
        draw_right_dock_rail(ctx, state);
    }

    if any_docked {
        let dock_offset_x = if any_collapsed { -62.0 } else { -10.0 };
        egui::Area::new(egui::Id::unique("sloppaint_right_column"))
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(dock_offset_x, 48.0))
            .show(ctx, |ui| {
                ui.set_max_width(256.0);
                ui.set_max_height(max_h);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing =
                        egui::vec2(0.0, if compact_right { 6.0 } else { 9.0 });
                    if state.view.color_panel_mode == RightPanelMode::Docked {
                        draw_color_card_ex(ui, state, actions, true);
                    }
                    if state.view.layers_panel_mode == RightPanelMode::Docked {
                        let layers_scroll_max =
                            if state.view.color_panel_mode == RightPanelMode::Docked {
                                (max_h - 395.0).clamp(72.0, 148.0)
                            } else {
                                (max_h - 150.0).clamp(110.0, 420.0)
                            };
                        draw_layers_card_sized_ex(ui, state, doc, actions, layers_scroll_max, true);
                    }
                });
            });
    }

    if state.view.color_panel_mode == RightPanelMode::Floating {
        let default_x = (screen.width() - 486.0).max(76.0);
        let mut open = true;
        studio_window(
            ctx,
            StudioWindowSpec {
                title: "Color & Palettes",
                width: 256.0,
                max_width: 264.0,
                default_pos: Some([default_x, 56.0]),
                resizable: false,
                scroll_salt_and_height: None,
            },
            Some(&mut open),
            |ui| {
                draw_color_card_contents(ui, state, actions, true);
            },
        );
        if !open {
            state.view.color_panel_mode = RightPanelMode::Collapsed;
        }
    }

    if state.view.layers_panel_mode == RightPanelMode::Floating {
        let default_x = (screen.width() - 486.0).max(76.0);
        let default_y = if state.view.color_panel_mode == RightPanelMode::Floating {
            450.0f32.min((screen.height() - 280.0).max(96.0))
        } else {
            56.0
        };
        let mut open = true;
        studio_window(
            ctx,
            StudioWindowSpec {
                title: "Layers",
                width: 256.0,
                max_width: 264.0,
                default_pos: Some([default_x, default_y]),
                resizable: false,
                scroll_salt_and_height: None,
            },
            Some(&mut open),
            |ui| {
                draw_layers_card_contents(ui, state, doc, actions, 210.0, true);
            },
        );
        if !open {
            state.view.layers_panel_mode = RightPanelMode::Collapsed;
        }
    }
}

fn draw_color_card(ui: &mut egui::Ui, state: &mut StudioState, actions: &mut UiActions) {
    draw_color_card_ex(ui, state, actions, false);
}

fn draw_color_card_ex(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    actions: &mut UiActions,
    allow_dock_controls: bool,
) {
    glass_card_frame()
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            draw_color_card_contents(ui, state, actions, allow_dock_controls);
        });
}

fn draw_color_card_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    actions: &mut UiActions,
    allow_dock_controls: bool,
) {
    let card_w = ui.available_width().clamp(212.0, 240.0);
    ui.set_width(card_w);
    ui.spacing_mut().item_spacing.y = 2.5;
    ui.horizontal(|ui| {
        ui.selectable_value(
            &mut state.view.color_panel_tab,
            ColorPanelTab::Colors,
            "Colors",
        );
        ui.selectable_value(
            &mut state.view.color_panel_tab,
            ColorPanelTab::Palettes,
            "Palettes",
        );
        if allow_dock_controls {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                draw_right_panel_mode_controls(
                    ui,
                    &mut state.view.color_panel_mode,
                    "Color & Palettes",
                );
            });
        } else if state.view.color_panel_tab == ColorPanelTab::Colors {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.selectable_value(&mut state.picker.mode, MixMode::Oklab, "Lab");
                ui.selectable_value(&mut state.picker.mode, MixMode::Pigment, "KM");
            });
        }
    });

    if state.view.color_panel_tab == ColorPanelTab::Palettes {
        draw_palettes_contents(ui, state, false, actions);
        return;
    }

    if allow_dock_controls {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Mix").small().color(TEXT_MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.selectable_value(&mut state.picker.mode, MixMode::Oklab, "Lab");
                ui.selectable_value(&mut state.picker.mode, MixMode::Pigment, "KM");
            });
        });
    }

    // Active edited swatch (Primary or Secondary).
    let target_swatch = if state.palettes.edit_secondary_swatch {
        &mut state.picker.secondary
    } else {
        &mut state.picker.primary
    };
    let [mut h, mut s, mut v] = linear_to_hsv(*target_swatch);
    let hsv_id = ui.make_persistent_id("sloppaint_hsv_cache");
    // Keep hue & saturation stable when V==0 or S==0 by caching in egui temp data.
    let (cached_h, cached_s): (f32, f32) = ui.ctx().data(|d| d.get_temp(hsv_id).unwrap_or((h, s)));
    if s < 0.002 {
        h = cached_h;
    }
    if v < 0.002 {
        h = cached_h;
        s = cached_s;
    }

    let wheel_changed = draw_color_wheel_triangle(ui, &mut h, &mut s, &mut v);
    let mut hsb_changed = wheel_changed;

    hsb_changed |= draw_hue_gradient_slider(ui, "Hue", &mut h);
    hsb_changed |= draw_sat_gradient_slider(ui, "Saturation", h, &mut s, v);
    hsb_changed |= draw_val_gradient_slider(ui, "Brightness", h, s, &mut v);

    ui.ctx().data_mut(|d| d.insert_temp(hsv_id, (h, s)));

    if hsb_changed {
        let updated = hsv_to_linear(h, s, v);
        if state.palettes.edit_secondary_swatch {
            state.picker.secondary = updated;
        } else {
            state.picker.primary = updated;
        }
    }

    ui.add_space(2.0);
    // Header row: Segmented Pigment Picker + Primary/Secondary swap circles.
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("{} Segment Picker", state.picker.steps))
                .small()
                .color(TEXT_MUTED),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let sec_u8 = state.picker.secondary.to_srgb_u8();
            let pri_u8 = state.picker.primary.to_srgb_u8();
            if swatch_dot_button(
                ui,
                egui::Color32::from_rgb(sec_u8[0], sec_u8[1], sec_u8[2]),
                state.palettes.edit_secondary_swatch,
            )
            .on_hover_text("Click to edit Secondary swatch")
            .clicked()
            {
                state.palettes.edit_secondary_swatch = true;
            }
            if ui
                .small_button("<>")
                .on_hover_text("Swap Primary/Secondary")
                .clicked()
            {
                state.picker.swap_swatches();
            }
            if swatch_dot_button(
                ui,
                egui::Color32::from_rgb(pri_u8[0], pri_u8[1], pri_u8[2]),
                !state.palettes.edit_secondary_swatch,
            )
            .on_hover_text("Click to edit Primary swatch")
            .clicked()
            {
                state.palettes.edit_secondary_swatch = false;
            }
        });
    });

    // Rounded segmented Kubelka-Munk strip.
    let strip = state.picker.generate_bridge_strip();
    let count = strip.len().max(1);
    let strip_w = ui.available_width();
    let (strip_rect, strip_resp) =
        ui.allocate_exact_size(egui::vec2(strip_w, 17.0), egui::Sense::click_and_drag());
    if ui.is_rect_visible(strip_rect) {
        let p = ui.painter();
        p.rect_filled(strip_rect, 6.0, BG_WELL);
        let seg_w = strip_w / count as f32;
        for (i, swatch) in strip.iter().enumerate() {
            let t = if count > 1 {
                i as f32 / (count - 1) as f32
            } else {
                0.5
            };
            let [r, g, b, _] = swatch.to_srgb_u8();
            let col = egui::Color32::from_rgb(r, g, b);
            let x0 = strip_rect.left() + seg_w * i as f32;
            let seg_rect = egui::Rect::from_min_max(
                egui::pos2(x0, strip_rect.top()),
                egui::pos2(x0 + seg_w, strip_rect.bottom()),
            );
            let cr = if i == 0 {
                egui::CornerRadius {
                    nw: 6,
                    sw: 6,
                    ne: 0,
                    se: 0,
                }
            } else if i + 1 == count {
                egui::CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: 6,
                    se: 6,
                }
            } else {
                egui::CornerRadius::ZERO
            };
            p.rect_filled(seg_rect, cr, col);
            let selected = (state.picker.bridge_t - t).abs() <= (0.5 / count as f32);
            if selected {
                p.rect_stroke(
                    seg_rect.shrink(1.0),
                    3.0,
                    egui::Stroke::new(2.0, egui::Color32::WHITE),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
    if (strip_resp.clicked() || strip_resp.dragged())
        && let Some(ptr) = strip_resp.interact_pointer_pos()
    {
        let norm = ((ptr.x - strip_rect.left()) / strip_w).clamp(0.0, 1.0);
        let snapped = if count > 1 {
            (norm * (count - 1) as f32).round() / (count - 1) as f32
        } else {
            0.5
        };
        state.picker.set_bridge_t(snapped);
    }

    let [pr, pg, pb, _] = state.picker.picked_color().to_srgb_u8();
    ui.horizontal(|ui| {
        ui.monospace(egui::RichText::new(format!("#{pr:02X}{pg:02X}{pb:02X}")).small());
        let mut t = state.picker.bridge_t;
        if ui
            .add(egui::Slider::new(&mut t, 0.0..=1.0).show_value(false))
            .on_hover_text("Smooth bridge mix")
            .changed()
        {
            state.picker.set_bridge_t(t);
        }
        if ui
            .small_button("50%")
            .on_hover_text("Snap bridge mix to the exact 50/50 midpoint")
            .clicked()
        {
            state.picker.snap_exact_midpoint();
        }
    });
}

fn swatch_dot_button(ui: &mut egui::Ui, color: egui::Color32, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.circle_filled(rect.center(), 7.0, color);
        if selected {
            p.circle_stroke(
                rect.center(),
                7.5,
                egui::Stroke::new(1.8, egui::Color32::WHITE),
            );
        } else {
            p.circle_stroke(rect.center(), 7.0, egui::Stroke::new(1.0, BORDER_CARD));
        }
    }
    resp
}

fn draw_palettes_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    compact_ui: bool,
    actions: &mut UiActions,
) {
    state.palettes.ensure_valid_index();
    let pal_count = state.palettes.decks.len();
    let active_idx = state.palettes.active;

    // Palette selector + New / Duplicate / Delete controls.
    ui.horizontal(|ui| {
        let cur_label = state
            .palettes
            .decks
            .get(active_idx)
            .map(|p| format!("{} ({}/{})", p.name, p.colors.len(), MAX_PALETTE_COLORS))
            .unwrap_or_else(|| "Palette".to_string());
        egui::ComboBox::from_id_salt("palette_selector_combo")
            .selected_text(cur_label)
            .width((ui.available_width() - 96.0).max(88.0))
            .show_ui(ui, |ui| {
                for idx in 0..pal_count {
                    let text = format!(
                        "{} ({}/{})",
                        state.palettes.decks[idx].name,
                        state.palettes.decks[idx].colors.len(),
                        MAX_PALETTE_COLORS
                    );
                    if ui
                        .selectable_value(&mut state.palettes.active, idx, text)
                        .clicked()
                    {
                        state.palettes.grad_anchor = None;
                        state.palettes.selected_slot = None;
                    }
                }
            });
        if ui
            .small_button("+New")
            .on_hover_text("Create new palette")
            .clicked()
        {
            state.palettes.create_new(&state.picker);
            actions.palettes_changed = true;
        }
        if ui
            .small_button("Dup")
            .on_hover_text("Duplicate active palette")
            .clicked()
        {
            let _ = state.palettes.duplicate_active();
            actions.palettes_changed = true;
        }
        if pal_count > 1
            && ui
                .small_button("Del")
                .on_hover_text("Delete active palette")
                .clicked()
        {
            let _ = state.palettes.delete_active();
            actions.palettes_changed = true;
        }
    });

    // Palette name editor + Mix mode & +Add color controls.
    ui.horizontal(|ui| {
        if let Some(pal) = state.palettes.decks.get_mut(state.palettes.active) {
            let name_edit = ui.add(
                egui::TextEdit::singleline(&mut pal.name)
                    .desired_width((ui.available_width() - 122.0).max(70.0))
                    .hint_text("Palette name"),
            );
            if name_edit.changed() {
                actions.palettes_changed = true;
            }
        }
        let can_add = state
            .palettes
            .decks
            .get(state.palettes.active)
            .is_some_and(|p| p.colors.len() < MAX_PALETTE_COLORS);
        if ui
            .add_enabled(can_add, egui::Button::new("+Add").small())
            .on_hover_text("Append active color (max 40)")
            .clicked()
        {
            let (idx, toast) = state.palettes.add_color(&state.picker);
            emit_palette_toast(actions, toast);
            if idx.is_some() {
                actions.palettes_changed = true;
            }
        }
        ui.selectable_value(&mut state.picker.mode, MixMode::Pigment, "KM")
            .on_hover_text("Kubelka-Munk pigment gradient");
        ui.selectable_value(&mut state.picker.mode, MixMode::Oklab, "Lab")
            .on_hover_text("Perceptual Oklab gradient");
    });

    if let Some((anchor_pal, anchor_slot)) = state.palettes.grad_anchor
        && anchor_pal == state.palettes.active
    {
        ui.horizontal(|ui| {
            ui.small(
                egui::RichText::new(format!(
                    "Gradient from slot {} — double-tap 2nd tile",
                    anchor_slot + 1
                ))
                .color(GOLD_HILIGHT),
            );
            if ui.small_button("Cancel").clicked() {
                state.palettes.grad_anchor = None;
            }
        });
    } else {
        ui.small(
            egui::RichText::new(
                "Click: Grab • Hold: Replace • 2x Click: Blend • Right-Click: Menu",
            )
            .color(TEXT_MUTED),
        );
    }

    ui.add_space(4.0);

    // Track pointer hold for long-press replacement cleanly without conflicting with short press or double tap.
    let hold_id = egui::Id::unique("sloppaint_palette_hold");
    let mut hold_state: Option<(usize, usize, f64, bool)> = ui.ctx().data(|d| d.get_temp(hold_id));
    let now = ui.ctx().input(|i| i.time);
    let pointer_down = ui.ctx().input(|i| i.pointer.primary_down());
    if !pointer_down {
        hold_state = None;
    }

    let cols: usize = 8;
    let gap = if compact_ui { 4.0 } else { 3.0 };
    let avail_w = ui.available_width().max(176.0);
    let tile_size = if compact_ui {
        ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).clamp(20.0, 32.0)
    } else {
        ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).clamp(17.0, 23.0)
    };

    let active_pal_idx = state.palettes.active;
    let colors_snapshot: Vec<[u8; 4]> = state
        .palettes
        .decks
        .get(active_pal_idx)
        .map(|p| p.colors.clone())
        .unwrap_or_default();
    let total_tiles = colors_snapshot.len();
    let show_plus = total_tiles < MAX_PALETTE_COLORS;
    let grid_items = total_tiles + usize::from(show_plus);
    let rows = grid_items.div_ceil(cols);

    let mut grab_slot: Option<usize> = None;
    let mut replace_slot: Option<usize> = None;
    let mut double_tap_slot: Option<usize> = None;
    let mut open_context: Option<(Option<usize>, [f32; 2])> = None;
    let mut append_new = false;

    egui::ScrollArea::vertical()
        .id_salt("sloppaint_palette_grid_scroll")
        .max_height(if compact_ui { 200.0 } else { 118.0 })
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show(ui, |ui| {
    for r in 0..rows {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
            for c in 0..cols {
                let idx = r * cols + c;
                if idx >= grid_items {
                    break;
                }
                if idx < total_tiles {
                    let [cr, cg, cb, ca] = colors_snapshot[idx];
                    let swatch_col = egui::Color32::from_rgba_unmultiplied(cr, cg, cb, ca);
                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(tile_size, tile_size),
                        egui::Sense::click(),
                    );
                    let is_anchor = state.palettes.grad_anchor == Some((active_pal_idx, idx));
                    let is_selected = state.palettes.selected_slot == Some(idx);

                    if ui.is_rect_visible(rect) {
                        let p = ui.painter();
                        p.rect_filled(rect, 4.0, swatch_col);
                        if is_anchor {
                            p.rect_stroke(
                                rect,
                                4.0,
                                egui::Stroke::new(2.2, GOLD_STROKE),
                                egui::StrokeKind::Inside,
                            );
                        } else if is_selected {
                            p.rect_stroke(
                                rect,
                                4.0,
                                egui::Stroke::new(1.8, egui::Color32::WHITE),
                                egui::StrokeKind::Inside,
                            );
                        } else {
                            p.rect_stroke(
                                rect,
                                4.0,
                                egui::Stroke::new(1.0, BORDER_CARD),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }

                    let resp = resp.on_hover_text(format!(
                        "#{cr:02X}{cg:02X}{cb:02X} • Click: Grab • 2x Click: Gradient • Right-Click: Menu"
                    ));

                    let mut suppress_click = false;
                    if resp.is_pointer_button_down_on() {
                        match hold_state {
                            Some((h_pal, h_idx, t0, fired))
                                if h_pal == active_pal_idx && h_idx == idx =>
                            {
                                if !fired && now - t0 >= 0.45 {
                                    replace_slot = Some(idx);
                                    hold_state = Some((h_pal, h_idx, t0, true));
                                    suppress_click = true;
                                } else {
                                    if fired {
                                        suppress_click = true;
                                    }
                                    ui.ctx().request_repaint_after(
                                        std::time::Duration::from_millis(55),
                                    );
                                }
                            }
                            _ => {
                                hold_state = Some((active_pal_idx, idx, now, false));
                                ui.ctx().request_repaint_after(
                                    std::time::Duration::from_millis(55),
                                );
                            }
                        }
                    } else if let Some((h_pal, h_idx, _t0, fired)) = hold_state
                        && h_pal == active_pal_idx
                        && h_idx == idx
                        && fired
                    {
                        suppress_click = true;
                        hold_state = None;
                    }

                    if resp.double_clicked() {
                        double_tap_slot = Some(idx);
                    } else if resp.clicked() && !suppress_click {
                        grab_slot = Some(idx);
                    } else if resp.secondary_clicked() {
                        let pos = resp
                            .interact_pointer_pos()
                            .unwrap_or_else(|| rect.right_bottom());
                        open_context = Some((Some(idx), [pos.x, pos.y]));
                    }
                } else {
                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(tile_size, tile_size),
                        egui::Sense::click(),
                    );
                    if ui.is_rect_visible(rect) {
                        let p = ui.painter();
                        p.rect_filled(rect, 4.0, BG_WELL);
                        p.rect_stroke(
                            rect,
                            4.0,
                            egui::Stroke::new(1.0, BORDER_CARD),
                            egui::StrokeKind::Inside,
                        );
                        p.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "+",
                            egui::FontId::proportional(14.0),
                            TEXT_MUTED,
                        );
                    }
                    let resp = resp.on_hover_text("Add active color to palette • Right-Click: Menu");
                    if resp.clicked() {
                        append_new = true;
                    } else if resp.secondary_clicked() {
                        let pos = resp
                            .interact_pointer_pos()
                            .unwrap_or_else(|| rect.right_bottom());
                        open_context = Some((None, [pos.x, pos.y]));
                    }
                }
            }
        });
    }
        });

    ui.ctx().data_mut(|d| d.insert_temp(hold_id, hold_state));

    if let Some((slot_opt, pos)) = open_context {
        state.palettes.context_menu = Some((
            active_pal_idx,
            slot_opt,
            pos,
            ui.ctx().cumulative_frame_nr(),
        ));
        if let Some(slot) = slot_opt {
            state.palettes.selected_slot = Some(slot);
        }
    } else if let Some(slot) = double_tap_slot {
        let (res, toast) = state.palettes.double_tap_slot(slot, &state.picker);
        emit_palette_toast(actions, toast);
        if res.is_some() {
            actions.palettes_changed = true;
        }
    } else if let Some(slot) = replace_slot {
        let (ok, toast) = state.palettes.replace_slot(slot, &state.picker);
        emit_palette_toast(actions, toast);
        if ok {
            actions.palettes_changed = true;
        }
    } else if let Some(slot) = grab_slot {
        let sec = state.palettes.edit_secondary_swatch;
        let (_, toast) = state.palettes.grab_slot_as(slot, sec, &mut state.picker);
        emit_palette_toast(actions, toast);
    } else if append_new {
        let (idx, toast) = state.palettes.add_color(&state.picker);
        emit_palette_toast(actions, toast);
        if idx.is_some() {
            actions.palettes_changed = true;
        }
    }

    // Selected slot quick editor strip (show hex, replace with active color, remove slot).
    if let Some(sel) = state.palettes.selected_slot
        && let Some(&[r, g, b, _]) = state
            .palettes
            .decks
            .get(state.palettes.active)
            .and_then(|p| p.colors.get(sel))
    {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let (sw_r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(sw_r, RADIUS_SWATCH_SM, egui::Color32::from_rgb(r, g, b));
            ui.monospace(egui::RichText::new(format!("#{r:02X}{g:02X}{b:02X}")).small());
            if ui.small_button("Set Active").clicked() {
                let (ok, toast) = state.palettes.replace_slot(sel, &state.picker);
                emit_palette_toast(actions, toast);
                if ok {
                    actions.palettes_changed = true;
                }
            }
            if ui.small_button("Remove").clicked() && state.palettes.remove_slot(sel) {
                actions.palettes_changed = true;
            }
        });
    }
}

fn draw_color_wheel_triangle(ui: &mut egui::Ui, h: &mut f32, s: &mut f32, v: &mut f32) -> bool {
    let side = if ui.ctx().content_rect().width() < 900.0 {
        142.0
    } else {
        118.0
    };
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), side),
        egui::Sense::click_and_drag(),
    );
    let center = rect.center();
    let outer_r = side * 0.48;
    let inner_r = outer_r * 0.74;
    let tri_r = inner_r * 0.94;

    let hue_rad = *h * TAU;
    let p_hue = center + egui::vec2(hue_rad.cos(), hue_rad.sin()) * tri_r;
    let p_white =
        center + egui::vec2((hue_rad + TAU / 3.0).cos(), (hue_rad + TAU / 3.0).sin()) * tri_r;
    let p_black = center
        + egui::vec2(
            (hue_rad + 2.0 * TAU / 3.0).cos(),
            (hue_rad + 2.0 * TAU / 3.0).sin(),
        ) * tri_r;

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        // Smooth hue ring mesh (72 segments).
        let segs = 72usize;
        let mut ring_mesh = egui::epaint::Mesh::default();
        for i in 0..segs {
            let a0 = (i as f32 / segs as f32) * TAU;
            let a1 = ((i + 1) as f32 / segs as f32) * TAU;
            let c0 = hsv_to_color32(i as f32 / segs as f32, 1.0, 1.0);
            let c1 = hsv_to_color32((i + 1) as f32 / segs as f32, 1.0, 1.0);
            let v0 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a0.cos(), a0.sin()) * inner_r,
                c0,
            );
            let v1 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a0.cos(), a0.sin()) * outer_r,
                c0,
            );
            let v2 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a1.cos(), a1.sin()) * outer_r,
                c1,
            );
            let v3 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a1.cos(), a1.sin()) * inner_r,
                c1,
            );
            ring_mesh.add_triangle(v0, v1, v2);
            ring_mesh.add_triangle(v0, v2, v3);
        }
        p.add(egui::Shape::mesh(ring_mesh));
        p.circle_stroke(center, outer_r, egui::Stroke::new(1.0, BORDER_CARD));
        p.circle_stroke(center, inner_r, egui::Stroke::new(1.0, BORDER_CARD));

        // Inner rotatable S/V triangle mesh.
        let mut tri_mesh = egui::epaint::Mesh::default();
        let pure_col = hsv_to_color32(*h, 1.0, 1.0);
        let i0 = push_mesh_vtx(&mut tri_mesh, p_hue, pure_col);
        let i1 = push_mesh_vtx(&mut tri_mesh, p_white, egui::Color32::WHITE);
        let i2 = push_mesh_vtx(&mut tri_mesh, p_black, egui::Color32::BLACK);
        tri_mesh.add_triangle(i0, i1, i2);
        p.add(egui::Shape::mesh(tri_mesh));

        // Hue indicator on ring.
        let ring_mid = (inner_r + outer_r) * 0.5;
        let ring_dot = center + egui::vec2(hue_rad.cos(), hue_rad.sin()) * ring_mid;
        p.circle_stroke(ring_dot, 5.0, egui::Stroke::new(2.0, egui::Color32::WHITE));
        p.circle_stroke(ring_dot, 3.0, egui::Stroke::new(1.0, egui::Color32::BLACK));

        // SV indicator inside triangle: P = V*S*p_hue + V*(1-S)*p_white + (1-V)*p_black.
        let sv_pos = p_hue.to_vec2() * (*v * *s)
            + p_white.to_vec2() * (*v * (1.0 - *s))
            + p_black.to_vec2() * (1.0 - *v);
        let sv_pt = egui::pos2(sv_pos.x, sv_pos.y);
        p.circle_stroke(sv_pt, 5.0, egui::Stroke::new(2.0, egui::Color32::WHITE));
        p.circle_stroke(sv_pt, 3.5, egui::Stroke::new(1.0, egui::Color32::BLACK));
    }

    let mode_id = ui.make_persistent_id("wheel_drag_mode");
    let mut changed = false;
    let started_or_clicked = resp.drag_started() || resp.clicked();
    if started_or_clicked && let Some(ptr) = resp.interact_pointer_pos() {
        let dist = ptr.distance(center);
        let mode = if dist >= inner_r * 0.96 { 1u8 } else { 2u8 };
        ui.ctx().data_mut(|d| d.insert_temp(mode_id, mode));
    }
    if (resp.clicked() || resp.dragged())
        && let Some(ptr) = resp.interact_pointer_pos()
    {
        let mode: u8 = ui.ctx().data(|d| d.get_temp(mode_id).unwrap_or(2u8));
        if mode == 1 {
            let d = ptr - center;
            *h = d.y.atan2(d.x).rem_euclid(TAU) / TAU;
            changed = true;
        } else {
            // Solve barycentric weights of `ptr` relative to (p_hue, p_white, p_black) and clamp to triangle.
            let (mut w_hue, mut w_white, mut w_black) = barycentric(ptr, p_hue, p_white, p_black);
            w_hue = w_hue.max(0.0);
            w_white = w_white.max(0.0);
            w_black = w_black.max(0.0);
            let sum = (w_hue + w_white + w_black).max(1e-5);
            w_hue /= sum;
            w_black /= sum;
            let new_v = (1.0 - w_black).clamp(0.0, 1.0);
            let new_s = if new_v > 1e-4 {
                (w_hue / new_v).clamp(0.0, 1.0)
            } else {
                *s
            };
            *v = new_v;
            *s = new_s;
            changed = true;
        }
    }
    changed
}

fn barycentric(p: egui::Pos2, a: egui::Pos2, b: egui::Pos2, c: egui::Pos2) -> (f32, f32, f32) {
    let v0 = b - a;
    let v1 = c - a;
    let v2 = p - a;
    let d00 = v0.dot(v0);
    let d01 = v0.dot(v1);
    let d11 = v1.dot(v1);
    let d20 = v2.dot(v0);
    let d21 = v2.dot(v1);
    let denom = d00 * d11 - d01 * d01;
    if denom.abs() <= 1e-6 {
        return (1.0, 0.0, 0.0);
    }
    let w_b = (d11 * d20 - d01 * d21) / denom;
    let w_c = (d00 * d21 - d01 * d20) / denom;
    let w_a = 1.0 - w_b - w_c;
    (w_a, w_b, w_c)
}

fn draw_hue_gradient_slider(ui: &mut egui::Ui, label: &str, h: &mut f32) -> bool {
    draw_custom_gradient_bar(ui, label, h, |p, rect| {
        let stops = 6usize;
        for i in 0..stops {
            let t0 = i as f32 / stops as f32;
            let t1 = (i + 1) as f32 / stops as f32;
            let x0 = egui::lerp(rect.left()..=rect.right(), t0);
            let x1 = egui::lerp(rect.left()..=rect.right(), t1);
            let r =
                egui::Rect::from_min_max(egui::pos2(x0, rect.top()), egui::pos2(x1, rect.bottom()));
            add_h_gradient_quad(
                p,
                r,
                hsv_to_color32(t0, 1.0, 1.0),
                hsv_to_color32(t1, 1.0, 1.0),
            );
        }
    })
}

fn draw_sat_gradient_slider(ui: &mut egui::Ui, label: &str, h: f32, s: &mut f32, v: f32) -> bool {
    draw_custom_gradient_bar(ui, label, s, |p, rect| {
        let left = hsv_to_color32(h, 0.0, v.max(0.2));
        let right = hsv_to_color32(h, 1.0, v.max(0.2));
        add_h_gradient_quad(p, rect, left, right);
    })
}

fn draw_val_gradient_slider(ui: &mut egui::Ui, label: &str, h: f32, s: f32, v: &mut f32) -> bool {
    draw_custom_gradient_bar(ui, label, v, |p, rect| {
        let left = egui::Color32::BLACK;
        let right = hsv_to_color32(h, s, 1.0);
        add_h_gradient_quad(p, rect, left, right);
    })
}

fn draw_custom_gradient_bar(
    ui: &mut egui::Ui,
    label: &str,
    val: &mut f32,
    paint_track: impl FnOnce(&egui::Painter, egui::Rect),
) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 12.0), egui::Sense::click_and_drag());
    let resp = resp.on_hover_text(label);
    if ui.is_rect_visible(rect) {
        let track = rect.shrink2(egui::vec2(2.0, 3.0));
        let p = ui.painter();
        p.rect_filled(track, 3.0, BG_WELL);
        paint_track(p, track);
        p.rect_stroke(
            track,
            3.0,
            egui::Stroke::new(0.8, BORDER_CARD),
            egui::StrokeKind::Outside,
        );
        let handle_x = egui::lerp(track.left()..=track.right(), val.clamp(0.0, 1.0));
        let handle = egui::pos2(handle_x, rect.center().y);
        p.circle_filled(handle, 5.0, egui::Color32::WHITE);
        p.circle_stroke(handle, 5.0, egui::Stroke::new(1.0, ACCENT_VIOLET));
    }
    if (resp.clicked() || resp.dragged())
        && let Some(ptr) = resp.interact_pointer_pos()
    {
        *val = ((ptr.x - rect.left()) / w.max(1.0)).clamp(0.0, 1.0);
        return true;
    }
    false
}

// ── Layers Card (with live raster thumbnails + eye toggles + bottom toolbar) ─────────────────────

fn draw_layers_card(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    draw_layers_card_sized_ex(ui, state, doc, actions, 140.0, false);
}

fn draw_layers_card_sized_ex(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
    scroll_max_h: f32,
    allow_dock_controls: bool,
) {
    glass_card_frame()
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            draw_layers_card_contents(ui, state, doc, actions, scroll_max_h, allow_dock_controls);
        });
}

fn draw_layers_card_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
    scroll_max_h: f32,
    allow_dock_controls: bool,
) {
    let card_w = ui.available_width().clamp(212.0, 240.0);
    ui.set_width(card_w);
    ui.spacing_mut().item_spacing.y = 5.0;
    ui.horizontal(|ui| {
        ui.label(brand_rich("Layers", 14.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if allow_dock_controls {
                draw_right_panel_mode_controls(ui, &mut state.view.layers_panel_mode, "Layers");
            }
            if ui
                .selectable_label(doc.value_check_overlay, "Gray")
                .on_hover_text("Toggle grayscale value check")
                .clicked()
            {
                doc.value_check_overlay = !doc.value_check_overlay;
                actions.recomposite_all = true;
            }
        });
    });

    // Active Blend Mode + Clip toggle + Opacity row matching mockup header above layer rows.
    if let Some(layer) = doc.find_layer(doc.active_layer) {
        let mut selected_blend = layer.blend_mode;
        ui.horizontal(|ui| {
            let combo_w = (ui.available_width() - 44.0).max(110.0);
            egui::ComboBox::from_id_salt("sloppaint_layer_blend")
                .width(combo_w)
                .selected_text(format!("{:?}", selected_blend))
                .show_ui(ui, |ui| {
                    for mode in all_blend_modes() {
                        ui.selectable_value(&mut selected_blend, mode, format!("{mode:?}"));
                    }
                });
            if ui
                .selectable_label(layer.clipping_mask, "Clip")
                .on_hover_text("Toggle clipping mask onto the layer or group below")
                .clicked()
            {
                actions
                    .layer_commands
                    .push(LayerCommand::ToggleClipping { id: layer.id });
            }
        });
        if selected_blend != layer.blend_mode {
            actions.layer_commands.push(LayerCommand::SetBlendMode {
                id: layer.id,
                mode: selected_blend,
            });
        }

        let mut op = layer.opacity;
        let op_resp = ui.add(
            egui::Slider::new(&mut op, 0.0..=1.0)
                .text("Opacity")
                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
        );
        if op_resp.drag_started() {
            state.view.layer_opacity_drag = Some((layer.id, layer.opacity));
        }
        if op_resp.changed() {
            let before = state
                .view
                .layer_opacity_drag
                .filter(|(id, _)| *id == layer.id)
                .map_or(layer.opacity, |(_, b)| b);
            let commit = !op_resp.dragged();
            if commit {
                state.view.layer_opacity_drag = None;
            }
            actions.layer_commands.push(LayerCommand::SetOpacity {
                id: layer.id,
                before,
                opacity: op,
                commit,
            });
        } else if op_resp.drag_stopped()
            && let Some((drag_id, before)) = state.view.layer_opacity_drag.take()
            && drag_id == layer.id
        {
            actions.layer_commands.push(LayerCommand::SetOpacity {
                id: layer.id,
                before,
                opacity: layer.opacity,
                commit: true,
            });
        }
    }

    ui.add_space(2.0);
    let mut active = doc.active_layer;
    let ctx = ui.ctx().clone();
    let doc_size = state.readback().document_size();
    let ptr_pos = ctx.input(|i| i.pointer.interact_pos());
    let ptr_down = ctx.input(|i| i.pointer.any_down());
    let sec_clicked = ctx.input(|i| i.pointer.secondary_clicked());
    let compact_ui = state
        .view
        .mobile_compact_ui
        .unwrap_or_else(|| ctx.content_rect().width() < 900.0);
    let mut drag_ui = LayerDragUiState {
        drag_source: state.view.layer_drag_source,
        pending_drop: None,
        open_context: None,
        toggle_visible: None,
        toggle_collapse: None,
        collapsed_groups: state.view.collapsed_groups.clone(),
        compact_ui,
        ptr_pos,
        sec_clicked,
        collab_connected: state.collab.status == crate::collab::CollabStatus::Connected,
        collab_is_guest: state.collab.role == Some(collab_proto::CollabRole::Guest),
        collab_self_peer_id: state.collab.self_peer_id,
        collab_ownership: state.collab.ownership.clone(),
    };
    let export_excluded = &mut state.export_excluded;
    egui::ScrollArea::vertical()
        .max_height(scroll_max_h)
        .id_salt("sloppaint_layers_scroll")
        .scroll_source(egui::scroll_area::ScrollSource::ALL)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show(ui, |ui| {
            draw_layer_rows(
                &ctx,
                doc_size,
                ui,
                &doc.layers,
                0,
                &mut active,
                export_excluded,
                false,
                &mut drag_ui,
            );
        });
    doc.active_layer = active;
    if let Some(vis_id) = drag_ui.toggle_visible {
        actions
            .layer_commands
            .push(LayerCommand::ToggleVisible { id: vis_id });
    }
    if let Some(grp_id) = drag_ui.toggle_collapse
        && !state.view.collapsed_groups.remove(&grp_id)
    {
        state.view.collapsed_groups.insert(grp_id);
    }
    state.view.layer_drag_source = drag_ui.drag_source;
    if let Some((ctx_id, ctx_pos)) = drag_ui.open_context {
        let frame_nr = ctx.cumulative_frame_nr();
        state.view.layer_context_menu = Some((ctx_id, ctx_pos, frame_nr));
        state.view.layer_rename_target = None;
        doc.active_layer = ctx_id;
    }
    if let Some(src_id) = state.view.layer_drag_source {
        if let Some(pos) = ptr_pos
            && ptr_down
        {
            let src_name = doc
                .find_layer(src_id)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "Layer".to_string());
            let badge = match drag_ui.pending_drop {
                Some(LayerDropZone::GroupOnto(tid)) => {
                    let tname = doc
                        .find_layer(tid)
                        .map(|l| l.name.as_str())
                        .unwrap_or("Layer");
                    format!("+ Group '{src_name}' onto '{tname}'")
                }
                Some(LayerDropZone::Above(_)) | Some(LayerDropZone::Below(_)) => {
                    format!("Reorder '{src_name}'")
                }
                None => format!("Dragging '{src_name}'"),
            };
            egui::Area::new(egui::Id::unique("sloppaint_layer_drag_pill"))
                .fixed_pos(egui::pos2(pos.x + 14.0, pos.y + 10.0))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .show(&ctx, |ui| {
                    egui::Frame::popup(ui.style())
                        .fill(BG_CARD)
                        .stroke(egui::Stroke::new(1.2, ACCENT_VIOLET))
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(badge).size(11.5).color(TEXT_PRIMARY));
                        });
                });
        } else {
            if let Some(zone) = drag_ui.pending_drop {
                match zone {
                    LayerDropZone::Above(target_id) => {
                        actions.layer_commands.push(LayerCommand::MoveRelative {
                            source: src_id,
                            target: target_id,
                            above: true,
                        });
                    }
                    LayerDropZone::Below(target_id) => {
                        actions.layer_commands.push(LayerCommand::MoveRelative {
                            source: src_id,
                            target: target_id,
                            above: false,
                        });
                    }
                    LayerDropZone::GroupOnto(target_id) => {
                        actions.layer_commands.push(LayerCommand::GroupOnto {
                            source: src_id,
                            target: target_id,
                        });
                    }
                }
            }
            state.view.layer_drag_source = None;
        }
    }

    ui.separator();
    ui.horizontal(|ui| {
        if ui
            .small_button("+L")
            .on_hover_text("Add raster layer")
            .clicked()
        {
            actions.layer_commands.push(LayerCommand::AddRasterLayer);
        }
        if ui
            .small_button("+Grp")
            .on_hover_text("Add layer group")
            .clicked()
        {
            actions.layer_commands.push(LayerCommand::AddGroup);
        }
        if ui
            .small_button("+Adj")
            .on_hover_text("Add Brightness/Contrast layer")
            .clicked()
        {
            actions
                .layer_commands
                .push(LayerCommand::AddAdjustmentLayer {
                    name: "B/C Adj".to_string(),
                    correction: ValueCorrection::BrightnessContrast {
                        brightness: 0.0,
                        contrast: 0.15,
                    },
                });
        }
        let active_is_group = doc
            .find_layer(doc.active_layer)
            .is_some_and(|l| matches!(l.kind, LayerKind::Group { .. }));
        let can_merge = active_is_group
            || doc
                .layer_parent_and_index(doc.active_layer)
                .is_some_and(|(_, idx)| idx > 0);
        if ui
            .add_enabled(can_merge, egui::Button::new("Mrg").small())
            .on_hover_text(if active_is_group {
                "Merge group into a single raster layer"
            } else {
                "Merge active layer down onto layer below"
            })
            .clicked()
        {
            if active_is_group {
                actions.layer_commands.push(LayerCommand::MergeGroup {
                    id: doc.active_layer,
                });
            } else {
                actions.layer_commands.push(LayerCommand::MergeDown {
                    id: doc.active_layer,
                });
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("v")
                .on_hover_text("Move layer down")
                .clicked()
            {
                actions.layer_commands.push(LayerCommand::MoveDown {
                    id: doc.active_layer,
                });
            }
            if ui
                .small_button("^")
                .on_hover_text("Move layer up")
                .clicked()
            {
                actions.layer_commands.push(LayerCommand::MoveUp {
                    id: doc.active_layer,
                });
            }
        });
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayerDropZone {
    Above(LayerId),
    GroupOnto(LayerId),
    Below(LayerId),
}

struct LayerDragUiState {
    drag_source: Option<LayerId>,
    pending_drop: Option<LayerDropZone>,
    open_context: Option<(LayerId, [f32; 2])>,
    toggle_visible: Option<LayerId>,
    toggle_collapse: Option<LayerId>,
    collapsed_groups: HashSet<LayerId>,
    compact_ui: bool,
    ptr_pos: Option<egui::Pos2>,
    sec_clicked: bool,
    collab_connected: bool,
    collab_is_guest: bool,
    collab_self_peer_id: Option<collab_proto::PeerId>,
    collab_ownership: collab_proto::LayerOwnershipMap,
}

fn state_collab_connected(drag_ui: &LayerDragUiState) -> bool {
    drag_ui.collab_connected
}

fn classify_layer_drop_zone(row_rect: egui::Rect, ptr_y: f32, target_id: LayerId) -> LayerDropZone {
    let h = row_rect.height().max(1.0);
    let rel_y = ((ptr_y - row_rect.top()) / h).clamp(0.0, 1.0);
    if rel_y < 0.28 {
        LayerDropZone::Above(target_id)
    } else if rel_y > 0.72 {
        LayerDropZone::Below(target_id)
    } else {
        LayerDropZone::GroupOnto(target_id)
    }
}

fn draw_layer_grip_handle(ui: &mut egui::Ui, id: LayerId) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(12.0, 20.0), egui::Sense::click_and_drag());
    if ui.is_rect_visible(rect) {
        let col = if resp.hovered() || resp.dragged() {
            ACCENT_VIOLET
        } else {
            TEXT_MUTED
        };
        let p = ui.painter();
        let c = rect.center();
        for row in [-4.5f32, 0.0, 4.5] {
            for col_dx in [-2.2f32, 2.2] {
                p.circle_filled(egui::pos2(c.x + col_dx, c.y + row), 1.15, col);
            }
        }
    }
    let _ = id;
    resp
}

#[allow(clippy::too_many_arguments)]
fn draw_layer_rows(
    ctx: &egui::Context,
    doc_size: [u32; 2],
    ui: &mut egui::Ui,
    layers: &[Layer],
    indent: usize,
    active: &mut LayerId,
    export_excluded: &mut HashSet<LayerId>,
    parent_export_excluded: bool,
    drag_ui: &mut LayerDragUiState,
) {
    for layer in layers.iter().rev() {
        let is_selected = layer.id == *active;
        let is_dragging_self = drag_ui.drag_source == Some(layer.id);
        let self_excluded = export_excluded.contains(&layer.id);
        let effectively_excluded = parent_export_excluded || self_excluded;
        let row_fill = if is_dragging_self {
            BG_WELL
        } else if is_selected {
            ACCENT_SOFT
        } else {
            BG_CARD_ALT
        };
        let row_stroke = if is_selected {
            egui::Stroke::new(1.0, ACCENT_VIOLET)
        } else {
            egui::Stroke::new(0.8, BORDER_CARD)
        };
        let frame_resp = egui::Frame::new()
            .fill(row_fill)
            .stroke(row_stroke)
            .corner_radius(egui::CornerRadius::same(RADIUS_INNER))
            .inner_margin(egui::Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if indent > 0 {
                        ui.add_space((indent * 10) as f32);
                    }
                    let grip_resp = draw_layer_grip_handle(ui, layer.id)
                        .on_hover_text("Drag to reorder or drop onto another layer to group");
                    if grip_resp.drag_started() {
                        drag_ui.drag_source = Some(layer.id);
                    }

                    let is_group = matches!(layer.kind, LayerKind::Group { .. });
                    let is_collapsed = is_group && drag_ui.collapsed_groups.contains(&layer.id);
                    if is_group {
                        let arrow = if is_collapsed { "▸" } else { "▾" };
                        let tip = if is_collapsed {
                            "Expand group"
                        } else {
                            "Minimize group"
                        };
                        if ui
                            .add(
                                egui::Button::new(egui::RichText::new(arrow).size(11.0))
                                    .frame(false)
                                    .min_size(egui::vec2(16.0, 18.0)),
                            )
                            .on_hover_text(tip)
                            .clicked()
                        {
                            drag_ui.toggle_collapse = Some(layer.id);
                        }
                    }

                    // Thumbnail (checkerboard + sampled TileGrid preview).
                    let thumb_rect = paint_layer_thumbnail(ctx, doc_size, ui, layer);
                    let thumb_resp = ui.interact(
                        thumb_rect,
                        ui.make_persistent_id(("lthumb", layer.id.0)),
                        egui::Sense::click_and_drag(),
                    );
                    if thumb_resp.clicked() {
                        *active = layer.id;
                    }
                    if thumb_resp.drag_started() {
                        drag_ui.drag_source = Some(layer.id);
                    }

                    let clip_prefix = if layer.clipping_mask { "↳ " } else { "" };
                    let kind_prefix = match &layer.kind {
                        LayerKind::Raster(_) => "",
                        LayerKind::Group { .. } => "[G] ",
                        LayerKind::Adjustment(_) => "[Adj] ",
                    };
                    let lock_tag = if layer.alpha_lock { " [L]" } else { "" };
                    let blend_tag = if layer.blend_mode != BlendMode::Normal {
                        format!(" [{}]", short_blend_tag(layer.blend_mode))
                    } else {
                        String::new()
                    };
                    let count_tag = match &layer.kind {
                        LayerKind::Group { children } if is_collapsed => {
                            format!(" ({})", children.len())
                        }
                        _ => String::new(),
                    };
                    let label = format!(
                        "{clip_prefix}{kind_prefix}{}{count_tag}{blend_tag}{lock_tag}",
                        layer.name
                    );
                    if state_collab_connected(drag_ui)
                        && let Some(owner_pid) = drag_ui.collab_ownership.owner_of(layer.id.0)
                    {
                        let col_rgb = collab_proto::peer_color_rgb(owner_pid);
                        let col = egui::Color32::from_rgb(col_rgb[0], col_rgb[1], col_rgb[2]);
                        let is_locked_for_guest = drag_ui.collab_is_guest
                            && drag_ui.collab_self_peer_id != Some(owner_pid);
                        let (dot_rect, dot_resp) =
                            ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot_rect.center(), 3.2, col);
                        if is_locked_for_guest {
                            ui.painter().circle_stroke(
                                dot_rect.center(),
                                3.8,
                                egui::Stroke::new(0.8, TEXT_MUTED),
                            );
                        }
                        dot_resp.on_hover_text(if is_locked_for_guest {
                            "Owned by another artist (read-only)"
                        } else {
                            "Collab layer owner"
                        });
                    }
                    let label_sense = if drag_ui.compact_ui {
                        egui::Sense::click()
                    } else {
                        egui::Sense::click_and_drag()
                    };
                    let label_resp = ui.add(egui::Label::new(label).truncate().sense(label_sense));
                    if label_resp.clicked() {
                        *active = layer.id;
                    }
                    if label_resp.drag_started() {
                        drag_ui.drag_source = Some(layer.id);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if eye_toggle_button(ui, layer.visible)
                            .on_hover_text("Toggle layer visibility")
                            .clicked()
                        {
                            drag_ui.toggle_visible = Some(layer.id);
                        }
                        let exp_included = !effectively_excluded;
                        let exp_resp = ui
                            .add(
                                egui::Button::new(egui::RichText::new("E").size(10.5).color(
                                    if exp_included {
                                        TEXT_PRIMARY
                                    } else {
                                        TEXT_MUTED
                                    },
                                ))
                                .fill(if exp_included {
                                    ACCENT_SOFT
                                } else {
                                    egui::Color32::TRANSPARENT
                                })
                                .min_size(egui::vec2(22.0, 22.0)),
                            )
                            .on_hover_text(if parent_export_excluded {
                                "Excluded from ZIP export by parent group"
                            } else if self_excluded {
                                "Excluded from ZIP export (click to include)"
                            } else {
                                "Included in ZIP export (click to exclude)"
                            });
                        if exp_resp.clicked() && !parent_export_excluded {
                            if self_excluded {
                                export_excluded.remove(&layer.id);
                            } else {
                                export_excluded.insert(layer.id);
                            }
                        }
                    });

                    let any_click =
                        grip_resp.clicked() || thumb_resp.clicked() || label_resp.clicked();
                    let any_dbl = grip_resp.double_clicked()
                        || thumb_resp.double_clicked()
                        || label_resp.double_clicked();
                    let any_sec = grip_resp.secondary_clicked()
                        || thumb_resp.secondary_clicked()
                        || label_resp.secondary_clicked();
                    (any_click, any_dbl, any_sec)
                })
                .inner
            });

        let row_rect = frame_resp.response.rect;
        let (any_click, any_dbl, any_sec) = frame_resp.inner;
        let row_sec =
            drag_ui.sec_clicked && drag_ui.ptr_pos.is_some_and(|pos| row_rect.contains(pos));

        let mut touch_dbl = false;
        if any_click {
            let now = ctx.input(|i| i.time);
            let tap_pos = drag_ui.ptr_pos.unwrap_or(row_rect.center());
            let tap_id = egui::Id::unique("sloppaint_layer_tap");
            let prev: Option<(u64, f64, [f32; 2])> = ctx.data(|d| d.get_temp(tap_id));
            if let Some((pid, pt, pxy)) = prev
                && pid == layer.id.0
                && (now - pt) <= 0.45
                && tap_pos.distance(egui::pos2(pxy[0], pxy[1])) <= 32.0
            {
                touch_dbl = true;
                ctx.data_mut(|d| d.remove_temp::<(u64, f64, [f32; 2])>(tap_id));
            } else {
                ctx.data_mut(|d| d.insert_temp(tap_id, (layer.id.0, now, [tap_pos.x, tap_pos.y])));
            }
        }

        if any_sec || row_sec || any_dbl || touch_dbl {
            let pos = drag_ui.ptr_pos.unwrap_or(row_rect.center());
            drag_ui.open_context = Some((layer.id, [pos.x, pos.y]));
            drag_ui.drag_source = None;
        }

        if let Some(src_id) = drag_ui.drag_source
            && src_id != layer.id
            && let Some(pos) = drag_ui.ptr_pos
            && row_rect.contains(pos)
        {
            let zone = classify_layer_drop_zone(row_rect, pos.y, layer.id);
            drag_ui.pending_drop = Some(zone);
            let p = ui.painter();
            match zone {
                LayerDropZone::Above(_) => {
                    let y = row_rect.top();
                    p.line_segment(
                        [
                            egui::pos2(row_rect.left() + 4.0, y),
                            egui::pos2(row_rect.right() - 4.0, y),
                        ],
                        egui::Stroke::new(2.5, ACCENT_VIOLET),
                    );
                    p.circle_filled(egui::pos2(row_rect.left() + 4.0, y), 3.5, ACCENT_VIOLET);
                }
                LayerDropZone::Below(_) => {
                    let y = row_rect.bottom();
                    p.line_segment(
                        [
                            egui::pos2(row_rect.left() + 4.0, y),
                            egui::pos2(row_rect.right() - 4.0, y),
                        ],
                        egui::Stroke::new(2.5, ACCENT_VIOLET),
                    );
                    p.circle_filled(egui::pos2(row_rect.left() + 4.0, y), 3.5, ACCENT_VIOLET);
                }
                LayerDropZone::GroupOnto(_) => {
                    p.rect_filled(
                        row_rect,
                        egui::CornerRadius::same(RADIUS_INNER),
                        drop_highlight_fill(),
                    );
                    p.rect_stroke(
                        row_rect,
                        egui::CornerRadius::same(RADIUS_INNER),
                        egui::Stroke::new(2.0, ACCENT_INDIGO),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }

        if let LayerKind::Group { children } = &layer.kind
            && !drag_ui.collapsed_groups.contains(&layer.id)
        {
            draw_layer_rows(
                ctx,
                doc_size,
                ui,
                children,
                indent + 1,
                active,
                export_excluded,
                effectively_excluded,
                drag_ui,
            );
        }
    }
}

fn draw_layer_context_menu(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let Some((target_id, anchor_xy, opened_frame)) = state.view.layer_context_menu else {
        return;
    };
    let Some((layer_name, is_locked, is_clipped, is_group)) = doc.find_layer(target_id).map(|l| {
        (
            l.name.clone(),
            l.alpha_lock,
            l.clipping_mask,
            matches!(l.kind, LayerKind::Group { .. }),
        )
    }) else {
        state.view.layer_context_menu = None;
        state.view.layer_rename_target = None;
        return;
    };
    let can_merge_down = doc
        .layer_parent_and_index(target_id)
        .is_some_and(|(_, idx)| idx > 0);
    let is_collapsed = is_group && state.view.collapsed_groups.contains(&target_id);

    let screen = ctx.content_rect();
    let menu_w = 186.0f32;
    let menu_h = 205.0f32;
    let x = anchor_xy[0].clamp(
        screen.left() + 8.0,
        (screen.right() - menu_w - 8.0).max(8.0),
    );
    let y = anchor_xy[1].clamp(
        screen.top() + 8.0,
        (screen.bottom() - menu_h - 8.0).max(8.0),
    );

    let mut close_menu = false;
    let resp = popup_frame(
        ctx,
        "sloppaint_layer_context_menu",
        egui::pos2(x, y),
        menu_w - 16.0,
        |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(&layer_name).strong().size(12.5))
                        .truncate(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("x").clicked() {
                        close_menu = true;
                    }
                });
            });
            ui.separator();

            let is_renaming = state
                .view
                .layer_rename_target
                .as_ref()
                .is_some_and(|(id, _)| *id == target_id);
            if is_renaming {
                let mut commit_name: Option<String> = None;
                let mut cancel_rename = false;
                if let Some((_, buf)) = &mut state.view.layer_rename_target {
                    let edit_resp = ui.add(
                        egui::TextEdit::singleline(buf)
                            .desired_width(ui.available_width() - 12.0)
                            .hint_text("Layer name"),
                    );
                    edit_resp.request_focus();
                    let mut commit =
                        edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        if ui.small_button("OK").clicked() {
                            commit = true;
                        }
                        if ui.small_button("Cancel").clicked() {
                            cancel_rename = true;
                        }
                    });
                    if commit {
                        commit_name = Some(buf.trim().to_string());
                    }
                }
                if let Some(clean) = commit_name {
                    if !clean.is_empty() {
                        actions.layer_commands.push(LayerCommand::Rename {
                            id: target_id,
                            new_name: clean,
                        });
                    }
                    state.view.layer_rename_target = None;
                    close_menu = true;
                } else if cancel_rename {
                    state.view.layer_rename_target = None;
                }
            } else {
                if ui
                    .add_sized([ui.available_width(), 24.0], egui::Button::new("Rename"))
                    .clicked()
                {
                    state.view.layer_rename_target = Some((target_id, layer_name.clone()));
                }
                let clip_label = if is_clipped {
                    "Release Clipping Mask"
                } else {
                    "Clip to Below"
                };
                if ui
                    .add_sized([ui.available_width(), 24.0], egui::Button::new(clip_label))
                    .clicked()
                {
                    actions
                        .layer_commands
                        .push(LayerCommand::ToggleClipping { id: target_id });
                    close_menu = true;
                }
                let lock_label = if is_locked {
                    "Unlock Alpha"
                } else {
                    "Lock Alpha"
                };
                if ui
                    .add_sized([ui.available_width(), 24.0], egui::Button::new(lock_label))
                    .clicked()
                {
                    actions
                        .layer_commands
                        .push(LayerCommand::ToggleAlphaLock { id: target_id });
                    close_menu = true;
                }
                if is_group {
                    let grp_toggle = if is_collapsed {
                        "Expand Group"
                    } else {
                        "Minimize Group"
                    };
                    if ui
                        .add_sized([ui.available_width(), 24.0], egui::Button::new(grp_toggle))
                        .clicked()
                    {
                        if !state.view.collapsed_groups.remove(&target_id) {
                            state.view.collapsed_groups.insert(target_id);
                        }
                        close_menu = true;
                    }
                    if ui
                        .add_sized(
                            [ui.available_width(), 24.0],
                            egui::Button::new("Merge Group"),
                        )
                        .clicked()
                    {
                        actions
                            .layer_commands
                            .push(LayerCommand::MergeGroup { id: target_id });
                        close_menu = true;
                    }
                }
                if ui
                    .add_enabled_ui(can_merge_down, |ui| {
                        ui.add_sized(
                            [ui.available_width(), 24.0],
                            egui::Button::new("Merge Down"),
                        )
                    })
                    .inner
                    .clicked()
                {
                    actions
                        .layer_commands
                        .push(LayerCommand::MergeDown { id: target_id });
                    close_menu = true;
                }
                if ui
                    .add_sized(
                        [ui.available_width(), 24.0],
                        egui::Button::new("Adjustments"),
                    )
                    .clicked()
                {
                    doc.active_layer = target_id;
                    state.view.show_adjustments_window = true;
                    close_menu = true;
                }
                if ui
                    .add_sized(
                        [ui.available_width(), 24.0],
                        egui::Button::new("Delete Layer"),
                    )
                    .clicked()
                {
                    actions
                        .layer_commands
                        .push(LayerCommand::DeleteLayer { id: target_id });
                    close_menu = true;
                }
            }
        },
    );

    if ctx.cumulative_frame_nr() > opened_frame {
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !resp.response.rect.contains(p))
        });
        if clicked_outside {
            close_menu = true;
        }
    }
    if close_menu {
        state.view.layer_context_menu = None;
        state.view.layer_rename_target = None;
    }
}

fn draw_palette_context_menu(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    let Some((pal_idx, slot_opt, anchor_xy, opened_frame)) = state.palettes.context_menu else {
        return;
    };
    state.palettes.ensure_valid_index();
    let Some(pal_snap) = state.palettes.decks.get(pal_idx).cloned() else {
        state.palettes.context_menu = None;
        return;
    };
    let valid_slot = slot_opt.filter(|&s| s < pal_snap.colors.len());
    let has_slot = valid_slot.is_some();
    let can_add = pal_snap.colors.len() < MAX_PALETTE_COLORS;

    let screen = ctx.content_rect();
    let menu_w = 212.0f32;
    let menu_h = if has_slot { 360.0f32 } else { 205.0f32 };
    let x = anchor_xy[0].clamp(
        screen.left() + 8.0,
        (screen.right() - menu_w - 8.0).max(8.0),
    );
    let y = anchor_xy[1].clamp(
        screen.top() + 8.0,
        (screen.bottom() - menu_h - 8.0).max(8.0),
    );

    let mut close_menu = false;
    let resp = popup_frame(
        ctx,
        "sloppaint_palette_context_menu",
        egui::pos2(x, y),
        menu_w - 16.0,
        |ui| {
            ui.horizontal(|ui| {
                if let Some(slot) = valid_slot {
                    let [r, g, b, _] = pal_snap.colors[slot];
                    let (sr, _) =
                        ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                    ui.painter().rect_filled(
                        sr,
                        RADIUS_SWATCH_SM,
                        egui::Color32::from_rgb(r, g, b),
                    );
                    ui.strong(format!("#{r:02X}{g:02X}{b:02X} • Slot {}", slot + 1));
                } else {
                    ui.add(
                        egui::Label::new(egui::RichText::new(&pal_snap.name).strong().size(12.5))
                            .truncate(),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("x").clicked() {
                        close_menu = true;
                    }
                });
            });
            ui.separator();

            let btn_w = ui.available_width();
            if let Some(slot) = valid_slot {
                let [r, g, b, _] = pal_snap.colors[slot];
                let hex = format!("#{r:02X}{g:02X}{b:02X}");

                if ui
                    .add_sized([btn_w, 22.0], egui::Button::new("Set as Primary"))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (_, toast) = state.palettes.grab_slot_as(slot, false, &mut state.picker);
                    if let Some(t) = toast {
                        actions.push_toast(t);
                    }
                    close_menu = true;
                }
                if ui
                    .add_sized([btn_w, 22.0], egui::Button::new("Set as Secondary"))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (_, toast) = state.palettes.grab_slot_as(slot, true, &mut state.picker);
                    if let Some(t) = toast {
                        actions.push_toast(t);
                    }
                    close_menu = true;
                }
                if ui
                    .add_sized(
                        [btn_w, 22.0],
                        egui::Button::new(format!("Copy Hex ({hex})")),
                    )
                    .clicked()
                {
                    ctx.copy_text(hex.clone());
                    actions.push_toast(format!("Copied {hex} to clipboard"));
                    close_menu = true;
                }
                ui.separator();

                if ui
                    .add_sized([btn_w, 22.0], egui::Button::new("Replace with Active"))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (ok, toast) = state.palettes.replace_slot(slot, &state.picker);
                    emit_palette_toast(actions, toast);
                    if ok {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                if ui
                    .add_enabled(
                        can_add,
                        egui::Button::new("Insert Active Color Here")
                            .min_size(egui::vec2(btn_w, 22.0)),
                    )
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (ok, toast) = state.palettes.insert_slot(slot, &state.picker);
                    emit_palette_toast(actions, toast);
                    if ok {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                if ui
                    .add_enabled(
                        can_add,
                        egui::Button::new("Duplicate Swatch").min_size(egui::vec2(btn_w, 22.0)),
                    )
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    if state.palettes.duplicate_slot(slot).is_some() {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                ui.horizontal(|ui| {
                    let half = (btn_w - 4.0) * 0.5;
                    if ui
                        .add_enabled(
                            slot > 0,
                            egui::Button::new("<- Move").min_size(egui::vec2(half, 22.0)),
                        )
                        .clicked()
                    {
                        state.palettes.active = pal_idx;
                        if state.palettes.move_slot(slot, -1).is_some() {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                    if ui
                        .add_enabled(
                            slot + 1 < pal_snap.colors.len(),
                            egui::Button::new("Move ->").min_size(egui::vec2(half, 22.0)),
                        )
                        .clicked()
                    {
                        state.palettes.active = pal_idx;
                        if state.palettes.move_slot(slot, 1).is_some() {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                });
                let grad_label = match state.palettes.grad_anchor {
                    Some((a_pal, a_slot)) if a_pal == pal_idx && a_slot == slot => {
                        "Clear Gradient Start".to_string()
                    }
                    Some((a_pal, a_slot)) if a_pal == pal_idx => {
                        format!("Blend Gradient from #{}", a_slot + 1)
                    }
                    _ => "Set Gradient Start".to_string(),
                };
                if ui
                    .add_sized([btn_w, 22.0], egui::Button::new(grad_label))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (res, toast) = state.palettes.double_tap_slot(slot, &state.picker);
                    emit_palette_toast(actions, toast);
                    if res.is_some() {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                if ui
                    .add_sized([btn_w, 22.0], egui::Button::new("Delete Swatch"))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    if state.palettes.remove_slot(slot) {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                ui.separator();
            } else if ui
                .add_enabled(
                    can_add,
                    egui::Button::new("Add Active Color").min_size(egui::vec2(btn_w, 22.0)),
                )
                .clicked()
            {
                state.palettes.active = pal_idx;
                let (idx, toast) = state.palettes.add_color(&state.picker);
                emit_palette_toast(actions, toast);
                if idx.is_some() {
                    actions.palettes_changed = true;
                }
                close_menu = true;
            }

            ui.horizontal(|ui| {
                let half = (btn_w - 4.0) * 0.5;
                if ui
                    .add_enabled(
                        pal_snap.colors.len() > 1,
                        egui::Button::new("Sort Hue").min_size(egui::vec2(half, 22.0)),
                    )
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (ok, toast) = state.palettes.sort_active(false);
                    emit_palette_toast(actions, toast);
                    if ok {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                if ui
                    .add_enabled(
                        pal_snap.colors.len() > 1,
                        egui::Button::new("Sort Luma").min_size(egui::vec2(half, 22.0)),
                    )
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    let (ok, toast) = state.palettes.sort_active(true);
                    emit_palette_toast(actions, toast);
                    if ok {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
            });
            if ui
                .add_enabled(
                    pal_snap.colors.len() > 1,
                    egui::Button::new("Remove Duplicates").min_size(egui::vec2(btn_w, 22.0)),
                )
                .clicked()
            {
                state.palettes.active = pal_idx;
                let (n, toast) = state.palettes.deduplicate_active();
                emit_palette_toast(actions, toast);
                if n > 0 {
                    actions.palettes_changed = true;
                }
                close_menu = true;
            }
            ui.horizontal(|ui| {
                let half = (btn_w - 4.0) * 0.5;
                if ui
                    .add_sized([half, 22.0], egui::Button::new("New Palette"))
                    .clicked()
                {
                    state.palettes.create_new(&state.picker);
                    actions.palettes_changed = true;
                    close_menu = true;
                }
                if ui
                    .add_sized([half, 22.0], egui::Button::new("Dup Palette"))
                    .clicked()
                {
                    state.palettes.active = pal_idx;
                    if state.palettes.duplicate_active().is_some() {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
            });
            if state.palettes.decks.len() > 1
                && ui
                    .add_sized([btn_w, 22.0], egui::Button::new("Delete Palette"))
                    .clicked()
            {
                state.palettes.active = pal_idx;
                if state.palettes.delete_active() {
                    actions.palettes_changed = true;
                }
                close_menu = true;
            }
        },
    );

    if ctx.cumulative_frame_nr() > opened_frame {
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !resp.response.rect.contains(p))
        });
        if clicked_outside {
            close_menu = true;
        }
    }
    if close_menu {
        state.palettes.context_menu = None;
    }
}

fn draw_export_menu_popup(ctx: &egui::Context, state: &mut StudioState, actions: &mut UiActions) {
    let screen = ctx.content_rect();
    let popup_w = (screen.width() - 16.0).clamp(220.0, 292.0);
    let x = (screen.right() - popup_w - 10.0).max(screen.left() + 8.0);
    let y = (screen.top() + 42.0).min((screen.bottom() - 260.0).max(screen.top() + 8.0));

    let mut close_menu = false;
    let resp = popup_frame(
        ctx,
        "sloppaint_export_menu_popup",
        egui::pos2(x, y),
        popup_w - 16.0,
        |ui| {
            ui.horizontal(|ui| {
                ui.label(brand_rich("Export", 13.5));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("x").clicked() {
                        close_menu = true;
                    }
                });
            });
            ui.separator();

            if state.studio_mode == StudioMode::TexturePaint3D {
                if ui
                    .add_sized(
                        [ui.available_width(), 26.0],
                        egui::Button::new("PNG (3D Render)..."),
                    )
                    .on_hover_text("Export shaded 3D textured model view as .png")
                    .clicked()
                {
                    actions.save_3d_render_png_dialog = true;
                    close_menu = true;
                }
                if ui
                    .add_sized(
                        [ui.available_width(), 26.0],
                        egui::Button::new("PNG (UV Texture)..."),
                    )
                    .on_hover_text("Export flattened UV texture map as .png")
                    .clicked()
                {
                    actions.save_png_dialog = true;
                    close_menu = true;
                }
                ui.separator();
                ui.label(
                    egui::RichText::new("3D Turntable Export")
                        .small()
                        .color(TEXT_MUTED),
                );
                ui.horizontal(|ui| {
                    ui.label("Folder:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.anim_export_dir)
                            .desired_width((ui.available_width() - 36.0).max(80.0)),
                    );
                    if ui.small_button("...").clicked() {
                        actions.pick_anim_dir_dialog = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.anim_export_stem)
                            .desired_width((ui.available_width() - 10.0).max(80.0)),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.small("Size:");
                    for sz in [256u32, 512, 768, 1024] {
                        if ui
                            .selectable_label(state.turntable_size == sz, format!("{sz}"))
                            .clicked()
                        {
                            state.turntable_size = sz;
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Frames");
                    ui.add(egui::DragValue::new(&mut state.turntable_frames).range(8..=72));
                    ui.label("FPS");
                    ui.add(
                        egui::DragValue::new(&mut state.turntable_fps)
                            .range(4.0..=30.0)
                            .speed(0.5),
                    );
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if draw_gradient_button(
                        ui,
                        "Export GIF...",
                        egui::vec2((ui.available_width() * 0.48).max(100.0), 26.0),
                        6,
                    )
                    .clicked()
                    {
                        actions.save_gif_dialog = true;
                        close_menu = true;
                    }
                    if ui
                        .add_sized(
                            [ui.available_width(), 26.0],
                            egui::Button::new("PNG Sequence"),
                        )
                        .clicked()
                    {
                        actions.export_3d_png_sequence = true;
                        close_menu = true;
                    }
                });
                return;
            }

            if ui
                .add_sized(
                    [ui.available_width(), 26.0],
                    egui::Button::new("PNG (Flattened)..."),
                )
                .on_hover_text("Export flattened canvas as a .png image")
                .clicked()
            {
                actions.save_png_dialog = true;
                close_menu = true;
            }
            if ui
                .add_sized(
                    [ui.available_width(), 26.0],
                    egui::Button::new("PSD (Layered)..."),
                )
                .on_hover_text("Export layered Adobe Photoshop .psd file")
                .clicked()
            {
                actions.save_psd_dialog = true;
                close_menu = true;
            }

            let anim_label = if state.view.export_menu_anim_open {
                "Animation v"
            } else {
                "Animation >"
            };
            if ui
                .add_sized(
                    [ui.available_width(), 26.0],
                    egui::Button::selectable(state.view.export_menu_anim_open, anim_label),
                )
                .clicked()
            {
                state.view.export_menu_anim_open = !state.view.export_menu_anim_open;
            }

            if state.view.export_menu_anim_open {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Folder:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.anim_export_dir)
                            .desired_width((ui.available_width() - 36.0).max(80.0)),
                    );
                    if ui.small_button("...").clicked() {
                        actions.pick_anim_dir_dialog = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.anim_export_stem)
                            .desired_width((ui.available_width() - 10.0).max(80.0)),
                    );
                });

                ui.horizontal_wrapped(|ui| {
                    let is_grid =
                        matches!(state.anim_sheet_cfg.layout, SpriteSheetLayout::Grid { .. });
                    if ui.selectable_label(is_grid, "Grid").clicked() && !is_grid {
                        state.anim_sheet_cfg.layout = SpriteSheetLayout::Grid {
                            columns: None,
                            rows: None,
                        };
                    }
                    for (layout, label) in [
                        (SpriteSheetLayout::HorizontalStrip, "H-Strip"),
                        (SpriteSheetLayout::VerticalStrip, "V-Strip"),
                        (SpriteSheetLayout::PackedShelf, "Packed"),
                    ] {
                        if ui
                            .selectable_label(state.anim_sheet_cfg.layout == layout, label)
                            .clicked()
                        {
                            state.anim_sheet_cfg.layout = layout;
                        }
                    }
                });

                if let SpriteSheetLayout::Grid { columns, rows } = &mut state.anim_sheet_cfg.layout
                {
                    let mut grid_w = columns.unwrap_or(0);
                    let mut grid_h = rows.unwrap_or(0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Grid W")
                            .on_hover_text("Sprites per row (0 = Auto)");
                        if ui
                            .add(egui::DragValue::new(&mut grid_w).range(0..=64).speed(0.2))
                            .on_hover_text("Horizontal sprite count (0 = Auto)")
                            .changed()
                        {
                            *columns = (grid_w > 0).then_some(grid_w);
                        }
                        ui.label("Grid H")
                            .on_hover_text("Minimum sprite rows (0 = Auto)");
                        if ui
                            .add(egui::DragValue::new(&mut grid_h).range(0..=64).speed(0.2))
                            .on_hover_text("Vertical sprite count (0 = Auto)")
                            .changed()
                        {
                            *rows = (grid_h > 0).then_some(grid_h);
                        }
                    });
                }

                ui.horizontal_wrapped(|ui| {
                    ui.label("Pad");
                    ui.add(
                        egui::DragValue::new(&mut state.anim_sheet_cfg.padding_px).range(0..=32),
                    );
                    ui.checkbox(&mut state.anim_sheet_cfg.power_of_two, "POT");
                    ui.checkbox(&mut state.anim_sheet_cfg.trim_transparent, "Trim");
                });

                ui.label(
                    egui::RichText::new("Sprite Sheet Layers")
                        .small()
                        .color(TEXT_MUTED),
                );
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(!state.anim_sheet_per_layer, "Compressed (Single Sheet)")
                        .on_hover_text("Flatten all visible layers per frame into one sprite sheet")
                        .clicked()
                    {
                        state.anim_sheet_per_layer = false;
                    }
                    if ui
                        .selectable_label(state.anim_sheet_per_layer, "Per Layer (Same Size)")
                        .on_hover_text(
                            "Export every layer as its own sprite sheet with matching dimensions",
                        )
                        .clicked()
                    {
                        state.anim_sheet_per_layer = true;
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if draw_gradient_button(
                        ui,
                        "Export Sprite Sheet",
                        egui::vec2((ui.available_width() * 0.56).max(115.0), 26.0),
                        6,
                    )
                    .clicked()
                    {
                        actions.export_sprite_sheet = true;
                        close_menu = true;
                    }
                    if ui
                        .add_sized(
                            [ui.available_width(), 26.0],
                            egui::Button::new("PNG Sequence"),
                        )
                        .clicked()
                    {
                        actions.export_png_sequence = true;
                        close_menu = true;
                    }
                });
            }
            ui.separator();
            ui.label(egui::RichText::new("Timelapse").small().color(TEXT_MUTED));
            if ui
                .add_sized(
                    [ui.available_width(), 24.0],
                    egui::Button::new("Timelapse Recorder..."),
                )
                .on_hover_text("Open timelapse recorder controls")
                .clicked()
            {
                state.view.show_timelapse_window = true;
                close_menu = true;
            }
            let has_tl_frames = state.timelapse.frame_count > 0;
            ui.horizontal(|ui| {
                let half_w = ((ui.available_width() - 6.0) * 0.5).max(88.0);
                if ui
                    .add_enabled(
                        has_tl_frames,
                        egui::Button::new("Timelapse MP4...").min_size(egui::vec2(half_w, 24.0)),
                    )
                    .on_hover_text("Export recorded timelapse as pure-Rust H.264 .mp4")
                    .clicked()
                {
                    actions.save_timelapse_mp4_dialog = true;
                    close_menu = true;
                }
                if ui
                    .add_enabled(
                        has_tl_frames,
                        egui::Button::new("Timelapse GIF...").min_size(egui::vec2(half_w, 24.0)),
                    )
                    .on_hover_text("Export recorded timelapse as animated .gif")
                    .clicked()
                {
                    actions.save_timelapse_gif_dialog = true;
                    close_menu = true;
                }
            });
        },
    );

    let clicked_outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer
                .interact_pos()
                .is_some_and(|p| !resp.response.rect.contains(p) && p.y > screen.top() + 34.0)
    });
    if clicked_outside {
        close_menu = true;
    }
    if close_menu {
        state.view.show_export_menu = false;
    }
}

fn eye_toggle_button(ui: &mut egui::Ui, visible: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let c = rect.center();
        let col = if visible { TEXT_PRIMARY } else { TEXT_MUTED };
        let st = egui::Stroke::new(1.3, col);
        let top_arc = vec![
            egui::pos2(c.x - 7.0, c.y),
            egui::pos2(c.x - 3.0, c.y - 4.0),
            egui::pos2(c.x + 3.0, c.y - 4.0),
            egui::pos2(c.x + 7.0, c.y),
        ];
        let bot_arc = vec![
            egui::pos2(c.x - 7.0, c.y),
            egui::pos2(c.x - 3.0, c.y + 4.0),
            egui::pos2(c.x + 3.0, c.y + 4.0),
            egui::pos2(c.x + 7.0, c.y),
        ];
        p.add(egui::Shape::line(top_arc, st));
        p.add(egui::Shape::line(bot_arc, st));
        if visible {
            p.circle_filled(c, 2.3, col);
        } else {
            p.line_segment(
                [
                    egui::pos2(c.x - 6.0, c.y + 5.0),
                    egui::pos2(c.x + 6.0, c.y - 5.0),
                ],
                st,
            );
        }
    }
    resp
}

#[derive(Clone)]
struct CachedThumb {
    hash: u64,
    tex: egui::TextureHandle,
}

fn paint_layer_thumbnail(
    ctx: &egui::Context,
    doc_size: [u32; 2],
    ui: &mut egui::Ui,
    layer: &Layer,
) -> egui::Rect {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return rect;
    }
    let p = ui.painter();
    p.rect_filled(rect, 4.0, BG_WELL);

    match &layer.kind {
        LayerKind::Raster(grid) => {
            let hash = grid_version_hash(grid);
            let cache_id = egui::Id::unique("sloppaint_layer_thumbs");
            let cached: Option<CachedThumb> = ctx.data(|d| {
                d.get_temp::<HashMap<u64, CachedThumb>>(cache_id)
                    .and_then(|m| m.get(&layer.id.0).cloned())
            });
            let tex = if let Some(entry) = cached
                && entry.hash == hash
            {
                entry.tex
            } else {
                let img = build_grid_thumbnail(grid, doc_size, 24);
                let handle = ctx.load_texture(
                    format!("layer_thumb_{}", layer.id.0),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                ctx.data_mut(|d| {
                    let mut map = d
                        .get_temp::<HashMap<u64, CachedThumb>>(cache_id)
                        .unwrap_or_default();
                    map.insert(
                        layer.id.0,
                        CachedThumb {
                            hash,
                            tex: handle.clone(),
                        },
                    );
                    d.insert_temp(cache_id, map);
                });
                handle
            };
            p.image(
                tex.id(),
                rect.shrink(1.0),
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        LayerKind::Adjustment(_) => {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Adj",
                egui::FontId::proportional(9.5),
                ACCENT_VIOLET,
            );
        }
        LayerKind::Group { .. } => {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Dir",
                egui::FontId::proportional(9.5),
                TEXT_MUTED,
            );
        }
    }
    p.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(0.8, BORDER_CARD),
        egui::StrokeKind::Inside,
    );
    rect
}

fn grid_version_hash(grid: &TileGrid) -> u64 {
    let mut h = 0x517cc1b727220a95u64 ^ (grid.tiles().len() as u64);
    for tile in grid.tiles().values() {
        h ^= tile.version().wrapping_mul(0x9e3779b97f4a7c15);
    }
    h
}

fn build_grid_thumbnail(grid: &TileGrid, doc_size: [u32; 2], thumb_sz: usize) -> egui::ColorImage {
    let dw = doc_size[0].max(1) as f32;
    let dh = doc_size[1].max(1) as f32;
    let mut rgba = vec![0u8; thumb_sz * thumb_sz * 4];

    for ty in 0..thumb_sz {
        for tx in 0..thumb_sz {
            let chk = if ((tx / 4) + (ty / 4)) % 2 == 0 {
                [56.0f32, 62.0, 82.0]
            } else {
                [38.0f32, 42.0, 58.0]
            };
            let cx = ((tx as f32 + 0.5) / thumb_sz as f32 * dw) as i32;
            let cy = ((ty as f32 + 0.5) / thumb_sz as f32 * dh) as i32;
            let (coord, lx, ly) = TileGrid::canvas_to_tile(cx, cy);
            let src = grid
                .get_tile(coord)
                .and_then(|t| t.get_pixel(lx, ly).ok())
                .unwrap_or([0.0, 0.0, 0.0, 0.0]);
            let a = src[3].clamp(0.0, 1.0);
            let sr = paint_pigment::linear_to_srgb(src[0]) * 255.0;
            let sg = paint_pigment::linear_to_srgb(src[1]) * 255.0;
            let sb = paint_pigment::linear_to_srgb(src[2]) * 255.0;
            let idx = (ty * thumb_sz + tx) * 4;
            rgba[idx] = (sr * a + chk[0] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = (sg * a + chk[1] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = (sb * a + chk[2] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = 255;
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([thumb_sz, thumb_sz], &rgba)
}

// ── Floating Draggable Quick `Tools` Mini-HUD (open by default, toggleable) ──────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolParamField {
    BrushRadius,
    BrushOpacity,
    ToolRadius,
    ToolStrength,
    ToolHardness,
    SmudgeColorMix,
    FillTolerance,
}

#[derive(Debug, Clone, Copy)]
pub struct ToolParamSpec {
    pub field: ToolParamField,
    pub hud_label: &'static str,
    pub mobile_prefix: &'static str,
    pub min: f32,
    pub max: f32,
    pub mobile_speed: f32,
}

const BRUSH_TOOL_PARAMS: &[ToolParamSpec] = &[
    ToolParamSpec {
        field: ToolParamField::BrushRadius,
        hud_label: "Brush Size",
        mobile_prefix: "Sz:",
        min: 1.0,
        max: 128.0,
        mobile_speed: 0.5,
    },
    ToolParamSpec {
        field: ToolParamField::BrushOpacity,
        hud_label: "Opacity",
        mobile_prefix: "Op:",
        min: 0.02,
        max: 1.0,
        mobile_speed: 0.02,
    },
];

const ERASER_BLUR_PARAMS: &[ToolParamSpec] = &[
    ToolParamSpec {
        field: ToolParamField::ToolRadius,
        hud_label: "Size",
        mobile_prefix: "Sz:",
        min: 2.0,
        max: 120.0,
        mobile_speed: 0.5,
    },
    ToolParamSpec {
        field: ToolParamField::ToolStrength,
        hud_label: "Strength",
        mobile_prefix: "St:",
        min: 0.05,
        max: 1.0,
        mobile_speed: 0.02,
    },
    ToolParamSpec {
        field: ToolParamField::ToolHardness,
        hud_label: "Hardness",
        mobile_prefix: "Hd:",
        min: 0.0,
        max: 1.0,
        mobile_speed: 0.02,
    },
];

const SMUDGE_TOOL_PARAMS: &[ToolParamSpec] = &[
    ToolParamSpec {
        field: ToolParamField::ToolRadius,
        hud_label: "Size",
        mobile_prefix: "Sz:",
        min: 2.0,
        max: 120.0,
        mobile_speed: 0.5,
    },
    ToolParamSpec {
        field: ToolParamField::ToolStrength,
        hud_label: "Pull",
        mobile_prefix: "St:",
        min: 0.05,
        max: 1.0,
        mobile_speed: 0.02,
    },
    ToolParamSpec {
        field: ToolParamField::SmudgeColorMix,
        hud_label: "Mix",
        mobile_prefix: "Mx:",
        min: 0.0,
        max: 1.0,
        mobile_speed: 0.02,
    },
];

const LIQUIFY_TOOL_PARAMS: &[ToolParamSpec] = &[
    ToolParamSpec {
        field: ToolParamField::ToolRadius,
        hud_label: "Size",
        mobile_prefix: "Sz:",
        min: 4.0,
        max: 160.0,
        mobile_speed: 0.5,
    },
    ToolParamSpec {
        field: ToolParamField::ToolStrength,
        hud_label: "Force",
        mobile_prefix: "St:",
        min: 0.05,
        max: 1.0,
        mobile_speed: 0.02,
    },
];

const BUCKET_TOOL_PARAMS: &[ToolParamSpec] = &[ToolParamSpec {
    field: ToolParamField::FillTolerance,
    hud_label: "Tolerance",
    mobile_prefix: "Tol:",
    min: 0.0,
    max: 0.5,
    mobile_speed: 0.01,
}];

/// Single-source table mapping every [`ToolKind`] to its shared HUD/mobile slider specs.
#[must_use]
pub fn tool_param_specs(tool: ToolKind) -> &'static [ToolParamSpec] {
    match tool {
        ToolKind::Brush | ToolKind::LassoFill | ToolKind::Eyedropper => BRUSH_TOOL_PARAMS,
        ToolKind::Eraser | ToolKind::Blur => ERASER_BLUR_PARAMS,
        ToolKind::Smudge => SMUDGE_TOOL_PARAMS,
        ToolKind::Liquify => LIQUIFY_TOOL_PARAMS,
        ToolKind::BucketFill => BUCKET_TOOL_PARAMS,
        ToolKind::Select | ToolKind::Transform | ToolKind::Text => &[],
    }
}

fn tool_param_mut(state: &mut StudioState, field: ToolParamField) -> &mut f32 {
    match field {
        ToolParamField::BrushRadius => &mut state.brush.radius_px,
        ToolParamField::BrushOpacity => &mut state.brush.opacity,
        ToolParamField::ToolRadius => &mut state.tool_params.radius_px,
        ToolParamField::ToolStrength => &mut state.tool_params.strength,
        ToolParamField::ToolHardness => &mut state.tool_params.hardness,
        ToolParamField::SmudgeColorMix => &mut state.tool_params.smudge_color_mix,
        ToolParamField::FillTolerance => &mut state.tool_params.fill_tolerance,
    }
}

fn draw_tool_param_control(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    spec: &ToolParamSpec,
    compact_drag: bool,
) {
    let val = tool_param_mut(state, spec.field);
    if compact_drag {
        ui.add(
            egui::DragValue::new(val)
                .range(spec.min..=spec.max)
                .speed(spec.mobile_speed)
                .prefix(spec.mobile_prefix),
        );
    } else {
        ui.add(egui::Slider::new(val, spec.min..=spec.max).text(spec.hud_label));
    }
}

fn short_tool_name(tool: ToolKind) -> &'static str {
    match tool {
        ToolKind::Brush => "Brush",
        ToolKind::Eraser => "Erase",
        ToolKind::Smudge => "Smudge",
        ToolKind::Blur => "Blur",
        ToolKind::Liquify => "Liquify",
        ToolKind::LassoFill => "Lasso",
        ToolKind::Eyedropper => "Pick",
        ToolKind::BucketFill => "Bucket",
        ToolKind::Select => "Select",
        ToolKind::Transform => "Xform",
        ToolKind::Text => "Text",
    }
}

fn draw_tools_hud_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
    show_all_tools_grid: bool,
    actions: &mut UiActions,
) {
    if show_all_tools_grid {
        ui.horizontal_wrapped(|ui| {
            for kind in [
                ToolKind::Brush,
                ToolKind::Eraser,
                ToolKind::Smudge,
                ToolKind::Blur,
                ToolKind::Liquify,
                ToolKind::LassoFill,
                ToolKind::Eyedropper,
                ToolKind::BucketFill,
                ToolKind::Select,
                ToolKind::Transform,
                ToolKind::Text,
            ] {
                let active = state.readback().active_tool() == kind;
                if ui.selectable_label(active, short_tool_name(kind)).clicked() {
                    actions.set_tool = Some(kind);
                }
            }
        });
        ui.separator();
    } else {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    for kind in [ToolKind::Brush, ToolKind::LassoFill] {
                        let active = state.readback().active_tool() == kind;
                        if dock_icon_button(ui, active, |p, r, fg| {
                            draw_tool_glyph(p, r, kind, fg);
                        })
                        .clicked()
                        {
                            actions.set_tool = Some(kind);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    for kind in [ToolKind::Eyedropper, ToolKind::Eraser] {
                        let active = state.readback().active_tool() == kind;
                        if dock_icon_button(ui, active, |p, r, fg| {
                            draw_tool_glyph(p, r, kind, fg);
                        })
                        .clicked()
                        {
                            actions.set_tool = Some(kind);
                        }
                    }
                });
            });
            ui.add_space(4.0);
        });
    }

    for spec in tool_param_specs(state.readback().active_tool()) {
        draw_tool_param_control(ui, state, spec, false);
    }
    match state.readback().active_tool() {
        ToolKind::Brush
        | ToolKind::LassoFill
        | ToolKind::Eyedropper
        | ToolKind::Eraser
        | ToolKind::Blur
        | ToolKind::BucketFill => {}
        ToolKind::Smudge => {
            ui.separator();
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut state.tool_params.smudge_mix_mode,
                    SmudgeMixMode::Pigment,
                    "KM",
                );
                ui.selectable_value(
                    &mut state.tool_params.smudge_mix_mode,
                    SmudgeMixMode::Oklab,
                    "Oklab",
                );
                ui.selectable_value(
                    &mut state.tool_params.smudge_mix_mode,
                    SmudgeMixMode::Direct,
                    "RGB",
                );
            });
        }
        ToolKind::Liquify => {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                for (mode, name) in [
                    (LiquifyMode::Push, "Push"),
                    (LiquifyMode::TwirlCw, "Twirl+"),
                    (LiquifyMode::TwirlCcw, "Twirl-"),
                    (LiquifyMode::Pinch, "Pinch"),
                    (LiquifyMode::Bloat, "Bloat"),
                ] {
                    ui.selectable_value(&mut state.tool_params.liquify_mode, mode, name);
                }
            });
        }
        ToolKind::Text => {
            let rb = state.readback();
            let mut size_px = rb.text_size_px();
            let mut line_height = rb.text_line_height();
            let mut letter_spacing_px = rb.text_letter_spacing_px();
            let mut align = rb.text_align();
            let mut wrap_enabled = rb.text_wrap_enabled();
            let mut wrap_width_px = rb.text_wrap_width_px();
            let font_name = rb.text_font_name().to_string();
            let is_editing = rb.is_editing();

            if ui
                .add(egui::Slider::new(&mut size_px, 8.0..=256.0).text("Size"))
                .changed()
            {
                actions.text_set_size_px = Some(size_px);
            }
            if ui
                .add(egui::Slider::new(&mut line_height, 0.5..=2.5).text("Line Height"))
                .changed()
            {
                actions.text_set_line_height = Some(line_height);
            }
            if ui
                .add(egui::Slider::new(&mut letter_spacing_px, -10.0..=40.0).text("Letter Spacing"))
                .changed()
            {
                actions.text_set_letter_spacing_px = Some(letter_spacing_px);
            }
            ui.horizontal(|ui| {
                ui.label("Align");
                let left = ui.selectable_value(&mut align, TextAlign::Left, "Left");
                let center = ui.selectable_value(&mut align, TextAlign::Center, "Center");
                let right = ui.selectable_value(&mut align, TextAlign::Right, "Right");
                if left.changed() || center.changed() || right.changed() {
                    actions.text_set_align = Some(align);
                }
            });
            if ui.checkbox(&mut wrap_enabled, "Wrap").changed() {
                actions.text_toggle_wrap = true;
            }
            if wrap_enabled
                && ui
                    .add(egui::Slider::new(&mut wrap_width_px, 32.0..=2048.0).text("Width"))
                    .changed()
            {
                actions.text_set_wrap_width_px = Some(wrap_width_px);
            }
            ui.horizontal(|ui| {
                ui.small(egui::RichText::new(format!("Font: {font_name}")).color(TEXT_MUTED));
                if ui
                    .small_button("Font…")
                    .on_hover_text("Load a .ttf/.otf/.ttc font file")
                    .clicked()
                {
                    actions.text_open_font_dialog = true;
                }
                if ui
                    .small_button("Default")
                    .on_hover_text("Use the bundled fallback font")
                    .clicked()
                {
                    actions.text_use_default_font = true;
                }
            });
            ui.separator();
            if is_editing {
                ui.horizontal(|ui| {
                    if ui
                        .button(egui::RichText::new("Apply").strong().color(ACCENT_VIOLET))
                        .on_hover_text("Commit text (Enter)")
                        .clicked()
                    {
                        actions.text_apply = true;
                    }
                    if ui
                        .button("Cancel")
                        .on_hover_text("Discard text (Esc)")
                        .clicked()
                    {
                        actions.text_cancel = true;
                    }
                });
                ui.small(
                    egui::RichText::new("Enter applies · Shift+Enter newline · Esc cancels")
                        .color(TEXT_MUTED),
                );
            } else {
                ui.small(
                    egui::RichText::new("Click the canvas to place text (T).").color(TEXT_MUTED),
                );
            }
        }
        ToolKind::Select => {
            ui.add(
                egui::Slider::new(&mut state.select_options.feather_px, 0.0..=32.0).text("Feather"),
            );
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut state.select_options.shape, SelectShape::Rect, "Rect");
                ui.selectable_value(
                    &mut state.select_options.shape,
                    SelectShape::Ellipse,
                    "Ellipse",
                );
                ui.selectable_value(&mut state.select_options.shape, SelectShape::Lasso, "Lasso");
                ui.selectable_value(
                    &mut state.select_options.shape,
                    SelectShape::MagicWand,
                    "Wand",
                );
            });
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(
                    &mut state.select_options.op,
                    SelectionOp::Replace,
                    "Replace",
                );
                ui.selectable_value(&mut state.select_options.op, SelectionOp::Add, "Add");
                ui.selectable_value(&mut state.select_options.op, SelectionOp::Subtract, "Sub");
                ui.selectable_value(&mut state.select_options.op, SelectionOp::Intersect, "Int");
            });
            if state.select_options.shape == SelectShape::MagicWand {
                ui.add(
                    egui::Slider::new(&mut state.select_options.wand_tolerance, 0.0..=0.5)
                        .text("Tol"),
                );
            }
            ui.horizontal_wrapped(|ui| {
                if ui.small_button("All").clicked() {
                    actions.select_all = true;
                }
                if ui.small_button("Clear").clicked() {
                    actions.clear_selection = true;
                }
                if ui.small_button("Invert").clicked() {
                    actions.invert_selection = true;
                }
                if !selection.is_empty() {
                    if ui.small_button("Fill").clicked() {
                        actions.fill_selection = true;
                    }
                    if ui.small_button("Del").clicked() {
                        actions.delete_selected = true;
                    }
                }
            });
        }
        ToolKind::Transform => {
            ui.small(if overlay.transform_active {
                "Drag canvas or edit below"
            } else {
                "Transform ready"
            });
            ui.separator();
            if !overlay.transform_active {
                if ui.button("Begin Transform").clicked() {
                    actions.begin_transform = true;
                }
            } else {
                let mut tx = overlay.transform_translate[0];
                let mut ty = overlay.transform_translate[1];
                let mut sx = overlay.transform_scale[0];
                let mut sy = overlay.transform_scale[1];
                let mut deg = overlay.transform_rotation_deg;
                let mut edited = false;
                edited |= ui
                    .add(egui::Slider::new(&mut tx, -1500.0..=1500.0).text("X"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut ty, -1500.0..=1500.0).text("Y"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut sx, -3.0..=3.0).text("ScaleX"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut sy, -3.0..=3.0).text("ScaleY"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut deg, -180.0..=180.0).text("Rot°"))
                    .changed();
                if edited {
                    actions.update_transform = Some(([tx, ty], [sx, sy], deg));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("Flip H").clicked() {
                        actions.flip_transform_h = true;
                    }
                    if ui.small_button("Flip V").clicked() {
                        actions.flip_transform_v = true;
                    }
                    if ui.small_button("90°").clicked() {
                        actions.rotate_transform_90 = true;
                    }
                    if ui.small_button("Apply").clicked() {
                        actions.commit_transform = true;
                    }
                    if ui.small_button("Cancel").clicked() {
                        actions.cancel_transform = true;
                    }
                });
            }
        }
    }
}

fn draw_status_toast(
    ctx: &egui::Context,
    state: &StudioState,
    compact_ui: bool,
    actions: &mut UiActions,
) {
    let Some(msg) = state.readback().toast().current().map(str::to_owned) else {
        return;
    };
    let toast_id = egui::Id::unique("sloppaint_toast_timer");
    let now = ctx.input(|i| i.time);
    let started_at: f64 = match ctx.data(|d| d.get_temp::<(String, f64)>(toast_id)) {
        Some((prev, t0)) if prev == msg => t0,
        _ => {
            ctx.data_mut(|d| d.insert_temp(toast_id, (msg.clone(), now)));
            now
        }
    };
    let elapsed = now - started_at;
    let is_err = state.readback().toast().is_error();
    let ttl = if is_err { 6.5 } else { 4.0 };
    if elapsed >= ttl {
        actions.dismiss_toast();
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(250));

    let y_off = if compact_ui {
        -132.0
    } else if state.view.show_timeline_bar {
        -56.0
    } else {
        -16.0
    };
    let t = active_theme();
    let max_w = (ctx.content_rect().width() - 32.0).clamp(180.0, 480.0);
    let stroke_col = if is_err { ERROR_STROKE } else { t.border_card };
    let text_col = if is_err { ERROR_TEXT } else { t.text_primary };

    egui::Area::new(egui::Id::unique("sloppaint_status_toast_area"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, y_off))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(t.toast_fill)
                .stroke(egui::Stroke::new(1.2, stroke_col))
                .corner_radius(egui::CornerRadius::same(RADIUS_TOAST))
                .inner_margin(egui::Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.set_max_width(max_w);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(&msg).small().color(text_col));
                        if ui.small_button("×").on_hover_text("Dismiss").clicked() {
                            actions.dismiss_toast();
                        }
                    });
                });
        });
}

fn draw_tools_hud(
    ctx: &egui::Context,
    state: &mut StudioState,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let default_y = (screen.height() - 185.0).max(160.0);
    let default_x = 70.0;
    let mut open = state.view.show_tools_hud;
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Tools",
            width: 248.0,
            max_width: 260.0,
            default_pos: Some([default_x, default_y]),
            resizable: false,
            scroll_salt_and_height: None,
        },
        Some(&mut open),
        |ui| {
            draw_tools_hud_contents(ui, state, selection, overlay, false, actions);
        },
    );
    state.view.show_tools_hud = open;
}

// ── Floating Draggable `Brush Editor` Window (open by default, toggleable) ───────────────────────

fn draw_brush_editor_window(ctx: &egui::Context, state: &mut StudioState, actions: &mut UiActions) {
    let screen = ctx.content_rect();
    let narrow_desktop = screen.width() < 920.0;
    let default_x = if narrow_desktop {
        70.0
    } else {
        (screen.width() - 566.0).max(326.0)
    };
    let default_y = if narrow_desktop {
        (screen.height() - 525.0).max(58.0)
    } else {
        (screen.height() - 360.0).max(160.0)
    };

    let mut open = state.view.show_brush_editor;
    const PANEL_INNER_W: f32 = 250.0;
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Brush Editor",
            width: 268.0,
            max_width: 276.0,
            default_pos: Some([default_x, default_y]),
            resizable: false,
            scroll_salt_and_height: None,
        },
        Some(&mut open),
        |ui| {
            draw_brush_editor_contents(ctx, ui, state, PANEL_INNER_W, actions);
        },
    );
    state.view.show_brush_editor = open;
}

fn draw_brush_editor_contents(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &mut StudioState,
    panel_w: f32,
    actions: &mut UiActions,
) {
    ui.set_width(panel_w);
    ui.set_max_width(panel_w);
    // Top preview card row matching mockup: Tip Bitmap well + Live S-Curve stroke well.
    ui.horizontal(|ui| {
        draw_brush_tip_preview(ctx, ui, state);
        draw_brush_stroke_preview(ctx, ui, state, (panel_w - 60.0).max(120.0));
    });
    ui.add_space(4.0);

    // Preset dropdown + quick Import/Delete pill.
    let active_name = state
        .active_preset
        .and_then(|i| state.presets.get(i))
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "Custom Brush".to_string());
    ui.horizontal(|ui| {
        let mut selected_opt = None;
        egui::ComboBox::from_id_salt("brush_editor_preset_combo")
            .width((panel_w - 208.0).max(56.0))
            .selected_text(&active_name)
            .show_ui(ui, |ui| {
                for (idx, preset) in state.presets.iter().enumerate() {
                    if ui
                        .selectable_label(state.active_preset == Some(idx), &preset.name)
                        .clicked()
                    {
                        selected_opt = Some(idx);
                    }
                }
            });
        if let Some(idx) = selected_opt {
            actions.select_brush_preset = Some(idx);
        }
        if let Some(idx) = state.active_preset
            && ui
                .small_button("Ren")
                .on_hover_text("Rename active brush preset")
                .clicked()
        {
            state.view.brush_rename_target = Some((idx, active_name.clone()));
        }
        if ui
            .small_button("Save")
            .on_hover_text("Save current brush settings to active preset & disk")
            .clicked()
        {
            actions.save_brush_settings = true;
        }
        if ui
            .small_button("+")
            .on_hover_text("Save current settings as a new brush preset copy")
            .clicked()
        {
            actions.duplicate_brush_preset = true;
        }
        if ui
            .small_button("Imp")
            .on_hover_text("Import .slopbrush/.abr/.sut/.brush")
            .clicked()
        {
            actions.open_brush_dialog = true;
        }
        if ui
            .small_button("Exp")
            .on_hover_text("Export active brush (.slopbrush or .brush)")
            .clicked()
        {
            actions.save_brush_dialog = true;
        }
        if let Some(idx) = state.active_preset
            && ui
                .small_button("x")
                .on_hover_text("Delete active brush preset")
                .clicked()
        {
            actions.delete_brush_preset = Some(idx);
        }
    });

    if let Some((target_idx, _)) = state.view.brush_rename_target.clone() {
        let mut commit = false;
        let mut cancel = false;
        let mut new_name = String::new();
        ui.horizontal(|ui| {
            if let Some((_, buf)) = &mut state.view.brush_rename_target {
                let edit = ui.add(
                    egui::TextEdit::singleline(buf)
                        .desired_width((panel_w - 98.0).max(80.0))
                        .hint_text("Brush name"),
                );
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cancel = true;
                }
                if ui.small_button("OK").clicked() {
                    commit = true;
                }
                if ui.small_button("Cancel").clicked() {
                    cancel = true;
                }
                new_name = buf.clone();
            }
        });
        if commit {
            if !new_name.trim().is_empty() {
                actions.rename_brush_preset = Some((target_idx, new_name));
            }
            state.view.brush_rename_target = None;
        } else if cancel {
            state.view.brush_rename_target = None;
        }
    }

    // Clean sub-tabs keeping Brush Editor compact while preserving every PS/CSP/Procreate control.
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(
            &mut state.view.brush_editor_tab,
            BrushEditorTab::Basic,
            "Basic",
        );
        ui.selectable_value(
            &mut state.view.brush_editor_tab,
            BrushEditorTab::ShapeTaper,
            "Shape",
        );
        ui.selectable_value(
            &mut state.view.brush_editor_tab,
            BrushEditorTab::ScatterJitter,
            "Scatter",
        );
        ui.selectable_value(
            &mut state.view.brush_editor_tab,
            BrushEditorTab::ColorGrain,
            "Wet/Grain",
        );
        ui.selectable_value(
            &mut state.view.brush_editor_tab,
            BrushEditorTab::Pressure,
            "Pressure",
        );
        ui.selectable_value(
            &mut state.view.brush_editor_tab,
            BrushEditorTab::Tilt,
            "Tilt",
        );
        ui.selectable_value(
            &mut state.view.brush_editor_tab,
            BrushEditorTab::Presets,
            "Packs",
        );
    });
    ui.separator();

    match state.view.brush_editor_tab {
        BrushEditorTab::Basic => {
            ui.add(egui::Slider::new(&mut state.brush.radius_px, 1.0..=128.0).text("Size"));
            ui.add(egui::Slider::new(&mut state.brush.opacity, 0.02..=1.0).text("Opacity"));
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.stabilization, 0.0..=1.0)
                    .text("Smoothing"),
            );
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Mode").small().color(TEXT_MUTED));
                ui.selectable_value(
                    &mut state.brush_dynamics.smoothing_mode,
                    SmoothingMode::MovingAverage,
                    "Moving Avg",
                );
                ui.selectable_value(
                    &mut state.brush_dynamics.smoothing_mode,
                    SmoothingMode::PulledString,
                    "Pulled String",
                );
            });
            ui.add(egui::Slider::new(&mut state.brush.flow, 0.02..=1.0).text("Flow"));
            ui.add(egui::Slider::new(&mut state.brush.hardness, 0.0..=1.0).text("Hardness"));
            ui.add(egui::Slider::new(&mut state.brush.spacing_ratio, 0.02..=2.0).text("Spacing"));
        }
        BrushEditorTab::ShapeTaper => {
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.angle_deg, -180.0..=180.0)
                    .text("Angle °"),
            );
            ui.checkbox(&mut state.brush_dynamics.follow_direction, "Azimuth Follow");
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.roundness, 0.05..=1.0)
                    .text("Roundness"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.min_roundness, 0.02..=1.0)
                    .text("Min Roundness"),
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut state.brush_dynamics.flip_x, "Flip X");
                ui.checkbox(&mut state.brush_dynamics.flip_y, "Flip Y");
                ui.checkbox(&mut state.brush_dynamics.anti_alias, "AA");
            });
            ui.separator();
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.taper_start, 0.0..=1.0)
                    .text("Taper Start"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.taper_end, 0.0..=1.0).text("Taper End"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.taper_size, 0.0..=1.0)
                    .text("Taper Size"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.taper_opacity, 0.0..=1.0)
                    .text("Taper Opac"),
            );
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .small_button("Load Tip Image…")
                    .on_hover_text("Use a PNG/JPEG/WebP/BMP image as the active brush tip mask")
                    .clicked()
                {
                    actions.open_brush_tip_image_dialog = true;
                }
                if ui
                    .small_button("Reset Tip")
                    .on_hover_text("Clear the custom tip back to the procedural dab falloff")
                    .clicked()
                {
                    actions.reset_brush_tip = true;
                }
            });
        }
        BrushEditorTab::ScatterJitter => {
            ui.add(egui::Slider::new(&mut state.brush_dynamics.scatter, 0.0..=2.0).text("Scatter"));
            ui.checkbox(
                &mut state.brush_dynamics.scatter_both_axes,
                "Scatter Both Axes",
            );
            ui.add(egui::Slider::new(&mut state.brush_dynamics.count, 1..=8).text("Count"));
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.count_jitter, 0.0..=1.0)
                    .text("Count Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.size_jitter, 0.0..=1.0)
                    .text("Size Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.opacity_jitter, 0.0..=1.0)
                    .text("Opacity Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.flow_jitter, 0.0..=1.0)
                    .text("Flow Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.angle_jitter_deg, 0.0..=360.0)
                    .text("Angle Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.roundness_jitter, 0.0..=1.0)
                    .text("Roundness Jitter"),
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut state.brush_dynamics.flip_x_jitter, "Flip X Jit");
                ui.checkbox(&mut state.brush_dynamics.flip_y_jitter, "Flip Y Jit");
            });
        }
        BrushEditorTab::ColorGrain => {
            ui.add(egui::Slider::new(&mut state.brush.wetness, 0.0..=1.0).text("Wetness"));
            ui.add(
                egui::Slider::new(&mut state.brush.pickup_rate, 0.0..=1.0)
                    .text("Pickup")
                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
            );
            ui.add(
                egui::Slider::new(&mut state.brush.depletion_rate, 0.0..=0.05)
                    .fixed_decimals(4)
                    .text("Deplete"),
            );
            ui.add(egui::Slider::new(&mut state.impasto_strength, 0.0..=2.0).text("Impasto"));
            draw_impasto_lighting_controls(
                ui,
                &mut state.impasto_light_angle_deg,
                &mut state.impasto_light_elevation_deg,
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.wet_edges, 0.0..=1.0).text("Wet Edges"),
            );
            ui.separator();
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.hue_jitter, 0.0..=1.0)
                    .text("Hue Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.saturation_jitter, 0.0..=1.0)
                    .text("Sat Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.brightness_jitter, 0.0..=1.0)
                    .text("Val Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.secondary_color_mix, 0.0..=1.0)
                    .text("2nd Mix"),
            );
            ui.separator();
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.grain_depth, 0.0..=1.0)
                    .text("Grain Depth"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.grain_scale, 0.2..=4.0)
                    .text("Grain Scale"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.grain_contrast, 0.2..=3.0)
                    .text("Contrast"),
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut state.brush_dynamics.grain_moving, "Moving");
                ui.checkbox(&mut state.brush_dynamics.grain_invert, "Invert");
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .small_button("Load Grain Image…")
                    .on_hover_text(
                        "Use a PNG/JPEG/WebP/BMP image as the active brush paper/grain texture",
                    )
                    .clicked()
                {
                    actions.open_brush_grain_image_dialog = true;
                }
                if ui
                    .small_button("Reset Grain")
                    .on_hover_text("Clear the custom grain back to the procedural paper texture")
                    .clicked()
                {
                    actions.reset_brush_grain = true;
                }
            });
        }
        BrushEditorTab::Pressure => {
            ui.horizontal(|ui| {
                for (ch, label) in [
                    (PressureChannel::Size, "Size"),
                    (PressureChannel::Opacity, "Opacity"),
                    (PressureChannel::Flow, "Flow"),
                    (PressureChannel::Pickup, "Pickup"),
                ] {
                    ui.selectable_value(&mut state.view.active_pressure_channel, ch, label);
                }
            });
            ui.add_space(4.0);
            let curve = match state.view.active_pressure_channel {
                PressureChannel::Size => &mut state.brush_dynamics.pressure_curves.size,
                PressureChannel::Opacity => &mut state.brush_dynamics.pressure_curves.opacity,
                PressureChannel::Flow => &mut state.brush_dynamics.pressure_curves.flow,
                PressureChannel::Pickup => &mut state.brush_dynamics.pressure_curves.pickup,
            };
            draw_pressure_curve_editor(ui, curve, (panel_w - 8.0).max(160.0));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.small_button("Linear").clicked() {
                    *curve = paint_core::PressureCurve::linear();
                }
                if ui.small_button("Soft").clicked() {
                    *curve = paint_core::PressureCurve::from_gamma(0.5);
                }
                if ui.small_button("Hard").clicked() {
                    *curve = paint_core::PressureCurve::from_gamma(2.0);
                }
                if ui.small_button("Flat").clicked() {
                    *curve = paint_core::PressureCurve::flat_one();
                }
            });
            ui.small(
                egui::RichText::new("Drag any handle to shape response (X: pressure, Y: output)")
                    .color(TEXT_MUTED),
            );
        }
        BrushEditorTab::Tilt => {
            let tilt = &mut state.brush_dynamics.tilt;
            ui.checkbox(&mut tilt.enabled, "Enable Stylus Tilt");
            ui.separator();
            ui.add_enabled_ui(tilt.enabled, |ui| {
                ui.label(
                    egui::RichText::new("Tilt Altitude")
                        .strong()
                        .small()
                        .color(TEXT_PRIMARY),
                );
                ui.add(
                    egui::Slider::new(&mut tilt.altitude_angle_deg, 5.0..=90.0)
                        .text("Tilt Angle °"),
                );
                ui.add(
                    egui::Slider::new(&mut tilt.altitude_size, -1.0..=2.0)
                        .text("Size")
                        .custom_formatter(|v, _| format!("{:+.0}%", v * 100.0)),
                );
                ui.add(
                    egui::Slider::new(&mut tilt.altitude_opacity, -1.0..=1.0)
                        .text("Opacity")
                        .custom_formatter(|v, _| format!("{:+.0}%", v * 100.0)),
                );
                ui.add(
                    egui::Slider::new(&mut tilt.altitude_roundness, 0.0..=1.0)
                        .text("Roundness")
                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                );
                ui.add(
                    egui::Slider::new(&mut tilt.altitude_hardness, -1.0..=1.0)
                        .text("Hardness")
                        .custom_formatter(|v, _| format!("{:+.0}%", v * 100.0)),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new("Tilt Azimuth")
                        .strong()
                        .small()
                        .color(TEXT_PRIMARY),
                );
                ui.checkbox(&mut tilt.azimuth_follow, "Follow Azimuth");
                ui.add_enabled_ui(tilt.azimuth_follow, |ui| {
                    ui.add(
                        egui::Slider::new(&mut tilt.azimuth_offset_deg, -180.0..=180.0)
                            .text("Offset °"),
                    );
                    ui.add(
                        egui::Slider::new(&mut tilt.azimuth_strength, 0.0..=1.0)
                            .text("Strength")
                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                    );
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.small_button("Pencil Shade").clicked() {
                    *tilt = paint_core::BrushTiltSettings {
                        enabled: true,
                        altitude_angle_deg: 55.0,
                        altitude_size: 1.4,
                        altitude_opacity: -0.45,
                        altitude_roundness: 0.55,
                        altitude_hardness: -0.45,
                        azimuth_follow: true,
                        azimuth_offset_deg: 0.0,
                        azimuth_strength: 1.0,
                    };
                }
                if ui.small_button("Calligraphy").clicked() {
                    *tilt = paint_core::BrushTiltSettings {
                        enabled: true,
                        altitude_angle_deg: 70.0,
                        altitude_size: 0.35,
                        altitude_opacity: 0.0,
                        altitude_roundness: 0.75,
                        altitude_hardness: 0.0,
                        azimuth_follow: true,
                        azimuth_offset_deg: 35.0,
                        azimuth_strength: 1.0,
                    };
                }
                if ui.small_button("Reset").clicked() {
                    *tilt = paint_core::BrushTiltSettings::default();
                }
            });
        }
        BrushEditorTab::Presets => {
            egui::ScrollArea::vertical()
                .max_height(124.0)
                .id_salt("sloppaint_brush_packs_scroll")
                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                .show(ui, |ui| {
                    for (idx, preset) in state.presets.iter().enumerate() {
                        let selected = state.active_preset == Some(idx);
                        let src_tag = state
                            .preset_sources
                            .get(idx)
                            .and_then(|s| s.as_deref())
                            .map(|p| {
                                let name = std::path::Path::new(p)
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or(p);
                                format!(" [{name}]")
                            })
                            .unwrap_or_default();
                        ui.horizontal(|ui| {
                            ui.allocate_ui(egui::vec2((panel_w - 72.0).max(110.0), 20.0), |ui| {
                                if ui
                                    .add(
                                        egui::Button::selectable(
                                            selected,
                                            format!("{}{src_tag}", preset.name),
                                        )
                                        .truncate(),
                                    )
                                    .clicked()
                                {
                                    actions.select_brush_preset = Some(idx);
                                }
                            });
                            if ui
                                .small_button("Ren")
                                .on_hover_text("Rename preset")
                                .clicked()
                            {
                                state.view.brush_rename_target = Some((idx, preset.name.clone()));
                            }
                            if ui
                                .small_button("x")
                                .on_hover_text("Delete preset")
                                .clicked()
                            {
                                actions.delete_brush_preset = Some(idx);
                            }
                        });
                    }
                });

            if let Some(active_src) = state
                .active_preset
                .and_then(|i| state.preset_sources.get(i))
                .and_then(|s| s.clone())
            {
                ui.horizontal(|ui| {
                    let label = std::path::Path::new(&active_src)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&active_src);
                    ui.small(format!("File: {label}"));
                    if ui.small_button("Delete Brush File").clicked() {
                        actions.delete_brush_pack = Some(active_src);
                    }
                });
            }
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.view.brush_import_draft)
                        .desired_width(130.0)
                        .hint_text(".abr, .sut, .brush..."),
                );
                if ui.small_button("Load").clicked() {
                    actions.import_brush = Some(state.view.brush_import_draft.clone());
                }
            });
            ui.horizontal(|ui| {
                if ui.small_button("Browse File...").clicked() {
                    actions.open_brush_dialog = true;
                }
                if ui.small_button("Folder...").clicked() {
                    actions.open_brush_dir_dialog = true;
                }
            });
        }
    }
}

fn draw_impasto_lighting_controls(ui: &mut egui::Ui, angle_deg: &mut f32, elevation_deg: &mut f32) {
    ui.horizontal(|ui| {
        let dial_size = 44.0;
        let (rect, resp) = ui.allocate_exact_size(
            egui::vec2(dial_size, dial_size),
            egui::Sense::click_and_drag(),
        );
        let center = rect.center();
        let radius = dial_size * 0.44;
        if (resp.dragged() || resp.clicked())
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let dx = pos.x - center.x;
            let dy = pos.y - center.y;
            if dx * dx + dy * dy > 4.0 {
                *angle_deg = dy.atan2(dx).to_degrees().rem_euclid(360.0);
            }
        }
        let rad = angle_deg.to_radians();
        let tip = center + egui::vec2(rad.cos(), rad.sin()) * (radius * 0.85);
        let p = ui.painter();
        p.circle_filled(center, radius, BG_WELL);
        p.circle_stroke(center, radius, egui::Stroke::new(1.0, BORDER_CARD));
        p.line_segment([center, tip], egui::Stroke::new(1.8, ACCENT_VIOLET));
        p.circle_filled(tip, 3.6, egui::Color32::WHITE);
        resp.on_hover_text("Drag to adjust impasto light direction");

        ui.vertical(|ui| {
            ui.add(
                egui::Slider::new(angle_deg, 0.0..=360.0)
                    .fixed_decimals(0)
                    .suffix("°")
                    .text("Light Angle"),
            );
            ui.add(
                egui::Slider::new(elevation_deg, 10.0..=85.0)
                    .fixed_decimals(0)
                    .suffix("°")
                    .text("Light Pitch"),
            );
        });
    });
}

fn draw_pressure_curve_editor(ui: &mut egui::Ui, curve: &mut paint_core::PressureCurve, w: f32) {
    let h = 140.0;
    let pad = 10.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click_and_drag());
    let plot = rect.shrink(pad);
    let t = active_theme();
    let p = ui.painter();

    p.rect_filled(rect, egui::CornerRadius::same(RADIUS_INNER), BG_WELL);
    p.rect_stroke(
        rect,
        egui::CornerRadius::same(RADIUS_INNER),
        egui::Stroke::new(1.0, BORDER_CARD),
        egui::StrokeKind::Inside,
    );

    // Subtle 4x4 grid + linear reference diagonal.
    let grid_stroke = egui::Stroke::new(0.6, egui::Color32::from_white_alpha(22));
    for i in 1..4 {
        let f = i as f32 / 4.0;
        let gx = egui::lerp(plot.left()..=plot.right(), f);
        let gy = egui::lerp(plot.bottom()..=plot.top(), f);
        p.line_segment(
            [egui::pos2(gx, plot.top()), egui::pos2(gx, plot.bottom())],
            grid_stroke,
        );
        p.line_segment(
            [egui::pos2(plot.left(), gy), egui::pos2(plot.right(), gy)],
            grid_stroke,
        );
    }
    p.line_segment(
        [plot.left_bottom(), plot.right_top()],
        egui::Stroke::new(0.9, egui::Color32::from_white_alpha(45)),
    );

    let to_screen = |pt: [f32; 2]| {
        egui::pos2(
            egui::lerp(plot.left()..=plot.right(), pt[0].clamp(0.0, 1.0)),
            egui::lerp(plot.bottom()..=plot.top(), pt[1].clamp(0.0, 1.0)),
        )
    };
    let to_norm = |pos: egui::Pos2| {
        [
            ((pos.x - plot.left()) / plot.width().max(1.0)).clamp(0.0, 1.0),
            ((plot.bottom() - pos.y) / plot.height().max(1.0)).clamp(0.0, 1.0),
        ]
    };

    let drag_id = ui.scope_id().with("pressure_curve_drag_idx");
    if resp.drag_started()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let mut best = 0usize;
        let mut best_d = f32::MAX;
        for (i, &pt) in curve.points.iter().enumerate() {
            let d = to_screen(pt).distance(pos);
            if d < best_d {
                best_d = d;
                best = i;
            }
        }
        if best_d <= 28.0 {
            ui.ctx().data_mut(|d| d.insert_temp(drag_id, best));
        } else {
            ui.ctx().data_mut(|d| d.remove_temp::<usize>(drag_id));
        }
    }
    if resp.dragged()
        && let Some(idx) = ui.ctx().data(|d| d.get_temp::<usize>(drag_id))
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let [nx, ny] = to_norm(pos);
        curve.points[idx][1] = ny;
        if idx == 1 || idx == 2 {
            curve.points[idx][0] = nx;
        }
        *curve = curve.sanitized();
    }
    if resp.drag_stopped() {
        ui.ctx().data_mut(|d| d.remove_temp::<usize>(drag_id));
    }

    let safe = curve.sanitized();
    let samples = 40usize;
    let mut line_pts = Vec::with_capacity(samples + 1);
    for i in 0..=samples {
        let x = i as f32 / samples as f32;
        line_pts.push(to_screen([x, safe.eval(x)]));
    }
    p.add(egui::Shape::line(
        line_pts,
        egui::Stroke::new(2.0, t.accent_primary),
    ));

    for (i, &pt) in safe.points.iter().enumerate() {
        let sp = to_screen(pt);
        let fill = if i == 0 || i == 3 {
            t.accent_secondary
        } else {
            TEXT_PRIMARY
        };
        p.circle_filled(sp, 5.5, fill);
        p.circle_stroke(sp, 5.5, egui::Stroke::new(1.5, t.accent_primary));
    }
}

fn brush_preview_hash(state: &StudioState, w: usize, h: usize) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    w.hash(&mut hasher);
    h.hash(&mut hasher);
    state.active_preset.hash(&mut hasher);
    if let Some(idx) = state.active_preset
        && let Some(preset) = state.presets.get(idx)
    {
        preset.name.hash(&mut hasher);
        if let Some(ref tip) = preset.tip {
            (tip.width, tip.height, tip.alpha.len()).hash(&mut hasher);
            if let Some(&first) = tip.alpha.first() {
                first.to_bits().hash(&mut hasher);
            }
            if let Some(&mid) = tip.alpha.get(tip.alpha.len() / 2) {
                mid.to_bits().hash(&mut hasher);
            }
        }
        if let Some(ref grain) = preset.texture {
            (grain.width, grain.height, grain.alpha.len()).hash(&mut hasher);
        }
    }
    let b = &state.brush;
    for f in [
        b.radius_px,
        b.opacity,
        b.flow,
        b.hardness,
        b.spacing_ratio,
        b.wetness,
        b.pickup_rate,
        b.depletion_rate,
        b.pressure_size_curve,
        b.pressure_flow_curve,
        state.impasto_strength,
    ] {
        f.to_bits().hash(&mut hasher);
    }
    let d = &state.brush_dynamics;
    for f in [
        d.angle_deg,
        d.roundness,
        d.min_roundness,
        d.taper_start,
        d.taper_end,
        d.taper_size,
        d.taper_opacity,
        d.scatter,
        d.count_jitter,
        d.size_jitter,
        d.opacity_jitter,
        d.flow_jitter,
        d.angle_jitter_deg,
        d.roundness_jitter,
        d.wet_edges,
        d.hue_jitter,
        d.saturation_jitter,
        d.brightness_jitter,
        d.secondary_color_mix,
        d.grain_depth,
        d.grain_scale,
        d.grain_contrast,
        d.stabilization,
    ] {
        f.to_bits().hash(&mut hasher);
    }
    for flag in [
        d.follow_direction,
        d.flip_x,
        d.flip_y,
        d.anti_alias,
        d.scatter_both_axes,
        d.flip_x_jitter,
        d.flip_y_jitter,
        d.grain_moving,
        d.grain_invert,
    ] {
        flag.hash(&mut hasher);
    }
    d.count.hash(&mut hasher);
    let pc = d.pressure_curves;
    for curve in [pc.size, pc.opacity, pc.flow, pc.pickup] {
        for pt in curve.points {
            pt[0].to_bits().hash(&mut hasher);
            pt[1].to_bits().hash(&mut hasher);
        }
    }
    let tl = d.tilt;
    tl.enabled.hash(&mut hasher);
    tl.azimuth_follow.hash(&mut hasher);
    for f in [
        tl.altitude_angle_deg,
        tl.altitude_size,
        tl.altitude_opacity,
        tl.altitude_roundness,
        tl.altitude_hardness,
        tl.azimuth_offset_deg,
        tl.azimuth_strength,
    ] {
        f.to_bits().hash(&mut hasher);
    }
    let col = state.picker.picked_color();
    let bg_a = state.picker.primary;
    let bg_b = state.picker.secondary;
    for f in [
        col.r, col.g, col.b, col.a, bg_a.r, bg_a.g, bg_a.b, bg_b.r, bg_b.g, bg_b.b,
    ] {
        f.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

fn preview_hash_u01(mut seed: u32) -> f32 {
    seed ^= seed << 13;
    seed ^= seed >> 17;
    seed ^= seed << 5;
    (seed as f32) * (1.0 / 4_294_967_295.0)
}

#[allow(clippy::too_many_arguments)]
fn sample_brush_dab_mask(
    dx: f32,
    dy: f32,
    r: f32,
    angle_rad: f32,
    roundness: f32,
    flip_x: bool,
    flip_y: bool,
    hardness: f32,
    wet_edges: f32,
    tip: Option<&brush_io::TipBitmap>,
) -> f32 {
    let (sa, ca) = angle_rad.sin_cos();
    let mut lx = (dx * ca + dy * sa) / r.max(0.5);
    let mut ly = (-dx * sa + dy * ca) / (r.max(0.5) * roundness.clamp(0.05, 1.0));
    if flip_x {
        lx = -lx;
    }
    if flip_y {
        ly = -ly;
    }
    let dist = (lx * lx + ly * ly).sqrt();
    if dist > 1.05 {
        return 0.0;
    }
    let mut mask = if let Some(t) = tip
        && t.width > 0
        && t.height > 0
    {
        if lx.abs() > 1.0 || ly.abs() > 1.0 {
            0.0
        } else {
            let u = (lx * 0.5 + 0.5).clamp(0.0, 1.0) * (t.width.saturating_sub(1)) as f32;
            let v = (ly * 0.5 + 0.5).clamp(0.0, 1.0) * (t.height.saturating_sub(1)) as f32;
            let x0 = (u.floor() as u32).min(t.width - 1);
            let y0 = (v.floor() as u32).min(t.height - 1);
            let x1 = (x0 + 1).min(t.width - 1);
            let y1 = (y0 + 1).min(t.height - 1);
            let fx = u - x0 as f32;
            let fy = v - y0 as f32;
            let s00 = *t.alpha.get((y0 * t.width + x0) as usize).unwrap_or(&0.0);
            let s10 = *t.alpha.get((y0 * t.width + x1) as usize).unwrap_or(&0.0);
            let s01 = *t.alpha.get((y1 * t.width + x0) as usize).unwrap_or(&0.0);
            let s11 = *t.alpha.get((y1 * t.width + x1) as usize).unwrap_or(&0.0);
            let top = s00 + (s10 - s00) * fx;
            let bot = s01 + (s11 - s01) * fx;
            (top + (bot - top) * fy).clamp(0.0, 1.0)
        }
    } else if dist >= 1.0 {
        0.0
    } else {
        let hard = hardness.clamp(0.0, 0.999);
        if dist <= hard {
            1.0
        } else {
            let t = ((1.0 - dist) / (1.0 - hard)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        }
    };

    if wet_edges > 0.01 && mask > 0.001 {
        let rim = ((dist - 0.55) / 0.45).clamp(0.0, 1.0);
        mask = (mask * (1.0 - wet_edges * 0.35 + wet_edges * 0.55 * rim)).clamp(0.0, 1.0);
    }
    mask
}

fn render_brush_tip_preview_rgba(state: &StudioState, w: usize, h: usize) -> Vec<u8> {
    let tip = state
        .active_preset
        .and_then(|i| state.presets.get(i))
        .and_then(|p| p.tip.as_ref());
    let mut out = vec![0u8; w * h * 4];
    let r = (w.min(h) as f32) * 0.38;
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let ang = state.brush_dynamics.angle_deg.to_radians();
    let op = state.brush.opacity.clamp(0.15, 1.0);
    for y in 0..h {
        for x in 0..w {
            let mask = sample_brush_dab_mask(
                x as f32 + 0.5 - cx,
                y as f32 + 0.5 - cy,
                r,
                ang,
                state.brush_dynamics.roundness,
                state.brush_dynamics.flip_x,
                state.brush_dynamics.flip_y,
                state.brush.hardness,
                state.brush_dynamics.wet_edges,
                tip,
            );
            let idx = (y * w + x) * 4;
            let a = (mask * op * 255.0).round().clamp(0.0, 255.0) as u8;
            out[idx] = 240;
            out[idx + 1] = 244;
            out[idx + 2] = 255;
            out[idx + 3] = a;
        }
    }
    out
}

fn render_brush_stroke_preview_rgba(state: &StudioState, w: usize, h: usize) -> Vec<u8> {
    let bg = [26.0f32 / 255.0, 24.0 / 255.0, 38.0 / 255.0];
    let mut stroke_rgb = vec![[0.0f32; 3]; w * h];
    let mut stroke_alpha = vec![0.0f32; w * h];

    let dyn_c = &state.brush_dynamics;
    let tip = state
        .active_preset
        .and_then(|i| state.presets.get(i))
        .and_then(|p| p.tip.as_ref());
    let grain = state
        .active_preset
        .and_then(|i| state.presets.get(i))
        .and_then(|p| p.texture.as_ref());

    let picked = state.picker.picked_color();
    let base_lin = [
        picked.r.clamp(0.0, 1.0),
        picked.g.clamp(0.0, 1.0),
        picked.b.clamp(0.0, 1.0),
    ];
    let sec_lin = [
        state.picker.secondary.r.clamp(0.0, 1.0),
        state.picker.secondary.g.clamp(0.0, 1.0),
        state.picker.secondary.b.clamp(0.0, 1.0),
    ];

    let pad = 12.0;
    let x0 = pad;
    let x1 = (w as f32 - pad).max(x0 + 16.0);
    let cy = h as f32 * 0.5;
    let amp = h as f32 * 0.25;
    let size_norm = ((state.brush.radius_px.clamp(1.0, 128.0) - 1.0) / 127.0).sqrt();
    let base_r = 1.8 + 12.5 * size_norm;
    let step_len = (base_r * state.brush.spacing_ratio.max(0.04)).max(1.25);

    // Sample dense S-curve spine points and emit spaced dabs by arc length.
    let eval_curve = |t: f32| -> (f32, f32, f32) {
        let x = x0 + (x1 - x0) * t;
        let phase = t * TAU;
        let y = cy - phase.sin() * amp;
        let dx = x1 - x0;
        let dy = -phase.cos() * TAU * amp;
        (x, y, dy.atan2(dx))
    };

    let mut stations: Vec<(f32, f32, f32, f32)> = Vec::new();
    let mut prev = eval_curve(0.0);
    stations.push((prev.0, prev.1, 0.0, prev.2));
    let mut accum_dist = 0.0f32;
    let sample_steps = 140usize;
    for i in 1..=sample_steps {
        let t = i as f32 / sample_steps as f32;
        let curr = eval_curve(t);
        let seg = ((curr.0 - prev.0).powi(2) + (curr.1 - prev.1).powi(2)).sqrt();
        accum_dist += seg;
        if accum_dist >= step_len {
            accum_dist %= step_len;
            stations.push((curr.0, curr.1, t, curr.2));
        }
        prev = curr;
        if stations.len() >= 180 {
            break;
        }
    }

    let curves = dyn_c.pressure_curves.sanitized();
    let tilt_eval = dyn_c.tilt.eval([0.65, -0.35]);
    let mut dab_idx = 0u32;
    for &(sx, sy, t, tangent) in &stations {
        // Simulate a natural stylus pressure arc (0.2 -> 1.0 -> 0.15) across the preview stroke.
        let sim_p = (0.15 + 0.85 * (t * std::f32::consts::PI).sin()).clamp(0.0, 1.0);
        let p_size = curves.size.eval(sim_p);
        let p_opac = curves.opacity.eval(sim_p);
        let p_flow = curves.flow.eval(sim_p);
        let start_f = if dyn_c.taper_start > 0.01 {
            (t / dyn_c.taper_start).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let end_f = if dyn_c.taper_end > 0.01 {
            ((1.0 - t) / dyn_c.taper_end).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let env = start_f.min(end_f);

        let count_var = (dyn_c.count.max(1) as f32
            * (1.0 - dyn_c.count_jitter * preview_hash_u01(dab_idx.wrapping_mul(73) ^ 0x9E37_79B9)))
        .round()
        .max(1.0) as usize;

        for c_sub in 0..count_var.min(8) {
            dab_idx = dab_idx.wrapping_add(1);
            let h1 = preview_hash_u01(dab_idx.wrapping_mul(1664525) ^ 0xA3C5_9AC3);
            let h2 = preview_hash_u01(dab_idx.wrapping_mul(22695477) ^ 0x3C6E_F372);
            let h3 = preview_hash_u01(dab_idx.wrapping_mul(1103515245) ^ 0x1B87_3593);
            let h4 = preview_hash_u01(dab_idx.wrapping_mul(69069) ^ 0x7FEB_352D);
            let _ = c_sub;

            let mut px = sx;
            let mut py = sy;
            if dyn_c.scatter > 0.001 {
                let perp_angle = tangent + std::f32::consts::FRAC_PI_2;
                let off_perp = (h1 * 2.0 - 1.0) * dyn_c.scatter * base_r;
                px += perp_angle.cos() * off_perp;
                py += perp_angle.sin() * off_perp;
                if dyn_c.scatter_both_axes {
                    let off_along = (h2 * 2.0 - 1.0) * dyn_c.scatter * base_r;
                    px += tangent.cos() * off_along;
                    py += tangent.sin() * off_along;
                }
            }

            let size_scale = (1.0 - dyn_c.size_jitter * h3).max(0.12) * p_size * tilt_eval.size_mul;
            let dab_r = (base_r * (dyn_c.taper_size + (1.0 - dyn_c.taper_size) * env) * size_scale)
                .clamp(1.0, 20.0);
            let roundness =
                (dyn_c.roundness * (1.0 - dyn_c.roundness_jitter * h4) * tilt_eval.roundness_mul)
                    .clamp(0.05, 1.0);
            let az_rot = tilt_eval
                .azimuth_angle_rad
                .map_or(0.0, |az| az * dyn_c.tilt.azimuth_strength.clamp(0.0, 1.0));
            let angle = dyn_c.angle_deg.to_radians()
                + az_rot
                + if dyn_c.follow_direction { tangent } else { 0.0 }
                + (h2 - 0.5) * dyn_c.angle_jitter_deg.to_radians();
            let fx = dyn_c.flip_x ^ (dyn_c.flip_x_jitter && h1 > 0.5);
            let fy = dyn_c.flip_y ^ (dyn_c.flip_y_jitter && h2 > 0.5);

            let dab_flow =
                (state.brush.flow * p_flow * (1.0 - dyn_c.flow_jitter * h3)).clamp(0.02, 1.0);
            let dab_op = (1.0 - dyn_c.opacity_jitter * h1)
                * p_opac
                * tilt_eval.opacity_mul
                * (dyn_c.taper_opacity + (1.0 - dyn_c.taper_opacity) * env);

            // Derive dab color in linear space with optional secondary color mix + HSB jitter.
            let mut lin = [
                base_lin[0] + (sec_lin[0] - base_lin[0]) * (dyn_c.secondary_color_mix * h4),
                base_lin[1] + (sec_lin[1] - base_lin[1]) * (dyn_c.secondary_color_mix * h4),
                base_lin[2] + (sec_lin[2] - base_lin[2]) * (dyn_c.secondary_color_mix * h4),
            ];
            if dyn_c.hue_jitter > 0.001
                || dyn_c.saturation_jitter > 0.001
                || dyn_c.brightness_jitter > 0.001
            {
                let [hh, ss, vv] = linear_to_hsv(LinearRgba {
                    r: lin[0],
                    g: lin[1],
                    b: lin[2],
                    a: 1.0,
                });
                let nh = (hh + (h1 - 0.5) * dyn_c.hue_jitter).rem_euclid(1.0);
                let ns = (ss + (h2 - 0.5) * dyn_c.saturation_jitter).clamp(0.0, 1.0);
                let nv = (vv + (h3 - 0.5) * dyn_c.brightness_jitter).clamp(0.0, 1.0);
                let c = hsv_to_linear(nh, ns, nv);
                lin = [c.r, c.g, c.b];
            }

            let min_x = ((px - dab_r - 1.0).floor() as isize).max(0) as usize;
            let max_x = ((px + dab_r + 1.0).ceil() as isize).min(w as isize - 1) as usize;
            let min_y = ((py - dab_r - 1.0).floor() as isize).max(0) as usize;
            let max_y = ((py + dab_r + 1.0).ceil() as isize).min(h as isize - 1) as usize;
            let g_scale = (24.0 / dyn_c.grain_scale.max(0.2)).max(2.0);

            for y in min_y..=max_y {
                for x in min_x..=max_x {
                    let mut m = sample_brush_dab_mask(
                        x as f32 + 0.5 - px,
                        y as f32 + 0.5 - py,
                        dab_r,
                        angle,
                        roundness,
                        fx,
                        fy,
                        state.brush.hardness,
                        dyn_c.wet_edges,
                        tip,
                    );
                    if m <= 0.001 {
                        continue;
                    }
                    if dyn_c.grain_depth > 0.01 {
                        let gx = if dyn_c.grain_moving {
                            (x as f32 + sx * 0.25).floor() as i32
                        } else {
                            x as i32
                        };
                        let gy = y as i32;
                        let mut g = if let Some(gr) = grain
                            && gr.width > 0
                            && gr.height > 0
                        {
                            let ux = (gx.rem_euclid(gr.width as i32)) as usize;
                            let uy = (gy.rem_euclid(gr.height as i32)) as usize;
                            *gr.alpha.get(uy * gr.width as usize + ux).unwrap_or(&0.5)
                        } else {
                            ((gx as f32 / g_scale).sin() * (gy as f32 / g_scale).cos() * 0.5 + 0.5)
                                .clamp(0.0, 1.0)
                        };
                        if dyn_c.grain_invert {
                            g = 1.0 - g;
                        }
                        g = ((g - 0.5) * dyn_c.grain_contrast + 0.5).clamp(0.0, 1.0);
                        m *= 1.0 - dyn_c.grain_depth * (1.0 - g);
                    }

                    let idx = y * w + x;
                    let src_a = (m * dab_flow * dab_op).clamp(0.0, 1.0);
                    let cur_a = stroke_alpha[idx];
                    let cap_a = (state.brush.opacity * dab_op).clamp(0.05, 1.0);
                    let next_a = (cur_a + src_a * (1.0 - cur_a)).min(cap_a);
                    let added = (next_a - cur_a).max(0.0);
                    if added > 0.0001 {
                        let total = next_a.max(1e-5);
                        stroke_rgb[idx][0] = (stroke_rgb[idx][0] * cur_a + lin[0] * added) / total;
                        stroke_rgb[idx][1] = (stroke_rgb[idx][1] * cur_a + lin[1] * added) / total;
                        stroke_rgb[idx][2] = (stroke_rgb[idx][2] * cur_a + lin[2] * added) / total;
                        stroke_alpha[idx] = next_a;
                    }
                }
            }
        }
    }

    let mut out = vec![0u8; w * h * 4];
    for i in 0..(w * h) {
        let a = stroke_alpha[i].clamp(0.0, 1.0);
        let lr = bg[0] * (1.0 - a) + stroke_rgb[i][0] * a;
        let lg = bg[1] * (1.0 - a) + stroke_rgb[i][1] * a;
        let lb = bg[2] * (1.0 - a) + stroke_rgb[i][2] * a;
        let o = i * 4;
        out[o] = (lr.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
        out[o + 1] = (lg.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
        out[o + 2] = (lb.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
        out[o + 3] = 255;
    }
    out
}

fn draw_brush_tip_preview(ctx: &egui::Context, ui: &mut egui::Ui, state: &StudioState) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(54.0, 54.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(rect, 8.0, BG_WELL);
    p.rect_stroke(
        rect,
        8.0,
        egui::Stroke::new(1.0, BORDER_CARD),
        egui::StrokeKind::Inside,
    );

    let key = brush_preview_hash(state, 54, 54);
    let cache_id = egui::Id::unique("sloppaint_tip_preview");
    let cached: Option<(u64, egui::TextureHandle)> = ctx.data(|d| d.get_temp(cache_id));
    let tex = if let Some((c_key, t)) = cached
        && c_key == key
    {
        t
    } else {
        let rgba = render_brush_tip_preview_rgba(state, 54, 54);
        let img = egui::ColorImage::from_rgba_unmultiplied([54, 54], &rgba);
        let handle = ctx.load_texture("tip_preview_live", img, egui::TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(cache_id, (key, handle.clone())));
        handle
    };
    p.image(
        tex.id(),
        rect.shrink(4.0),
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}

fn draw_brush_stroke_preview(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &StudioState,
    preview_w: f32,
) {
    let avail_w = preview_w.max(80.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(avail_w, 54.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(rect, 8.0, BG_WELL);

    let tex_w = (avail_w.round() as usize).clamp(80, 320);
    let tex_h = 54usize;
    let key = brush_preview_hash(state, tex_w, tex_h);
    let cache_id = egui::Id::unique("sloppaint_stroke_preview");
    let cached: Option<(u64, egui::TextureHandle)> = ctx.data(|d| d.get_temp(cache_id));
    let tex = if let Some((c_key, t)) = cached
        && c_key == key
    {
        t
    } else {
        let rgba = render_brush_stroke_preview_rgba(state, tex_w, tex_h);
        let img = egui::ColorImage::from_rgba_unmultiplied([tex_w, tex_h], &rgba);
        let handle = ctx.load_texture("stroke_preview_live", img, egui::TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(cache_id, (key, handle.clone())));
        handle
    };
    p.image(
        tex.id(),
        rect.shrink(1.0),
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
    p.rect_stroke(
        rect,
        8.0,
        egui::Stroke::new(1.0, BORDER_CARD),
        egui::StrokeKind::Inside,
    );
}

// ── Toggleable Adjustments & Shortcuts Windows ───────────────────────────────────────────────────

#[derive(Default)]
struct CurveEditResponse {
    started: bool,
    changed: bool,
    dragged: bool,
    stopped: bool,
}

fn eval_curve_4_smooth(points: &[[f32; 2]; 4], x: f32) -> f32 {
    let xc = x.clamp(0.0, 1.0);
    if xc <= points[0][0] {
        return points[0][1];
    }
    for win in points.windows(2) {
        let (p0, p1) = (win[0], win[1]);
        if xc <= p1[0] {
            let t = ((xc - p0[0]) / (p1[0] - p0[0]).max(1e-6)).clamp(0.0, 1.0);
            let smooth = t * t * (3.0 - 2.0 * t);
            return p0[1] + (p1[1] - p0[1]) * smooth;
        }
    }
    points[3][1]
}

fn normalize_curve_4(points: &[[f32; 2]]) -> [[f32; 2]; 4] {
    if points.len() == 4 {
        [points[0], points[1], points[2], points[3]]
    } else if points.is_empty() {
        [[0.0, 0.0], [0.33, 0.33], [0.67, 0.67], [1.0, 1.0]]
    } else {
        let last = points[points.len() - 1];
        [
            points[0],
            points.get(1).copied().unwrap_or(last),
            points.get(2).copied().unwrap_or(last),
            last,
        ]
    }
}

fn draw_gradient_curve_editor(
    ui: &mut egui::Ui,
    points: &mut [[f32; 2]; 4],
    w: f32,
    id_salt: &str,
) -> CurveEditResponse {
    let mut out = CurveEditResponse::default();
    let h = 136.0;
    let bar_w = 10.0;
    let pad = 8.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click_and_drag());
    let plot = egui::Rect::from_min_max(
        egui::pos2(rect.left() + bar_w + pad, rect.top() + pad),
        egui::pos2(rect.right() - pad, rect.bottom() - bar_w - pad),
    );
    let p = ui.painter();

    p.rect_filled(rect, egui::CornerRadius::same(RADIUS_INNER), BG_WELL);
    p.rect_stroke(
        rect,
        egui::CornerRadius::same(RADIUS_INNER),
        egui::Stroke::new(1.0, BORDER_CARD),
        egui::StrokeKind::Inside,
    );

    // Horizontal (input) and vertical (output) luminance gradient bars.
    let grad_steps = 16usize;
    let bottom_y0 = plot.bottom() + 2.0;
    let bottom_y1 = rect.bottom() - 3.0;
    let left_x0 = rect.left() + 3.0;
    let left_x1 = plot.left() - 2.0;
    for i in 0..grad_steps {
        let f0 = i as f32 / grad_steps as f32;
        let f1 = (i + 1) as f32 / grad_steps as f32;
        let g = (f0 * 255.0).round() as u8;
        let col = egui::Color32::from_gray(g);
        let hx0 = egui::lerp(plot.left()..=plot.right(), f0);
        let hx1 = egui::lerp(plot.left()..=plot.right(), f1);
        p.rect_filled(
            egui::Rect::from_min_max(egui::pos2(hx0, bottom_y0), egui::pos2(hx1, bottom_y1)),
            0.0,
            col,
        );
        let vy0 = egui::lerp(plot.bottom()..=plot.top(), f1);
        let vy1 = egui::lerp(plot.bottom()..=plot.top(), f0);
        p.rect_filled(
            egui::Rect::from_min_max(egui::pos2(left_x0, vy0), egui::pos2(left_x1, vy1)),
            0.0,
            col,
        );
    }

    // Subtle 4x4 grid + linear reference diagonal.
    let grid_stroke = egui::Stroke::new(0.6, egui::Color32::from_white_alpha(22));
    for i in 1..4 {
        let f = i as f32 / 4.0;
        let gx = egui::lerp(plot.left()..=plot.right(), f);
        let gy = egui::lerp(plot.bottom()..=plot.top(), f);
        p.line_segment(
            [egui::pos2(gx, plot.top()), egui::pos2(gx, plot.bottom())],
            grid_stroke,
        );
        p.line_segment(
            [egui::pos2(plot.left(), gy), egui::pos2(plot.right(), gy)],
            grid_stroke,
        );
    }
    p.line_segment(
        [plot.left_bottom(), plot.right_top()],
        egui::Stroke::new(0.9, egui::Color32::from_white_alpha(45)),
    );

    let to_screen = |pt: [f32; 2]| {
        egui::pos2(
            egui::lerp(plot.left()..=plot.right(), pt[0].clamp(0.0, 1.0)),
            egui::lerp(plot.bottom()..=plot.top(), pt[1].clamp(0.0, 1.0)),
        )
    };
    let to_norm = |pos: egui::Pos2| {
        [
            ((pos.x - plot.left()) / plot.width().max(1.0)).clamp(0.0, 1.0),
            ((plot.bottom() - pos.y) / plot.height().max(1.0)).clamp(0.0, 1.0),
        ]
    };

    let drag_id = ui.scope_id().with(id_salt);
    if resp.drag_started()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let mut best = 0usize;
        let mut best_d = f32::MAX;
        for (i, &pt) in points.iter().enumerate() {
            let d = to_screen(pt).distance(pos);
            if d < best_d {
                best_d = d;
                best = i;
            }
        }
        if best_d <= 28.0 {
            ui.ctx().data_mut(|d| d.insert_temp(drag_id, best));
            out.started = true;
        } else {
            ui.ctx().data_mut(|d| d.remove_temp::<usize>(drag_id));
        }
    }
    if resp.dragged()
        && let Some(pos) = resp.interact_pointer_pos()
        && let Some(idx) = ui.ctx().data(|d| d.get_temp::<usize>(drag_id))
    {
        let mut np = to_norm(pos);
        let min_gap = 0.02;
        if idx == 0 {
            np[0] = 0.0;
        } else if idx == 3 {
            np[0] = 1.0;
        } else {
            let lo = points[idx - 1][0] + min_gap;
            let hi = points[idx + 1][0] - min_gap;
            np[0] = np[0].clamp(lo, hi);
        }
        if (points[idx][0] - np[0]).abs() > 1e-4 || (points[idx][1] - np[1]).abs() > 1e-4 {
            points[idx] = np;
            out.changed = true;
        }
        out.dragged = true;
    }
    if resp.drag_stopped() {
        let had_drag = ui.ctx().data(|d| d.get_temp::<usize>(drag_id)).is_some();
        ui.ctx().data_mut(|d| d.remove_temp::<usize>(drag_id));
        if had_drag {
            out.stopped = true;
        }
    }

    // Draw smooth evaluated curve polyline.
    let samples: Vec<egui::Pos2> = (0..=32)
        .map(|i| {
            let x = i as f32 / 32.0;
            to_screen([x, eval_curve_4_smooth(points, x)])
        })
        .collect();
    p.add(egui::Shape::line(
        samples,
        egui::Stroke::new(2.0, ACCENT_VIOLET),
    ));

    // Draw draggable handles.
    for (i, &pt) in points.iter().enumerate() {
        let sp = to_screen(pt);
        let active = ui.ctx().data(|d| d.get_temp::<usize>(drag_id)) == Some(i);
        p.circle_filled(
            sp,
            if active { 6.0 } else { 4.8 },
            if active {
                egui::Color32::WHITE
            } else {
                ACCENT_VIOLET
            },
        );
        p.circle_stroke(
            sp,
            if active { 6.0 } else { 4.8 },
            egui::Stroke::new(1.2, egui::Color32::WHITE),
        );
    }

    // Preset row.
    ui.horizontal_wrapped(|ui| {
        for (lbl, preset) in [
            (
                "Linear",
                [[0.0, 0.0], [0.33, 0.33], [0.67, 0.67], [1.0, 1.0]],
            ),
            (
                "S-Curve",
                [[0.0, 0.0], [0.25, 0.14], [0.75, 0.86], [1.0, 1.0]],
            ),
            (
                "Lift",
                [[0.0, 0.12], [0.33, 0.48], [0.67, 0.80], [1.0, 1.0]],
            ),
            (
                "Deepen",
                [[0.0, 0.0], [0.33, 0.18], [0.67, 0.52], [1.0, 0.94]],
            ),
            (
                "Invert",
                [[0.0, 1.0], [0.33, 0.67], [0.67, 0.33], [1.0, 0.0]],
            ),
        ] {
            if ui.small_button(lbl).clicked() {
                *points = preset;
                out.changed = true;
            }
        }
    });
    out
}

fn draw_adjustments_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let portrait_mobile = screen.width() < 600.0;
    let panel_w = (screen.width() - 16.0).clamp(220.0, 276.0);
    let max_h = (screen.height() * 0.56).clamp(180.0, 380.0);
    let mut open = state.view.show_adjustments_window;
    let default_pos = if portrait_mobile {
        [((screen.width() - panel_w) * 0.5).max(8.0), 40.0]
    } else {
        [(screen.width() - panel_w - 20.0).clamp(12.0, 340.0), 64.0]
    };
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Adjustments & Filters",
            width: panel_w,
            max_width: panel_w,
            default_pos: Some(default_pos),
            resizable: !portrait_mobile,
            scroll_salt_and_height: Some(("sloppaint_adjustments_scroll", max_h)),
        },
        Some(&mut open),
        |ui| {
            if let Some(layer) = doc.find_layer(doc.active_layer)
                && let LayerKind::Adjustment(orig_corr) = &layer.kind
            {
                let mut draft_corr = orig_corr.clone();
                let mut started = false;
                let mut changed = false;
                let mut dragged = false;
                let mut stopped = false;

                ui.label(egui::RichText::new("Live Adjustment Layer").strong());
                match &mut draft_corr {
                    ValueCorrection::BrightnessContrast {
                        brightness,
                        contrast,
                    } => {
                        let r1 =
                            ui.add(egui::Slider::new(brightness, -0.5..=0.5).text("Brightness"));
                        let r2 = ui.add(egui::Slider::new(contrast, -0.8..=0.8).text("Contrast"));
                        started = r1.drag_started() || r2.drag_started();
                        changed = r1.changed() || r2.changed();
                        dragged = r1.dragged() || r2.dragged();
                        stopped = r1.drag_stopped() || r2.drag_stopped();
                    }
                    ValueCorrection::Levels {
                        in_black,
                        gamma,
                        in_white,
                        ..
                    } => {
                        let r1 = ui.add(egui::Slider::new(in_black, 0.0..=0.8).text("Black"));
                        let r2 = ui.add(egui::Slider::new(gamma, 0.2..=3.0).text("Gamma"));
                        let r3 = ui.add(egui::Slider::new(in_white, 0.2..=1.0).text("White"));
                        started = r1.drag_started() || r2.drag_started() || r3.drag_started();
                        changed = r1.changed() || r2.changed() || r3.changed();
                        dragged = r1.dragged() || r2.dragged() || r3.dragged();
                        stopped = r1.drag_stopped() || r2.drag_stopped() || r3.drag_stopped();
                    }
                    ValueCorrection::ToneCurve { points } => {
                        let mut pts = normalize_curve_4(points);
                        let resp = draw_gradient_curve_editor(
                            ui,
                            &mut pts,
                            (ui.available_width() - 4.0).clamp(160.0, 248.0),
                            "live_tone_curve_drag",
                        );
                        if resp.changed {
                            *points = pts.to_vec();
                        }
                        started = resp.started;
                        changed = resp.changed;
                        dragged = resp.dragged;
                        stopped = resp.stopped;
                    }
                    _ => {}
                }

                if started {
                    state.view.layer_adj_drag = Some((layer.id, orig_corr.clone()));
                }
                if changed {
                    let before = state
                        .view
                        .layer_adj_drag
                        .as_ref()
                        .filter(|(id, _)| *id == layer.id)
                        .map_or_else(|| orig_corr.clone(), |(_, c)| c.clone());
                    let commit = !dragged;
                    if commit {
                        state.view.layer_adj_drag = None;
                    }
                    actions.layer_commands.push(LayerCommand::SetAdjustment {
                        id: layer.id,
                        before,
                        correction: draft_corr,
                        commit,
                    });
                } else if stopped
                    && let Some((drag_id, before)) = state.view.layer_adj_drag.take()
                    && drag_id == layer.id
                {
                    actions.layer_commands.push(LayerCommand::SetAdjustment {
                        id: layer.id,
                        before,
                        correction: orig_corr.clone(),
                        commit: true,
                    });
                }
                ui.separator();
            }

            ui.label(egui::RichText::new("Apply to Active Layer").strong());
            ui.add(
                egui::Slider::new(&mut state.adj_draft.brightness, -0.5..=0.5).text("Brightness"),
            );
            ui.add(egui::Slider::new(&mut state.adj_draft.contrast, -0.8..=0.8).text("Contrast"));
            if ui.button("Apply B/C").clicked() {
                actions.apply_correction = Some(ValueCorrection::BrightnessContrast {
                    brightness: state.adj_draft.brightness,
                    contrast: state.adj_draft.contrast,
                });
            }

            ui.separator();
            ui.add(
                egui::Slider::new(&mut state.adj_draft.levels_black, 0.0..=0.8).text("In Black"),
            );
            ui.add(egui::Slider::new(&mut state.adj_draft.levels_gamma, 0.2..=3.0).text("Gamma"));
            ui.add(
                egui::Slider::new(&mut state.adj_draft.levels_white, 0.2..=1.0).text("In White"),
            );
            if ui.button("Apply Levels").clicked() {
                actions.apply_correction = Some(ValueCorrection::Levels {
                    in_black: state.adj_draft.levels_black,
                    gamma: state.adj_draft.levels_gamma,
                    in_white: state.adj_draft.levels_white,
                    out_black: 0.0,
                    out_white: 1.0,
                });
            }

            ui.separator();
            ui.add(egui::Slider::new(&mut state.adj_draft.hue_deg, -180.0..=180.0).text("Hue"));
            ui.add(egui::Slider::new(&mut state.adj_draft.saturation, -1.0..=1.0).text("Sat"));
            ui.add(egui::Slider::new(&mut state.adj_draft.lightness, -1.0..=1.0).text("Light"));
            ui.horizontal(|ui| {
                if ui.button("Apply HSL").clicked() {
                    actions.apply_correction = Some(ValueCorrection::HueSaturation {
                        hue_deg: state.adj_draft.hue_deg,
                        saturation: state.adj_draft.saturation,
                        lightness: state.adj_draft.lightness,
                    });
                }
                if ui.button("Desaturate").clicked() {
                    actions.apply_correction = Some(ValueCorrection::GrayscaleValueMap);
                }
            });

            ui.separator();
            ui.label(egui::RichText::new("Gradient Curves").strong());
            draw_gradient_curve_editor(
                ui,
                &mut state.adj_draft.curve_points,
                (ui.available_width() - 4.0).clamp(160.0, 248.0),
                "draft_tone_curve_drag",
            );
            ui.horizontal(|ui| {
                if ui.button("Apply Curve").clicked() {
                    actions.apply_correction = Some(ValueCorrection::ToneCurve {
                        points: state.adj_draft.curve_points.to_vec(),
                    });
                }
                if ui.button("+ Curve Adj").clicked() {
                    actions
                        .layer_commands
                        .push(LayerCommand::AddAdjustmentLayer {
                            name: "Curves".to_string(),
                            correction: ValueCorrection::ToneCurve {
                                points: state.adj_draft.curve_points.to_vec(),
                            },
                        });
                }
            });

            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Dry Paint").clicked() {
                    actions.dry_paint = true;
                }
                if ui.button("Clear Layer").clicked() {
                    actions.clear_canvas = true;
                }
            });
        },
    );
    state.view.show_adjustments_window = open;
}

/// Phase C.2: editor for the canvas background rendered beneath Layer 0.
/// Reads live state from `doc.background` and emits [`UiActions`] that the
/// renderer applies (and pushes to the GPU) within the same frame.
fn draw_canvas_background_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let portrait_mobile = screen.width() < 600.0;
    let panel_w = (screen.width() - 16.0).clamp(232.0, 300.0);
    let max_h = (screen.height() * 0.52).clamp(170.0, 360.0);
    let mut open = state.view.show_canvas_bg_window;
    let default_pos = if portrait_mobile {
        [((screen.width() - panel_w) * 0.5).max(8.0), 40.0]
    } else {
        [(screen.width() - panel_w - 20.0).clamp(12.0, 340.0), 64.0]
    };
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Canvas Background",
            width: panel_w,
            max_width: panel_w,
            default_pos: Some(default_pos),
            resizable: !portrait_mobile,
            scroll_salt_and_height: Some(("sloppaint_canvas_bg_scroll", max_h)),
        },
        Some(&mut open),
        |ui| {
            ui.label(
                egui::RichText::new("Workspace surface rendered beneath Layer 0")
                    .small()
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);

            let mode = doc.background.mode();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(mode == 0, "Checkerboard")
                    .on_hover_text("Neutral parity checkerboard paper")
                    .clicked()
                    && mode != 0
                {
                    actions.set_canvas_bg_mode = Some(0);
                }
                if ui
                    .selectable_label(mode == 1, "Solid")
                    .on_hover_text("Flat solid color fill")
                    .clicked()
                    && mode != 1
                {
                    actions.set_canvas_bg_mode = Some(1);
                }
                if ui
                    .selectable_label(mode == 2, "Tiled")
                    .on_hover_text("Seamless texture tiled across the canvas")
                    .clicked()
                    && mode != 2
                {
                    actions.set_canvas_bg_mode = Some(2);
                }
            });

            // Solid and tiled modes share a linear-RGBA tint.
            if mode == 1 || mode == 2 {
                ui.add_space(6.0);
                let tint = doc.background.tint();
                let [r, g, b, a] = LinearRgba {
                    r: tint[0],
                    g: tint[1],
                    b: tint[2],
                    a: tint[3],
                }
                .to_srgb_u8();
                let mut srgba = [r, g, b, a];
                ui.horizontal(|ui| {
                    ui.label("Tint");
                    if ui
                        .color_edit_button_srgba_unmultiplied(&mut srgba)
                        .changed()
                    {
                        let lin = LinearRgba::from_srgb_u8(srgba[0], srgba[1], srgba[2], srgba[3]);
                        actions.set_canvas_bg_tint = Some([lin.r, lin.g, lin.b, lin.a]);
                    }
                });
            }

            if mode == 2 {
                ui.add_space(6.0);
                if ui
                    .button("Load Texture Image…")
                    .on_hover_text("Import a seamless PNG/JPEG/WebP/BMP as the tiled background")
                    .clicked()
                {
                    actions.open_canvas_bg_texture_dialog = true;
                }
                let mut tile_scale = doc.background.tile_scale();
                if ui
                    .add(
                        egui::Slider::new(&mut tile_scale, 8.0..=2048.0)
                            .text("Tile Scale")
                            .custom_formatter(|v, _| format!("{v:.0}px")),
                    )
                    .changed()
                {
                    actions.set_canvas_bg_tile_scale = Some(tile_scale);
                }
                let mut tooth = doc.background.paper_tooth();
                if ui
                    .add(
                        egui::Slider::new(&mut tooth, 0.0..=paint_core::MAX_PAPER_TOOTH)
                            .text("Impasto Height"),
                    )
                    .on_hover_text(
                        "Solves background texture luminance as a 3D height map affecting impasto lighting on paint",
                    )
                    .changed()
                {
                    actions.set_canvas_bg_paper_tooth = Some(tooth);
                }
                if let Some((_, w, h)) = doc.background.texture() {
                    ui.small(format!("Texture: {w}×{h} px"));
                }
            }

            if mode == 0 {
                ui.add_space(6.0);
                ui.small("Checkerboard ignores tint, tile scale, and impasto height.");
            }
        },
    );
    state.view.show_canvas_bg_window = open;
}

fn draw_pref_section_heading(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    let t = active_theme();
    ui.label(brand_rich(title, 14.0).color(t.brand_wordmark));
    if !subtitle.is_empty() {
        ui.label(egui::RichText::new(subtitle).small().color(t.text_muted));
    }
    ui.add_space(3.0);
}

fn draw_preferences_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    _compact_ui: bool,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let narrow = screen.width() < 600.0;
    let panel_w = (screen.width() - 20.0).clamp(260.0, 440.0);
    let max_h = (screen.height() * 0.72).clamp(240.0, 480.0);
    let default_pos = [
        ((screen.width() - panel_w) * 0.5).max(10.0),
        ((screen.height() - max_h) * 0.35).clamp(36.0, 140.0),
    ];
    let mut open = state.view.show_preferences_window;
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Preferences",
            width: panel_w,
            max_width: panel_w,
            default_pos: Some(default_pos),
            resizable: !narrow,
            scroll_salt_and_height: Some(("sloppaint_preferences_scroll", max_h)),
        },
        Some(&mut open),
        |ui| {
            let t = active_theme();
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(
                    &mut state.view.preferences_tab,
                    PreferencesTab::Appearance,
                    "Appearance",
                );
                ui.selectable_value(
                    &mut state.view.preferences_tab,
                    PreferencesTab::CanvasView,
                    "Canvas & View",
                );
                ui.selectable_value(
                    &mut state.view.preferences_tab,
                    PreferencesTab::InputStylus,
                    "Input & Stylus",
                );
                ui.selectable_value(
                    &mut state.view.preferences_tab,
                    PreferencesTab::FilesSystem,
                    "Files & System",
                );
                ui.selectable_value(
                    &mut state.view.preferences_tab,
                    PreferencesTab::Collab,
                    "Collab",
                );
            });
            ui.separator();

            match state.view.preferences_tab {
                PreferencesTab::Appearance => {
                    draw_pref_section_heading(
                        ui,
                        "Theme Presets",
                        "One-click studio palettes keeping glass depth and fonts intact.",
                    );
                    ui.horizontal_wrapped(|ui| {
                        for (preset, label) in [
                            (ThemePreset::SloppaintViolet, "Sloppaint Violet"),
                            (ThemePreset::MidnightCharcoal, "Midnight Charcoal"),
                            (ThemePreset::OceanTeal, "Ocean Teal"),
                            (ThemePreset::WarmEmber, "Warm Ember"),
                            (ThemePreset::RoseQuartz, "Rose Quartz"),
                        ] {
                            let target = StudioTheme::from_preset(preset);
                            let selected = state.preferences.theme.accent_primary
                                == target.accent_primary
                                && state.preferences.theme.surface_card == target.surface_card;
                            if ui.selectable_label(selected, label).clicked() {
                                state.preferences.theme = target;
                            }
                        }
                    });

                    ui.add_space(6.0);
                    inset_well_frame().show(ui, |ui| {
                        draw_pref_section_heading(
                            ui,
                            "Basic Theme Colors",
                            "Customize studio accents, card surfaces, text, and canvas desk surround.",
                        );
                        egui::Grid::new("sloppaint_pref_theme_grid")
                            .num_columns(2)
                            .spacing([14.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Primary Accent");
                                ui.color_edit_button_srgb(
                                    &mut state.preferences.theme.accent_primary,
                                );
                                ui.end_row();

                                ui.label("Secondary Accent");
                                ui.color_edit_button_srgb(
                                    &mut state.preferences.theme.accent_secondary,
                                );
                                ui.end_row();

                                ui.label("Panel / Card Surface");
                                ui.color_edit_button_srgb(
                                    &mut state.preferences.theme.surface_card,
                                );
                                ui.end_row();

                                ui.label("Primary Text");
                                ui.color_edit_button_srgb(
                                    &mut state.preferences.theme.text_primary,
                                );
                                ui.end_row();

                                ui.label("Workspace Desk");
                                ui.color_edit_button_srgb(
                                    &mut state.preferences.theme.workspace_desk,
                                );
                                ui.end_row();
                            });

                        ui.add_space(4.0);
                        let mut opacity_pct =
                            (f32::from(state.preferences.theme.card_opacity) / 255.0 * 100.0)
                                .round();
                        if ui
                            .add(
                                egui::Slider::new(&mut opacity_pct, 71.0..=100.0)
                                    .text("Glass Opacity")
                                    .custom_formatter(|v, _| format!("{v:.0}%")),
                            )
                            .changed()
                        {
                            state.preferences.theme.card_opacity =
                                ((opacity_pct / 100.0) * 255.0).round().clamp(180.0, 255.0) as u8;
                        }
                        if ui.small_button("Reset Theme Colors").clicked() {
                            state.preferences.theme = StudioTheme::default();
                        }
                    });

                    ui.add_space(6.0);
                    draw_pref_section_heading(
                        ui,
                        "Typography & Layout",
                        "Adjust control text scale for comfort and high-DPI readability.",
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.label("UI Text Scale:");
                        for (scale, lbl) in [
                            (0.90f32, "90%"),
                            (1.00, "100%"),
                            (1.10, "110%"),
                            (1.25, "125%"),
                        ] {
                            let sel = (state.preferences.ui_font_scale - scale).abs() < 0.02;
                            if ui.selectable_label(sel, lbl).clicked() {
                                state.preferences.ui_font_scale = scale;
                            }
                        }
                    });
                    ui.add(
                        egui::Slider::new(&mut state.preferences.ui_font_scale, 0.85..=1.35)
                            .text("Custom Scale")
                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                    );

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Interface Layout:");
                        if ui
                            .selectable_label(state.view.mobile_compact_ui.is_none(), "Auto")
                            .clicked()
                        {
                            state.view.mobile_compact_ui = None;
                        }
                        if ui
                            .selectable_label(
                                state.view.mobile_compact_ui == Some(false),
                                "Desktop",
                            )
                            .clicked()
                        {
                            state.view.mobile_compact_ui = Some(false);
                        }
                        if ui
                            .selectable_label(
                                state.view.mobile_compact_ui == Some(true),
                                "Compact / Mobile",
                            )
                            .clicked()
                        {
                            state.view.mobile_compact_ui = Some(true);
                        }
                    });
                }

                PreferencesTab::CanvasView => {
                    inset_well_frame().show(ui, |ui| {
                        draw_pref_section_heading(
                            ui,
                            "Fit to Screen",
                            "Controls whether Fit brings the canvas edge-to-edge or keeps an N-pixel margin.",
                        );
                        let mut fit_changed = false;
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .selectable_label(
                                    state.preferences.fit_mode == FitScreenMode::Full,
                                    "Full (Edge-to-Edge)",
                                )
                                .on_hover_text(
                                    "Brings the canvas all the way to the touching edges of the screen (0 px margin)",
                                )
                                .clicked()
                                && state.preferences.fit_mode != FitScreenMode::Full
                            {
                                state.preferences.fit_mode = FitScreenMode::Full;
                                fit_changed = true;
                            }
                            let margin_lbl =
                                format!("Margin ({} px)", state.preferences.fit_margin_px);
                            if ui
                                .selectable_label(
                                    state.preferences.fit_mode == FitScreenMode::Margin,
                                    margin_lbl,
                                )
                                .on_hover_text(
                                    "Leaves a uniform N-pixel margin around the canvas when fitting to screen",
                                )
                                .clicked()
                                && state.preferences.fit_mode != FitScreenMode::Margin
                            {
                                state.preferences.fit_mode = FitScreenMode::Margin;
                                fit_changed = true;
                            }
                        });

                        ui.add_enabled_ui(
                            state.preferences.fit_mode == FitScreenMode::Margin,
                            |ui| {
                                if ui
                                    .add(
                                        egui::Slider::new(
                                            &mut state.preferences.fit_margin_px,
                                            0..=256,
                                        )
                                        .text("Margin (N)")
                                        .suffix(" px"),
                                    )
                                    .changed()
                                {
                                    fit_changed = true;
                                }
                            },
                        );

                        ui.horizontal(|ui| {
                            if ui
                                .button("Apply Fit Now")
                                .on_hover_text("Reframe the active canvas using this Fit setting")
                                .clicked()
                                || fit_changed
                            {
                                actions.reset_view = true;
                            }
                            ui.checkbox(
                                &mut state.preferences.auto_fit_on_open,
                                "Auto-fit when opening/creating canvas",
                            );
                        });
                    });

                    ui.add_space(6.0);
                    draw_pref_section_heading(
                        ui,
                        "Viewport & Surface Shading",
                        "Cursor feedback and studio impasto surface lighting.",
                    );
                    ui.checkbox(
                        &mut state.preferences.show_brush_cursor_ring,
                        "Show Brush Radius Cursor Ring",
                    );
                    ui.add(
                        egui::Slider::new(&mut state.impasto_strength, 0.0..=2.0)
                            .text("Impasto Lighting"),
                    );
                    draw_impasto_lighting_controls(
                        ui,
                        &mut state.impasto_light_angle_deg,
                        &mut state.impasto_light_elevation_deg,
                    );
                    if ui
                        .small_button("Open Canvas Background & Texture Impasto...")
                        .clicked()
                    {
                        state.view.show_canvas_bg_window = true;
                    }
                }

                PreferencesTab::InputStylus => {
                    draw_pref_section_heading(
                        ui,
                        "Stylus & Multi-Touch",
                        "Configure pen-only drawing and multi-finger canvas shortcuts.",
                    );
                    ui.checkbox(
                        &mut state.palm_rejection,
                        "Palm Rejection (Stylus-Only Drawing)",
                    )
                    .on_hover_text(
                        "Ignores single-finger/palm drawing contacts while still allowing pinch/pan gestures.",
                    );
                    ui.checkbox(
                        &mut state.preferences.touch_undo_redo_gestures,
                        "2-Finger Tap Undo & 3-Finger Tap Redo",
                    )
                    .on_hover_text(
                        "Quick multi-finger tap history shortcuts on touchscreens and pen displays.",
                    );

                    ui.add_space(6.0);
                    draw_pref_section_heading(
                        ui,
                        "Navigation Sensitivity",
                        "Adjust scroll wheel and trackpad zoom speed.",
                    );
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Slider::new(&mut state.preferences.wheel_zoom_speed, 0.4..=2.5)
                                .text("Wheel Zoom Speed")
                                .custom_formatter(|v, _| format!("{v:.2}×")),
                        );
                        if ui.small_button("1.0×").clicked() {
                            state.preferences.wheel_zoom_speed = 1.0;
                        }
                    });
                }

                PreferencesTab::FilesSystem => {
                    draw_pref_section_heading(
                        ui,
                        "Autosave Recovery",
                        "Periodically saves recovery snapshots when the document has unsaved edits.",
                    );
                    ui.checkbox(&mut state.autosave_enabled, "Enable Periodic Autosave");
                    ui.add_enabled_ui(state.autosave_enabled, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Interval:");
                            for (label, secs) in [("30s", 30), ("1m", 60), ("2m", 120), ("5m", 300)]
                            {
                                if ui
                                    .selectable_label(state.autosave_interval_secs == secs, label)
                                    .clicked()
                                {
                                    state.autosave_interval_secs = secs;
                                }
                            }
                            ui.add(
                                egui::DragValue::new(&mut state.autosave_interval_secs)
                                    .range(15..=1800)
                                    .suffix("s"),
                            );
                            if ui.small_button("Autosave Now").clicked() {
                                actions.autosave_now = true;
                            }
                        });
                    });

                    ui.add_space(6.0);
                    draw_pref_section_heading(
                        ui,
                        "Undo Memory & Diagnostics",
                        "Cap RAM retained by tile undo snapshots and inspect live GPU frame timings.",
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Undo Budget:");
                        for mb in [128u32, 256, 512, 1024] {
                            if ui
                                .selectable_label(
                                    state.preferences.undo_memory_limit_mb == mb,
                                    format!("{mb} MB"),
                                )
                                .clicked()
                            {
                                state.preferences.undo_memory_limit_mb = mb;
                            }
                        }
                    });
                    ui.add(
                        egui::Slider::new(&mut state.preferences.undo_memory_limit_mb, 64..=2048)
                            .text("Custom Limit")
                            .suffix(" MB"),
                    );
                    ui.checkbox(
                        &mut state.view.show_profiler_hud,
                        "Show Frame & GPU Profiler HUD",
                    );
                    ui.label(
                        egui::RichText::new("All preferences save automatically across sessions.")
                            .small()
                            .color(t.text_muted),
                    );
                }
                PreferencesTab::Collab => {
                    draw_pref_section_heading(
                        ui,
                        "Multiplayer / Collab Server",
                        "Configure your relay server (e.g. wss:// from Cloudflare Tunnel) or leave blank for local Wi-Fi auto-discovery.",
                    );
                    ui.horizontal(|ui| {
                        ui.label("Display Name:");
                        ui.add(
                            egui::TextEdit::singleline(&mut state.preferences.collab_display_name)
                                .desired_width(180.0)
                                .hint_text("Artist"),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Server URL:");
                        ui.add(
                            egui::TextEdit::singleline(&mut state.preferences.collab_server_url)
                                .desired_width(240.0)
                                .hint_text("wss://collab.example.com (blank = LAN)"),
                        );
                        #[cfg(target_os = "android")]
                        if ui.button("Paste").clicked()
                            && let Some(text) = crate::mobile_stubs::get_system_clipboard_text()
                        {
                            state.preferences.collab_server_url = text.trim().to_string();
                        }
                        if ui.button("Copy").clicked() {
                            ui.ctx()
                                .copy_text(state.preferences.collab_server_url.clone());
                        }
                    });
                    ui.checkbox(
                        &mut state.preferences.collab_lan_fallback,
                        "Auto-discover collab server on local Wi-Fi (UDP port 41890)",
                    );
                    ui.label(
                        egui::RichText::new(
                            "Run the sandboxed host server via ./packaging/collab/run_sandboxed.sh",
                        )
                        .small()
                        .color(t.text_muted),
                    );
                }
            }
        },
    );
    state.view.show_preferences_window = open;
}

fn draw_shortcut_row(ui: &mut egui::Ui, keys: &str, desc: &str) {
    let t = active_theme();
    egui::Frame::new()
        .fill(t.bg_card_alt)
        .stroke(egui::Stroke::new(1.0, t.border_card))
        .corner_radius(egui::CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(keys)
                    .monospace()
                    .color(t.brand_wordmark),
            );
        });
    ui.label(egui::RichText::new(desc).color(t.text_primary));
    ui.end_row();
}

fn draw_shortcuts_window(ctx: &egui::Context, state: &mut StudioState) {
    let mut open = state.view.show_shortcuts_help;
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Shortcuts & Controls",
            width: 390.0,
            max_width: 440.0,
            default_pos: Some([320.0, 96.0]),
            resizable: false,
            scroll_salt_and_height: Some(("sloppaint_shortcuts_scroll", 420.0)),
        },
        Some(&mut open),
        |ui| {
            draw_pref_section_heading(ui, "File & History", "");
            egui::Grid::new("shortcuts_grid_file")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    draw_shortcut_row(ui, "Ctrl+Z / Ctrl+Y", "Undo / Redo");
                    draw_shortcut_row(ui, "2-Tap / 3-Tap", "Touch Undo / Redo");
                    draw_shortcut_row(ui, "Ctrl+S / Ctrl+Shift+S", "Save / Save As (.slop)");
                    draw_shortcut_row(ui, "Ctrl+O", "Open Project (.slop)");
                    draw_shortcut_row(ui, "Ctrl+,", "Open Preferences");
                });
            ui.add_space(6.0);
            draw_pref_section_heading(ui, "Canvas & Selection", "");
            egui::Grid::new("shortcuts_grid_canvas")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    draw_shortcut_row(ui, "Space + Drag", "Pan Canvas");
                    draw_shortcut_row(ui, "Wheel / Pinch", "Zoom Canvas");
                    draw_shortcut_row(ui, "Ctrl+A / Ctrl+D", "Select All / Deselect");
                    draw_shortcut_row(ui, "Ctrl+Shift+I", "Invert Selection");
                    draw_shortcut_row(ui, "Ctrl+C / X / V", "Copy / Cut / Paste");
                });
            ui.add_space(6.0);
            draw_pref_section_heading(ui, "Tools", "");
            egui::Grid::new("shortcuts_grid_tools")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    draw_shortcut_row(
                        ui,
                        "B / E / S / U / Q",
                        "Brush / Erase / Smudge / Blur / Liquify",
                    );
                    draw_shortcut_row(ui, "L / G / M / I", "Lasso Fill / Bucket / Select / Pick");
                    draw_shortcut_row(ui, "T / Ctrl+T", "Text Tool / Transform Tool");
                    draw_shortcut_row(ui, "[  /  ]", "Decrease / Increase Brush Size");
                });
        },
    );
    state.view.show_shortcuts_help = open;
}

// ── Animation Timeline Bottom Bar ────────────────────────────────────────────────────────────────

fn draw_timeline_bar(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    _doc: &mut Document,
    timeline: &mut Timeline,
    actions: &mut UiActions,
) {
    let screen = ui.ctx().content_rect();
    let narrow = screen.width() < 760.0;
    let frame = egui::Frame::new()
        .fill(BG_CARD)
        .stroke(egui::Stroke::new(1.0, BORDER_CARD))
        .inner_margin(if narrow {
            egui::Margin::symmetric(6, 4)
        } else {
            egui::Margin::symmetric(12, 8)
        });

    egui::Panel::bottom("sloppaint_timeline_bar")
        .frame(frame)
        .show(ui, |ui| {
            let max_h = if narrow {
                (screen.height() * 0.28).clamp(88.0, 170.0)
            } else {
                260.0
            };
            egui::ScrollArea::vertical()
                .id_salt("sloppaint_timeline_vertical_scroll")
                .max_height(max_h)
                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(brand_rich("Timeline", 14.0));
                        if ui.button("|<").on_hover_text("First Frame").clicked() {
                            actions.jump_anim_frame = Some(0);
                        }
                        if ui.button("<").on_hover_text("Previous Frame").clicked() {
                            actions.jump_anim_frame =
                                Some(timeline.playback.current_frame.saturating_sub(1));
                        }
                        let play_label = if timeline.playback.playing {
                            "Pause"
                        } else {
                            "Play"
                        };
                        if ui.button(play_label).clicked() {
                            actions.toggle_anim_play = true;
                        }
                        if ui.button("Stop").clicked() {
                            actions.stop_anim = true;
                        }
                        if ui.button(">").on_hover_text("Next Frame").clicked() {
                            let next = (timeline.playback.current_frame + 1)
                                .min(timeline.total_frames.saturating_sub(1));
                            actions.jump_anim_frame = Some(next);
                        }
                        ui.monospace(format!(
                            "F {}/{}",
                            timeline.playback.current_frame + 1,
                            timeline.total_frames
                        ));

                        ui.separator();
                        ui.label("FPS");
                        ui.add(
                            egui::DragValue::new(&mut timeline.fps)
                                .range(1.0..=60.0)
                                .speed(0.5),
                        );
                        for (mode, label) in [
                            (PlaybackLoopMode::Loop, "Loop"),
                            (PlaybackLoopMode::PingPong, "PingPong"),
                            (PlaybackLoopMode::Once, "Once"),
                        ] {
                            if ui
                                .selectable_label(timeline.playback.loop_mode == mode, label)
                                .clicked()
                            {
                                timeline.playback.loop_mode = mode;
                            }
                        }

                        ui.separator();
                        if ui
                            .toggle_value(&mut timeline.onion_skin.enabled, "Onion Skin")
                            .changed()
                        {
                            actions.sync_anim_frame = true;
                        }
                        ui.toggle_value(&mut state.view.show_onion_settings, "Onion Settings");
                    });

                    if state.view.show_onion_settings {
                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Past");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut timeline.onion_skin.prev_frames)
                                        .range(0..=8),
                                )
                                .changed()
                            {
                                actions.sync_anim_frame = true;
                            }
                            color_edit_linear(ui, &mut timeline.onion_skin.prev_tint);
                            ui.label("Future");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut timeline.onion_skin.next_frames)
                                        .range(0..=8),
                                )
                                .changed()
                            {
                                actions.sync_anim_frame = true;
                            }
                            color_edit_linear(ui, &mut timeline.onion_skin.next_tint);
                            if ui
                                .add(
                                    egui::Slider::new(
                                        &mut timeline.onion_skin.base_opacity,
                                        0.05..=1.0,
                                    )
                                    .text("Opacity"),
                                )
                                .changed()
                            {
                                actions.sync_anim_frame = true;
                            }
                            if ui
                                .add(
                                    egui::Slider::new(
                                        &mut timeline.onion_skin.tint_strength,
                                        0.0..=1.0,
                                    )
                                    .text("Tint"),
                                )
                                .changed()
                            {
                                actions.sync_anim_frame = true;
                            }
                            let mut kf_only =
                                timeline.onion_skin.step_mode == OnionStepMode::KeyframesOnly;
                            if ui.checkbox(&mut kf_only, "Keyframes Only").changed() {
                                timeline.onion_skin.step_mode = if kf_only {
                                    OnionStepMode::KeyframesOnly
                                } else {
                                    OnionStepMode::AllFrames
                                };
                                actions.sync_anim_frame = true;
                            }
                            if ui
                                .checkbox(&mut timeline.onion_skin.behind_current, "Behind")
                                .changed()
                            {
                                actions.sync_anim_frame = true;
                            }
                        });
                    }

                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("+ Keyframe").clicked() {
                            actions.add_anim_keyframe = true;
                        }
                        if ui.button("+ Hold").clicked() {
                            actions.adjust_anim_hold = 1;
                        }
                        if ui.button("- Hold").clicked() {
                            actions.adjust_anim_hold = -1;
                        }
                        if ui.button("+ Frame").clicked() {
                            actions.extend_anim_timeline = true;
                        }
                        if ui
                            .add_enabled(timeline.total_frames > 1, egui::Button::new("- Frame"))
                            .on_hover_text("Delete current frame")
                            .clicked()
                        {
                            actions.delete_anim_frame = true;
                        }
                        ui.separator();
                        egui::ScrollArea::horizontal()
                            .id_salt("sloppaint_timeline_frames")
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let cur = timeline.playback.current_frame;
                                    for f in 0..timeline.total_frames {
                                        let is_cur = f == cur;
                                        let is_kf = timeline.is_keyframe(f);
                                        let has_cel = !timeline.active_layer_ids_at(f).is_empty();
                                        let marker = if is_kf {
                                            "●"
                                        } else if has_cel {
                                            "─"
                                        } else {
                                            "·"
                                        };
                                        if ui
                                            .selectable_label(is_cur, format!("{}{marker}", f + 1))
                                            .clicked()
                                        {
                                            actions.jump_anim_frame = Some(f);
                                        }
                                    }
                                });
                            });
                    });
                });
        });
}

// ── Canvas Overlays ──────────────────────────────────────────────────────────────────────────────

fn draw_canvas_overlay(ctx: &egui::Context, overlay: &CanvasOverlay) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::unique("canvas_gizmo_overlay"),
    ));
    let ppp = ctx.pixels_per_point().max(0.5);
    let to_pt = |p: [f32; 2]| egui::pos2(p[0] / ppp, p[1] / ppp);

    if let Some(ref drop_label) = overlay.hovered_drop_label {
        let screen = ctx.content_rect();
        painter.rect_stroke(
            screen.shrink(8.0),
            12.0,
            egui::Stroke::new(3.0, ACCENT_VIOLET),
            egui::StrokeKind::Inside,
        );
        let banner = egui::Rect::from_center_size(screen.center(), egui::vec2(380.0, 58.0));
        painter.rect_filled(banner, 12.0, BG_CARD);
        painter.text(
            banner.center(),
            egui::Align2::CENTER_CENTER,
            format!("Drop to Import: {drop_label}"),
            egui::FontId::proportional(16.0),
            egui::Color32::WHITE,
        );
    }

    if let Some((min_s, max_s)) = overlay.selection_bounds_screen {
        let rect = egui::Rect::from_two_pos(to_pt(min_s), to_pt(max_s));
        painter.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.5, ACCENT_INDIGO),
            egui::StrokeKind::Outside,
        );
    }

    if let Some((a, b)) = overlay.select_rect_screen {
        let rect = egui::Rect::from_two_pos(to_pt(a), to_pt(b));
        if overlay.select_is_ellipse {
            let center = rect.center();
            let rx = (rect.width() * 0.5).max(1.0);
            let ry = (rect.height() * 0.5).max(1.0);
            let pts: Vec<egui::Pos2> = (0..=48)
                .map(|i| {
                    let ang = (i as f32 / 48.0) * TAU;
                    egui::pos2(center.x + rx * ang.cos(), center.y + ry * ang.sin())
                })
                .collect();
            painter.add(egui::Shape::line(
                pts,
                egui::Stroke::new(1.5, ACCENT_VIOLET),
            ));
        } else {
            painter.rect_stroke(
                rect,
                0.0,
                egui::Stroke::new(1.5, ACCENT_VIOLET),
                egui::StrokeKind::Outside,
            );
        }
    }

    if overlay.lasso_screen_pts.len() >= 2 {
        let pts: Vec<egui::Pos2> = overlay.lasso_screen_pts.iter().map(|&p| to_pt(p)).collect();
        painter.add(egui::Shape::line(
            pts,
            egui::Stroke::new(2.0, ACCENT_VIOLET),
        ));
    }

    if let Some(corners) = overlay.transform_corners_screen {
        let pts = vec![
            to_pt(corners[0]),
            to_pt(corners[1]),
            to_pt(corners[2]),
            to_pt(corners[3]),
        ];
        painter.add(egui::Shape::closed_line(
            pts,
            egui::Stroke::new(2.0, ACCENT_VIOLET),
        ));

        let top_mid = [
            (corners[0][0] + corners[1][0]) * 0.5,
            (corners[0][1] + corners[1][1]) * 0.5,
        ];
        if let Some(rot_h) = overlay.transform_rotate_handle_screen {
            let tm_pt = to_pt(top_mid);
            let rh_pt = to_pt(rot_h);
            painter.line_segment([tm_pt, rh_pt], egui::Stroke::new(1.8, ACCENT_VIOLET));
            painter.circle_filled(rh_pt, 6.0, egui::Color32::WHITE);
            painter.circle_stroke(rh_pt, 6.0, egui::Stroke::new(1.8, ACCENT_INDIGO));
        }

        let edge_mids = [
            top_mid,
            [
                (corners[1][0] + corners[2][0]) * 0.5,
                (corners[1][1] + corners[2][1]) * 0.5,
            ],
            [
                (corners[2][0] + corners[3][0]) * 0.5,
                (corners[2][1] + corners[3][1]) * 0.5,
            ],
            [
                (corners[3][0] + corners[0][0]) * 0.5,
                (corners[3][1] + corners[0][1]) * 0.5,
            ],
        ];
        for em in edge_mids {
            let p = to_pt(em);
            let handle = egui::Rect::from_center_size(p, egui::vec2(8.0, 8.0));
            painter.rect_filled(handle, 2.0, egui::Color32::WHITE);
            painter.rect_stroke(
                handle,
                2.0,
                egui::Stroke::new(1.5, ACCENT_VIOLET),
                egui::StrokeKind::Outside,
            );
        }

        for c in corners {
            let p = to_pt(c);
            let handle = egui::Rect::from_center_size(p, egui::vec2(10.5, 10.5));
            painter.rect_filled(handle, 2.5, egui::Color32::WHITE);
            painter.rect_stroke(
                handle,
                2.5,
                egui::Stroke::new(1.8, ACCENT_INDIGO),
                egui::StrokeKind::Outside,
            );
        }
    }

    if let Some(corners) = overlay.text_box_corners_screen {
        let pts: Vec<egui::Pos2> = corners.iter().map(|&c| to_pt(c)).collect();
        painter.add(egui::Shape::closed_line(
            pts,
            egui::Stroke::new(1.2, text_box_stroke()),
        ));
    }
    if let (Some(top), Some(bottom)) = (overlay.text_caret_screen, overlay.text_caret_bottom_screen)
    {
        // Blink at ~1.4 Hz so the caret reads as an insertion point.
        let blink_on = (ctx.input(|i| i.time) * 1.4).fract() < 0.55;
        if blink_on {
            painter.line_segment(
                [to_pt(top), to_pt(bottom)],
                egui::Stroke::new(2.0, ACCENT_VIOLET),
            );
        }
    }

    if let Some((anchor_s, raw_s, radius_s)) = overlay.pulled_string_tether {
        let a_pt = to_pt(anchor_s);
        let r_pt = to_pt(raw_s);
        let rad = (radius_s / ppp).max(2.0);
        painter.circle_stroke(
            a_pt,
            rad,
            egui::Stroke::new(
                1.0,
                egui::Color32::from_rgba_unmultiplied(164, 128, 255, 95),
            ),
        );
        painter.line_segment([a_pt, r_pt], egui::Stroke::new(1.6, ACCENT_VIOLET_BRIGHT));
        painter.circle_filled(a_pt, 3.0, ACCENT_VIOLET_BRIGHT);
    }

    if overlay.show_brush_ring
        && let Some(pos) = overlay.cursor_screen_pos
    {
        let r = (overlay.brush_screen_radius / ppp).max(2.0);
        painter.circle_stroke(to_pt(pos), r, egui::Stroke::new(1.1, brush_ring_stroke()));
    }

    for &(a, b, kind) in &overlay.guide_segments_screen {
        painter.line_segment(
            [to_pt(a), to_pt(b)],
            egui::Stroke::new(1.1, guide_stroke_color(kind)),
        );
    }

    for (idx, &vp) in overlay.vanishing_points_screen.iter().enumerate() {
        let p = to_pt(vp);
        painter.circle_stroke(p, 7.0, egui::Stroke::new(1.6, ACCENT_VIOLET));
        painter.text(
            egui::pos2(p.x + 10.0, p.y - 10.0),
            egui::Align2::LEFT_BOTTOM,
            format!("VP{}", idx + 1),
            egui::FontId::proportional(11.0),
            TEXT_PRIMARY,
        );
    }

    for rc in &overlay.remote_cursors {
        let p = to_pt(rc.screen_pos);
        let col = egui::Color32::from_rgb(rc.color_rgb[0], rc.color_rgb[1], rc.color_rgb[2]);
        painter.circle_stroke(p, 8.0, egui::Stroke::new(2.0, col));
        painter.circle_filled(p, 2.5, col);
        let label_pos = egui::pos2(p.x + 11.0, p.y - 11.0);
        let galley = painter.layout_no_wrap(
            rc.name.clone(),
            egui::FontId::proportional(11.0),
            egui::Color32::WHITE,
        );
        let bg_rect = egui::Rect::from_min_size(
            label_pos - egui::vec2(4.0, 2.0),
            galley.size() + egui::vec2(8.0, 4.0),
        );
        painter.rect_filled(
            bg_rect,
            4.0,
            egui::Color32::from_rgba_unmultiplied(18, 22, 34, 210),
        );
        painter.rect_stroke(
            bg_rect,
            4.0,
            egui::Stroke::new(1.0, col),
            egui::StrokeKind::Inside,
        );
        painter.galley(label_pos, galley, egui::Color32::WHITE);
    }
}

fn draw_collab_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &Document,
    actions: &mut UiActions,
) {
    let mut open = state.view.show_collab_window;
    let t = active_theme();
    let is_connected = state.collab.status == crate::collab::CollabStatus::Connected
        && state.collab.room_code.is_some();
    let is_host = state.collab.role == Some(collab_proto::CollabRole::Host);

    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Collab Room",
            width: 300.0,
            max_width: 360.0,
            default_pos: Some([84.0, 62.0]),
            resizable: false,
            scroll_salt_and_height: None,
        },
        Some(&mut open),
        |ui| {
            if !is_connected {
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.preferences.collab_display_name)
                            .desired_width(180.0)
                            .hint_text("Artist"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Server:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.preferences.collab_server_url)
                            .desired_width(if cfg!(target_os = "android") {
                                150.0
                            } else {
                                180.0
                            })
                            .hint_text("wss://... (blank = LAN auto)"),
                    );
                    #[cfg(target_os = "android")]
                    if ui.small_button("Paste").clicked()
                        && let Some(text) = crate::mobile_stubs::get_system_clipboard_text()
                    {
                        state.preferences.collab_server_url = text.trim().to_string();
                    }
                });
                ui.add_space(6.0);

                if ui
                    .add_sized(
                        [ui.available_width(), 28.0],
                        egui::Button::new("Host Room (Current Canvas)"),
                    )
                    .clicked()
                {
                    actions.collab_host_room = true;
                }
                ui.separator();
                ui.label("Join with 6-hex code:");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.collab_join_code_draft)
                            .desired_width(120.0)
                            .hint_text("A3F91C"),
                    );
                    #[cfg(target_os = "android")]
                    if ui.small_button("Paste").clicked()
                        && let Some(text) = crate::mobile_stubs::get_system_clipboard_text()
                    {
                        state.collab_join_code_draft = text.trim().to_string();
                    }
                    if ui.button("Join").clicked() {
                        actions.collab_join_room = Some(state.collab_join_code_draft.clone());
                    }
                });
                if !state.collab.status_line.is_empty() && state.collab.status_line != "Offline" {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&state.collab.status_line)
                                .small()
                                .color(egui::Color32::from_rgb(251, 191, 36)),
                        )
                        .wrap(),
                    );
                }
                return;
            }

            let code = state.collab.room_code.clone().unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label("Room Code:");
                ui.strong(
                    egui::RichText::new(&code)
                        .size(18.0)
                        .color(t.accent_primary),
                );
                if ui.small_button("Copy").clicked() {
                    ctx.copy_text(code.clone());
                    actions.push_toast(format!("Copied room code {code}"));
                }
            });
            ui.label(
                egui::RichText::new(if is_host {
                    "Role: Host (can edit all layers)"
                } else {
                    "Role: Guest (paint on your own layers)"
                })
                .small()
                .color(t.text_muted),
            );
            ui.separator();

            ui.label(egui::RichText::new("Participants").strong());
            let self_pid = state.collab.self_peer_id;
            let active_layer = doc.active_layer;
            for peer in &state.collab.peers {
                let col = egui::Color32::from_rgb(
                    peer.color_rgb[0],
                    peer.color_rgb[1],
                    peer.color_rgb[2],
                );
                ui.horizontal(|ui| {
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 4.5, col);
                    let suffix = if peer.role == collab_proto::CollabRole::Host {
                        " (Host)"
                    } else if self_pid == Some(peer.id) {
                        " (You)"
                    } else {
                        ""
                    };
                    ui.label(format!("{}{suffix}", peer.name));
                    if is_host && self_pid != Some(peer.id) {
                        if ui
                            .small_button("Give Layer")
                            .on_hover_text("Assign active layer to this peer")
                            .clicked()
                        {
                            actions.collab_reassign_layer = Some((active_layer, peer.id));
                        }
                        if ui.small_button("Kick").clicked() {
                            actions.collab_kick_peer = Some(peer.id);
                        }
                    }
                });
            }

            if is_host {
                ui.separator();
                let mut locked = state.collab.locked;
                if ui
                    .checkbox(&mut locked, "Lock room (block new joins)")
                    .changed()
                {
                    actions.collab_set_locked = Some(locked);
                }
            }

            ui.separator();
            if ui
                .add_sized(
                    [ui.available_width(), 26.0],
                    egui::Button::new(if is_host { "Close Room" } else { "Leave Room" }),
                )
                .clicked()
            {
                actions.collab_leave_room = true;
            }
        },
    );

    state.view.show_collab_window = open;
}

fn draw_timelapse_window(ctx: &egui::Context, state: &mut StudioState, actions: &mut UiActions) {
    let mut open = state.view.show_timelapse_window;
    let tl = &state.timelapse;
    let recording = tl.recording;
    let frames = tl.frame_count;
    let (w, h) = (tl.width, tl.height);
    let ram_mb = tl.memory_bytes as f32 / (1024.0 * 1024.0);
    let est_secs = if state.timelapse_fps > 0 {
        frames as f32 / state.timelapse_fps as f32
    } else {
        0.0
    };

    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Timelapse Recorder",
            width: 280.0,
            max_width: 340.0,
            default_pos: Some([84.0, 96.0]),
            resizable: false,
            scroll_salt_and_height: None,
        },
        Some(&mut open),
        |ui| {
            ui.horizontal(|ui| {
                let rec_label = if recording {
                    "⏸ Pause Recording"
                } else {
                    "● Start Recording"
                };
                if draw_gradient_button(ui, rec_label, egui::vec2(142.0, 28.0), 6).clicked() {
                    actions.timelapse_toggle_record = true;
                }
                if ui
                    .button("Capture")
                    .on_hover_text("Manually capture the current canvas frame")
                    .clicked()
                {
                    actions.timelapse_capture_now = true;
                }
                if ui
                    .add_enabled(frames > 0, egui::Button::new("Clear"))
                    .on_hover_text("Discard all recorded timelapse frames")
                    .clicked()
                {
                    actions.timelapse_clear = true;
                }
            });

            ui.add_space(6.0);
            inset_well_frame().show(ui, |ui| {
                let dims = if w > 0 && h > 0 {
                    format!("{w}×{h}")
                } else {
                    "—".to_string()
                };
                ui.label(
                    egui::RichText::new(format!(
                        "Frames: {frames}  •  {dims}\nDuration: {est_secs:.1}s  •  RAM: {ram_mb:.2} MiB"
                    ))
                    .small()
                    .color(TEXT_MUTED),
                );
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.small("Max Res:");
                for (sz, lbl) in [(480u32, "480p"), (720, "720p"), (1080, "1080p")] {
                    if ui
                        .selectable_label(state.timelapse_max_dim == sz, lbl)
                        .clicked()
                    {
                        state.timelapse_max_dim = sz;
                    }
                }
            });
            ui.add(
                egui::Slider::new(&mut state.timelapse_fps, 1..=60)
                    .suffix(" fps")
                    .text("Playback FPS"),
            );

            ui.separator();
            ui.horizontal(|ui| {
                let half_w = ((ui.available_width() - 6.0) * 0.5).max(100.0);
                if ui
                    .add_enabled(
                        frames > 0,
                        egui::Button::new("Export MP4...").min_size(egui::vec2(half_w, 28.0)),
                    )
                    .on_hover_text("Export pure-Rust H.264 Baseline .mp4 (faststart)")
                    .clicked()
                {
                    actions.save_timelapse_mp4_dialog = true;
                }
                if ui
                    .add_enabled(
                        frames > 0,
                        egui::Button::new("Export GIF...").min_size(egui::vec2(half_w, 28.0)),
                    )
                    .on_hover_text("Export looping animated GIF89a")
                    .clicked()
                {
                    actions.save_timelapse_gif_dialog = true;
                }
            });
        },
    );

    state.view.show_timelapse_window = open;
}

fn draw_rulers_3d_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    mesh_3d: &mut Mesh3D,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let portrait_mobile = screen.width() < 600.0;
    let panel_w = (screen.width() - 16.0).clamp(220.0, 292.0);
    let max_h = (screen.height() * 0.54).clamp(180.0, 390.0);
    let mut open = state.view.show_rulers_3d_window;
    let default_pos = if portrait_mobile {
        [((screen.width() - panel_w) * 0.5).max(8.0), 40.0]
    } else {
        [(screen.width() - panel_w - 20.0).clamp(12.0, 340.0), 90.0]
    };
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Rulers & 3D Reference",
            width: panel_w,
            max_width: panel_w,
            default_pos: Some(default_pos),
            resizable: false,
            scroll_salt_and_height: Some(("sloppaint_rulers_3d_scroll", max_h)),
        },
        Some(&mut open),
        |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut state.view.rulers_3d_tab,
                    Rulers3dTab::Perspective,
                    "Perspective & Sym",
                );
                ui.selectable_value(
                    &mut state.view.rulers_3d_tab,
                    Rulers3dTab::Model3d,
                    "3D Pose & Ref",
                );
            });
            ui.separator();

            let [cw, ch] = state.readback().document_size();
            let cw_f = cw as f32;
            let ch_f = ch as f32;

            if state.view.rulers_3d_tab == Rulers3dTab::Perspective {
                ui.checkbox(&mut state.ruler.enabled, "Enable Perspective Ruler");
                ui.horizontal_wrapped(|ui| {
                    for (mode, label) in [
                        (PerspectiveMode::None, "Off"),
                        (PerspectiveMode::OnePoint, "1-Pt"),
                        (PerspectiveMode::TwoPoint, "2-Pt"),
                        (PerspectiveMode::ThreePoint, "3-Pt"),
                        (PerspectiveMode::Curvilinear, "Curve"),
                    ] {
                        if ui
                            .selectable_label(state.ruler.mode == mode, label)
                            .clicked()
                        {
                            state.ruler.mode = mode;
                            if mode != PerspectiveMode::None {
                                state.ruler.enabled = true;
                            }
                            state.ruler.ensure_vp_count(cw_f, ch_f);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut state.ruler.snap_enabled, "Snap");
                    ui.add(
                        egui::Slider::new(&mut state.ruler.snap_strength, 0.0..=1.0)
                            .text("Strength"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Horizon Y");
                    let prev_h = state.ruler.horizon_y;
                    if ui
                        .add(egui::DragValue::new(&mut state.ruler.horizon_y).speed(2.0))
                        .changed()
                    {
                        let dy = state.ruler.horizon_y - prev_h;
                        for (i, vp) in state.ruler.vanishing_points.iter_mut().enumerate() {
                            if i < 2 {
                                vp[1] += dy;
                            }
                        }
                    }
                    ui.label("Tilt");
                    ui.add(
                        egui::DragValue::new(&mut state.ruler.horizon_tilt_deg)
                            .range(-45.0..=45.0)
                            .speed(0.5)
                            .suffix("°"),
                    );
                });
                let vp_count = match state.ruler.mode {
                    PerspectiveMode::None => 0,
                    PerspectiveMode::OnePoint => 1,
                    PerspectiveMode::TwoPoint => 2,
                    PerspectiveMode::ThreePoint | PerspectiveMode::Curvilinear => 3,
                };
                for idx in 0..vp_count.min(state.ruler.vanishing_points.len()) {
                    ui.horizontal(|ui| {
                        ui.label(format!("VP{}", idx + 1));
                        ui.add(
                            egui::DragValue::new(&mut state.ruler.vanishing_points[idx][0])
                                .speed(4.0)
                                .prefix("X:"),
                        );
                        ui.add(
                            egui::DragValue::new(&mut state.ruler.vanishing_points[idx][1])
                                .speed(4.0)
                                .prefix("Y:"),
                        );
                    });
                }
                ui.separator();
                ui.label(egui::RichText::new("Symmetry Ruler").strong());
                ui.horizontal_wrapped(|ui| {
                    for (sym, label) in [
                        (SymmetryMode::None, "Off"),
                        (SymmetryMode::MirrorHorizontal, "Mir X"),
                        (SymmetryMode::MirrorVertical, "Mir Y"),
                        (SymmetryMode::Quadrant, "Quad"),
                    ] {
                        if ui
                            .selectable_label(state.ruler.symmetry == sym, label)
                            .clicked()
                        {
                            state.ruler.symmetry = sym;
                        }
                    }
                    let radial_active = matches!(state.ruler.symmetry, SymmetryMode::Radial { .. });
                    if ui.selectable_label(radial_active, "Radial").clicked() {
                        state.ruler.symmetry = SymmetryMode::Radial { spokes: 6 };
                    }
                });
                if let SymmetryMode::Radial { ref mut spokes } = state.ruler.symmetry {
                    ui.add(egui::Slider::new(spokes, 2..=16).text("Spokes"));
                }
                if ui.small_button("Center VPs & Symmetry on Canvas").clicked() {
                    state.ruler.horizon_y = ch_f * 0.5;
                    state.ruler.symmetry_center = [cw_f * 0.5, ch_f * 0.5];
                    state.ruler.reset_mode_defaults(cw_f, ch_f);
                }
            } else {
                ui.checkbox(&mut state.camera_3d.enabled, "Show 3D Reference Overlay");
                ui.horizontal(|ui| {
                    if ui.small_button("Import .obj/.fbx").clicked() {
                        actions.open_model_3d_dialog = true;
                    }
                    if ui.small_button("Mannequin").clicked() {
                        actions.reset_mannequin_3d = true;
                    }
                    if ui.small_button("Reset Pose").clicked() {
                        actions.reset_pose_3d = true;
                    }
                    if ui.small_button("Action IK").clicked() {
                        actions.apply_action_ik_3d = true;
                    }
                });
                ui.label(egui::RichText::new(format!("Model: {}", mesh_3d.name)).color(TEXT_MUTED));
                ui.add(egui::Slider::new(&mut state.camera_3d.opacity, 0.1..=1.0).text("Opacity"));
                ui.add(
                    egui::Slider::new(&mut state.camera_3d.yaw_deg, -180.0..=180.0)
                        .text("Orbit Yaw"),
                );
                ui.add(
                    egui::Slider::new(&mut state.camera_3d.pitch_deg, -180.0..=180.0)
                        .text("Orbit Pitch"),
                );
                ui.add(
                    egui::Slider::new(&mut state.camera_3d.roll_deg, -180.0..=180.0)
                        .text("Orbit Roll"),
                );
                ui.add(
                    egui::Slider::new(&mut state.camera_3d.distance, 0.005..=5000.0)
                        .logarithmic(true)
                        .text("Distance"),
                );
                ui.add(
                    egui::Slider::new(&mut state.camera_3d.fov_y_deg, 3.0..=110.0).text("FOV °"),
                );
                ui.horizontal(|ui| {
                    ui.label("Pan");
                    ui.add(
                        egui::DragValue::new(&mut state.camera_3d.target[0])
                            .speed(0.05)
                            .prefix("X:"),
                    );
                    ui.add(
                        egui::DragValue::new(&mut state.camera_3d.target[1])
                            .speed(0.05)
                            .prefix("Y:"),
                    );
                    ui.add(
                        egui::DragValue::new(&mut state.camera_3d.target[2])
                            .speed(0.05)
                            .prefix("Z:"),
                    );
                });

                if !mesh_3d.skeleton.joints.is_empty() {
                    ui.separator();
                    let j_len = mesh_3d.skeleton.joints.len();
                    let j_idx = state.selected_joint_idx.min(j_len - 1);
                    state.selected_joint_idx = j_idx;
                    let j_name = mesh_3d.skeleton.joints[j_idx].name.clone();
                    egui::ComboBox::from_id_salt("sloppaint_joint_combo")
                        .width(210.0)
                        .selected_text(j_name)
                        .show_ui(ui, |ui| {
                            for (i, j) in mesh_3d.skeleton.joints.iter().enumerate() {
                                ui.selectable_value(&mut state.selected_joint_idx, i, &j.name);
                            }
                        });
                    let joint = &mut mesh_3d.skeleton.joints[j_idx];
                    let mut dirty = false;
                    dirty |= ui
                        .add(
                            egui::Slider::new(&mut joint.pose_euler_deg.x, -160.0..=160.0)
                                .text("Pitch X"),
                        )
                        .changed();
                    dirty |= ui
                        .add(
                            egui::Slider::new(&mut joint.pose_euler_deg.y, -160.0..=160.0)
                                .text("Yaw Y"),
                        )
                        .changed();
                    dirty |= ui
                        .add(
                            egui::Slider::new(&mut joint.pose_euler_deg.z, -160.0..=160.0)
                                .text("Roll Z"),
                        )
                        .changed();
                    if dirty {
                        actions.pose_3d_dirty = true;
                    }
                }
            }
        },
    );
    state.view.show_rulers_3d_window = open;
}

fn draw_3d_submenu_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    mesh_3d: &mut Mesh3D,
    actions: &mut UiActions,
) {
    ui.set_min_width(250.0);
    egui::ScrollArea::vertical()
        .id_salt("sloppaint_3d_submenu_scroll")
        .max_height(460.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("3D Scene & Shading").strong().color(ACCENT_VIOLET));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .selectable_label(state.view.show_3d_scene_panel, "Pin Panel")
                        .on_hover_text("Toggle floating 3D Scene panel")
                        .clicked()
                    {
                        state.view.show_3d_scene_panel = !state.view.show_3d_scene_panel;
                    }
                });
            });
            ui.separator();

            // ── Light Direction ───────────────────────────────────────────────────────────────────
            ui.label(egui::RichText::new("Light Direction").strong());
            let mut l = Vec3::from_array(state.camera_3d.light_dir).normalize_or(Vec3::Y);
            let mut az_deg = l.x.atan2(l.z).to_degrees();
            let mut el_deg = l.y.clamp(-1.0, 1.0).asin().to_degrees();
            let mut light_changed = false;
            light_changed |= ui
                .add(egui::Slider::new(&mut az_deg, -180.0..=180.0).text("Azimuth °"))
                .changed();
            light_changed |= ui
                .add(egui::Slider::new(&mut el_deg, -89.0..=89.0).text("Elevation °"))
                .changed();
            if light_changed {
                let az = az_deg.to_radians();
                let el = el_deg.to_radians();
                let cos_e = el.cos();
                l = Vec3::new(cos_e * az.sin(), el.sin(), cos_e * az.cos()).normalize_or(Vec3::Y);
                state.camera_3d.light_dir = l.to_array();
            }
            ui.horizontal_wrapped(|ui| {
                for (label, dir) in [
                    ("Key", [0.45f32, 0.78, 0.42]),
                    ("Front", [0.0, 0.25, 0.97]),
                    ("Side", [0.95, 0.30, 0.10]),
                    ("Rim", [-0.35, 0.40, -0.85]),
                    ("Top", [0.0, 1.0, 0.05]),
                    ("Under", [0.15, -0.85, 0.50]),
                ] {
                    if ui.small_button(label).clicked() {
                        state.camera_3d.light_dir =
                            Vec3::from_array(dir).normalize_or(Vec3::Y).to_array();
                    }
                }
            });
            ui.separator();

            // ── Automatic Ambient Occlusion (AO) ──────────────────────────────────────────────────
            ui.label(egui::RichText::new("Ambient Occlusion (Auto AO)").strong());
            ui.checkbox(&mut state.auto_ao_on_load, "Auto-Calculate AO on Model Load")
                .on_hover_text("Automatically bake cavity/contact ambient occlusion whenever importing .obj/.fbx models");
            ui.add(
                egui::Slider::new(&mut state.camera_3d.ao_strength, 0.0..=1.0)
                    .text("AO Strength"),
            );
            ui.horizontal(|ui| {
                ui.label("Samples:");
                for (label, s) in [("Fast (12)", 12u32), ("Med (20)", 20u32), ("High (32)", 32u32)] {
                    ui.selectable_value(&mut state.ao_quality_samples, s, label);
                }
            });
            ui.horizontal(|ui| {
                if draw_gradient_button(ui, "Calculate AO", egui::vec2(106.0, 24.0), 6)
                    .on_hover_text("Run raycast hemisphere Auto AO across visible parts & current blendshapes")
                    .clicked()
                {
                    actions.compute_auto_ao = true;
                }
                let has_ao = !mesh_3d.vertex_ao.is_empty();
                if ui
                    .add_enabled(has_ao, egui::Button::new("Clear AO"))
                    .clicked()
                {
                    actions.clear_auto_ao = true;
                }
            });
            ui.separator();

            // ── Mesh Parts Visibility ─────────────────────────────────────────────────────────────
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("Parts ({})", mesh_3d.parts.len())).strong());
                if !mesh_3d.parts.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("None").clicked() {
                            for pt in &mut mesh_3d.parts {
                                pt.visible = false;
                            }
                            actions.mesh_3d_dirty = true;
                        }
                        if ui.small_button("All").clicked() {
                            for pt in &mut mesh_3d.parts {
                                pt.visible = true;
                            }
                            actions.mesh_3d_dirty = true;
                        }
                    });
                }
            });
            if mesh_3d.parts.is_empty() {
                ui.label(egui::RichText::new("No named parts in current mesh").small().color(TEXT_MUTED));
            } else {
                for pt in &mut mesh_3d.parts {
                    if ui.checkbox(&mut pt.visible, &pt.name).changed() {
                        actions.mesh_3d_dirty = true;
                    }
                }
            }
            ui.separator();

            // ── Blendshapes / Morph Targets ───────────────────────────────────────────────────────
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Blendshapes ({})", mesh_3d.blendshapes.len()))
                        .strong(),
                );
                if !mesh_3d.blendshapes.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Reset").clicked() {
                            for bs in &mut mesh_3d.blendshapes {
                                bs.weight = 0.0;
                            }
                            actions.mesh_3d_dirty = true;
                        }
                    });
                }
            });
            if mesh_3d.blendshapes.is_empty() {
                ui.label(
                    egui::RichText::new("No morph targets / blendshapes in mesh")
                        .small()
                        .color(TEXT_MUTED),
                );
            } else {
                for bs in &mut mesh_3d.blendshapes {
                    if ui
                        .add(egui::Slider::new(&mut bs.weight, 0.0..=1.0).text(&bs.name))
                        .changed()
                    {
                        actions.mesh_3d_dirty = true;
                    }
                }
            }
        });
}

fn draw_3d_scene_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    mesh_3d: &mut Mesh3D,
    actions: &mut UiActions,
) {
    let mut open = state.view.show_3d_scene_panel;
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "3D Parts, Blendshapes & AO",
            width: 276.0,
            max_width: 300.0,
            default_pos: None,
            resizable: false,
            scroll_salt_and_height: None,
        },
        Some(&mut open),
        |ui| {
            draw_3d_submenu_contents(ui, state, mesh_3d, actions);
        },
    );
    state.view.show_3d_scene_panel = open;
}

fn mobile_drawer_window(
    ctx: &egui::Context,
    title: &str,
    scroll_salt: &str,
    (drawer_w, drawer_h, default_pos): (f32, f32, [f32; 2]),
    state: &mut StudioState,
    body: impl FnOnce(&mut egui::Ui, &mut StudioState),
) {
    let mut open = true;
    studio_window(
        ctx,
        StudioWindowSpec {
            title,
            width: drawer_w,
            max_width: drawer_w,
            default_pos: Some(default_pos),
            resizable: false,
            scroll_salt_and_height: Some((scroll_salt, drawer_h)),
        },
        Some(&mut open),
        |ui| {
            body(ui, state);
        },
    );
    if !open {
        state.view.mobile_drawer_tab = MobileDrawerTab::Closed;
    }
}

fn compact_param_label(spec: &ToolParamSpec) -> &'static str {
    if spec.hud_label == "Brush Size" {
        "Size"
    } else {
        spec.hud_label
    }
}

fn format_compact_param_value(spec: &ToolParamSpec, val: f32) -> String {
    if spec.max <= 1.0 + 1e-4 {
        format!("{}%", (val * 100.0).round() as i32)
    } else {
        format!("{}", val.round() as i32)
    }
}

fn draw_compact_param_slider(ui: &mut egui::Ui, state: &mut StudioState, spec: &ToolParamSpec) {
    let val = tool_param_mut(state, spec.field);
    let label = compact_param_label(spec);
    let value_str = format_compact_param_value(spec, *val);
    let span = (spec.max - spec.min).max(1e-5);
    let mut t = ((*val - spec.min) / span).clamp(0.0, 1.0);

    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(label).size(11.5).color(TEXT_MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(value_str)
                        .size(11.5)
                        .color(TEXT_PRIMARY),
                );
            });
        });

        let avail_w = ui.available_width().max(48.0);
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(avail_w, 22.0), egui::Sense::click_and_drag());
        let pad_x = 8.0;
        let track_left = rect.left() + pad_x;
        let track_right = (rect.right() - pad_x).max(track_left + 1.0);
        let track_w = track_right - track_left;

        if (resp.dragged() || resp.clicked())
            && let Some(pos) = resp.interact_pointer_pos()
        {
            t = ((pos.x - track_left) / track_w).clamp(0.0, 1.0);
            *val = (spec.min + t * span).clamp(spec.min, spec.max);
        }

        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            let cy = rect.center().y;
            let track_rect = egui::Rect::from_min_max(
                egui::pos2(track_left, cy - 2.2),
                egui::pos2(track_right, cy + 2.2),
            );
            p.rect_filled(track_rect, 2.2, egui::Color32::from_rgb(76, 82, 104));

            let thumb_x = track_left + t * track_w;
            if thumb_x > track_left + 1.0 {
                let fill_rect = egui::Rect::from_min_max(
                    egui::pos2(track_left, cy - 2.2),
                    egui::pos2(thumb_x, cy + 2.2),
                );
                add_h_gradient_quad(p, fill_rect, ACCENT_INDIGO, ACCENT_VIOLET);
            }

            let thumb_c = egui::pos2(thumb_x, cy);
            p.circle_filled(thumb_c, 7.8, egui::Color32::from_rgb(38, 44, 64));
            p.circle_stroke(
                thumb_c,
                7.8,
                egui::Stroke::new(2.0, egui::Color32::from_rgb(206, 212, 228)),
            );
        }
    });
}

fn draw_compact_tab_glyph(
    p: &egui::Painter,
    rect: egui::Rect,
    tab: MobileDrawerTab,
    fg: egui::Color32,
    swatch_col: egui::Color32,
) {
    let c = rect.center();
    let st = egui::Stroke::new(1.7, fg);
    match tab {
        MobileDrawerTab::Tools => {
            // Diagonal pen nib / pencil icon matching Tools tab.
            p.line_segment(
                [
                    egui::pos2(c.x - 5.5, c.y + 5.5),
                    egui::pos2(c.x + 5.5, c.y - 5.5),
                ],
                egui::Stroke::new(2.2, fg),
            );
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 7.5, c.y + 7.5),
                    egui::pos2(c.x - 3.5, c.y + 6.5),
                    egui::pos2(c.x - 6.5, c.y + 3.5),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        MobileDrawerTab::Brush => {
            // Three vertical slider faders matching Brush Settings tab.
            for (dx, knob_y) in [(-5.5, -2.5), (0.0, 3.0), (5.5, -1.0)] {
                let x = c.x + dx;
                p.line_segment([egui::pos2(x, c.y - 7.5), egui::pos2(x, c.y + 7.5)], st);
                p.line_segment(
                    [
                        egui::pos2(x - 2.3, c.y + knob_y),
                        egui::pos2(x + 2.3, c.y + knob_y),
                    ],
                    egui::Stroke::new(2.4, fg),
                );
            }
        }
        MobileDrawerTab::Color => {
            // Live primary color circle with crisp outer ring matching Colors tab.
            p.circle_filled(c, 8.2, swatch_col);
            p.circle_stroke(c, 8.2, egui::Stroke::new(1.8, fg));
        }
        MobileDrawerTab::Palettes => {
            // 2x2 rounded square grid matching Palettes tab.
            for sx in [-4.5f32, 4.5] {
                for sy in [-4.5f32, 4.5] {
                    let sq = egui::Rect::from_center_size(
                        egui::pos2(c.x + sx, c.y + sy),
                        egui::vec2(6.2, 6.2),
                    );
                    p.rect_stroke(sq, 1.4, st, egui::StrokeKind::Inside);
                }
            }
        }
        MobileDrawerTab::Layers => {
            // Stacked isometric layer diamonds matching Layers tab.
            let top = vec![
                egui::pos2(c.x, c.y - 7.5),
                egui::pos2(c.x + 8.0, c.y - 3.0),
                egui::pos2(c.x, c.y + 1.5),
                egui::pos2(c.x - 8.0, c.y - 3.0),
            ];
            p.add(egui::Shape::closed_line(top, st));
            for dy in [3.8, 7.2] {
                p.add(egui::Shape::line(
                    vec![
                        egui::pos2(c.x - 8.0, c.y - 3.0 + dy),
                        egui::pos2(c.x, c.y + 1.5 + dy),
                        egui::pos2(c.x + 8.0, c.y - 3.0 + dy),
                    ],
                    st,
                ));
            }
        }
        MobileDrawerTab::More => {
            // Three horizontal dots matching More tab.
            for dx in [-5.5, 0.0, 5.5] {
                p.circle_filled(egui::pos2(c.x + dx, c.y), 1.8, fg);
            }
        }
        MobileDrawerTab::Closed => {}
    }
}

fn draw_compact_bottom_tab(
    ui: &mut egui::Ui,
    tab: MobileDrawerTab,
    label: &str,
    active: bool,
    swatch_col: egui::Color32,
) -> egui::Response {
    let w = ui.available_width().max(42.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 46.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if active {
            p.rect_filled(rect.shrink2(egui::vec2(2.0, 1.0)), 8.0, ACCENT_SOFT);
        } else if resp.hovered() {
            p.rect_filled(rect.shrink2(egui::vec2(2.0, 1.0)), 8.0, HOVER_FILL);
        }
        let fg = if active {
            ACCENT_VIOLET_BRIGHT
        } else {
            TEXT_PRIMARY
        };
        let label_col = if active {
            ACCENT_VIOLET_BRIGHT
        } else {
            TEXT_MUTED
        };
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(rect.center().x, rect.top() + 14.0),
            egui::vec2(22.0, 22.0),
        );
        draw_compact_tab_glyph(p, icon_rect, tab, fg, swatch_col);
        p.text(
            egui::pos2(rect.center().x, rect.top() + 34.5),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(10.0),
            label_col,
        );
    }
    resp
}

fn draw_mobile_compact_chrome(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let is_portrait = screen.width() < 600.0;
    let active_tool = state.readback().active_tool();
    let specs = tool_param_specs(active_tool);
    let swatch = state.picker.primary.to_srgb_u8();
    let primary_swatch = egui::Color32::from_rgb(swatch[0], swatch[1], swatch[2]);

    if !selection.is_empty() {
        egui::Area::new(egui::Id::unique("sloppaint_mobile_selection_bar"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -118.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                dock_card_frame(8, 4).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.small_button("Del Sel").clicked() {
                            actions.delete_selected = true;
                        }
                        if ui.small_button("Fill Sel").clicked() {
                            actions.fill_selection = true;
                        }
                        if ui.small_button("Deselect").clicked() {
                            actions.clear_selection = true;
                        }
                    });
                });
            });
    }

    let bottom_frame = egui::Frame::new()
        .fill(BG_TOP_BAR)
        .stroke(egui::Stroke::new(1.0, BORDER_CARD))
        .inner_margin(egui::Margin::symmetric(10, 6));
    egui::Panel::bottom("sloppaint_mobile_bottom_bar")
        .frame(bottom_frame)
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                if specs.len() >= 2 {
                    ui.columns(2, |cols| {
                        draw_compact_param_slider(&mut cols[0], state, &specs[0]);
                        draw_compact_param_slider(&mut cols[1], state, &specs[1]);
                    });
                } else if let Some(spec) = specs.first() {
                    draw_compact_param_slider(ui, state, spec);
                }

                ui.columns(6, |cols| {
                    let tabs = [
                        (MobileDrawerTab::Tools, "Tools"),
                        (MobileDrawerTab::Brush, "Brush\nSettings"),
                        (MobileDrawerTab::Color, "Colors"),
                        (MobileDrawerTab::Palettes, "Palettes"),
                        (MobileDrawerTab::Layers, "Layers"),
                        (MobileDrawerTab::More, "More"),
                    ];
                    for (idx, (tab, label)) in tabs.into_iter().enumerate() {
                        let active = state.view.mobile_drawer_tab == tab;
                        if draw_compact_bottom_tab(
                            &mut cols[idx],
                            tab,
                            label,
                            active,
                            primary_swatch,
                        )
                        .clicked()
                        {
                            state.view.mobile_drawer_tab =
                                if active { MobileDrawerTab::Closed } else { tab };
                        }
                    }
                });
            });
        });

    let drawer_h = (screen.height() * 0.50).clamp(180.0, 340.0);
    let drawer_w = (screen.width() - 16.0).clamp(224.0, 316.0);
    let default_x = if is_portrait {
        ((screen.width() - drawer_w) * 0.5).max(8.0)
    } else {
        (screen.width() - drawer_w - 8.0).max(8.0)
    };
    let default_y = (screen.height() - drawer_h - 134.0).max(52.0);
    let drawer_layout = (drawer_w, drawer_h, [default_x, default_y]);

    match state.view.mobile_drawer_tab {
        MobileDrawerTab::Closed => {}
        MobileDrawerTab::Color => {
            mobile_drawer_window(
                ctx,
                "Color",
                "mobile_color_drawer",
                drawer_layout,
                state,
                |ui, state| draw_color_card(ui, state, actions),
            );
        }
        MobileDrawerTab::Palettes => {
            mobile_drawer_window(
                ctx,
                "Palettes",
                "mobile_palettes_drawer",
                drawer_layout,
                state,
                |ui, state| draw_palettes_contents(ui, state, true, actions),
            );
        }
        MobileDrawerTab::Layers => {
            mobile_drawer_window(
                ctx,
                "Layers",
                "mobile_layers_drawer",
                drawer_layout,
                state,
                |ui, state| draw_layers_card(ui, state, doc, actions),
            );
        }
        MobileDrawerTab::Brush => {
            let inner_w = (drawer_w - 22.0).max(198.0);
            mobile_drawer_window(
                ctx,
                "Brush Menu",
                "mobile_brush_drawer",
                drawer_layout,
                state,
                |ui, state| draw_brush_editor_contents(ctx, ui, state, inner_w, actions),
            );
        }
        MobileDrawerTab::Tools => {
            mobile_drawer_window(
                ctx,
                "Tools Menu",
                "mobile_tools_drawer",
                drawer_layout,
                state,
                |ui, state| draw_tools_hud_contents(ui, state, selection, overlay, true, actions),
            );
        }
        MobileDrawerTab::More => {
            mobile_drawer_window(
                ctx,
                "Studio Panels",
                "mobile_more_drawer",
                drawer_layout,
                state,
                |ui, state| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .selectable_label(state.view.show_rulers_3d_window, "3D & Rulers")
                            .clicked()
                        {
                            state.view.show_rulers_3d_window = !state.view.show_rulers_3d_window;
                            state.view.mobile_drawer_tab = MobileDrawerTab::Closed;
                        }
                        if ui
                            .selectable_label(state.view.show_reference_window, "Ref Image")
                            .clicked()
                        {
                            state.view.show_reference_window = !state.view.show_reference_window;
                            state.view.mobile_drawer_tab = MobileDrawerTab::Closed;
                        }
                        if ui
                            .selectable_label(state.view.show_timeline_bar, "Timeline / Anim")
                            .clicked()
                        {
                            state.view.show_timeline_bar = !state.view.show_timeline_bar;
                            state.view.mobile_drawer_tab = MobileDrawerTab::Closed;
                        }
                        if ui
                            .selectable_label(state.view.show_adjustments_window, "Adjustments")
                            .clicked()
                        {
                            state.view.show_adjustments_window =
                                !state.view.show_adjustments_window;
                            state.view.mobile_drawer_tab = MobileDrawerTab::Closed;
                        }
                        if ui
                            .selectable_label(state.view.show_profiler_hud, "Profiler")
                            .clicked()
                        {
                            state.view.show_profiler_hud = !state.view.show_profiler_hud;
                            state.view.mobile_drawer_tab = MobileDrawerTab::Closed;
                        }
                    });
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Import Image").clicked() {
                            actions.open_canvas_image_dialog = true;
                            state.view.mobile_drawer_tab = MobileDrawerTab::Closed;
                        }
                        if ui.button("Load Ref").clicked() {
                            actions.open_reference_image_dialog = true;
                            state.view.mobile_drawer_tab = MobileDrawerTab::Closed;
                        }
                    });
                    ui.separator();
                    ui.checkbox(&mut state.palm_rejection, "Palm Rejection (Stylus Only)");
                    ui.checkbox(&mut state.autosave_enabled, "Autosave");
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Fit Canvas").clicked() {
                            actions.reset_view = true;
                            state.view.mobile_drawer_tab = MobileDrawerTab::Closed;
                        }
                        if ui.button("Dry Paint").clicked() {
                            actions.dry_paint = true;
                        }
                        if ui.button("Shortcuts").clicked() {
                            state.view.show_shortcuts_help = true;
                            state.view.mobile_drawer_tab = MobileDrawerTab::Closed;
                        }
                    });
                },
            );
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
enum RefBoardDragMode {
    #[default]
    Pan,
    MoveItem(u64),
    ResizeImage {
        id: u64,
        start_scale: f32,
        start_x: f32,
    },
}

fn draw_reference_image_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    use crate::ref_panel::{ReferenceBoardItem, estimated_text_world_size};

    let screen = ctx.content_rect();
    let win_w = (screen.width() - 24.0).clamp(260.0, 380.0);
    let canvas_h = (screen.height() * 0.42).clamp(180.0, 360.0);
    let compact_layout = state
        .view
        .mobile_compact_ui
        .unwrap_or_else(|| screen.width() < 900.0);
    let def_x = if compact_layout {
        ((screen.width() - win_w) * 0.5).max(8.0)
    } else {
        72.0
    };
    let mut open = state.view.show_reference_window;
    let mut clear_board = false;
    let mut remove_id: Option<u64> = None;
    let mut bring_front_id: Option<u64> = None;
    let mut fit_requested = false;
    let mut add_text_requested = false;

    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Reference Board",
            width: win_w,
            max_width: screen.width().max(280.0),
            default_pos: Some([def_x, 58.0]),
            resizable: true,
            scroll_salt_and_height: None,
        },
        Some(&mut open),
        |ui| {
            // Toolbar
            ui.horizontal_wrapped(|ui| {
                if ui
                    .small_button("+ Img")
                    .on_hover_text("Add reference image to board")
                    .clicked()
                {
                    actions.open_reference_image_dialog = true;
                }
                if ui
                    .small_button("+ Text")
                    .on_hover_text("Add editable sticky-note text to board")
                    .clicked()
                {
                    add_text_requested = true;
                }
                if ui
                    .small_button("Fit")
                    .on_hover_text("Frame all reference items")
                    .clicked()
                {
                    fit_requested = true;
                }
                if ui
                    .selectable_label(state.view.ref_eyedrop_mode, "Drop")
                    .on_hover_text("Eyedropper mode (or hold Alt and click any image)")
                    .clicked()
                {
                    state.view.ref_eyedrop_mode = !state.view.ref_eyedrop_mode;
                }
                if ui
                    .small_button("Open")
                    .on_hover_text("Load .sloppanel reference board")
                    .clicked()
                {
                    actions.open_ref_panel_dialog = true;
                }
                if ui
                    .small_button("Save")
                    .on_hover_text("Save board as .sloppanel")
                    .clicked()
                {
                    actions.save_ref_panel_dialog = true;
                }
                if !state.reference_board.items.is_empty()
                    && ui
                        .small_button("Clear")
                        .on_hover_text("Remove all items from board")
                        .clicked()
                {
                    clear_board = true;
                }
            });

            // Selected item inspector
            if let Some(sel_id) = state.reference_board.selected
                && let Some(item) = state.reference_board.find_item_mut(sel_id)
            {
                match item {
                    ReferenceBoardItem::Image(img) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::Slider::new(&mut img.scale, 0.05..=8.0)
                                    .logarithmic(true)
                                    .text("Scale"),
                            );
                            ui.checkbox(&mut img.grayscale, "Gray");
                            ui.checkbox(&mut img.flip_h, "Flip");
                            if ui
                                .small_button("To Canvas")
                                .on_hover_text("Copy selected image to a new canvas layer")
                                .clicked()
                            {
                                actions.reference_to_canvas = true;
                            }
                            if ui.small_button("Front").clicked() {
                                bring_front_id = Some(sel_id);
                            }
                            if ui.small_button("Del").clicked() {
                                remove_id = Some(sel_id);
                            }
                        });
                    }
                    ReferenceBoardItem::Text(txt) => {
                        ui.add(
                            egui::TextEdit::multiline(&mut txt.text)
                                .desired_rows(2)
                                .desired_width(ui.available_width())
                                .hint_text("Note text..."),
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.add(egui::Slider::new(&mut txt.font_size, 8.0..=72.0).text("Size"));
                            for (label, bg) in [
                                ("Y", [252u8, 232, 131, 240]),
                                ("C", [176, 232, 248, 240]),
                                ("P", [255, 198, 210, 240]),
                                ("W", [244, 244, 248, 245]),
                            ] {
                                let col = egui::Color32::from_rgba_unmultiplied(
                                    bg[0], bg[1], bg[2], bg[3],
                                );
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new(label)
                                                .size(10.0)
                                                .color(egui::Color32::from_rgb(24, 24, 30)),
                                        )
                                        .fill(col)
                                        .min_size(egui::vec2(20.0, 18.0)),
                                    )
                                    .clicked()
                                {
                                    txt.bg_srgba = bg;
                                }
                            }
                            if ui.small_button("Front").clicked() {
                                bring_front_id = Some(sel_id);
                            }
                            if ui.small_button("Del").clicked() {
                                remove_id = Some(sel_id);
                            }
                        });
                    }
                }
            }

            ui.separator();

            // Interactive PureRef-style canvas viewport
            let avail_w = ui.available_width().max(200.0);
            let (canvas_rect, resp) = ui
                .allocate_exact_size(egui::vec2(avail_w, canvas_h), egui::Sense::click_and_drag());
            let origin = [canvas_rect.min.x, canvas_rect.min.y];
            let vp_size = [canvas_rect.width(), canvas_rect.height()];

            if add_text_requested {
                let center = state
                    .reference_board
                    .screen_to_world(origin, [canvas_rect.center().x, canvas_rect.center().y]);
                state
                    .reference_board
                    .add_text("Note".to_string(), [center[0] - 40.0, center[1] - 24.0]);
            }
            if fit_requested {
                state.reference_board.fit_all(vp_size);
            }

            // Wheel / pinch zoom around cursor
            if resp.hovered() {
                let scroll_y = ctx.input(|i| i.smooth_scroll_delta.y);
                let zoom_d = ctx.input(|i| i.zoom_delta());
                let pivot = ctx
                    .input(|i| i.pointer.hover_pos())
                    .unwrap_or(canvas_rect.center());
                if (zoom_d - 1.0).abs() > 1e-3 {
                    state
                        .reference_board
                        .zoom_around(origin, [pivot.x, pivot.y], zoom_d);
                } else if scroll_y.abs() > 0.5 {
                    let factor = (1.0 + scroll_y * 0.0025).clamp(0.75, 1.35);
                    state
                        .reference_board
                        .zoom_around(origin, [pivot.x, pivot.y], factor);
                }
            }

            // Compute item screen rects for rendering and hit testing
            let item_rects: Vec<(u64, egui::Rect, bool)> = state
                .reference_board
                .items
                .iter()
                .map(|it| {
                    let [wx, wy] = it.pos();
                    let [ww, wh] = match it {
                        ReferenceBoardItem::Image(img) => img.display_size(),
                        ReferenceBoardItem::Text(txt) => estimated_text_world_size(txt),
                    };
                    let [sx, sy] = state.reference_board.world_to_screen(origin, [wx, wy]);
                    let r = egui::Rect::from_min_size(
                        egui::pos2(sx, sy),
                        egui::vec2(
                            ww * state.reference_board.zoom,
                            wh * state.reference_board.zoom,
                        ),
                    );
                    (it.id(), r, matches!(it, ReferenceBoardItem::Image(_)))
                })
                .collect();

            // Interaction: pan / select / move / resize / eyedrop
            let drag_id = egui::Id::unique("sloppaint_ref_board_drag");
            let alt_down = ctx.input(|i| i.modifiers.alt);
            let middle_or_right =
                ctx.input(|i| i.pointer.middle_down() || i.pointer.secondary_down());

            let sample_ref_image_at =
                |pos: egui::Pos2, state: &mut StudioState, actions: &mut UiActions| -> bool {
                    for &(id, rect, is_img) in item_rects.iter().rev() {
                        if !rect.contains(pos) {
                            continue;
                        }
                        if is_img
                            && let Some(ReferenceBoardItem::Image(img)) =
                                state.reference_board.find_item(id)
                            && img.width > 0
                            && img.height > 0
                        {
                            let mut u =
                                ((pos.x - rect.min.x) / rect.width().max(1.0)).clamp(0.0, 0.9999);
                            if img.flip_h {
                                u = 1.0 - u;
                            }
                            let v =
                                ((pos.y - rect.min.y) / rect.height().max(1.0)).clamp(0.0, 0.9999);
                            let px = (u * img.width as f32) as usize;
                            let py = (v * img.height as f32) as usize;
                            let idx = py.min(img.height as usize - 1) * img.width as usize
                                + px.min(img.width as usize - 1);
                            if let Some(&lin) = img.linear_pixels.get(idx) {
                                state.picker.primary = paint_pigment::LinearRgba {
                                    r: lin[0],
                                    g: lin[1],
                                    b: lin[2],
                                    a: 1.0,
                                };
                                state.picker.set_bridge_t(0.0);
                                actions.push_toast("Picked color from Reference");
                            }
                        }
                        return true;
                    }
                    false
                };

            let eyedrop_active = state.view.ref_eyedrop_mode || alt_down;
            if resp.drag_started()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let mode = if middle_or_right {
                    Some(RefBoardDragMode::Pan)
                } else if eyedrop_active {
                    if sample_ref_image_at(pos, state, actions) {
                        None
                    } else {
                        Some(RefBoardDragMode::Pan)
                    }
                } else {
                    let mut chosen = RefBoardDragMode::Pan;
                    for &(id, rect, is_img) in item_rects.iter().rev() {
                        if is_img && state.reference_board.selected == Some(id) {
                            let handle = egui::Rect::from_center_size(
                                rect.right_bottom(),
                                egui::vec2(18.0, 18.0),
                            );
                            if handle.contains(pos) {
                                let start_scale = state
                                    .reference_board
                                    .find_item(id)
                                    .and_then(|it| match it {
                                        ReferenceBoardItem::Image(im) => Some(im.scale),
                                        ReferenceBoardItem::Text(_) => None,
                                    })
                                    .unwrap_or(1.0);
                                chosen = RefBoardDragMode::ResizeImage {
                                    id,
                                    start_scale,
                                    start_x: pos.x,
                                };
                                break;
                            }
                        }
                        if rect.contains(pos) {
                            state.reference_board.selected = Some(id);
                            state.reference_board.bring_to_front(id);
                            chosen = RefBoardDragMode::MoveItem(id);
                            break;
                        }
                    }
                    Some(chosen)
                };
                if let Some(mode) = mode {
                    ctx.data_mut(|d| d.insert_temp(drag_id, mode));
                } else {
                    ctx.data_mut(|d| d.remove_temp::<RefBoardDragMode>(drag_id));
                }
            }
            if resp.dragged()
                && let Some(mode) = ctx.data(|d| d.get_temp::<RefBoardDragMode>(drag_id))
            {
                let delta = resp.drag_delta();
                match mode {
                    RefBoardDragMode::Pan => {
                        state.reference_board.pan[0] += delta.x;
                        state.reference_board.pan[1] += delta.y;
                    }
                    RefBoardDragMode::MoveItem(id) => {
                        let z = state.reference_board.zoom.max(0.1);
                        if let Some(it) = state.reference_board.find_item_mut(id) {
                            let p = it.pos_mut();
                            p[0] += delta.x / z;
                            p[1] += delta.y / z;
                        }
                    }
                    RefBoardDragMode::ResizeImage {
                        id,
                        start_scale,
                        start_x,
                    } => {
                        if let Some(pos) = resp.interact_pointer_pos() {
                            let dx = pos.x - start_x;
                            let factor = (1.0 + dx * 0.008).clamp(0.1, 8.0);
                            if let Some(ReferenceBoardItem::Image(img)) =
                                state.reference_board.find_item_mut(id)
                            {
                                img.scale = (start_scale * factor).clamp(0.05, 8.0);
                            }
                        }
                    }
                }
            }
            if resp.drag_stopped() {
                ctx.data_mut(|d| d.remove_temp::<RefBoardDragMode>(drag_id));
            }

            if resp.clicked()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let mut hit_any = false;
                if eyedrop_active {
                    hit_any = sample_ref_image_at(pos, state, actions);
                } else {
                    for &(id, rect, _) in item_rects.iter().rev() {
                        if rect.contains(pos) {
                            hit_any = true;
                            state.reference_board.selected = Some(id);
                            state.reference_board.bring_to_front(id);
                            break;
                        }
                    }
                }
                if !hit_any {
                    state.reference_board.selected = None;
                }
            }

            // Paint board background + dot grid
            let p = ui.painter_at(canvas_rect);
            p.rect_filled(canvas_rect, egui::CornerRadius::same(RADIUS_INNER), BG_WELL);
            let grid_step = (28.0 * state.reference_board.zoom).clamp(12.0, 96.0);
            let ox = state.reference_board.pan[0].rem_euclid(grid_step);
            let oy = state.reference_board.pan[1].rem_euclid(grid_step);
            let dot_col = egui::Color32::from_white_alpha(20);
            let mut gx = canvas_rect.min.x + ox;
            while gx < canvas_rect.max.x {
                let mut gy = canvas_rect.min.y + oy;
                while gy < canvas_rect.max.y {
                    p.circle_filled(egui::pos2(gx, gy), 1.0, dot_col);
                    gy += grid_step;
                }
                gx += grid_step;
            }

            // Texture cache keyed per (board.version, item.id, grayscale)
            let cache_id = egui::Id::unique("sloppaint_ref_board_tex_cache");
            let mut tex_cache: std::collections::HashMap<(u64, u64, bool), egui::TextureHandle> =
                ctx.data(|d| d.get_temp(cache_id)).unwrap_or_default();
            tex_cache.retain(|&(ver, _, _), _| ver == state.reference_board.version);

            let max_dim = state.max_gpu_tex_dim.max(256) as usize;
            let t = active_theme();
            for (idx, item) in state.reference_board.items.iter().enumerate() {
                let (_, rect, _) = item_rects[idx];
                if !canvas_rect.intersects(rect) {
                    continue;
                }
                let is_sel = state.reference_board.selected == Some(item.id());
                match item {
                    ReferenceBoardItem::Image(img) => {
                        if img.width as usize <= max_dim && img.height as usize <= max_dim {
                            let key = (state.reference_board.version, img.id, img.grayscale);
                            let handle = tex_cache.entry(key).or_insert_with(|| {
                                let rgba_bytes: Vec<u8> = if img.grayscale {
                                    img.srgb_rgba
                                        .as_chunks::<4>()
                                        .0
                                        .iter()
                                        .flat_map(|rgba| {
                                            let y = ((0.299 * f32::from(rgba[0])
                                                + 0.587 * f32::from(rgba[1])
                                                + 0.114 * f32::from(rgba[2]))
                                            .round()
                                            .clamp(0.0, 255.0))
                                                as u8;
                                            [y, y, y, rgba[3]]
                                        })
                                        .collect()
                                } else {
                                    img.srgb_rgba.clone()
                                };
                                let color_img = egui::ColorImage::from_rgba_unmultiplied(
                                    [img.width as usize, img.height as usize],
                                    &rgba_bytes,
                                );
                                ctx.load_texture(
                                    format!("ref_board_{}_{}_{}", key.0, key.1, key.2),
                                    color_img,
                                    egui::TextureOptions::LINEAR,
                                )
                            });
                            let uv = if img.flip_h {
                                egui::Rect::from_min_max(egui::pos2(1.0, 0.0), egui::pos2(0.0, 1.0))
                            } else {
                                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0))
                            };
                            p.image(handle.id(), rect, uv, egui::Color32::WHITE);
                        }
                        if is_sel {
                            p.rect_stroke(
                                rect,
                                0.0,
                                egui::Stroke::new(1.5, t.accent_primary),
                                egui::StrokeKind::Outside,
                            );
                            let handle_rect = egui::Rect::from_center_size(
                                rect.right_bottom(),
                                egui::vec2(10.0, 10.0),
                            );
                            p.rect_filled(handle_rect, 2.0, t.accent_primary);
                            p.rect_stroke(
                                handle_rect,
                                2.0,
                                egui::Stroke::new(1.0, TEXT_PRIMARY),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }
                    ReferenceBoardItem::Text(txt) => {
                        let bg = egui::Color32::from_rgba_unmultiplied(
                            txt.bg_srgba[0],
                            txt.bg_srgba[1],
                            txt.bg_srgba[2],
                            txt.bg_srgba[3],
                        );
                        let fg = egui::Color32::from_rgba_unmultiplied(
                            txt.color_srgba[0],
                            txt.color_srgba[1],
                            txt.color_srgba[2],
                            txt.color_srgba[3],
                        );
                        p.rect_filled(rect, 6.0, bg);
                        p.rect_stroke(
                            rect,
                            6.0,
                            egui::Stroke::new(
                                if is_sel { 1.8 } else { 0.8 },
                                if is_sel {
                                    t.accent_primary
                                } else {
                                    egui::Color32::from_black_alpha(60)
                                },
                            ),
                            egui::StrokeKind::Inside,
                        );
                        let font_px = (txt.font_size * state.reference_board.zoom).clamp(7.0, 96.0);
                        let galley = p.layout(
                            txt.text.clone(),
                            egui::FontId::proportional(font_px),
                            fg,
                            (rect.width() - 12.0 * state.reference_board.zoom).max(20.0),
                        );
                        p.galley(
                            rect.min + egui::vec2(6.0, 6.0) * state.reference_board.zoom,
                            galley,
                            fg,
                        );
                    }
                }
            }
            ctx.data_mut(|d| d.insert_temp(cache_id, tex_cache));

            if state.reference_board.items.is_empty() {
                p.text(
                    canvas_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Add images (+ Img) or notes (+ Text)\nScroll to zoom • Drag empty space to pan",
                    egui::FontId::proportional(12.0),
                    TEXT_MUTED,
                );
            }

            p.rect_stroke(
                canvas_rect,
                egui::CornerRadius::same(RADIUS_INNER),
                egui::Stroke::new(1.0, BORDER_CARD),
                egui::StrokeKind::Inside,
            );

            // Bottom zoom controls (touch-friendly)
            ui.horizontal(|ui| {
                if ui.small_button(" - ").clicked() {
                    state.reference_board.zoom_around(
                        origin,
                        [canvas_rect.center().x, canvas_rect.center().y],
                        0.8,
                    );
                }
                if ui
                    .small_button(format!("{:.0}%", state.reference_board.zoom * 100.0))
                    .on_hover_text("Reset zoom to 100%")
                    .clicked()
                {
                    let factor = 1.0 / state.reference_board.zoom.max(0.1);
                    state.reference_board.zoom_around(
                        origin,
                        [canvas_rect.center().x, canvas_rect.center().y],
                        factor,
                    );
                }
                if ui.small_button(" + ").clicked() {
                    state.reference_board.zoom_around(
                        origin,
                        [canvas_rect.center().x, canvas_rect.center().y],
                        1.25,
                    );
                }
                if !state.reference_board.board_name.is_empty() {
                    ui.small(
                        egui::RichText::new(&state.reference_board.board_name).color(TEXT_MUTED),
                    );
                }
            });
        },
    );

    if let Some(id) = bring_front_id {
        state.reference_board.bring_to_front(id);
    }
    if let Some(id) = remove_id {
        state.reference_board.remove_item(id);
    }
    if clear_board {
        state.reference_board.clear();
    }
    state.view.show_reference_window = open;
}

fn draw_file_browser_modal(ctx: &egui::Context, state: &mut StudioState, actions: &mut UiActions) {
    let Some(mut modal) = state.view.file_browser.take() else {
        return;
    };
    let screen = ctx.content_rect();
    let w = (screen.width() - 28.0).clamp(260.0, 520.0);
    let h = (screen.height() - 36.0).clamp(240.0, 440.0);

    let spec = modal.kind.spec();
    let title = spec.title;
    let is_save = spec.mode == DialogMode::SaveFile;
    let is_dir_pick = spec.mode == DialogMode::Directory;

    let mut close_modal = false;
    let mut picked_path: Option<PathBuf> = None;

    egui::Window::new(brand_rich(title, 15.0))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size(egui::vec2(w, h))
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if let Some(app_dir) = crate::mobile_stubs::preferred_app_data_dir()
                    && ui.small_button("App Files").clicked()
                {
                    modal.dir = app_dir;
                }
                for (label, candidate) in [
                    ("Download", "/sdcard/Download"),
                    ("Docs", "/sdcard/Documents"),
                    ("Pics", "/sdcard/Pictures"),
                ] {
                    let p = PathBuf::from(candidate);
                    if p.is_dir() && ui.small_button(label).clicked() {
                        modal.dir = p;
                    }
                }
                if let Some(home) = std::env::var_os("HOME")
                    && ui.small_button("Home").clicked()
                {
                    modal.dir = PathBuf::from(home);
                }
                if let Some(parent) = modal.dir.parent().map(PathBuf::from)
                    && ui.small_button(".. Up").clicked()
                {
                    modal.dir = parent;
                }
            });
            ui.small(egui::RichText::new(modal.dir.display().to_string()).color(TEXT_MUTED));
            if let Some(err) = &modal.error {
                ui.small(egui::RichText::new(err).color(STATUS_ERR_SOFT));
            }
            ui.separator();

            let mut dirs = Vec::new();
            let mut files = Vec::new();
            match std::fs::read_dir(&modal.dir) {
                Ok(rd) => {
                    modal.error = None;
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if p.is_dir() {
                            dirs.push(p);
                        } else if !is_dir_pick && file_matches_dialog_kind(modal.kind, &p) {
                            files.push(p);
                        }
                    }
                    dirs.sort();
                    files.sort();
                }
                Err(err) => {
                    modal.error = Some(format!("Cannot read folder: {err}"));
                }
            }

            egui::ScrollArea::vertical()
                .id_salt("inapp_file_browser_scroll")
                .max_height((h - 140.0).max(110.0))
                .show(ui, |ui| {
                    for d in dirs {
                        let name = d.file_name().and_then(|s| s.to_str()).unwrap_or("folder");
                        if ui
                            .selectable_label(false, format!("[Dir] {name}"))
                            .clicked()
                        {
                            modal.dir = d;
                        }
                    }
                    for f in files {
                        let name = f.file_name().and_then(|s| s.to_str()).unwrap_or("file");
                        if ui.selectable_label(false, name).clicked() {
                            if is_save {
                                modal.filename = name.to_string();
                            } else {
                                picked_path = Some(f);
                            }
                        }
                    }
                });

            ui.separator();
            if is_save {
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(
                        egui::TextEdit::singleline(&mut modal.filename)
                            .desired_width((w - 150.0).max(100.0)),
                    );
                    if draw_gradient_button(ui, "Save", egui::vec2(64.0, 24.0), 6).clicked() {
                        let clean = modal.filename.trim();
                        if !clean.is_empty() {
                            picked_path = Some(modal.dir.join(clean));
                        }
                    }
                });
            }
            ui.horizontal(|ui| {
                if is_dir_pick
                    && draw_gradient_button(ui, "Select This Folder", egui::vec2(130.0, 24.0), 6)
                        .clicked()
                {
                    picked_path = Some(modal.dir.clone());
                }
                if ui.button("Cancel").clicked() {
                    close_modal = true;
                }
            });
        });

    if let Some(raw_path) = picked_path {
        let valid_path = match modal.kind.validate_picked_path(raw_path) {
            Ok(p) => p,
            Err(err) => {
                modal.error = Some(err.to_string());
                state.view.file_browser = Some(modal);
                return;
            }
        };
        let p_str = valid_path.display().to_string();
        match modal.kind {
            DialogKind::OpenBrush | DialogKind::PickBrushDir => {
                actions.import_brush = Some(p_str);
            }
            DialogKind::SaveBrush => actions.export_brush = Some(p_str),
            DialogKind::SaveBrushPack => actions.export_brush_pack = Some(p_str),
            DialogKind::OpenBrushTipImage => actions.load_brush_tip_image = Some(p_str),
            DialogKind::OpenBrushGrainImage => actions.load_brush_grain_image = Some(p_str),
            DialogKind::OpenPsd => actions.load_psd = Some(p_str),
            DialogKind::SavePsd => actions.save_psd = Some(p_str),
            DialogKind::OpenAseprite => actions.load_aseprite = Some(p_str),
            DialogKind::SavePng => actions.save_png = Some(p_str),
            DialogKind::OpenSlop => actions.load_slop = Some(p_str),
            DialogKind::SaveSlop => actions.save_slop = Some(p_str),
            DialogKind::ExportLayersZip => actions.export_layers_zip = Some(p_str),
            DialogKind::OpenModel3d => {
                actions.load_model_3d = Some(p_str);
            }
            DialogKind::Open3dSlop => actions.load_3dslop = Some(p_str),
            DialogKind::Save3dSlop => actions.save_3dslop = Some(p_str),
            DialogKind::SaveGif => actions.save_gif = Some(p_str),
            DialogKind::Save3dRenderPng => actions.save_3d_render_png = Some(p_str),
            DialogKind::New3dSlopModel => {
                actions.load_3dslop = None;
                actions.save_3dslop = None;
                actions.load_model_3d = Some(p_str);
                state.studio_mode = StudioMode::TexturePaint3D;
            }
            DialogKind::PickAnimDir => state.anim_export_dir = p_str,
            DialogKind::ImportCanvasImage => actions.import_canvas_image = Some(p_str),
            DialogKind::OpenReferenceImage => actions.load_reference_image = Some(p_str),
            DialogKind::OpenRefPanel => actions.load_ref_panel = Some(p_str),
            DialogKind::SaveRefPanel => actions.save_ref_panel = Some(p_str),
            DialogKind::OpenCanvasBgTexture => actions.load_canvas_bg_texture = Some(p_str),
            DialogKind::OpenFontFile => actions.load_font_file = Some(p_str),
            DialogKind::SaveTimelapseMp4 => actions.save_timelapse_mp4 = Some(p_str),
            DialogKind::SaveTimelapseGif => actions.save_timelapse_gif = Some(p_str),
        }
        return;
    }

    if !close_modal {
        state.view.file_browser = Some(modal);
    }
}

fn file_matches_dialog_kind(kind: DialogKind, path: &std::path::Path) -> bool {
    kind.matches_extension(path)
}

fn draw_profiler_hud(ctx: &egui::Context, state: &mut StudioState, prof: &ProfilerSnapshot) {
    let screen = ctx.content_rect();
    let w = (screen.width() - 16.0).clamp(180.0, 224.0);
    let mut open = state.view.show_profiler_hud;
    studio_window(
        ctx,
        StudioWindowSpec {
            title: "Profiler",
            width: w,
            max_width: w,
            default_pos: Some([12.0, 44.0]),
            resizable: false,
            scroll_salt_and_height: None,
        },
        Some(&mut open),
        |ui| {
            let fps_col = if prof.p95_frame_ms > 16.67 {
                STATUS_WARN
            } else if prof.p95_frame_ms <= 8.33 && prof.p95_frame_ms > 0.0 {
                STATUS_OK
            } else {
                ACCENT_VIOLET
            };
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("{:.0} FPS", prof.fps))
                        .strong()
                        .size(15.0)
                        .color(fps_col),
                );
                ui.small(format!(
                    "avg {:.2} | p95 {:.2} | pk {:.2} ms",
                    prof.avg_frame_ms, prof.p95_frame_ms, prof.peak_frame_ms
                ));
            });
            ui.small(format!(
                "Frame {:.2} | UI {:.2} | Compose {:.2} | Dab {:.2} ms",
                prof.frame_ms, prof.ui_ms, prof.compose_ms, prof.dab_ms
            ));
            ui.small(format!(
                "GPU Tiles: {} (evict {}) ~{:.1} MB VRAM",
                prof.gpu_tile_count, prof.gpu_evicted_tiles, prof.approx_vram_mb
            ));
            ui.small(format!(
                "Undo: {} steps (~{:.1} MB RAM)",
                prof.undo_steps, prof.undo_bytes_mb
            ));

            let (rect, _) = ui.allocate_exact_size(egui::vec2(194.0, 34.0), egui::Sense::hover());
            if ui.is_rect_visible(rect) && !prof.history_ms.is_empty() {
                let p = ui.painter();
                p.rect_filled(rect, 4.0, BG_WELL);
                let max_ms = prof.peak_frame_ms.max(16.67);
                let bw = rect.width() / prof.history_ms.len().max(1) as f32;
                for (i, &ms) in prof.history_ms.iter().enumerate() {
                    let frac = (ms / max_ms).clamp(0.05, 1.0);
                    let h = frac * (rect.height() - 4.0);
                    let x0 = rect.min.x + (i as f32) * bw;
                    let col = if ms > 16.67 {
                        STATUS_WARN
                    } else {
                        ACCENT_INDIGO
                    };
                    p.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(x0, rect.max.y - 2.0 - h),
                            egui::pos2((x0 + bw - 0.5).max(x0 + 1.0), rect.max.y - 2.0),
                        ),
                        1.0,
                        col,
                    );
                }
            }
        },
    );
    state.view.show_profiler_hud = open;
}

// ── Startup Home Screen (Recent `.slop` Files + Brush Import Menu) ───────────────────────────────

/// Recent-project row: filename over a truncated path with a remove button.
/// The full path stays reachable via the hover tooltip on the path line.
/// Returns `(open_clicked, remove_clicked)`.
fn draw_recent_project_row(
    ui: &mut egui::Ui,
    row_w: f32,
    fname: &str,
    path: &str,
    badge: &str,
    preview: Option<(egui::TextureId, egui::Vec2)>,
) -> (bool, bool) {
    let remove_w = 26.0;
    let thumb_w = 64.0;
    let thumb_h = 48.0;
    let (row_rect, row_resp) =
        ui.allocate_exact_size(egui::vec2(row_w, 60.0), egui::Sense::hover());
    if !ui.is_rect_visible(row_rect) {
        return (false, false);
    }
    let t = active_theme();
    {
        let p = ui.painter();
        p.rect_filled(
            row_rect,
            8.0,
            if row_resp.hovered() {
                t.hover_fill
            } else {
                t.bg_card_alt
            },
        );
        p.rect_stroke(
            row_rect,
            8.0,
            egui::Stroke::new(1.0, t.border_card),
            egui::StrokeKind::Inside,
        );
    }

    let thumb_rect = egui::Rect::from_min_size(
        egui::pos2(row_rect.left() + 6.0, row_rect.center().y - thumb_h * 0.5),
        egui::vec2(thumb_w, thumb_h),
    );
    {
        let p = ui.painter();
        p.rect_filled(thumb_rect, 6.0, BG_WELL);
        if let Some((tex_id, tex_size)) = preview {
            let tw = tex_size.x.max(1.0);
            let th = tex_size.y.max(1.0);
            let scale = (thumb_w / tw).min(thumb_h / th);
            let draw_sz = egui::vec2(tw * scale, th * scale);
            let fit_rect = egui::Rect::from_center_size(thumb_rect.center(), draw_sz);
            p.image(
                tex_id,
                fit_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            p.text(
                thumb_rect.center(),
                egui::Align2::CENTER_CENTER,
                badge,
                egui::FontId::proportional(11.5),
                TEXT_MUTED,
            );
        }
        p.rect_stroke(
            thumb_rect,
            6.0,
            egui::Stroke::new(1.0, t.border_card),
            egui::StrokeKind::Inside,
        );
    }
    if let Some((tex_id, tex_size)) = preview {
        let thumb_resp = ui.interact(
            thumb_rect,
            ui.make_persistent_id(("sloppaint_recent_thumb", path)),
            egui::Sense::hover(),
        );
        thumb_resp.on_hover_ui(|ui| {
            let tw = tex_size.x.max(1.0);
            let th = tex_size.y.max(1.0);
            let scale = (160.0 / tw).min(120.0 / th).min(1.0);
            ui.image(egui::load::SizedTexture::new(
                tex_id,
                egui::vec2(tw * scale, th * scale),
            ));
        });
    }

    let text_rect = egui::Rect::from_min_max(
        egui::pos2(thumb_rect.right() + 10.0, row_rect.top() + 8.0),
        row_rect.right_bottom() - egui::vec2(remove_w + 6.0, 8.0),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(text_rect), |ui| {
        ui.vertical(|ui| {
            ui.set_width(text_rect.width());
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.label(
                egui::RichText::new(fname)
                    .strong()
                    .size(12.5)
                    .color(t.text_primary),
            );
            ui.add(
                egui::Label::new(egui::RichText::new(path).size(10.5).color(t.text_muted))
                    .truncate(),
            )
            .on_hover_text(path);
        });
    });
    let click_rect = egui::Rect::from_min_max(
        row_rect.left_top() + egui::vec2(4.0, 4.0),
        row_rect.right_bottom() - egui::vec2(remove_w + 6.0, 4.0),
    );
    let open_resp = ui.interact(
        click_rect,
        ui.make_persistent_id(("sloppaint_recent_row", path)),
        egui::Sense::click(),
    );

    let rm_rect = egui::Rect::from_two_pos(
        egui::pos2(
            row_rect.right() - remove_w - 3.0,
            row_rect.center().y - 12.0,
        ),
        egui::pos2(row_rect.right() - 3.0, row_rect.center().y + 12.0),
    );
    let rm_resp = ui.interact(
        rm_rect,
        ui.make_persistent_id(("sloppaint_recent_remove", path)),
        egui::Sense::click(),
    );
    {
        let p = ui.painter();
        if rm_resp.hovered() {
            p.rect_filled(rm_rect, 6.0, HOVER_FILL);
        }
        let c = rm_rect.center();
        let glyph = if rm_resp.hovered() {
            egui::Color32::WHITE
        } else {
            TEXT_MUTED
        };
        let st = egui::Stroke::new(1.6, glyph);
        p.line_segment([c + egui::vec2(-4.0, -4.0), c + egui::vec2(4.0, 4.0)], st);
        p.line_segment([c + egui::vec2(4.0, -4.0), c + egui::vec2(-4.0, 4.0)], st);
    }

    (open_resp.clicked(), rm_resp.clicked())
}

/// Computes the live physical screen/viewport pixel dimensions `[w, h]` for the Home Launcher,
/// automatically reflecting rotated portrait (`h > w`) or landscape (`w >= h`) displays.
#[must_use]
fn resolve_launcher_screen_size(ctx: &egui::Context, state: &StudioState) -> [u32; 2] {
    let rect = ctx.content_rect();
    let ppp = ctx.pixels_per_point().max(1.0);
    if rect.width() >= 64.0
        && rect.height() >= 64.0
        && rect.width().is_finite()
        && rect.height().is_finite()
    {
        let w = (rect.width() * ppp).round() as u32;
        let h = (rect.height() * ppp).round() as u32;
        [w.clamp(64, 8192), h.clamp(64, 8192)]
    } else {
        let [vw, vh] = state.readback().viewport_size();
        [vw.clamp(64, 8192), vh.clamp(64, 8192)]
    }
}

fn draw_home_launcher(ctx: &egui::Context, state: &mut StudioState, actions: &mut UiActions) {
    if state.launcher_previews.poll_ready(ctx) {
        ctx.request_repaint();
    }
    let t = active_theme();
    let screen = ctx.content_rect();
    let [live_screen_w, live_screen_h] = resolve_launcher_screen_size(ctx, state);
    if state.view.home_use_screen_size {
        state.home_preset_w = live_screen_w;
        state.home_preset_h = live_screen_h;
    }

    let is_narrow = screen.height() > screen.width() || screen.width() < 640.0;
    let max_w = if is_narrow {
        (screen.width() - 28.0).clamp(260.0, 520.0)
    } else {
        (screen.width() - 32.0).clamp(340.0, 820.0)
    };
    let max_h = (screen.height() - 32.0).clamp(280.0, 620.0);

    egui::Area::new(egui::Id::unique("sloppaint_home_backdrop"))
        .fixed_pos(screen.min)
        .order(egui::Order::Background)
        .show(ctx, |ui| {
            ui.painter().rect_filled(screen, 0.0, backdrop_deep());
        });

    egui::Window::new("sloppaint — Home")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .default_width(max_w)
        .max_width(max_w)
        .max_height(max_h)
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(brand_rich("sloppaint", 24.0).color(t.brand_wordmark));
                let (star_r, _) =
                    ui.allocate_exact_size(egui::vec2(18.0, 22.0), egui::Sense::hover());
                draw_brand_star(ui.painter(), star_r.center(), 7.0, STAR_GOLD);
                if !is_narrow {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("Project Launcher & Brush Studio")
                            .size(13.0)
                            .color(t.text_muted),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if draw_gradient_button(ui, "Enter Canvas", egui::vec2(110.0, 30.0), 8).clicked()
                    {
                        state.view.show_home_screen = false;
                    }
                    if ui
                        .selectable_label(state.view.show_preferences_window, "Preferences")
                        .on_hover_text("Open Studio Preferences (Theme Colors, Fit-to-Screen, UI Scale)")
                        .clicked()
                    {
                        state.view.show_preferences_window = !state.view.show_preferences_window;
                    }
                });
            });
            ui.separator();

            let col_w = if is_narrow {
                (max_w - 28.0).max(240.0)
            } else {
                ((max_w - 42.0) * 0.5).max(260.0)
            };

            let draw_projects_col = |ui: &mut egui::Ui, state: &mut StudioState, actions: &mut UiActions| {
                ui.horizontal(|ui| {
                    ui.selectable_value(
                        &mut state.view.launcher_tab,
                        LauncherTab::Canvas2D,
                        "2D Canvas (.slop)",
                    );
                    ui.selectable_value(
                        &mut state.view.launcher_tab,
                        LauncherTab::TexturePaint3D,
                        "3D Texture Paint (.3dslop)",
                    );
                });
                ui.separator();

                if state.view.launcher_tab == LauncherTab::TexturePaint3D {
                    ui.label(brand_rich("3D Texture Painting (.3dslop)", 14.0));
                    ui.small(
                        egui::RichText::new(
                            "Paint with all brushes, layers & Kubelka-Munk pigments directly onto an .obj/.fbx model.",
                        )
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.small("Texture:");
                        for sz in [512u32, 1024, 2048, 4096] {
                            let label = format!("{sz}px");
                            if ui.selectable_label(state.tex_paint_size_preset == sz, label).clicked() {
                                state.tex_paint_size_preset = sz;
                            }
                        }
                    });
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        if draw_gradient_button(ui, "New .3dslop (.obj/.fbx)...", egui::vec2(174.0, 28.0), 8)
                            .on_hover_text("Load an .obj or .fbx file into a new 3D texture paint workspace")
                            .clicked()
                        {
                            actions.new_3dslop_model_dialog = true;
                        }
                        if ui
                            .button("Load .3dslop...")
                            .on_hover_text("Open an existing .3dslop 3D texture paint file")
                            .clicked()
                        {
                            actions.open_3dslop_dialog = true;
                        }
                        if ui
                            .button("Demo Mannequin")
                            .on_hover_text("Start texture painting on the built-in 3D artist mannequin")
                            .clicked()
                        {
                            actions.new_3dslop_demo = true;
                        }
                    });
                    ui.separator();
                    ui.label(
                        brand_rich("Recent .3dslop Files", 13.0).color(TEXT_MUTED),
                    );
                    let mut remove_3d_idx: Option<usize> = None;
                    let mut open_3d_recent: Option<String> = None;
                    egui::ScrollArea::vertical()
                        .id_salt("home_recent_3dslop_scroll")
                        .max_height(240.0)
                        .show(ui, |ui| {
                            if state.readback().recent_3dslop_files().is_empty() {
                                ui.small(
                                    egui::RichText::new(
                                        "No recent .3dslop projects yet.\nPick New .3dslop or Load .3dslop above to enter 3D texture paint mode.",
                                    )
                                    .color(TEXT_MUTED),
                                );
                            } else {
                                let recent_3d: Vec<String> =
                                    state.readback().recent_3dslop_files().to_vec();
                                for (i, path_str) in recent_3d.iter().enumerate() {
                                    let fname = std::path::Path::new(path_str)
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or(path_str);
                                    let preview = state.launcher_previews.request_or_get(
                                        path_str,
                                        crate::launcher_previews::PreviewKind::Slop3D,
                                    );
                                    let (opened, removed) = draw_recent_project_row(
                                        ui,
                                        (col_w - 34.0).max(140.0),
                                        fname,
                                        path_str,
                                        "3D",
                                        preview,
                                    );
                                    if opened {
                                        open_3d_recent = Some(path_str.clone());
                                    }
                                    if removed {
                                        remove_3d_idx = Some(i);
                                    }
                                }
                            }
                        });
                    if let Some(p) = open_3d_recent {
                        actions.load_3dslop = Some(p);
                    }
                    if let Some(i) = remove_3d_idx {
                        actions.remove_recent_3dslop = Some(i);
                    }
                    return;
                }

                ui.label(brand_rich("New & Recent .slop Projects", 14.0));
                ui.add_space(4.0);
                inset_well_frame().show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let screen_lbl = format!("Screen ({live_screen_w}×{live_screen_h})");
                        let screen_tip = if live_screen_h > live_screen_w {
                            "Matches current rotated Portrait screen size (auto-adjusts on screen rotation)"
                        } else {
                            "Matches current Landscape screen size (auto-adjusts on screen rotation)"
                        };
                        if ui
                            .selectable_label(state.view.home_use_screen_size, screen_lbl)
                            .on_hover_text(screen_tip)
                            .clicked()
                        {
                            state.view.home_use_screen_size = true;
                            state.home_preset_w = live_screen_w;
                            state.home_preset_h = live_screen_h;
                        }
                        for (w, h, lbl) in [
                            (1920u32, 1080u32, "1080p"),
                            (2560, 1440, "1440p"),
                            (3000, 3000, "3K Sq"),
                            (4096, 4096, "4K Sq"),
                        ] {
                            let ( target_w, target_h ) = if live_screen_h > live_screen_w && w != h {
                                (h, w)
                            } else {
                                (w, h)
                            };
                            let sel = !state.view.home_use_screen_size
                                && state.home_preset_w == target_w
                                && state.home_preset_h == target_h;
                            if ui
                                .selectable_label(sel, lbl)
                                .on_hover_text(format!("{target_w}×{target_h} px"))
                                .clicked()
                            {
                                state.view.home_use_screen_size = false;
                                state.home_preset_w = target_w;
                                state.home_preset_h = target_h;
                            }
                        }
                    });
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add(
                                egui::DragValue::new(&mut state.home_preset_w)
                                    .range(64..=8192)
                                    .prefix("W: "),
                            )
                            .changed()
                        {
                            state.view.home_use_screen_size = false;
                        }
                        if ui
                            .small_button("⇄")
                            .on_hover_text("Swap Width & Height (Portrait / Landscape)")
                            .clicked()
                        {
                            state.view.home_use_screen_size = false;
                            std::mem::swap(&mut state.home_preset_w, &mut state.home_preset_h);
                        }
                        if ui
                            .add(
                                egui::DragValue::new(&mut state.home_preset_h)
                                    .range(64..=8192)
                                    .prefix("H: "),
                            )
                            .changed()
                        {
                            state.view.home_use_screen_size = false;
                        }
                        let orient = if state.home_preset_w == state.home_preset_h {
                            "Square"
                        } else if state.home_preset_h > state.home_preset_w {
                            "Portrait"
                        } else {
                            "Landscape"
                        };
                        ui.small(egui::RichText::new(orient).color(t.text_muted));
                        if draw_gradient_button(ui, "New Canvas", egui::vec2(104.0, 28.0), 8)
                            .clicked()
                        {
                            actions.new_canvas =
                                Some([state.home_preset_w.max(64), state.home_preset_h.max(64)]);
                        }
                    });
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Open .slop File...").clicked() {
                        actions.open_slop_dialog = true;
                    }
                    if ui.button("Open .psd File...").clicked() {
                        actions.open_psd_dialog = true;
                    }
                    if ui.button("Import .aseprite...").clicked() {
                        actions.open_aseprite_dialog = true;
                    }
                    if ui.button("Import Image...").clicked() {
                        actions.open_canvas_image_dialog = true;
                    }
                    if !state.readback().autosave_path().is_empty()
                        && std::path::Path::new(state.readback().autosave_path()).exists()
                        && ui
                            .button("Recover Autosave")
                            .on_hover_text(state.readback().autosave_path())
                            .clicked()
                    {
                        actions.load_slop = Some(state.readback().autosave_path().to_string());
                    }
                });

                ui.separator();
                ui.label(brand_rich("Recent .slop Files", 13.0).color(TEXT_MUTED));
                let mut remove_idx: Option<usize> = None;
                let mut open_recent: Option<String> = None;
                egui::ScrollArea::vertical()
                    .id_salt("home_recent_slop_scroll")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        if state.readback().recent_slop_files().is_empty() {
                            ui.small(
                                egui::RichText::new(
                                    "No recent .slop projects yet.\nSave or open a .slop file and it will appear here.",
                                )
                                .color(TEXT_MUTED),
                            );
                        } else {
                            let recent_2d: Vec<String> =
                                state.readback().recent_slop_files().to_vec();
                            for (i, path_str) in recent_2d.iter().enumerate() {
                                let fname = std::path::Path::new(path_str)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or(path_str);
                                let preview = state.launcher_previews.request_or_get(
                                    path_str,
                                    crate::launcher_previews::PreviewKind::Slop2D,
                                );
                                let (opened, removed) = draw_recent_project_row(
                                    ui,
                                    (col_w - 34.0).max(140.0),
                                    fname,
                                    path_str,
                                    "2D",
                                    preview,
                                );
                                if opened {
                                    open_recent = Some(path_str.clone());
                                }
                                if removed {
                                    remove_idx = Some(i);
                                }
                            }
                        }
                    });
                if let Some(p) = open_recent {
                    actions.load_slop = Some(p);
                }
                if let Some(i) = remove_idx {
                    actions.remove_recent_slop = Some(i);
                }
            };

            let draw_brushes_col = |ui: &mut egui::Ui, state: &mut StudioState, actions: &mut UiActions| {
                ui.label(brand_rich("Brush Import Menu", 14.0));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if draw_gradient_button(ui, "Import Brush File...", egui::vec2(142.0, 28.0), 8)
                        .on_hover_text("Import .abr, .sut, .brush, or .brushset")
                        .clicked()
                    {
                        actions.open_brush_dialog = true;
                    }
                    if ui
                        .button("Import Procreate Folder...")
                        .on_hover_text("Import extracted Procreate brush directory")
                        .clicked()
                    {
                        actions.open_brush_dir_dialog = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.view.brush_import_draft)
                            .hint_text("Path to .abr / .sut / .brush...")
                            .desired_width((col_w - 78.0).max(110.0)),
                    );
                    if ui.button("Import").clicked()
                        && !state.view.brush_import_draft.trim().is_empty()
                    {
                        actions.import_brush = Some(state.view.brush_import_draft.clone());
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("Save Brush Library").clicked() {
                        actions.save_brush_settings = true;
                    }
                    if ui
                        .small_button("Export Brush...")
                        .on_hover_text("Export selected brush (.slopbrush or .brush)")
                        .clicked()
                    {
                        actions.save_brush_dialog = true;
                    }
                    if ui
                        .small_button("Export Pack...")
                        .on_hover_text("Export all loaded brushes (.slopbrush or .brushset)")
                        .clicked()
                    {
                        actions.save_brush_pack_dialog = true;
                    }
                    if let Some(src) = state
                        .active_preset
                        .and_then(|i| state.preset_sources.get(i))
                        .and_then(|s| s.clone())
                        && ui.small_button("Delete Selected Pack").clicked()
                    {
                        actions.delete_brush_pack = Some(src);
                    }
                });

                ui.separator();
                ui.label(
                    brand_rich(format!("Loaded Brushes ({})", state.presets.len()), 13.0)
                        .color(TEXT_MUTED),
                );
                egui::ScrollArea::vertical()
                    .id_salt("home_brush_import_scroll")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for (idx, preset) in state.presets.iter().enumerate() {
                            let sel = state.active_preset == Some(idx);
                            let tag = match preset.dynamics.source_format {
                                BrushSourceFormat::Abr => "ABR",
                                BrushSourceFormat::Sut => "SUT",
                                BrushSourceFormat::Procreate => "PRO",
                            };
                            ui.horizontal(|ui| {
                                if ui
                                    .add_sized(
                                        [col_w - 42.0, 24.0],
                                        egui::Button::selectable(
                                            sel,
                                            format!("[{tag}] {}", preset.name),
                                        )
                                        .truncate(),
                                    )
                                    .clicked()
                                {
                                    actions.select_brush_preset = Some(idx);
                                }
                                if ui.small_button("x").on_hover_text("Delete brush").clicked() {
                                    actions.delete_brush_preset = Some(idx);
                                }
                            });
                        }
                    });
            };

            if is_narrow {
                egui::ScrollArea::vertical()
                    .id_salt("home_mobile_scroll")
                    .max_height((max_h - 68.0).max(160.0))
                    .scroll_source(egui::scroll_area::ScrollSource::ALL)
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .show(ui, |ui| {
                        draw_projects_col(ui, state, actions);
                        ui.separator();
                        draw_brushes_col(ui, state, actions);
                    });
            } else {
                ui.columns(2, |cols| {
                    draw_projects_col(&mut cols[0], state, actions);
                    draw_brushes_col(&mut cols[1], state, actions);
                });
            }

            if let Some(msg) = state.readback().toast().current() {
                ui.separator();
                // Errors keep the error treatment instead of the info accent.
                let col = if state.readback().toast().is_error() {
                    ERROR_TEXT
                } else {
                    ACCENT_INDIGO
                };
                ui.small(egui::RichText::new(msg).color(col));
            }
        });
}

// ── Color Conversion Utilities ───────────────────────────────────────────────────────────────────

fn all_blend_modes() -> [BlendMode; 19] {
    [
        BlendMode::Normal,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::ColorDodge,
        BlendMode::ColorBurn,
        BlendMode::LinearDodge,
        BlendMode::LinearBurn,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::LinearLight,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
    ]
}

fn short_blend_tag(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::Normal => "Nrm",
        BlendMode::Multiply => "Mul",
        BlendMode::Screen => "Scr",
        BlendMode::Overlay => "Ovl",
        BlendMode::Darken => "Drk",
        BlendMode::Lighten => "Lgt",
        BlendMode::ColorDodge => "CDg",
        BlendMode::ColorBurn => "CBn",
        BlendMode::LinearDodge => "LDg",
        BlendMode::LinearBurn => "LBn",
        BlendMode::SoftLight => "SLt",
        BlendMode::HardLight => "HLt",
        BlendMode::LinearLight => "LLt",
        BlendMode::Difference => "Dif",
        BlendMode::Exclusion => "Exc",
        BlendMode::Hue => "Hue",
        BlendMode::Saturation => "Sat",
        BlendMode::Color => "Col",
        BlendMode::Luminosity => "Lum",
    }
}

fn color_edit_linear(ui: &mut egui::Ui, color: &mut LinearRgba) {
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

fn hsv_to_srgb(h: f32, s: f32, v: f32) -> [f32; 3] {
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

fn hsv_to_linear(h: f32, s: f32, v: f32) -> LinearRgba {
    let [sr, sg, sb] = hsv_to_srgb(h, s, v);
    LinearRgba {
        r: paint_pigment::srgb_to_linear(sr),
        g: paint_pigment::srgb_to_linear(sg),
        b: paint_pigment::srgb_to_linear(sb),
        a: 1.0,
    }
}

fn hsv_to_color32(h: f32, s: f32, v: f32) -> egui::Color32 {
    let [sr, sg, sb] = hsv_to_srgb(h, s, v);
    egui::Color32::from_rgb(
        (sr * 255.0).round().clamp(0.0, 255.0) as u8,
        (sg * 255.0).round().clamp(0.0, 255.0) as u8,
        (sb * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_font_is_registered_in_shared_context() {
        let ctx = crate::sloppaint_egui_context();
        let ok = ctx.fonts(|f| {
            let defs = f.definitions();
            defs.font_data.contains_key(BRAND_FONT_NAME)
                && defs
                    .families
                    .contains_key(&egui::FontFamily::Name(BRAND_FONT_NAME.into()))
        });
        assert!(
            ok,
            "the bundled MangoFill brand font must be registered as a named family"
        );
    }

    #[test]
    fn delete_brush_preset_and_pack_updates_selection_cleanly() {
        let mut state = StudioState::default();
        assert!(state.view.show_tools_hud && state.view.show_brush_editor);
        let starter_count = state.presets.len();
        let mut imported = state.presets[0].clone();
        imported.name = "Pack Brush A".to_string();
        state.presets.push(imported.clone());
        state
            .preset_sources
            .push(Some("/tmp/test_pack.abr".to_string()));
        imported.name = "Pack Brush B".to_string();
        state.presets.push(imported);
        state
            .preset_sources
            .push(Some("/tmp/test_pack.abr".to_string()));
        state.active_preset = Some(starter_count + 1);

        let (name, next) = state.remove_brush_preset(starter_count).unwrap();
        assert_eq!(name, "Pack Brush A");
        assert_eq!(next, Some(starter_count));

        let (removed, next_after_pack) = state.remove_brush_pack("/tmp/test_pack.abr");
        assert_eq!(removed, 1);
        assert_eq!(next_after_pack, Some(0));
        assert_eq!(state.presets.len(), starter_count);
    }

    #[test]
    fn hsv_linear_round_trip_preserves_primary_colors() {
        let blue = LinearRgba::from_srgb_u8(24, 72, 224, 255);
        let [h, s, v] = linear_to_hsv(blue);
        let back = hsv_to_linear(h, s, v);
        assert!((back.r - blue.r).abs() < 1e-4);
        assert!((back.g - blue.g).abs() < 1e-4);
        assert!((back.b - blue.b).abs() < 1e-4);
    }

    #[test]
    fn sync_and_duplicate_brush_preset_retains_settings_across_tools() {
        let mut state = StudioState::default();
        state.brush.radius_px = 48.0;
        state.brush_dynamics.stabilization = 0.85;
        state.sync_active_brush_preset();

        // Simulate switching tools cleanly and restoring preset #0.
        // active_tool is renderer-owned; presets sync directly on StudioState.
        assert!((state.presets[0].params.radius_px - 48.0).abs() < 1e-5);
        assert!((state.presets[0].dynamics.stabilization - 0.85).abs() < 1e-5);

        let copy_idx = state.duplicate_active_brush_preset().unwrap();
        assert_eq!(state.active_preset, Some(copy_idx));
        assert!((state.presets[copy_idx].params.radius_px - 48.0).abs() < 1e-5);
        assert!(state.presets[copy_idx].name.ends_with("Copy"));

        assert!(!state.rename_brush_preset(copy_idx, "   "));
        assert!(!state.rename_brush_preset(999, "Nope"));
        assert!(state.rename_brush_preset(copy_idx, "  Dry Charcoal  "));
        assert_eq!(state.presets[copy_idx].name, "Dry Charcoal");
    }

    #[test]
    fn home_screen_starts_open_and_deduplicates_recent_slop_files() {
        let mut state = StudioState::default();
        assert!(state.view.show_home_screen);
        state.record_recent_slop("/art/one.slop");
        state.record_recent_slop("/art/two.slop");
        state.record_recent_slop("/art/one.slop");
        assert_eq!(
            state.readback().recent_slop_files(),
            vec!["/art/one.slop".to_string(), "/art/two.slop".to_string()]
        );
        assert!(state.autosave_enabled);
        assert_eq!(state.autosave_interval_secs, 120);
    }

    #[test]
    fn short_tool_names_cover_all_tools() {
        for tool in [
            ToolKind::Brush,
            ToolKind::Eraser,
            ToolKind::Smudge,
            ToolKind::Blur,
            ToolKind::Liquify,
            ToolKind::LassoFill,
            ToolKind::Eyedropper,
            ToolKind::BucketFill,
            ToolKind::Select,
            ToolKind::Transform,
            ToolKind::Text,
        ] {
            assert!(!short_tool_name(tool).is_empty());
        }
    }

    #[test]
    fn palette_grab_replace_cap_and_double_tap_gradient_work() {
        let mut state = StudioState::default();
        let new_idx = state.palettes.create_new(&state.picker);
        assert_eq!(state.palettes.active, new_idx);
        assert_eq!(state.palettes.decks[new_idx].colors.len(), 2);

        // Set primary to red, secondary to blue, and test short-press grab + cap at 40.
        state.palettes.edit_secondary_swatch = false;
        state.picker.primary = LinearRgba::from_srgb_u8(255, 0, 0, 255);
        state.picker.set_bridge_t(0.0);
        assert!(state.replace_palette_slot(0));
        state.picker.primary = LinearRgba::from_srgb_u8(0, 0, 255, 255);
        state.picker.set_bridge_t(0.0);
        for _ in 0..50 {
            let _ = state.add_active_color_to_palette();
        }
        assert_eq!(
            state.palettes.decks[new_idx].colors.len(),
            MAX_PALETTE_COLORS
        );
        assert!(state.add_active_color_to_palette().is_none());

        // Double tap slot 0 then slot 4 -> blends slots 1..=3 smoothly from red to blue.
        assert_eq!(state.double_tap_palette_slot(0), None);
        assert_eq!(state.double_tap_palette_slot(4), Some((0, 4)));
        let mid = state.palettes.decks[new_idx].colors[2];
        assert_ne!(mid, [0, 0, 255, 255]);
        assert!(mid[0] > 20 && mid[2] > 20);

        // Grab slot 2 back into picker.
        let sec = state.palettes.edit_secondary_swatch;
        let grabbed = state
            .palettes
            .grab_slot_as(2, sec, &mut state.picker)
            .0
            .unwrap();
        assert_eq!(grabbed, mid);
        assert_eq!(state.picker.picked_color().to_srgb_u8(), mid);

        // Persistence round-trip preserves names and up to 40 colors safely.
        let encoded = encode_palettes_file(&state.palettes.decks);
        let decoded = decode_palettes_file(&encoded);
        assert_eq!(decoded.len(), state.palettes.decks.len());
        assert_eq!(decoded[new_idx].colors.len(), MAX_PALETTE_COLORS);
        assert_eq!(decoded[new_idx].colors[0], [255, 0, 0, 255]);
        assert_eq!(decoded[new_idx].colors[2], mid);
    }

    #[test]
    fn non_mobile_portrait_detection_respects_orientation_and_compact_flag() {
        assert!(is_non_mobile_portrait(720.0, 1280.0, false));
        assert!(!is_non_mobile_portrait(1280.0, 720.0, false));
        assert!(!is_non_mobile_portrait(720.0, 1280.0, true));
    }

    #[test]
    fn workspace_layout_round_trip_and_toast_error_detection_work() {
        let mut src = StudioState::default();
        src.view.show_tools_hud = false;
        src.view.show_timeline_bar = false;
        src.view.show_reference_window = true;
        src.view.color_panel_tab = ColorPanelTab::Palettes;
        src.view.color_panel_mode = RightPanelMode::Floating;
        src.view.layers_panel_mode = RightPanelMode::Collapsed;
        src.view.mobile_compact_ui = Some(false);
        src.palm_rejection = true;
        src.autosave_enabled = false;
        src.autosave_interval_secs = 240;

        let encoded = encode_workspace_layout(&src);
        let mut dst = StudioState::default();
        apply_workspace_layout(&mut dst, &encoded);

        assert!(!dst.view.show_tools_hud);
        assert!(!dst.view.show_timeline_bar);
        assert!(dst.view.show_reference_window);
        assert!(dst.palm_rejection);
        assert!(!dst.autosave_enabled);
        assert_eq!(dst.autosave_interval_secs, 240);
        assert_eq!(dst.view.color_panel_tab, ColorPanelTab::Palettes);
        assert_eq!(dst.view.color_panel_mode, RightPanelMode::Floating);
        assert_eq!(dst.view.layers_panel_mode, RightPanelMode::Collapsed);
        assert_eq!(dst.view.mobile_compact_ui, Some(false));

        // Corrupt values fall back cleanly without panicking.
        apply_workspace_layout(
            &mut dst,
            "autosave_interval_secs=abc\ncolor_panel_mode=bogus\nlayers_panel_mode=nope\nunknown_key=123\n",
        );
        assert_eq!(dst.autosave_interval_secs, 240);
        assert_eq!(dst.view.color_panel_mode, RightPanelMode::Floating);
        assert_eq!(dst.view.layers_panel_mode, RightPanelMode::Collapsed);

        assert!(toast_is_error_message(
            "PSD import error: malformed signature"
        ));
        assert!(toast_is_error_message(
            "Cannot read folder: permission denied"
        ));
        assert!(!toast_is_error_message(
            "Saved project.slop to Android storage"
        ));
    }

    #[test]
    fn brush_preview_renders_differently_when_settings_change() {
        let base_state = StudioState::default();
        let base_img = render_brush_stroke_preview_rgba(&base_state, 160, 54);
        let base_hash = brush_preview_hash(&base_state, 160, 54);

        let mut spaced_state = StudioState::default();
        spaced_state.brush.spacing_ratio = 1.4;
        assert_ne!(brush_preview_hash(&spaced_state, 160, 54), base_hash);
        assert_ne!(
            render_brush_stroke_preview_rgba(&spaced_state, 160, 54),
            base_img
        );

        let mut scattered_state = StudioState::default();
        scattered_state.brush_dynamics.scatter = 1.2;
        scattered_state.brush_dynamics.size_jitter = 0.7;
        assert_ne!(brush_preview_hash(&scattered_state, 160, 54), base_hash);
        assert_ne!(
            render_brush_stroke_preview_rgba(&scattered_state, 160, 54),
            base_img
        );

        let mut shaped_state = StudioState::default();
        shaped_state.brush_dynamics.roundness = 0.25;
        shaped_state.brush_dynamics.angle_deg = 45.0;
        assert_ne!(
            render_brush_tip_preview_rgba(&shaped_state, 54, 54),
            render_brush_tip_preview_rgba(&base_state, 54, 54)
        );
    }

    #[test]
    fn layer_drop_zone_classification_splits_above_group_and_below() {
        let r = egui::Rect::from_min_size(egui::pos2(0.0, 100.0), egui::vec2(200.0, 40.0));
        let tid = LayerId(7);
        assert_eq!(
            classify_layer_drop_zone(r, 104.0, tid),
            LayerDropZone::Above(tid)
        );
        assert_eq!(
            classify_layer_drop_zone(r, 120.0, tid),
            LayerDropZone::GroupOnto(tid)
        );
        assert_eq!(
            classify_layer_drop_zone(r, 136.0, tid),
            LayerDropZone::Below(tid)
        );
    }

    #[test]
    fn palette_context_menu_actions_insert_move_sort_and_dedup_work() {
        let mut s = StudioState::default();
        s.palettes = PaletteState {
            decks: vec![ColorPalette {
                name: "Deck".to_string(),
                colors: vec![
                    [255, 255, 255, 255],
                    [255, 0, 0, 255],
                    [255, 0, 0, 255],
                    [10, 10, 10, 255],
                ],
            }],
            active: 0,
            ..Default::default()
        };

        // Deduplicate preserves first-seen order and drops exact repeats.
        assert_eq!(s.deduplicate_active_palette(), 1);
        assert_eq!(s.palettes.decks[0].colors.len(), 3);

        // Sort by luma puts darkest first and white last.
        assert!(s.sort_active_palette(true));
        assert_eq!(s.palettes.decks[0].colors[0], [10, 10, 10, 255]);
        assert_eq!(s.palettes.decks[0].colors[2], [255, 255, 255, 255]);

        // Duplicate & move swatch cleanly.
        assert_eq!(s.duplicate_palette_slot(0), Some(1));
        assert_eq!(s.palettes.decks[0].colors[1], [10, 10, 10, 255]);
        assert_eq!(s.move_palette_slot(2, 1), Some(3));
        assert_eq!(s.palettes.decks[0].colors[3], [255, 0, 0, 255]);

        // Insert active picker color explicitly into Secondary grab test.
        s.picker.primary = LinearRgba::from_srgb_u8(0, 180, 90, 255);
        s.picker.set_bridge_t(0.0);
        assert!(s.insert_palette_slot(0));
        assert_eq!(s.palettes.decks[0].colors[0], [0, 180, 90, 255]);
        assert_eq!(s.grab_palette_slot_as(0, true), Some([0, 180, 90, 255]));
        assert_eq!(s.picker.secondary.to_srgb_u8(), [0, 180, 90, 255]);
    }

    #[test]
    fn text_tool_selection_requests_intent_without_mutating_readback() {
        let state = StudioState::default();
        let actions = UiActions {
            set_tool: Some(ToolKind::Text),
            ..Default::default()
        };
        assert_eq!(actions.set_tool, Some(ToolKind::Text));
        assert_eq!(state.readback().active_tool(), ToolKind::Brush);
        assert!(!actions.begin_transform);
        assert!(!actions.commit_transform);
    }

    #[test]
    fn font_dialog_matches_font_extensions() {
        use std::path::Path;
        assert!(file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.ttf")
        ));
        assert!(file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.otf")
        ));
        assert!(file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("FONT.TTC")
        ));
        assert!(!file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.png")
        ));
        assert!(!file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.woff")
        ));
    }

    #[test]
    fn non_compact_right_panels_render_across_all_dock_modes() {
        let ctx = crate::sloppaint_egui_context();
        let modes = [
            RightPanelMode::Docked,
            RightPanelMode::Floating,
            RightPanelMode::Collapsed,
        ];
        for color_mode in modes {
            for layers_mode in modes {
                for color_tab in [ColorPanelTab::Colors, ColorPanelTab::Palettes] {
                    let mut state = StudioState::default();
                    state.view.show_home_screen = false;
                    state.view.mobile_compact_ui = Some(false);
                    state.view.color_panel_tab = color_tab;
                    state.view.color_panel_mode = color_mode;
                    state.view.layers_panel_mode = layers_mode;
                    let mut doc = Document::new(64, 64).unwrap();
                    let mut timeline = Timeline::new(2, 12.0).unwrap();
                    let mut mesh_3d = rulers_3d::builtin_mannequin();
                    let selection = SelectionMask::default();
                    let overlay = CanvasOverlay::default();
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1280.0, 800.0),
                        )),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(raw, |ui| {
                        let _ = draw_studio_ui(
                            ui,
                            &mut state,
                            &mut doc,
                            &mut timeline,
                            &mut mesh_3d,
                            &selection,
                            &overlay,
                        );
                    });
                    assert!(
                        !out.shapes.is_empty(),
                        "expected rendered shapes for ({color_mode:?}, {layers_mode:?}, tab={color_tab:?})"
                    );
                    out.textures_delta.clear();
                }
            }
        }
    }

    #[test]
    fn theme_tokens_and_contrast_meet_aa_without_ctx() {
        fn rel_luminance(c: egui::Color32) -> f64 {
            let [r, g, b, _] = c.to_srgba_unmultiplied();
            let lin =
                |u: u8| -> f64 { f64::from(paint_pigment::srgb_to_linear(f32::from(u) / 255.0)) };
            0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
        }
        fn contrast_ratio(a: egui::Color32, b: egui::Color32) -> f64 {
            let la = rel_luminance(a);
            let lb = rel_luminance(b);
            let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
            (hi + 0.05) / (lo + 0.05)
        }

        // Concentric outer/inner rounding invariant for floating cards.
        assert_eq!(RADIUS_CARD, RADIUS_INNER + CARD_PADDING as u8);

        // Text on surfaces >= 4.5:1 (WCAG AA).
        assert!(contrast_ratio(TEXT_PRIMARY, BG_TOP_BAR) >= 4.5);
        assert!(contrast_ratio(TEXT_PRIMARY, BG_CARD) >= 4.5);
        assert!(contrast_ratio(TEXT_PRIMARY, BG_CARD_ALT) >= 4.5);
        assert!(contrast_ratio(TEXT_MUTED, BG_TOP_BAR) >= 4.5);

        // Dark ink on bright accents >= 4.5:1.
        for accent in [
            ACCENT_VIOLET,
            ACCENT_INDIGO,
            STAR_GOLD,
            ACCENT_VIOLET_BRIGHT,
            ACCENT_VIOLET_DEEP,
        ] {
            assert!(
                contrast_ratio(INK_ON_ACCENT, accent) >= 4.5,
                "INK_ON_ACCENT failed AA contrast on {accent:?}"
            );
        }

        // Semantic tokens stay distinct.
        assert_ne!(STATUS_WARN, STATUS_OK);
        assert_ne!(STATUS_ERR_SOFT, STATUS_OK);
        assert_ne!(BG_WELL, BG_CARD);
    }

    #[test]
    fn tool_param_specs_cover_all_tools_with_valid_ranges() {
        use std::collections::HashSet;
        for tool in [
            ToolKind::Brush,
            ToolKind::Eraser,
            ToolKind::Smudge,
            ToolKind::Blur,
            ToolKind::Liquify,
            ToolKind::LassoFill,
            ToolKind::Eyedropper,
            ToolKind::BucketFill,
            ToolKind::Select,
            ToolKind::Transform,
            ToolKind::Text,
        ] {
            let specs = tool_param_specs(tool);
            let mut seen = HashSet::new();
            for spec in specs {
                assert!(spec.min.is_finite() && spec.max.is_finite());
                assert!(
                    spec.min < spec.max,
                    "{tool:?} {:?} invalid range",
                    spec.field
                );
                assert!(spec.mobile_speed > 0.0);
                assert!(
                    seen.insert(spec.field as u8),
                    "duplicate field {:?} for {tool:?}",
                    spec.field
                );
            }
            if matches!(tool, ToolKind::Smudge) {
                assert_eq!(specs[0].field, ToolParamField::ToolRadius);
                assert!((specs[0].max - 120.0).abs() < f32::EPSILON);
            }
            if matches!(tool, ToolKind::Liquify) {
                assert_eq!(specs[0].field, ToolParamField::ToolRadius);
                assert!((specs[0].max - 160.0).abs() < f32::EPSILON);
            }
        }
    }

    #[test]
    fn brand_star_geometry_matches_app_icon() {
        let pts = crate::app_icon::unit_star_points(0.0, 0.0, 1.0);
        for (i, &(x, y)) in pts.iter().enumerate() {
            let r = (x * x + y * y).sqrt();
            let expected_r = if i % 2 == 0 {
                crate::app_icon::STAR_OUTER_SCALES[i / 2]
            } else {
                crate::app_icon::STAR_INNER_SCALES[i / 2]
            };
            assert!(
                (r - expected_r).abs() < 1e-5,
                "star vertex {i} radius {r} != {expected_r}"
            );
            let mut angle = y.atan2(x);
            let mut expected_angle = -std::f32::consts::FRAC_PI_2
                + (i as f32) * (std::f32::consts::TAU / 10.0)
                + crate::app_icon::STAR_TILT_RAD;
            while expected_angle > std::f32::consts::PI {
                expected_angle -= std::f32::consts::TAU;
            }
            while expected_angle < -std::f32::consts::PI {
                expected_angle += std::f32::consts::TAU;
            }
            while angle > std::f32::consts::PI {
                angle -= std::f32::consts::TAU;
            }
            let diff = (angle - expected_angle).abs();
            let wrap_diff = diff.min(std::f32::consts::TAU - diff);
            assert!(
                wrap_diff < 1e-5,
                "star vertex {i} angle mismatch: {wrap_diff}"
            );
        }
    }

    #[test]
    fn mobile_compact_ui_renders_across_phone_and_tablet_viewports() {
        let ctx = crate::sloppaint_egui_context();
        for (w, h, tab) in [
            (390.0f32, 844.0f32, MobileDrawerTab::Closed),
            (390.0, 844.0, MobileDrawerTab::Brush),
            (844.0, 390.0, MobileDrawerTab::Color),
        ] {
            let mut state = StudioState::default();
            state.view.show_home_screen = false;
            state.view.mobile_compact_ui = Some(true);
            state.view.mobile_drawer_tab = tab;
            let mut doc = Document::new(64, 64).unwrap();
            let mut timeline = Timeline::new(2, 12.0).unwrap();
            let mut mesh_3d = rulers_3d::builtin_mannequin();
            let selection = SelectionMask::default();
            let overlay = CanvasOverlay::default();
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w, h),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let _ = draw_studio_ui(
                    ui,
                    &mut state,
                    &mut doc,
                    &mut timeline,
                    &mut mesh_3d,
                    &selection,
                    &overlay,
                );
            });
            assert!(
                !out.shapes.is_empty(),
                "expected compact mobile UI shapes for {w}x{h} tab={tab:?}"
            );
            out.textures_delta.clear();
        }
    }

    #[test]
    fn starter_brushes_have_unique_names_and_valid_procedural_masks() {
        let state = StudioState::default();
        assert_eq!(state.presets.len(), 12);
        let mut names = std::collections::HashSet::new();
        let mut textured_tips = 0usize;
        let mut textured_grains = 0usize;
        for preset in &state.presets {
            assert!(
                names.insert(preset.name.clone()),
                "duplicate preset {}",
                preset.name
            );
            assert!(preset.params.radius_px > 0.0 && preset.params.radius_px.is_finite());
            if let Some(tip) = &preset.tip {
                assert!(tip.width >= 32 && tip.height >= 32);
                assert!(tip.alpha.iter().any(|&a| a > 0.5));
                assert!(tip.alpha.iter().any(|&a| a < 0.2));
                textured_tips += 1;
            }
            if let Some(grain) = &preset.texture {
                assert!(grain.width >= 64 && grain.height >= 64);
                assert!(grain.alpha.iter().all(|a| a.is_finite()));
                textured_grains += 1;
            }
        }
        assert!(textured_tips >= 8);
        assert!(textured_grains >= 5);
    }

    #[test]
    fn launcher_screen_size_option_adjusts_to_rotated_screens() {
        let ctx = crate::sloppaint_egui_context();
        let mut state = StudioState::default();
        state.view.show_home_screen = true;
        state.view.home_use_screen_size = true;
        let mut doc = Document::new_clamped(64, 64);
        let mut timeline = Timeline::new_clamped(2, 12.0);
        let mut mesh_3d = rulers_3d::builtin_mannequin();
        let selection = SelectionMask::default();
        let overlay = CanvasOverlay::default();

        // 1) Landscape viewport 1600x900 -> Screen preset sets 1600x900.
        let raw_landscape = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600.0, 900.0),
            )),
            ..Default::default()
        };
        let mut out_l = ctx.run_ui(raw_landscape, |ui| {
            let _ = draw_studio_ui(
                ui,
                &mut state,
                &mut doc,
                &mut timeline,
                &mut mesh_3d,
                &selection,
                &overlay,
            );
        });
        out_l.textures_delta.clear();
        assert_eq!((state.home_preset_w, state.home_preset_h), (1600, 900));

        // 2) Rotated portrait viewport 900x1600 -> Screen preset auto-rotates to 900x1600.
        let raw_portrait = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 1600.0),
            )),
            ..Default::default()
        };
        let mut out_p = ctx.run_ui(raw_portrait, |ui| {
            let _ = draw_studio_ui(
                ui,
                &mut state,
                &mut doc,
                &mut timeline,
                &mut mesh_3d,
                &selection,
                &overlay,
            );
        });
        out_p.textures_delta.clear();
        assert_eq!((state.home_preset_w, state.home_preset_h), (900, 1600));
    }

    #[test]
    fn preferences_window_and_theme_presets_render_and_preserve_contrast() {
        for preset in [
            ThemePreset::SloppaintViolet,
            ThemePreset::MidnightCharcoal,
            ThemePreset::OceanTeal,
            ThemePreset::WarmEmber,
            ThemePreset::RoseQuartz,
        ] {
            let theme = StudioTheme::from_preset(preset);
            let resolved = resolve_studio_theme(&theme);
            let mid = resolved
                .accent_secondary
                .lerp_to_gamma(resolved.accent_primary, 0.5);
            let la = color_rel_luminance(mid);
            let lb = color_rel_luminance(resolved.ink_on_accent);
            let contrast = (la.max(lb) + 0.05) / (la.min(lb) + 0.05);
            assert!(
                contrast >= 4.2,
                "preset {preset:?} CTA ink contrast {contrast} too low"
            );
        }

        let ctx = crate::sloppaint_egui_context();
        let mut state = StudioState::default();
        state.view.show_home_screen = false;
        state.view.show_preferences_window = true;
        state.preferences.theme = StudioTheme::from_preset(ThemePreset::OceanTeal);
        let mut doc = Document::new_clamped(64, 64);
        let mut timeline = Timeline::new_clamped(2, 12.0);
        let mut mesh_3d = rulers_3d::builtin_mannequin();
        let selection = SelectionMask::default();
        let overlay = CanvasOverlay::default();

        for tab in [
            PreferencesTab::Appearance,
            PreferencesTab::CanvasView,
            PreferencesTab::InputStylus,
            PreferencesTab::FilesSystem,
        ] {
            state.view.preferences_tab = tab;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 800.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let _ = draw_studio_ui(
                    ui,
                    &mut state,
                    &mut doc,
                    &mut timeline,
                    &mut mesh_3d,
                    &selection,
                    &overlay,
                );
            });
            assert!(!out.shapes.is_empty());
            out.textures_delta.clear();
        }
    }
}
