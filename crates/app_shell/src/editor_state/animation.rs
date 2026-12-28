//! Animation timeline playback, frame ops, sprite-sheet export, and timelapse capture.

#![allow(unused_imports)]

use std::collections::{BTreeMap, HashSet};
use std::time::Instant;

use anim_timeline::{
    OnionSlice, Slop3dProject, SlopProject, Timeline, build_per_layer_sprite_sheets,
    build_sprite_sheet, compute_onion_slices, encode_rgba8_png, export_3d_png_sequence,
    export_3d_turntable_gif, export_layers_zip, export_png_sequence, load_aseprite_file,
    load_slop_project, load_slop3d_project, render_per_frame_animation_frames, save_slop_project,
    save_slop3d_project,
};
use glam::{Vec2, Vec3};
use layer_psd::{
    CanvasBackground, Document, LayerId, LayerKind, apply_correction_to_grid, export_psd,
    import_psd,
};
use paint_core::stroke::{
    DabDynamics, DabExpansionState, StrokeEngine, StrokeStabilizer, expand_dabs,
};
use paint_core::wet_paint::{BrushReservoir, StylusPoint};
use paint_core::{TileCoord, TileGrid};
use rulers_3d::{
    Mesh3D, SnapStrokeLock, builtin_mannequin, load_mesh_file, render_mesh_to_rgba,
    render_turntable_frames,
};
use tools_engine::{
    CanvasClipboard, FloatingTransform, HistoryBuilder, HistoryEntry, SelectShape, SelectionMask,
    TextRasterizer, ToolKind, ToolSession, TransformParams, copy_selected_pixels,
    cut_selected_pixels,
};

use crate::history::{LayerHistoryOp, StudioHistory};
use crate::native_dialog::{DialogKind, PendingDialog};
use crate::paint_gpu::{
    Camera2D, CanvasBgParams, DabRenderOptions, PaintGpuPipeline, ReadbackError,
};
use crate::profiling::FrameProfiler;
use crate::ref_3d_gpu::Ref3dGpuPipeline;
use crate::studio_state::LayerCommand;
use crate::text_session::ActiveTextSession;
use crate::ui::{
    CanvasOverlay, ColorPalette, MAX_PALETTE_COLORS, StudioMode, StudioState, UiActions,
    apply_workspace_layout, decode_palettes_file, encode_palettes_file, encode_workspace_layout,
};

use super::*;

impl EditorState {
    /// Returns `true` when animation playback is currently running.
    #[must_use]
    pub fn is_anim_playing(&self) -> bool {
        self.timeline.playback.playing
    }

    /// Returns `true` when Palm Rejection (stylus-only drawing) is enabled.
    #[must_use]
    pub fn palm_rejection_enabled(&self) -> bool {
        self.studio.palm_rejection
    }

    pub fn switch_anim_frame(&mut self, target_frame: u32, ctx: &mut EditorGpuCtx<'_>) {
        let clamped = target_frame.min(self.timeline.total_frames.saturating_sub(1));
        if self.text_session.is_some() {
            self.cancel_text_session(ctx);
        }
        self.timeline.playback.current_frame = clamped;
        if clamped == self.active_anim_frame {
            return;
        }

        self.clear_transient_edit_sessions();

        let next_doc = self
            .frame_docs
            .remove(&clamped)
            .unwrap_or_else(|| self.new_empty_frame_doc());
        let prev_doc = std::mem::replace(&mut self.doc, next_doc);
        self.frame_docs.insert(self.active_anim_frame, prev_doc);

        let next_hist = self.frame_histories.remove(&clamped).unwrap_or_default();
        let prev_hist = std::mem::replace(&mut self.history, next_hist);
        self.frame_histories
            .insert(self.active_anim_frame, prev_hist);

        self.active_anim_frame = clamped;
        ctx.paint_gpu.clear_gpu_tiles();
    }

