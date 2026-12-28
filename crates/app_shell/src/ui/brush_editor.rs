//! Brush Editor studio window, impasto lighting controls, curves, and dab/stroke previews.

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

pub(super) fn draw_brush_editor_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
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

pub(super) fn draw_brush_editor_contents(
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

pub(super) fn draw_impasto_lighting_controls(
    ui: &mut egui::Ui,
    angle_deg: &mut f32,
    elevation_deg: &mut f32,
) {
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

pub(super) fn draw_pressure_curve_editor(
    ui: &mut egui::Ui,
    curve: &mut paint_core::PressureCurve,
    w: f32,
) {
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

pub(super) fn brush_preview_hash(state: &StudioState, w: usize, h: usize) -> u64 {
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

pub(super) fn preview_hash_u01(mut seed: u32) -> f32 {
    seed ^= seed << 13;
    seed ^= seed >> 17;
    seed ^= seed << 5;
    (seed as f32) * (1.0 / 4_294_967_295.0)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sample_brush_dab_mask(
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

pub(super) fn render_brush_tip_preview_rgba(state: &StudioState, w: usize, h: usize) -> Vec<u8> {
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

pub(super) fn render_brush_stroke_preview_rgba(state: &StudioState, w: usize, h: usize) -> Vec<u8> {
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

pub(super) fn draw_brush_tip_preview(ctx: &egui::Context, ui: &mut egui::Ui, state: &StudioState) {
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

pub(super) fn draw_brush_stroke_preview(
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
