//! Compact mobile HUD, bottom tab bar, drawer chrome, and touch param sliders.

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

pub(super) fn mobile_drawer_window(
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

pub(super) fn compact_param_label(spec: &ToolParamSpec) -> &'static str {
    if spec.hud_label == "Brush Size" {
        "Size"
    } else {
        spec.hud_label
    }
}

pub(super) fn format_compact_param_value(spec: &ToolParamSpec, val: f32) -> String {
    if spec.max <= 1.0 + 1e-4 {
        format!("{}%", (val * 100.0).round() as i32)
    } else {
        format!("{}", val.round() as i32)
    }
}

pub(super) fn draw_compact_param_slider(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    spec: &ToolParamSpec,
) {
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

pub(super) fn draw_compact_tab_glyph(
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

pub(super) fn draw_compact_bottom_tab(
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

pub(super) fn draw_mobile_compact_chrome(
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