    pub(super) fn delete_active_anim_frame(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if self.text_session.is_some() {
            self.cancel_text_session(ctx);
        }
        let cur = self.timeline.playback.current_frame;
        if self.timeline.delete_frame(cur).is_err() {
            return;
        }
        let next_frame = self.timeline.playback.current_frame;
        self.clear_transient_edit_sessions();

        let mut old_docs = std::mem::take(&mut self.frame_docs);
        let mut old_hists = std::mem::take(&mut self.frame_histories);
        if self.active_anim_frame != cur {
            let placeholder = self.new_empty_frame_doc();
            old_docs.insert(
                self.active_anim_frame,
                std::mem::replace(&mut self.doc, placeholder),
            );
            old_hists.insert(self.active_anim_frame, std::mem::take(&mut self.history));
        }
        let mut shifted = BTreeMap::new();
        for (f, doc) in old_docs {
            if f < cur {
                shifted.insert(f, doc);
            } else if f > cur {
                shifted.insert(f - 1, doc);
            }
        }
        let mut shifted_hists = BTreeMap::new();
        for (f, hist) in old_hists {
            if f < cur {
                shifted_hists.insert(f, hist);
            } else if f > cur {
                shifted_hists.insert(f - 1, hist);
            }
        }
        self.doc = shifted
            .remove(&next_frame)
            .unwrap_or_else(|| self.new_empty_frame_doc());
        self.history = shifted_hists.remove(&next_frame).unwrap_or_default();
        self.frame_docs = shifted;
        self.frame_histories = shifted_hists;
        self.active_anim_frame = next_frame;
        ctx.paint_gpu.clear_gpu_tiles();
        self.set_status(format!("Deleted frame {}", cur + 1));
    }

    pub fn recomposite_tiles(&mut self, coords: Option<&[TileCoord]>, ctx: &mut EditorGpuCtx<'_>) {
        let mut target = recomposite_target!(self, ctx);
        recomposite_tiles_with_state(&mut target, coords);
    }

    pub(super) fn add_anim_keyframe_cel(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let frame = self.timeline.playback.current_frame;
        let Some(track) = self.timeline.tracks.first() else {
            return;
        };
        let track_id = track.id;
        let target_frame = if let Some(cur) = track.cel_at(frame) {
            cur.end_frame()
        } else {
            frame
        };
        if target_frame >= self.timeline.total_frames {
            self.timeline.total_frames = target_frame + 1;
        }
        self.switch_anim_frame(target_frame, ctx);
        let layer_id = self.doc.active_layer;
        if self
            .timeline
            .add_cel(track_id, target_frame, 1, Some(layer_id))
            .is_ok()
        {
            self.set_status(format!(
                "Added animation keyframe on frame {}",
                target_frame + 1
            ));
        }
    }

    pub(super) fn adjust_active_cel_hold(&mut self, delta: i32) {
        let frame = self.timeline.playback.current_frame;
        let Some(track) = self.timeline.tracks.first_mut() else {
            return;
        };
        let Some(cel) = track.cel_at(frame) else {
            return;
        };
        let cel_id = cel.id;
        let next_dur = (cel.duration as i32 + delta).max(1) as u32;
        if let Err(err) = track.set_cel_duration(cel_id, next_dur) {
            self.set_status(format!("Hold adjust blocked: {err}"));
        } else if let Some(updated) = track.cels.iter().find(|c| c.id == cel_id) {
            let end = updated.end_frame();
            if end > self.timeline.total_frames {
                self.timeline.total_frames = end;
            }
        }
    }

