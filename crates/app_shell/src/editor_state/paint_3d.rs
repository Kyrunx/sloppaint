//! 3D mesh loading, `.3dslop` persistence, and 3D render/turntable exports.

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
    pub(super) fn load_model_3d_path(
        &mut self,
        path: &std::path::Path,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        match load_mesh_file(path) {
            Ok(mut loaded) => {
                if self.studio.auto_ao_on_load {
                    loaded.compute_ambient_occlusion(self.studio.ao_quality_samples);
                }
                self.set_status(format!(
                    "Loaded 3D model \"{}\" ({} tris, {} parts, {} blendshapes, {} joints)",
                    loaded.name,
                    loaded.indices.len() / 3,
                    loaded.parts.len(),
                    loaded.blendshapes.len(),
                    loaded.skeleton.joints.len()
                ));
                self.mesh_3d = loaded;
                self.studio.selected_joint_idx = 0;
                self.studio.camera_3d.enabled = true;
                self.studio.camera_3d.target = [0.0, 0.5, 0.0];
                if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                    ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
                }
            }
            Err(err) => {
                self.set_status(format!("3D import error: {err}"));
            }
        }
    }

    pub(super) fn new_3dslop_from_model_path(
        &mut self,
        path: &std::path::Path,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        match load_mesh_file(path) {
            Ok(loaded) => {
                let src = path.display().to_string();
                self.create_new_3dslop_from_mesh(loaded, &src, ctx);
            }
            Err(err) => {
                self.set_status(format!("3D model load error: {err}"));
            }
        }
    }

    pub(super) fn create_new_3dslop_from_mesh(
        &mut self,
        mut mesh: Mesh3D,
        source_label: &str,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        mesh.ensure_valid_uvs();
        if self.studio.auto_ao_on_load && mesh.vertex_ao.is_empty() {
            mesh.compute_ambient_occlusion(self.studio.ao_quality_samples);
        }
        let sz = self
            .studio
            .tex_paint_size_preset
            .clamp(256, self.studio.max_gpu_tex_dim.clamp(256, 4096));
        // Both constructors only fail on zero/invalid dimensions and `sz` is
        // clamped to >= 256, so failure is unreachable in practice; surface it
        // as a typed status message instead of panicking.
        let Ok(doc) = Document::new(sz.max(1), sz.max(1)) else {
            self.set_status("3D texture canvas could not be created".to_string());
            return;
        };
        let Ok(timeline) = Timeline::new(1, 12.0) else {
            self.set_status("3D texture timeline could not be created".to_string());
            return;
        };
        self.install_document_state(doc, timeline, 0, BTreeMap::new(), BTreeMap::new(), ctx);

        self.mesh_3d = mesh;
        self.model_3d_source = source_label.to_string();
        self.studio.studio_mode = StudioMode::TexturePaint3D;
        self.studio.tex_paint_show_uv_2d = false;
        self.studio.view.show_timeline_bar = false;
        self.studio.view.show_rulers_3d_window = false;
        self.studio.camera_3d.enabled = true;
        self.studio.camera_3d.frame_mesh(&self.mesh_3d);

        if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
            ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
            ref_3d.ensure_paint_texture(ctx.device, ctx.queue, sz, sz);
            ref_3d.clear_paint_texture(ctx.queue);
        }
        self.recomposite_tiles(None, ctx);
        self.set_status(format!(
            "3D Texture Paint: \"{}\" ({} tris, {}x{} UV canvas)",
            self.mesh_3d.name,
            self.mesh_3d.indices.len() / 3,
            sz,
            sz
        ));
    }

    pub(super) fn save_3dslop_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("3dslop")
        } else {
            path.to_path_buf()
        };
        let proj = Slop3dProject {
            tex_width: self.doc.width,
            tex_height: self.doc.height,
            model_source: self.model_3d_source.clone(),
            mesh: self.mesh_3d.clone(),
            camera: self.studio.camera_3d,
            document: self.doc.clone(),
        };
        match save_slop3d_project(&proj, &target) {
            Ok(()) => {
                let s = target.display().to_string();
                self.studio.readback_mut().set_slop3d_path(s.clone());
                self.studio.record_recent_3dslop(&s);
                save_recent_3dslop_files(self.studio.readback().recent_3dslop_files());
                match crate::mobile::sync_android_saved_file(&target) {
                    Ok(true) => {
                        self.set_status("Saved .3dslop to Android storage".to_string());
                    }
                    Ok(false) => {
                        self.set_status(format!("Saved .3dslop project {}", target.display()));
                    }
                    Err(err) => {
                        self.set_status(format!(
                            ".3dslop saved locally, Android sync error: {err}"
                        ));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("Save .3dslop error: {err}"));
            }
        }
    }

    pub(super) fn load_3dslop_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        match load_slop3d_project(path) {
            Ok(mut proj) => {
                let s = path.display().to_string();
                self.studio.readback_mut().set_slop3d_path(s.clone());
                self.studio.record_recent_3dslop(&s);
                save_recent_3dslop_files(self.studio.readback().recent_3dslop_files());
                if self.studio.auto_ao_on_load && proj.mesh.vertex_ao.is_empty() {
                    proj.mesh
                        .compute_ambient_occlusion(self.studio.ao_quality_samples);
                }
                self.mesh_3d = proj.mesh;
                self.model_3d_source = proj.model_source;
                let timeline = Timeline::first_frame();
                self.install_document_state(
                    proj.document,
                    timeline,
                    0,
                    BTreeMap::new(),
                    BTreeMap::new(),
                    ctx,
                );

                self.studio
                    .readback_mut()
                    .set_document_size([proj.tex_width, proj.tex_height]);
                self.studio.camera_3d = proj.camera;
                self.studio.studio_mode = StudioMode::TexturePaint3D;
                self.studio.tex_paint_show_uv_2d = false;
                self.studio.view.show_timeline_bar = false;
                self.studio.view.show_rulers_3d_window = false;

                if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                    ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
                }
                if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                    ref_3d.ensure_paint_texture(
                        ctx.device,
                        ctx.queue,
                        proj.tex_width,
                        proj.tex_height,
                    );
                    ref_3d.clear_paint_texture(ctx.queue);
                }
                self.recomposite_tiles(None, ctx);
                self.set_status(format!(
                    "Opened .3dslop \"{}\" ({}x{})",
                    self.mesh_3d.name, proj.tex_width, proj.tex_height
                ));
            }
            Err(err) => {
                self.set_status(format!("Open .3dslop error: {err}"));
            }
        }
    }

    pub(super) fn save_3d_render_png_path(&mut self, path: &std::path::Path) {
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
        let tex = self.doc.flatten_srgb_u8();
        let out_sz = self.studio.turntable_size.clamp(128, 2048);
        let frame = render_mesh_to_rgba(
            &self.mesh_3d,
            &self.studio.camera_3d,
            &tex,
            self.doc.width,
            self.doc.height,
            out_sz,
            out_sz,
        );
        match encode_rgba8_png(out_sz, out_sz, &frame)
            .map_err(|e| e.to_string())
            .and_then(|bytes| std::fs::write(&target, bytes).map_err(|e| e.to_string()))
        {
            Ok(()) => {
                self.studio
                    .readback_mut()
                    .set_png_path(target.display().to_string());
                match crate::mobile::sync_android_saved_file(&target) {
                    Ok(true) => {
                        self.set_status("Exported 3D render PNG to Android storage".to_string());
                    }
                    Ok(false) => {
                        self.set_status(format!("Exported 3D render PNG {}", target.display()));
                    }
                    Err(err) => {
                        self.set_status(format!("3D PNG saved locally, Android sync error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("3D PNG export error: {err}"));
            }
        }
    }

    pub(super) fn save_3d_turntable_gif_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("gif")
        } else {
            path.to_path_buf()
        };
        let tex = self.doc.flatten_srgb_u8();
        let sz = self.studio.turntable_size.clamp(128, 1024);
        let n_frames = self.studio.turntable_frames.clamp(8, 72);
        let frames = render_turntable_frames(
            &self.mesh_3d,
            &self.studio.camera_3d,
            &tex,
            self.doc.width,
            self.doc.height,
            sz,
            sz,
            n_frames,
        );
        match export_3d_turntable_gif(&frames, sz, sz, self.studio.turntable_fps, &target) {
            Ok(()) => {
                self.studio
                    .readback_mut()
                    .set_gif_path(target.display().to_string());
                match crate::mobile::sync_android_saved_file(&target) {
                    Ok(true) => {
                        self.set_status(format!(
                            "Exported {n_frames}-frame 3D GIF to Android storage"
                        ));
                    }
                    Ok(false) => {
                        self.set_status(format!(
                            "Exported {n_frames}-frame 3D turntable GIF {}",
                            target.display()
                        ));
                    }
                    Err(err) => {
                        self.set_status(format!("GIF saved locally, Android sync error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("3D GIF export error: {err}"));
            }
        }
    }

    pub(super) fn export_3d_png_sequence_now(&mut self) {
        let dir = std::path::PathBuf::from(&self.studio.anim_export_dir);
        let stem = self.studio.anim_export_stem.trim();
        let prefix = if stem.is_empty() { "turntable" } else { stem };
        let tex = self.doc.flatten_srgb_u8();
        let sz = self.studio.turntable_size.clamp(128, 2048);
        let n_frames = self.studio.turntable_frames.clamp(8, 72);
        let frames = render_turntable_frames(
            &self.mesh_3d,
            &self.studio.camera_3d,
            &tex,
            self.doc.width,
            self.doc.height,
            sz,
            sz,
            n_frames,
        );
        match export_3d_png_sequence(&frames, sz, sz, &dir, prefix) {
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
                        "3D PNG sequence saved locally ({} files), Android sync error: {err}",
                        paths.len()
                    )
                } else if synced > 0 {
                    format!("Exported {synced} 3D turntable PNG(s) to selected Android folder")
                } else {
                    format!(
                        "Exported {} 3D turntable PNG(s) to {}",
                        paths.len(),
                        dir.display()
                    )
                });
            }
            Err(err) => {
                self.set_status(format!("3D PNG sequence error: {err}"));
            }
        }
    }
}
