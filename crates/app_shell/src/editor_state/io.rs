//! Autosave, session restore, native dialogs, brush library IO, and `.slop`/`.psd`/PNG import/export.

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
    pub fn quick_save_slop(&mut self) {
        if self.pending_dialog.is_some() {
            return;
        }
        if self.studio.studio_mode == StudioMode::TexturePaint3D {
            let path_str = self.studio.readback().slop3d_path().trim().to_string();
            if path_str.is_empty() {
                self.open_file_dialog_or_browser(DialogKind::Save3dSlop, "model.3dslop");
            } else {
                self.save_3dslop_path(std::path::Path::new(&path_str));
            }
            return;
        }
        let path_str = self.studio.readback().slop_path().trim().to_string();
        if path_str.is_empty() {
            self.open_file_dialog_or_browser(DialogKind::SaveSlop, "project.slop");
        } else {
            self.save_slop_path(std::path::Path::new(&path_str));
        }
    }

    /// Opens the native / in-app Save As `.slop` or `.3dslop` dialog for the active mode.
    pub fn trigger_save_as_slop_dialog(&mut self) {
        if self.pending_dialog.is_none() {
            if self.studio.studio_mode == StudioMode::TexturePaint3D {
                let p = self.studio.readback().slop3d_path().to_string();
                self.open_file_dialog_or_browser(DialogKind::Save3dSlop, &p);
            } else {
                let p = self.studio.readback().slop_path().to_string();
                self.open_file_dialog_or_browser(DialogKind::SaveSlop, &p);
            }
        }
    }

    /// Opens the native / in-app Open `.slop` or `.3dslop` dialog for the active mode.
    pub fn trigger_open_slop_dialog(&mut self) {
        if self.pending_dialog.is_none() {
            if self.studio.studio_mode == StudioMode::TexturePaint3D {
                let p = self.studio.readback().slop3d_path().to_string();
                self.open_file_dialog_or_browser(DialogKind::Open3dSlop, &p);
            } else {
                let p = self.studio.readback().slop_path().to_string();
                self.open_file_dialog_or_browser(DialogKind::OpenSlop, &p);
            }
        }
    }

    /// Returns the next scheduled autosave deadline when autosave is enabled and unsaved edits exist.
    #[must_use]
    pub fn next_autosave_deadline(&self) -> Option<Instant> {
        if !self.studio.autosave_enabled || !self.autosave_dirty {
            return None;
        }
        let secs = u64::from(self.studio.autosave_interval_secs.max(15));
        Some(self.last_autosave_at + std::time::Duration::from_secs(secs))
    }

    /// Runs an interval autosave if enabled, dirty, due, and no active pointer stroke is mid-flight.
    pub fn maybe_autosave(&mut self) -> bool {
        if !self.studio.autosave_enabled
            || !self.autosave_dirty
            || self.active_brush.is_some()
            || self.active_tool_session.is_some()
            || self.floating_transform.is_some()
        {
            return false;
        }
        let interval_secs = u64::from(self.studio.autosave_interval_secs.max(15));
        if self.last_autosave_at.elapsed().as_secs() < interval_secs {
            return false;
        }
        self.perform_autosave(false)
    }

    /// Immediately writes the overwriting autosave project if autosave is enabled and dirty (e.g. on app suspend).
    pub fn flush_autosave_if_dirty(&mut self) -> bool {
        if !self.studio.autosave_enabled || !self.autosave_dirty {
            return false;
        }
        self.perform_autosave(true)
    }

    /// Persists an active drawing session on background/suspend/low-memory so an older mobile OS
    /// killing the backgrounded activity can restore the drawing cleanly upon reopening.
    pub fn save_background_session(&mut self) {
        if self.studio.view.show_home_screen {
            self.clear_session_restore_flag();
            return;
        }
        if self.autosave_dirty || self.studio.readback().total_strokes() > 0 {
            let saved = self.perform_autosave(false);
            if saved {
                let target = self.resolved_autosave_target();
                let flag = default_session_flag_path(&target);
                let _ = std::fs::write(flag, b"1");
            }
        }
    }

    /// Clears the background session marker (e.g., on explicit clean desktop exit or returning to Home).
    pub fn clear_session_restore_flag(&self) {
        let target = self.resolved_autosave_target();
        let flag = default_session_flag_path(&target);
        let _ = std::fs::remove_file(flag);
    }

    pub(super) fn try_restore_interrupted_session(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let target = self.resolved_autosave_target();
        let flag = default_session_flag_path(&target);
        if !flag.exists() || !target.exists() {
            return;
        }
        if let Ok(project) = load_slop_project(&target) {
            self.install_loaded_project(project, ctx);
            self.recomposite_tiles(None, ctx);
            self.set_status("Restored drawing session".to_string());
        }
    }

    pub(super) fn resolved_autosave_target(&self) -> std::path::PathBuf {
        let raw = if self.studio.readback().autosave_path().trim().is_empty() {
            default_autosave_slop_path()
        } else {
            std::path::PathBuf::from(self.studio.readback().autosave_path().trim())
        };
        if raw.extension().is_none() {
            raw.with_extension("slop")
        } else {
            raw
        }
    }

    pub(super) fn perform_autosave(&mut self, manual_feedback: bool) -> bool {
        let target = self.resolved_autosave_target();
        let project = SlopProject {
            width: self.doc.width,
            height: self.doc.height,
            timeline: self.timeline.clone(),
            frame_docs: self.snapshot_frame_docs(),
            export_excluded: self.studio.export_excluded.clone(),
            // Project font table (text-tool fonts loaded via the font picker).
            fonts: self.project_fonts.clone(),
        };
        match write_slop_project_atomic(&project, &target) {
            Ok(()) => {
                self.autosave_dirty = false;
                self.last_autosave_at = Instant::now();
                self.studio
                    .readback_mut()
                    .set_autosave_path(target.display().to_string());
                self.set_status(if manual_feedback {
                    format!("Autosaved to {}", target.display())
                } else {
                    format!(
                        "Autosaved ({}s interval)",
                        self.studio.autosave_interval_secs.max(15)
                    )
                });
                true
            }
            Err(err) => {
                log::error!("autosave failed ({}): {err}", target.display());
                self.last_autosave_at = Instant::now();
                if manual_feedback {
                    self.set_status(format!("Autosave failed: {err}"));
                }
                false
            }
        }
    }

    pub(super) fn open_file_dialog_or_browser(&mut self, kind: DialogKind, default_name: &str) {
        #[cfg(target_os = "ios")]
        {
            self.studio.open_inapp_file_browser(kind, default_name);
        }
        #[cfg(not(target_os = "ios"))]
        {
            self.pending_dialog = Some(PendingDialog::spawn(kind, default_name));
        }
    }

    /// Polls any in-flight native file dialog and applies chosen paths; returns `true` if UI changed.
    pub fn poll_file_dialog(&mut self, ctx: &mut EditorGpuCtx<'_>) -> bool {
        let Some(dlg) = &self.pending_dialog else {
            return false;
        };
        let Some(res) = dlg.try_recv() else {
            return false;
        };
        let kind = dlg.kind;
        self.pending_dialog = None;

        match res {
            Ok(Some(raw_path)) => match kind.validate_picked_path(raw_path) {
                Ok(path) => self.apply_validated_dialog_path(kind, &path, ctx),
                Err(err) => {
                    self.set_status(err.to_string());
                }
            },
            Ok(None) => {}
            Err(err) => {
                self.set_status(err);
                self.studio.open_inapp_file_browser(kind, "");
            }
        }
        true
    }

    pub(super) fn apply_validated_dialog_path(
        &mut self,
        kind: DialogKind,
        path: &std::path::Path,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        match kind {
            DialogKind::OpenBrush | DialogKind::PickBrushDir => {
                self.import_brush_path(path, ctx);
            }
            DialogKind::SaveBrush => {
                self.export_active_brush_path(path);
            }
            DialogKind::SaveBrushPack => {
                self.export_brush_pack_path(path);
            }
            DialogKind::OpenBrushTipImage => {
                self.load_custom_brush_tip_path(path, ctx);
            }
            DialogKind::OpenBrushGrainImage => {
                self.load_custom_brush_grain_path(path, ctx);
            }
            DialogKind::OpenCanvasBgTexture => {
                self.load_canvas_bg_texture_path(path, ctx);
            }
            DialogKind::OpenFontFile => {
                self.load_font_file(path, ctx);
            }
            DialogKind::OpenPsd => {
                self.load_psd_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            DialogKind::OpenAseprite => {
                self.load_aseprite_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            DialogKind::SavePsd => self.save_psd_path(path),
            DialogKind::SavePng => self.save_png_path(path),
            DialogKind::OpenSlop => {
                self.load_slop_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            DialogKind::SaveSlop => self.save_slop_path(path),
            DialogKind::ExportLayersZip => self.export_layers_zip_path(path),
            DialogKind::OpenModel3d => self.load_model_3d_path(path, ctx),
            DialogKind::New3dSlopModel => self.new_3dslop_from_model_path(path, ctx),
            DialogKind::Open3dSlop => self.load_3dslop_path(path, ctx),
            DialogKind::Save3dSlop => self.save_3dslop_path(path),
            DialogKind::SaveGif => self.save_3d_turntable_gif_path(path),
            DialogKind::SaveTimelapseMp4 => self.save_timelapse_mp4_path(path),
            DialogKind::SaveTimelapseGif => self.save_timelapse_gif_path(path),
            DialogKind::Save3dRenderPng => self.save_3d_render_png_path(path),
            DialogKind::PickAnimDir => {
                self.studio.anim_export_dir = path.display().to_string();
                self.set_status(format!("Export folder: {}", path.display()));
            }
            DialogKind::ImportCanvasImage => self.import_image_to_canvas_path(path, ctx),
            DialogKind::OpenReferenceImage => self.load_reference_image_path(path),
            DialogKind::OpenRefPanel => self.load_ref_panel_path(path),
            DialogKind::SaveRefPanel => self.save_ref_panel_path(path),
        }
    }

    pub(super) fn save_brush_library_to_disk(&mut self) {
        self.studio.sync_active_brush_preset();
        let Some(path) = default_brush_library_path() else {
            self.set_status("Brush settings synced to session preset memory".to_string());
            return;
        };
        let items: Vec<_> = self
            .studio
            .presets
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let src = self.studio.preset_sources.get(i).cloned().unwrap_or(None);
                (p.clone(), src)
            })
            .collect();
        match brush_io::save_brush_library(&path, &items) {
            Ok(()) => {
                self.set_status(format!(
                    "Saved {} brush preset(s) to {}",
                    items.len(),
                    path.display()
                ));
            }
            Err(err) => {
                self.set_status(format!("Brush save error: {err}"));
            }
        }
    }

    /// Removes a single brush preset by index, updating selection and GPU tip/grain masks.
    pub fn delete_brush_preset(&mut self, idx: usize, ctx: &mut EditorGpuCtx<'_>) {
        let Some((removed_name, next_idx)) = self.studio.remove_brush_preset(idx) else {
            return;
        };
        if let Some(next) = next_idx {
            self.apply_brush_preset(next, ctx);
        } else {
            ctx.paint_gpu.set_brush_tip(ctx.device, None);
            ctx.paint_gpu.set_brush_grain(ctx.device, None);
        }
        self.set_status(format!("Deleted brush preset \"{removed_name}\""));
    }

    /// Removes all presets imported from `source_path`, updating active selection and GPU masks.
    pub fn delete_brush_pack(&mut self, source_path: &str, ctx: &mut EditorGpuCtx<'_>) {
        let (removed_count, next_idx) = self.studio.remove_brush_pack(source_path);
        if removed_count == 0 {
            return;
        }
        if let Some(next) = next_idx {
            self.apply_brush_preset(next, ctx);
        } else {
            ctx.paint_gpu.set_brush_tip(ctx.device, None);
            ctx.paint_gpu.set_brush_grain(ctx.device, None);
        }
        let label = std::path::Path::new(source_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(source_path);
        self.set_status(format!("Deleted {removed_count} brush(es) from {label}"));
    }

    /// Imports an `.abr`, `.sut`, `.brush`, or `.brushset` file from disk, appends presets, and activates the first.
    pub fn import_brush_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        let trimmed = path.to_string_lossy();
        let clean = std::path::Path::new(trimmed.trim().trim_matches('"').trim_matches('\''));
        match brush_io::import_brush_file(clean) {
            Ok(pack) => {
                let count = pack.brushes.len();
                if count == 0 {
                    self.set_status(format!("No brush presets found in {}", clean.display()));
                    return;
                }
                let src_key = clean.display().to_string();
                let first_idx = self.studio.presets.len();
                self.studio.presets.extend(pack.brushes);
                self.studio.preset_sources.resize_with(first_idx, || None);
                self.studio
                    .preset_sources
                    .extend(std::iter::repeat_n(Some(src_key.clone()), count));
                self.studio.readback_mut().set_brush_path(src_key);
                self.apply_brush_preset(first_idx, ctx);
                self.set_status(format!(
                    "Imported {count} brush(es) from {}",
                    clean.display()
                ));
            }
            Err(err) => {
                self.set_status(format!("Brush import error: {err}"));
            }
        }
    }

    /// Updates active hovered drag-and-drop file path for visual overlay feedback.
    pub fn set_hovered_drop(&mut self, path: Option<std::path::PathBuf>) {
        self.hovered_drop_file = path;
    }

    /// Imports a dropped `.abr`, `.sut`, `.brush`, `.brushset`, or `.psd` file from the OS window manager.
    pub fn import_dropped_file(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("abr" | "sut" | "brush" | "brushset") => self.import_brush_path(path, ctx),
            Some("psd") => {
                self.load_psd_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            Some("aseprite" | "ase" | "aesprite") => {
                self.load_aseprite_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            Some("slop") => {
                self.load_slop_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            Some("3dslop") => {
                self.load_3dslop_path(path, ctx);
            }
            Some("obj" | "fbx") => {
                if self.studio.studio_mode == StudioMode::TexturePaint3D
                    || self.studio.view.show_home_screen
                {
                    self.new_3dslop_from_model_path(path, ctx);
                } else {
                    self.load_model_3d_path(path, ctx);
                }
            }
            Some("png" | "jpg" | "jpeg") => {
                self.import_image_to_canvas_path(path, ctx);
            }
            _ => {
                self.set_status(format!(
                    "Unsupported file drop: {} (expected .slop, .png/.jpg, .obj/.fbx, .abr/.sut/.brush, or .psd)",
                    path.display()
                ));
            }
        }
    }

    pub(super) fn insert_linear_image_layer(
        &mut self,
        layer_name: &str,
        img_w: u32,
        img_h: u32,
        pixels: &[[f32; 4]],
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        let doc_w = self.doc.width;
        let doc_h = self.doc.height;
        let new_id = self.doc.add_raster_layer(layer_name);
        self.doc.active_layer = new_id;
        let off_x = (doc_w as i32 - img_w as i32) / 2;
        let off_y = (doc_h as i32 - img_h as i32) / 2;
        if let Some(layer) = self.doc.find_layer_mut(new_id)
            && let LayerKind::Raster(grid) = &mut layer.kind
        {
            write_linear_image_centered(
                grid,
                [doc_w, doc_h],
                [img_w, img_h],
                pixels,
                [off_x, off_y],
            );
        }
        self.studio.view.show_home_screen = false;
        self.autosave_dirty = true;
        self.recomposite_tiles(None, ctx);
    }

    pub(super) fn import_image_to_canvas_path(
        &mut self,
        path: &std::path::Path,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        let cap = [
            self.doc.width.min(self.studio.max_gpu_tex_dim).max(64),
            self.doc.height.min(self.studio.max_gpu_tex_dim).max(64),
        ];
        match decode_image_file_rgba(path, cap) {
            Ok(img) => {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Imported Image");
                self.insert_linear_image_layer(
                    &format!("Img: {name}"),
                    img.width,
                    img.height,
                    &img.linear,
                    ctx,
                );
                self.set_status(format!(
                    "Imported {}x{} image onto layer \"Img: {name}\"",
                    img.width, img.height
                ));
            }
            Err(err) => {
                self.set_status(format!("Image import error: {err}"));
            }
        }
    }

    pub(super) fn load_reference_image_path(&mut self, path: &std::path::Path) {
        let cap = self.studio.max_gpu_tex_dim.clamp(256, 2048);
        match decode_image_file_rgba(path, [cap, cap]) {
            Ok(img) => {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Reference")
                    .to_string();
                self.studio.reference_board.add_image(
                    name.clone(),
                    img.width,
                    img.height,
                    img.srgb,
                    img.linear,
                    None,
                );
                self.studio.view.show_reference_window = true;
                self.set_status(format!("Added reference image {name}"));
            }
            Err(err) => {
                self.set_status(format!("Reference load error: {err}"));
            }
        }
    }

    pub(super) fn load_ref_panel_path(&mut self, path: &std::path::Path) {
        match crate::ref_panel::load_sloppanel(path) {
            Ok(board) => {
                let count = board.items.len();
                let name = if board.board_name.is_empty() {
                    path.file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("board.sloppanel")
                        .to_string()
                } else {
                    board.board_name.clone()
                };
                self.studio.reference_board = {
                    let mut board = board;
                    board.downscale_images_to_max_dim(self.studio.max_gpu_tex_dim.clamp(256, 4096));
                    board.version = self.studio.reference_board.version.saturating_add(1);
                    board
                };
                self.studio.view.show_reference_window = true;
                self.set_status(format!("Loaded {name} ({count} item(s))"));
            }
            Err(err) => {
                self.set_status(format!("Reference board load error: {err}"));
            }
        }
    }

    pub(super) fn save_ref_panel_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("sloppanel")
        } else {
            path.to_path_buf()
        };
        if let Err(err) = crate::ref_panel::save_sloppanel(&target, &self.studio.reference_board) {
            self.set_status(format!("Reference board save error: {err}"));
            return;
        }
        let name = target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("board.sloppanel")
            .to_string();
        self.studio.reference_board.board_name = name.clone();
        match crate::mobile::sync_android_saved_file(&target) {
            Ok(true) => self.set_status(format!("Saved reference board to Android ({name})")),
            Ok(false) => self.set_status(format!("Saved reference board to {}", target.display())),
            Err(err) => self.set_status(format!("Saved locally, Android write error: {err}")),
        }
    }

    pub(super) fn reference_to_canvas_layer(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let Some(ref_img) = self.studio.reference_board.selected_or_top_image().cloned() else {
            return;
        };
        self.insert_linear_image_layer(
            &format!("Ref: {}", ref_img.name),
            ref_img.width,
            ref_img.height,
            &ref_img.linear_pixels,
            ctx,
        );
        self.set_status(format!(
            "Placed reference \"{}\" onto new layer",
            ref_img.name
        ));
    }

    pub(super) fn save_slop_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("slop")
        } else {
            path.to_path_buf()
        };
        let project = SlopProject {
            width: self.doc.width,
            height: self.doc.height,
            timeline: self.timeline.clone(),
            frame_docs: self.snapshot_frame_docs(),
            export_excluded: self.studio.export_excluded.clone(),
            // Project font table (text-tool fonts loaded via the font picker).
            fonts: self.project_fonts.clone(),
        };
        match save_slop_project(&project, &target) {
            Ok(()) => {
                let s = target.display().to_string();
                self.studio.readback_mut().set_slop_path(s.clone());
                self.studio.record_recent_slop(&s);
                save_recent_slop_files(self.studio.readback().recent_slop_files());
                match crate::mobile::sync_android_saved_file(&target) {
                    Ok(true) => {
                        let name = target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("project.slop");
                        self.set_status(format!("Saved {name} to Android storage"));
                    }
                    Ok(false) => {
                        self.set_status(format!("Saved project {}", target.display()));
                    }
                    Err(err) => {
                        self.set_status(format!("Saved locally, Android write error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("Project save error: {err}"));
            }
        }
    }

    pub(super) fn reset_new_canvas(&mut self, w: u32, h: u32, ctx: &mut EditorGpuCtx<'_>) {
        let cw = w.max(64);
        let ch = h.max(64);
        let doc = Document::new_clamped(cw, ch);
        let mut timeline = Timeline::new_clamped(4, 12.0);
        let track_id = timeline.tracks[0].id;
        let _ = timeline.add_cel(track_id, 0, 1, Some(doc.active_layer));

        self.studio.studio_mode = StudioMode::Canvas2D;
        self.studio.tex_paint_show_uv_2d = false;
        self.studio.ruler = rulers_3d::PerspectiveRuler::for_canvas(cw as f32, ch as f32);
        self.studio.export_excluded.clear();
        self.clear_session_restore_flag();
        self.install_document_state(doc, timeline, 0, BTreeMap::new(), BTreeMap::new(), ctx);
        self.recomposite_tiles(None, ctx);
        self.set_status(format!("Created {cw}x{ch} canvas"));
    }

    pub(super) fn install_loaded_project(
        &mut self,
        mut project: SlopProject,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        let target_frame = project
            .timeline
            .playback
            .current_frame
            .min(project.timeline.total_frames.saturating_sub(1));
        let active_doc = project
            .frame_docs
            .remove(&target_frame)
            .unwrap_or_else(|| Document::new_clamped(project.width, project.height));
        project.timeline.playback.current_frame = target_frame;
        self.studio.export_excluded = project.export_excluded;
        self.studio.studio_mode = StudioMode::Canvas2D;
        self.studio.tex_paint_show_uv_2d = false;
        let fonts = std::mem::take(&mut project.fonts);
        self.install_document_state(
            active_doc,
            project.timeline,
            target_frame,
            project.frame_docs,
            fonts,
            ctx,
        );
    }

    pub(super) fn load_slop_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        match load_slop_project(path) {
            Ok(project) => {
                let s = path.display().to_string();
                self.studio.readback_mut().set_slop_path(s.clone());
                self.studio.record_recent_slop(&s);
                save_recent_slop_files(self.studio.readback().recent_slop_files());
                self.install_loaded_project(project, ctx);
                self.set_status(format!("Loaded project {}", path.display()));
            }
            Err(err) => {
                self.set_status(format!("Project load error: {err}"));
            }
        }
    }

    pub(super) fn load_aseprite_path(
        &mut self,
        path: &std::path::Path,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        match load_aseprite_file(path) {
            Ok(imported) => {
                let frames = imported.project.timeline.total_frames;
                let layers = imported.layer_count;
                let w = imported.project.width;
                let h = imported.project.height;
                self.install_loaded_project(imported.project, ctx);
                if frames > 1 {
                    self.studio.view.show_timeline_bar = true;
                }
                if !imported.palette.is_empty() {
                    let pal_name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Aseprite")
                        .to_string();
                    let colors: Vec<[u8; 4]> = imported
                        .palette
                        .into_iter()
                        .take(MAX_PALETTE_COLORS)
                        .collect();
                    self.studio.palettes.decks.push(ColorPalette {
                        name: pal_name,
                        colors,
                    });
                    self.studio.palettes.active = self.studio.palettes.decks.len() - 1;
                    save_palettes_to_disk(&self.studio.palettes.decks);
                }
                self.set_status(format!(
                    "Imported Aseprite ({w}x{h}, {layers} layers, {frames} frames)"
                ));
            }
            Err(err) => {
                self.set_status(format!("Aseprite import error: {err}"));
            }
        }
    }

    pub(super) fn save_png_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("png")
        } else {
            path.to_path_buf()
        };
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let rgba8 = self.doc.flatten_srgb_u8();
        match encode_rgba8_png(self.doc.width, self.doc.height, &rgba8)
            .map_err(|e| e.to_string())
            .and_then(|bytes| std::fs::write(&target, bytes).map_err(|e| e.to_string()))
        {
            Ok(()) => {
                let s = target.display().to_string();
                self.studio.readback_mut().set_png_path(s);
                match crate::mobile::sync_android_saved_file(&target) {
                    Ok(true) => {
                        let name = target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("artwork.png");
                        self.set_status(format!("Exported {name} to Android storage"));
                    }
                    Ok(false) => {
                        self.set_status(format!("Exported PNG {}", target.display()));
                    }
                    Err(err) => {
                        self.set_status(format!("PNG saved locally, Android write error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("PNG export error: {err}"));
            }
        }
    }

    pub(super) fn export_layers_zip_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("zip")
        } else {
            path.to_path_buf()
        };
        match export_layers_zip(
            &self.doc,
            &self.studio.export_excluded,
            self.studio.export_include_hidden,
            &target,
        ) {
            Ok(entries) => {
                self.studio
                    .readback_mut()
                    .set_export_zip_path(target.display().to_string());
                match crate::mobile::sync_android_saved_file(&target) {
                    Ok(true) => {
                        let name = target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("layers.zip");
                        self.set_status(format!(
                            "Exported {} layer PNG(s) to Android storage ({name})",
                            entries.len()
                        ));
                    }
                    Ok(false) => {
                        self.set_status(format!(
                            "Exported {} layer PNG(s) to {}",
                            entries.len(),
                            target.display()
                        ));
                    }
                    Err(err) => {
                        self.set_status(format!("Exported locally, Android write error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("ZIP layer export error: {err}"));
            }
        }
    }

    pub(super) fn save_psd_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("psd")
        } else {
            path.to_path_buf()
        };
        match export_psd(&self.doc)
            .and_then(|bytes| std::fs::write(&target, bytes).map_err(layer_psd::PsdError::Io))
        {
            Ok(()) => {
                self.studio
                    .readback_mut()
                    .set_psd_path(target.display().to_string());
                match crate::mobile::sync_android_saved_file(&target) {
                    Ok(true) => {
                        let name = target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("artwork.psd");
                        self.set_status(format!("Saved {name} to Android storage"));
                    }
                    Ok(false) => {
                        self.set_status(format!("Saved {}", target.display()));
                    }
                    Err(err) => {
                        self.set_status(format!("Saved locally, Android write error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("Save error: {err}"));
            }
        }
    }

    pub(super) fn load_psd_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        match std::fs::read(path)
            .map_err(layer_psd::PsdError::Io)
            .and_then(|bytes| import_psd(&bytes))
        {
            Ok(loaded) => {
                self.studio
                    .readback_mut()
                    .set_psd_path(path.display().to_string());
                let mut timeline = Timeline::new_clamped(4, 12.0);
                let track_id = timeline.tracks[0].id;
                let _ = timeline.add_cel(track_id, 0, 1, Some(loaded.active_layer));
                self.install_document_state(
                    loaded,
                    timeline,
                    0,
                    BTreeMap::new(),
                    BTreeMap::new(),
                    ctx,
                );
                self.set_status(format!("Loaded {}", path.display()));
            }
            Err(err) => {
                self.set_status(format!("Load error: {err}"));
            }
        }
    }
}
