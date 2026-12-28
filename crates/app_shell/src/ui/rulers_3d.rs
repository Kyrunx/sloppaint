//! Perspective rulers, 3D mannequin posing, lighting, and 3D scene windows.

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

pub(super) fn draw_rulers_3d_window(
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

pub(super) fn draw_3d_submenu_contents(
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

pub(super) fn draw_3d_scene_window(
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