    pub(super) fn export_anim_png_sequence(&mut self) {
        let dir = std::path::PathBuf::from(&self.studio.anim_export_dir);
        let stem = self.studio.anim_export_stem.trim();
        let prefix = if stem.is_empty() { "frame" } else { stem };
        let docs = self.snapshot_frame_docs();
        match render_per_frame_animation_frames(
            &self.timeline,
            &docs,
            &self.doc,
            self.studio.anim_sheet_cfg.frame_range,
        )
        .and_then(|frames| export_png_sequence(&frames, &dir, prefix))
        {
            Ok(paths) => {
                let mut sync_err: Option<String> = None;
                let mut synced = 0usize;
                for p in &paths {
                    match crate::mobile::sync_android_anim_file(p, "image/png") {
                        Ok(true) => synced += 1,
                        Ok(false) => {}
                        Err(e) => {
                            if sync_err.is_none() {
                                sync_err = Some(e);
                            }
                        }
                    }
                }
                self.set_status(if let Some(err) = sync_err {
                    format!(
                        "PNG export saved locally ({} files), Android sync error: {err}",
                        paths.len()
                    )
                } else if synced > 0 {
                    format!("Exported {synced} PNG frame(s) to selected Android folder")
                } else {
                    format!("Exported {} PNG frame(s) to {}", paths.len(), dir.display())
                });
            }
            Err(err) => {
                self.set_status(format!("PNG sequence export error: {err}"));
            }
        }
    }

    pub(super) fn export_anim_sprite_sheet(&mut self) {
        let dir = std::path::PathBuf::from(&self.studio.anim_export_dir);
        let stem = self.studio.anim_export_stem.trim();
        let stem = if stem.is_empty() {
            "sprite_sheet"
        } else {
            stem
        };
        let docs = self.snapshot_frame_docs();
        if self.studio.anim_sheet_per_layer {
            let res = build_per_layer_sprite_sheets(
                &self.timeline,
                &docs,
                &self.doc,
                &self.studio.anim_sheet_cfg,
            )
            .and_then(|layers| {
                std::fs::create_dir_all(&dir)?;
                let mut written = Vec::with_capacity(layers.len() * 2);
                let mut dims = (0u32, 0u32);
                let mut frame_cnt = 0usize;
                for l in layers {
                    dims = (l.sheet.width, l.sheet.height);
                    frame_cnt = l.sheet.manifest.frames.len();
                    let png_p = dir.join(format!("{stem}_{}.png", l.file_stem));
                    let json_p = dir.join(format!("{stem}_{}.json", l.file_stem));
                    let png_bytes =
                        encode_rgba8_png(l.sheet.width, l.sheet.height, &l.sheet.rgba8)?;
                    std::fs::write(&png_p, png_bytes)?;
                    std::fs::write(&json_p, l.sheet.manifest.to_json())?;
                    written.push((png_p, json_p));
                }
                Ok((written, dims, frame_cnt))
            });
            match res {
                Ok((written, (sw, sh), fcnt)) => {
                    let mut sync_err: Option<String> = None;
                    let mut synced = 0usize;
                    for (png_p, json_p) in &written {
                        for (p, mime) in [(png_p, "image/png"), (json_p, "application/json")] {
                            match crate::mobile::sync_android_anim_file(p, mime) {
                                Ok(true) => synced += 1,
                                Ok(false) => {}
                                Err(e) if sync_err.is_none() => sync_err = Some(e),
                                Err(_) => {}
                            }
                        }
                    }
                    self.set_status(if let Some(err) = sync_err {
                        format!(
                            "Exported {} layer sheets ({sw}x{sh}), Android sync error: {err}",
                            written.len()
                        )
                    } else if synced > 0 {
                        format!(
                            "Exported {} uniform {sw}x{sh} layer sheets ({fcnt} frames) to Android folder",
                            written.len()
                        )
                    } else {
                        format!(
                            "Exported {} uniform {sw}x{sh} layer sheets ({fcnt} frames) to {}",
                            written.len(),
                            dir.display()
                        )
                    });
                }
                Err(err) => {
                    self.set_status(format!("Sprite sheet export error: {err}"));
                }
            }
            return;
        }

        let res = render_per_frame_animation_frames(
            &self.timeline,
            &docs,
            &self.doc,
            self.studio.anim_sheet_cfg.frame_range,
        )
        .and_then(|frames| build_sprite_sheet(&self.timeline, &frames, &self.studio.anim_sheet_cfg))
        .and_then(|sheet| {
            std::fs::create_dir_all(&dir)?;
            let png_p = dir.join(format!("{stem}.png"));
            let json_p = dir.join(format!("{stem}.json"));
            let png_bytes = encode_rgba8_png(sheet.width, sheet.height, &sheet.rgba8)?;
            std::fs::write(&png_p, png_bytes)?;
            std::fs::write(&json_p, sheet.manifest.to_json())?;
            Ok((png_p, json_p, sheet.manifest))
        });
        match res {
            Ok((png_p, json_p, manifest)) => {
                let sync_png = crate::mobile::sync_android_anim_file(&png_p, "image/png");
                let sync_json = crate::mobile::sync_android_anim_file(&json_p, "application/json");
                self.set_status(match (sync_png, sync_json) {
                    (Ok(true), Ok(true)) => format!(
                        "Exported {}x{} sheet ({} frames) to selected Android folder",
                        manifest.sheet_width,
                        manifest.sheet_height,
                        manifest.frames.len()
                    ),
                    (Err(e), _) | (_, Err(e)) => {
                        format!("Sprite sheet saved locally, Android sync error: {e}")
                    }
                    _ => format!(
                        "Exported {}x{} sheet ({} frames): {}, {}",
                        manifest.sheet_width,
                        manifest.sheet_height,
                        manifest.frames.len(),
                        png_p.display(),
                        json_p.display()
                    ),
                });
            }
            Err(err) => {
                self.set_status(format!("Sprite sheet export error: {err}"));
            }
        }
    }

