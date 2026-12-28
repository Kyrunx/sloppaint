//! Animation timeline strip, onion skinning, and playback controls.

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

pub(super) fn draw_timeline_bar(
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
