//! Document frame swapping, transient session cleanup, and canvas background settings.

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
    pub(super) fn new_empty_frame_doc(&self) -> Document {
        let [w, h] = self.studio.readback().document_size();
        let mut doc = Document::new_clamped(w, h);
        // The active document's background is the source of truth for the whole
        // animation; newly created frames inherit it instead of resetting to the
        // default checkerboard.
        doc.background = self.doc.background.clone();
        doc
    }

    /// Copies the active document's background onto every cached frame document
    /// so `.slop` snapshots and frame switches stay consistent (Phase C.2).
    pub(super) fn propagate_background_to_frames(&mut self) {
        let bg = self.doc.background.clone();
        for frame_doc in self.frame_docs.values_mut() {
            frame_doc.background = bg.clone();
        }
    }

    /// Builds the GPU [`CanvasBgParams`] from the active document's background.
    pub(super) fn canvas_bg_params(&self) -> CanvasBgParams {
        let bg = &self.doc.background;
        CanvasBgParams {
            mode: bg.mode(),
            tile_scale: bg.tile_scale(),
            paper_tooth: bg.paper_tooth(),
            tint: bg.tint(),
            tex_size: match bg {
                CanvasBackground::TiledTexture { width, height, .. } => {
                    [*width as f32, *height as f32]
                }
                _ => [1.0, 1.0],
            },
        }
    }

    /// Folds the active document's background into the GPU uniform parameters
    /// and uploads (or clears) its tiled texture. Call after the texture or mode
    /// changes; the params are read back by `update_uniforms` each frame.
    pub(super) fn sync_canvas_background(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let params = self.canvas_bg_params();
        let texture = self.doc.background.texture();
        ctx.paint_gpu
            .set_canvas_background(ctx.device, ctx.queue, params, texture);
    }

    /// Pushes only the background uniform parameters to the GPU (no texture
    /// re-upload). Used for tint / tile-scale / paper-tooth edits where the
    /// texture pixels are unchanged, so slider drags stay cheap.
    pub(super) fn push_canvas_bg_params(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let params = self.canvas_bg_params();
        ctx.paint_gpu.update_canvas_bg_params(params);
    }

    /// Propagates the active background to every frame document and re-syncs the
    /// GPU background uniforms (texture included). Used by mode/texture changes.
    pub(super) fn apply_canvas_background(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.propagate_background_to_frames();
        self.sync_canvas_background(ctx);
    }

    /// Propagates the active background to every frame document and pushes only
    /// the GPU uniform parameters. Used by tint/scale/tooth edits.
    pub(super) fn apply_canvas_bg_params(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.propagate_background_to_frames();
        self.push_canvas_bg_params(ctx);
    }

    pub(super) fn snapshot_frame_docs(&self) -> BTreeMap<u32, Document> {
        let mut docs = self.frame_docs.clone();
        docs.insert(self.active_anim_frame, self.doc.clone());
        docs
    }

    pub(super) fn clear_transient_edit_sessions(&mut self) {
        self.active_brush = None;
        self.active_tool_session = None;
        self.text_session = None;
        self.studio.readback_mut().clear_text_editing();
        self.floating_transform = None;
        self.transform_drag = None;
        self.transform_preview_dirty = false;
        self.select_drag = None;
        self.pending_tool_points.clear();
        self.brush_flush_pending = false;
        self.selection.clear();
    }

    pub(super) fn install_document_state(
        &mut self,
        doc: Document,
        timeline: Timeline,
        active_anim_frame: u32,
        frame_docs: BTreeMap<u32, Document>,
        project_fonts: BTreeMap<u64, Vec<u8>>,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        let doc_w = doc.width.max(1);
        let doc_h = doc.height.max(1);
        self.studio.readback_mut().set_document_size([doc_w, doc_h]);
        self.studio.view.show_home_screen = false;
        self.doc = doc;
        self.timeline = timeline;
        self.active_anim_frame = active_anim_frame;
        self.frame_docs = frame_docs;
        self.frame_histories.clear();
        self.history = StudioHistory::default();
        self.sync_history_memory_budget();
        self.project_fonts = project_fonts;
        self.studio.view.collapsed_groups.clear();
        self.clear_transient_edit_sessions();
        ctx.paint_gpu.clear_gpu_tiles();
        self.apply_canvas_background(ctx);
        self.autosave_dirty = false;
        self.last_autosave_at = Instant::now();
        if self.studio.preferences.auto_fit_on_open {
            self.fit_camera_to_viewport(ctx.viewport);
        }
        self.timelapse.clear();
        if self.timelapse.config.enabled {
            self.timelapse.config.max_dim = self.studio.timelapse_max_dim.clamp(128, 1920);
            self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
            let _ = self.timelapse.capture_document(&self.doc);
        }
        self.sync_timelapse_snapshot();
    }

    /// Switches the canvas background between checkerboard (`0`), solid color
    /// (`1`), and tiled texture (`2`), preserving the current tint, tile scale,
    /// paper tooth, and texture pixels so toggling modes never loses edits.
    pub fn set_canvas_bg_mode(&mut self, mode: u32, ctx: &mut EditorGpuCtx<'_>) {
        let tint = self.doc.background.tint();
        let tile_scale = self.doc.background.tile_scale();
        let paper_tooth = self.doc.background.paper_tooth();
        let (rgba, width, height) = match self.doc.background.texture() {
            Some((pixels, w, h)) => (pixels.to_vec(), w, h),
            None => (vec![255u8; 4], 1, 1), // 1x1 opaque white seed texture
        };
        self.doc.background = match mode {
            1 => CanvasBackground::SolidColor { tint },
            2 => CanvasBackground::TiledTexture {
                rgba,
                width,
                height,
                tile_scale,
                tint,
                paper_tooth,
            }
            .sanitized(),
            _ => CanvasBackground::TransparentCheckerboard,
        };
        self.apply_canvas_background(ctx);
        let name = match mode {
            1 => "solid color",
            2 => "tiled texture",
            _ => "transparent checkerboard",
        };
        self.set_status(format!("Canvas background: {name}"));
    }

    /// Sets the linear-RGBA tint used by the solid and tiled background modes.
    pub fn set_canvas_bg_tint(&mut self, tint: [f32; 4], ctx: &mut EditorGpuCtx<'_>) {
        match &mut self.doc.background {
            CanvasBackground::SolidColor { tint: t } => *t = tint,
            CanvasBackground::TiledTexture { tint: t, .. } => *t = tint,
            CanvasBackground::TransparentCheckerboard => {}
        }
        self.apply_canvas_bg_params(ctx);
    }

    /// Sets how many canvas pixels one tiled-texture repeat covers (clamped >= 1).
    pub fn set_canvas_bg_tile_scale(&mut self, scale: f32, ctx: &mut EditorGpuCtx<'_>) {
        if let CanvasBackground::TiledTexture { tile_scale, .. } = &mut self.doc.background {
            *tile_scale = scale.max(1.0);
        }
        self.apply_canvas_bg_params(ctx);
    }

    /// Sets the height-map impasto strength `[0.0, MAX_PAPER_TOOTH]` solved from
    /// background texture values for the tiled background mode.
    pub fn set_canvas_bg_paper_tooth(&mut self, tooth: f32, ctx: &mut EditorGpuCtx<'_>) {
        if let CanvasBackground::TiledTexture { paper_tooth, .. } = &mut self.doc.background {
            *paper_tooth = tooth.clamp(0.0, paint_core::MAX_PAPER_TOOTH);
        }
        self.apply_canvas_bg_params(ctx);
    }

    /// Loads an image file (PNG/JPEG/WebP/BMP) as the tiled canvas background
    /// texture, preserving any existing tile scale / tint / tooth settings.
    pub fn load_canvas_bg_texture_path(
        &mut self,
        path: &std::path::Path,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        let cap = self.studio.max_gpu_tex_dim.clamp(256, 4096);
        match decode_image_file_rgba(path, [cap, cap]) {
            Ok(img) => {
                let (tile_scale, tint, paper_tooth) = match &self.doc.background {
                    CanvasBackground::TiledTexture {
                        tile_scale,
                        tint,
                        paper_tooth,
                        ..
                    } => (*tile_scale, *tint, *paper_tooth),
                    _ => (256.0, [1.0, 1.0, 1.0, 1.0], 0.6),
                };
                self.doc.background = CanvasBackground::TiledTexture {
                    rgba: img.srgb,
                    width: img.width,
                    height: img.height,
                    tile_scale,
                    tint,
                    paper_tooth,
                }
                .sanitized();
                self.apply_canvas_background(ctx);
                self.set_status(format!(
                    "Canvas background texture {}x{} loaded from {}",
                    img.width,
                    img.height,
                    path.display()
                ));
            }
            Err(err) => {
                self.set_status(format!("Canvas background texture error: {err}"));
            }
        }
    }
}