    pub(super) fn sync_timelapse_snapshot(&mut self) {
        let (width, height) = self.timelapse.dimensions();
        self.studio.timelapse = crate::studio_state::TimelapseUiSnapshot {
            recording: self.timelapse.config.enabled,
            frame_count: self.timelapse.frame_count(),
            width,
            height,
            memory_bytes: self.timelapse.memory_bytes(),
        };
    }

    pub(super) fn maybe_capture_timelapse(&mut self) {
        if !self.timelapse.config.enabled {
            return;
        }
        self.timelapse.config.max_dim = self.studio.timelapse_max_dim.clamp(128, 1920);
        self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
        if self.timelapse.capture_document(&self.doc) {
            self.sync_timelapse_snapshot();
        }
    }

    pub(super) fn save_timelapse_mp4_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("mp4")
        } else {
            path.to_path_buf()
        };
        self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
        let n_frames = self.timelapse.frame_count();
        match self.timelapse.export_mp4(&target) {
            Ok(()) => match crate::mobile::sync_android_saved_file(&target) {
                Ok(true) => self.set_status(format!(
                    "Exported {n_frames}-frame timelapse MP4 to Android storage"
                )),
                Ok(false) => self.set_status(format!(
                    "Exported {n_frames}-frame timelapse MP4 {}",
                    target.display()
                )),
                Err(err) => {
                    self.set_status(format!("MP4 saved locally, Android sync error: {err}"))
                }
            },
            Err(err) => self.set_status(format!("Timelapse MP4 export error: {err}")),
        }
    }

    pub(super) fn save_timelapse_gif_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("gif")
        } else {
            path.to_path_buf()
        };
        self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
        let n_frames = self.timelapse.frame_count();
        match self.timelapse.export_gif(&target) {
            Ok(()) => match crate::mobile::sync_android_saved_file(&target) {
                Ok(true) => self.set_status(format!(
                    "Exported {n_frames}-frame timelapse GIF to Android storage"
                )),
                Ok(false) => self.set_status(format!(
                    "Exported {n_frames}-frame timelapse GIF {}",
                    target.display()
                )),
                Err(err) => {
                    self.set_status(format!("GIF saved locally, Android sync error: {err}"))
                }
            },
            Err(err) => self.set_status(format!("Timelapse GIF export error: {err}")),
        }
    }
}
