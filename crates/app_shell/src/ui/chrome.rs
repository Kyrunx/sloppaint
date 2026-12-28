//! Shared window, popup, dock card, glyph, toast, and tool-parameter chrome helpers.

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

pub(super) fn push_mesh_vtx(
    mesh: &mut egui::epaint::Mesh,
    pos: egui::Pos2,
    col: egui::Color32,
) -> u32 {
    let idx = mesh.vertices.len() as u32;
    mesh.colored_vertex(pos, col);
    idx
}

pub(super) fn add_h_gradient_quad(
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

pub(super) fn glass_card_frame() -> egui::Frame {
    let t = active_theme();
    egui::Frame::new()
        .fill(t.bg_card)
        .stroke(egui::Stroke::new(1.0, t.border_card))
        .corner_radius(egui::CornerRadius::same(RADIUS_CARD))
        .inner_margin(egui::Margin::same(CARD_PADDING))
        .shadow(CARD_SHADOW)
}

pub(super) fn inset_well_frame() -> egui::Frame {
    let t = active_theme();
    egui::Frame::new()
        .fill(t.bg_well)
        .stroke(egui::Stroke::new(1.0, t.border_card))
        .corner_radius(egui::CornerRadius::same(RADIUS_INNER))
        .inner_margin(egui::Margin::symmetric(8, 6))
}

pub(super) fn dock_card_frame(margin_x: i8, margin_y: i8) -> egui::Frame {
    glass_card_frame()
        .corner_radius(egui::CornerRadius::same(RADIUS_DOCK))
        .inner_margin(egui::Margin::symmetric(margin_x, margin_y))
}

pub(super) fn popup_frame(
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

pub(super) struct StudioWindowSpec<'a> {
    pub(super) title: &'a str,
    pub(super) width: f32,
    pub(super) max_width: f32,
    pub(super) default_pos: Option<[f32; 2]>,
    pub(super) resizable: bool,
    pub(super) scroll_salt_and_height: Option<(&'a str, f32)>,
}

pub(super) fn studio_window(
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

pub(super) fn draw_gradient_button(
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

pub(super) fn draw_brand_star(p: &egui::Painter, c: egui::Pos2, r: f32, col: egui::Color32) {
    let pts = crate::app_icon::unit_star_points(c.x, c.y, r)
        .into_iter()
        .map(|(x, y)| egui::pos2(x, y))
        .collect();
    p.add(egui::Shape::convex_polygon(pts, col, egui::Stroke::NONE));
}

pub(super) fn draw_undo_redo_glyph(
    p: &egui::Painter,
    rect: egui::Rect,
    fg: egui::Color32,
    is_redo: bool,
) {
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

pub(super) fn draw_gear_glyph(p: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
    let c = rect.center();
    for i in 0..8 {
        let a = i as f32 * (TAU / 8.0);
        let tooth = egui::pos2(c.x + a.cos() * 5.6, c.y + a.sin() * 5.6);
        p.circle_filled(tooth, 1.7, fg);
    }
    p.circle_filled(c, 4.6, fg);
    p.circle_filled(c, 2.0, BG_TOP_BAR);
}

pub(super) fn icon_action_button(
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

pub(super) fn draw_hamburger_glyph(p: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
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

pub(super) fn draw_fit_canvas_glyph(p: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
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

pub(super) fn draw_compact_export_button(ui: &mut egui::Ui, size: egui::Vec2) -> egui::Response {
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

pub(super) fn draw_compact_tool_toggle_button(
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

pub(super) const BRUSH_TOOL_PARAMS: &[ToolParamSpec] = &[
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

pub(super) const ERASER_BLUR_PARAMS: &[ToolParamSpec] = &[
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

pub(super) const SMUDGE_TOOL_PARAMS: &[ToolParamSpec] = &[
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

pub(super) const LIQUIFY_TOOL_PARAMS: &[ToolParamSpec] = &[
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

pub(super) const BUCKET_TOOL_PARAMS: &[ToolParamSpec] = &[ToolParamSpec {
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

pub(super) fn tool_param_mut(state: &mut StudioState, field: ToolParamField) -> &mut f32 {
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

pub(super) fn draw_tool_param_control(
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

pub(super) fn short_tool_name(tool: ToolKind) -> &'static str {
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

pub(super) fn draw_status_toast(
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

pub(super) fn draw_tools_hud(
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
