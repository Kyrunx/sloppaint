//! Timelapse recorder window and MP4/GIF export controls.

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

pub(super) fn draw_timelapse_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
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
