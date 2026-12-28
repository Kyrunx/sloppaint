//! Pointer/stylus stroke lifecycle, camera controls, undo/redo, overlay, and UI action dispatch.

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

use super::collab::tool_kind_to_wire;
use super::*;

impl EditorState {
    pub fn begin_stroke(
        &mut self,
        screen_pos: [f32; 2],
        pressure: f32,
        timestamp_ms: u64,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        self.begin_stroke_with_tilt(screen_pos, pressure, [0.0, 0.0], timestamp_ms, ctx);
    }

    /// Returns `true` when painting directly onto the 3D mesh surface (`.3dslop` mode in 3D view).
    #[must_use]
    pub fn is_3d_paint_viewport_active(&self) -> bool {
        self.studio.studio_mode == StudioMode::TexturePaint3D && !self.studio.tex_paint_show_uv_2d
    }

    /// Orbits or pans the 3D viewport camera (`pan = false` -> orbit, `pan = true` -> screen pan).
    pub fn orbit_or_pan_3d(&mut self, dx: f32, dy: f32, pan: bool) {
        if self.is_modal_open() || !self.is_3d_paint_viewport_active() {
            return;
        }
        if pan {
            self.studio.camera_3d.pan_screen(dx, dy);
        } else {
            self.studio.camera_3d.orbit_by(dx, dy);
        }
    }

    /// Zooms the 3D texture-painting camera by multiplicative factor.
    pub fn zoom_3d(&mut self, factor: f32) {
        if self.is_modal_open() || !self.is_3d_paint_viewport_active() {
            return;
        }
        self.studio.camera_3d.zoom_by(factor);
    }

    pub(super) fn resolve_canvas_pos(
        &self,
        screen_pos: [f32; 2],
        ctx: &EditorGpuCtx<'_>,
    ) -> Option<Vec2> {
        if self.is_3d_paint_viewport_active() {
            let hit = self.mesh_3d.raycast_screen_to_uv(
                screen_pos,
                [ctx.viewport[0].max(1) as f32, ctx.viewport[1].max(1) as f32],
                &self.studio.camera_3d,
            )?;
            let [doc_w, doc_h] = self.studio.readback().document_size();
            let u = hit.uv[0].rem_euclid(1.0);
            let v = 1.0 - hit.uv[1].rem_euclid(1.0);
            Some(Vec2::new(
                (u * doc_w as f32).clamp(0.0, (doc_w.saturating_sub(1)) as f32),
                (v * doc_h as f32).clamp(0.0, (doc_h.saturating_sub(1)) as f32),
            ))
        } else {
            Some(self.camera.screen_to_canvas(screen_pos[0], screen_pos[1]))
        }
    }

    /// Begins a stylus/touch interaction supplying normalized tilt axes (`[-1.0, 1.0]`).
    pub fn begin_stroke_with_tilt(
        &mut self,
        screen_pos: [f32; 2],
        pressure: f32,
        tilt: [f32; 2],
        timestamp_ms: u64,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        if self.is_modal_open() {
            return;
        }
        self.cursor_screen_pos = Some(screen_pos);
        let Some(canvas_pos) = self.resolve_canvas_pos(screen_pos, ctx) else {
            self.last_3d_uv_pos = None;
            return;
        };
        if self.is_3d_paint_viewport_active() {
            self.last_3d_uv_pos = Some(canvas_pos);
        }
        if !can_draw_at_canvas_pos(
            self.studio.readback().document_size(),
            canvas_pos,
            self.studio.readback().active_tool(),
        ) {
            return;
        }
        let active_tool = self.studio.readback().active_tool();
        if self.collab.is_connected() {
            self.collab.send_presence(
                [canvas_pos.x, canvas_pos.y],
                self.active_anim_frame,
                tool_kind_to_wire(active_tool),
                self.doc.active_layer.0,
            );
            if active_tool != ToolKind::Select
                && active_tool != ToolKind::Eyedropper
                && !self.collab.can_edit_layer(self.doc.active_layer)
            {
                self.set_status(
                    "Layer is owned by another artist — select one of your layers".to_string(),
                );
                return;
            }
        }
        self.snap_lock = SnapStrokeLock {
            anchor: Some(canvas_pos),
            locked_dir: None,
        };

        if self.studio.readback().active_tool() == ToolKind::Select {
            self.select_drag = Some(SelectDrag {
                start: canvas_pos,
                curr: canvas_pos,
                points: vec![canvas_pos],
            });
            return;
        }

        if self.studio.readback().active_tool() == ToolKind::Transform {
            if self.floating_transform.is_none() {
                self.begin_transform_session();
            }
            if let Some((_, ft)) = &self.floating_transform {
                self.transform_drag = Some(begin_transform_drag(
                    ft,
                    &self.camera,
                    screen_pos,
                    canvas_pos,
                    self.last_ppp,
                ));
            }
            return;
        }

        let active_id = self.doc.active_layer;
        let Some(layer) = self.doc.find_layer(active_id) else {
            return;
        };
        if !matches!(layer.kind, LayerKind::Raster(_)) || !layer.visible {
            self.set_status("Select a visible raster layer to use this tool.".to_string());
            return;
        }
        let alpha_lock = layer.alpha_lock;

        if self.studio.readback().active_tool() == ToolKind::Brush {
            let picked = self.studio.picker.picked_color();
            let mut reservoir = BrushReservoir::new();
            reservoir.load([picked.r, picked.g, picked.b, picked.a], 1.0);
            let clamped_pressure = pressure.clamp(0.05, 1.0);
            let mut engine = StrokeEngine::new();
            engine.push_point(StylusPoint {
                pos: canvas_pos,
                pressure: clamped_pressure,
                tilt: Vec2::new(tilt[0], tilt[1]),
                timestamp_ms,
            });
            let canvas_per_screen_px = if self.is_3d_paint_viewport_active() {
                1.0
            } else {
                1.0 / self.camera.zoom.max(0.05)
            };
            let stabilizer = StrokeStabilizer::new(
                canvas_pos,
                self.studio.brush_dynamics.smoothing_mode,
                self.studio.brush_dynamics.stabilization,
                canvas_per_screen_px,
            );
            self.active_brush = Some(ActiveBrushStroke {
                alpha_lock,
                engine,
                reservoir,
                stabilizer,
                last_pressure: clamped_pressure,
                last_tilt: tilt,
                last_timestamp_ms: timestamp_ms,
                expansion: {
                    let mut st = DabExpansionState::new(
                        (timestamp_ms as u32)
                            ^ (self.studio.readback().total_strokes() as u32)
                                .wrapping_mul(2_654_435_761),
                    );
                    st.tilt = tilt;
                    st
                },
                tx: EditTransaction::new("Brush", active_id),
            });
            self.flush_stroke_dabs(false, ctx);
            return;
        }

        // All other `tools_engine` tools (Eraser, Smudge, Blur, Liquify, LassoFill, Eyedropper, BucketFill).
        let picked = self.studio.picker.picked_color();
        let mut params = self.studio.tool_params;
        params.alpha_lock = alpha_lock;
        let doc_size = self.studio.readback().document_size();
        let tool = self.studio.readback().active_tool();

        if let Some(layer) = self.doc.find_layer_mut(active_id)
            && let LayerKind::Raster(grid) = &mut layer.kind
        {
            let session = ToolSession::begin(
                tool,
                params,
                doc_size,
                [picked.r, picked.g, picked.b, picked.a],
                active_id.0,
                canvas_pos,
                grid,
            );
            let touched: Vec<TileCoord> = grid.dirty_tiles();
            self.active_tool_session = Some((active_id, session));
            if !touched.is_empty() {
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
    }

    /// Advances an active tool drag at `screen_pos`.
    pub fn move_stroke(
        &mut self,
        screen_pos: [f32; 2],
        pressure: f32,
        timestamp_ms: u64,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        self.move_stroke_with_tilt(screen_pos, pressure, [0.0, 0.0], timestamp_ms, ctx);
    }

    /// Advances an active stylus/touch drag supplying normalized tilt axes.
    pub fn move_stroke_with_tilt(
        &mut self,
        screen_pos: [f32; 2],
        pressure: f32,
        tilt: [f32; 2],
        timestamp_ms: u64,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        if self.is_modal_open() {
            return;
        }
        self.cursor_screen_pos = Some(screen_pos);
        let Some(canvas_pos) = self.resolve_canvas_pos(screen_pos, ctx) else {
            if self.is_3d_paint_viewport_active()
                && (self.active_brush.is_some() || self.active_tool_session.is_some())
            {
                self.end_stroke(ctx);
            }
            self.last_3d_uv_pos = None;
            return;
        };
        if self.is_3d_paint_viewport_active() {
            let seam_jump = (self.studio.readback().document_size()[0]
                .max(self.studio.readback().document_size()[1])
                as f32
                * 0.22)
                .max(48.0);
            if let Some(prev_uv) = self.last_3d_uv_pos
                && prev_uv.distance(canvas_pos) > seam_jump
            {
                if self.active_brush.is_some() || self.active_tool_session.is_some() {
                    self.end_stroke(ctx);
                }
                self.last_3d_uv_pos = Some(canvas_pos);
                self.begin_stroke_with_tilt(screen_pos, pressure, tilt, timestamp_ms, ctx);
                return;
            }
            if self.active_brush.is_none() && self.active_tool_session.is_none() {
                self.last_3d_uv_pos = Some(canvas_pos);
                self.begin_stroke_with_tilt(screen_pos, pressure, tilt, timestamp_ms, ctx);
                return;
            }
            self.last_3d_uv_pos = Some(canvas_pos);
        }

        if self.collab.is_connected() {
            self.collab.send_presence(
                [canvas_pos.x, canvas_pos.y],
                self.active_anim_frame,
                tool_kind_to_wire(self.studio.readback().active_tool()),
                self.doc.active_layer.0,
            );
        }

        if let Some(drag) = &mut self.select_drag {
            drag.curr = canvas_pos;
            if drag
                .points
                .last()
                .is_none_or(|p| p.distance_squared(canvas_pos) >= 4.0)
            {
                drag.points.push(canvas_pos);
            }
            return;
        }

        if let (Some(drag), Some((_layer_id, ft))) =
            (&mut self.transform_drag, &mut self.floating_transform)
        {
            update_transform_drag(drag, ft, canvas_pos);
            self.transform_preview_dirty = true;
            return;
        }

        if let Some(stroke) = &mut self.active_brush {
            let anchor = self.snap_lock.anchor.unwrap_or(stroke.stabilizer.anchor());
            let snapped =
                self.studio
                    .ruler
                    .snap_stroke_point(anchor, canvas_pos, &mut self.snap_lock);
            let clamped_pressure = pressure.clamp(0.05, 1.0);
            stroke.last_pressure = clamped_pressure;
            stroke.last_tilt = tilt;
            stroke.last_timestamp_ms = timestamp_ms;
            stroke.expansion.tilt = tilt;
            let stabilized_pts = stroke.stabilizer.update(snapped);
            if stabilized_pts.is_empty() {
                return;
            }
            for pos in stabilized_pts {
                stroke.engine.push_point(StylusPoint {
                    pos,
                    pressure: clamped_pressure,
                    tilt: Vec2::new(tilt[0], tilt[1]),
                    timestamp_ms,
                });
            }
            // Coalesce high-frequency touch/stylus move events into one GPU submit per frame.
            self.brush_flush_pending = true;
            return;
        }

        if self.active_tool_session.is_some() {
            let anchor = self.snap_lock.anchor.unwrap_or(canvas_pos);
            let target_pos =
                self.studio
                    .ruler
                    .snap_stroke_point(anchor, canvas_pos, &mut self.snap_lock);
            let push = match self.studio.readback().active_tool() {
                ToolKind::LassoFill => self
                    .pending_tool_points
                    .last()
                    .is_none_or(|p| p.distance_squared(target_pos) >= 9.0),
                _ => self
                    .pending_tool_points
                    .last()
                    .is_none_or(|p| p.distance_squared(target_pos) >= 6.25),
            };
            if push {
                self.pending_tool_points.push(target_pos);
            }
        }
    }

    /// Coalesces and executes queued high-frequency drag updates once per frame.
    pub fn flush_pending_interactive_work(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if self.brush_flush_pending {
            self.brush_flush_pending = false;
            self.flush_stroke_dabs(false, ctx);
        }
        if !self.pending_tool_points.is_empty() {
            let points = std::mem::take(&mut self.pending_tool_points);
            if let Some((layer_id, session)) = &mut self.active_tool_session {
                let mut touched_set = HashSet::new();
                if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                    && let LayerKind::Raster(grid) = &mut layer.kind
                {
                    for pt in points {
                        for c in session.move_to(pt, grid) {
                            touched_set.insert(c);
                        }
                    }
                }
                if !touched_set.is_empty() {
                    let touched: Vec<TileCoord> = touched_set.into_iter().collect();
                    self.recomposite_tiles(Some(&touched), ctx);
                }
            }
        }

        if self.transform_preview_dirty {
            self.transform_preview_dirty = false;
            if let Some((layer_id, ft)) = &mut self.floating_transform {
                let touched = if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                    && let LayerKind::Raster(grid) = &mut layer.kind
                {
                    ft.preview_into(grid)
                } else {
                    Vec::new()
                };
                if !touched.is_empty() {
                    self.recomposite_tiles(Some(&touched), ctx);
                }
            }
        }
    }

    /// Finishes the active stroke/tool/selection drag and commits undo history.
    pub fn end_stroke(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.flush_pending_interactive_work(ctx);

        if let Some(drag) = self.select_drag.take() {
            self.commit_select_drag(drag);
            return;
        }

        if self.transform_drag.take().is_some() {
            return;
        }

        if let Some(stroke) = &mut self.active_brush {
            self.brush_flush_pending = false;
            let tail = stroke.stabilizer.finish();
            let pressure = stroke.last_pressure;
            let tilt = stroke.last_tilt;
            let ts = stroke.last_timestamp_ms;
            for pos in tail {
                stroke.engine.push_point(StylusPoint {
                    pos,
                    pressure,
                    tilt: Vec2::new(tilt[0], tilt[1]),
                    timestamp_ms: ts,
                });
            }
            self.flush_stroke_dabs(true, ctx);
            if let Some(stroke) = self.active_brush.take() {
                let stroke_layer = stroke.tx.layer_id;
                let stroke_coords: Vec<TileCoord> =
                    stroke.tx.touched_tiles.iter().copied().collect();
                let mut target = recomposite_target!(self, ctx);
                match commit_brush_stroke_on_target(stroke, &mut target, &mut self.history) {
                    Ok(side) => {
                        if side.stroked {
                            self.studio.readback_mut().bump_total_strokes();
                        }
                        if side.mutated {
                            self.autosave_dirty = true;
                            self.broadcast_layer_tiles(stroke_layer, &stroke_coords);
                            self.maybe_capture_timelapse();
                        }
                    }
                    Err(err) => {
                        self.set_status(format!("Brush readback failed (undo skipped): {err}"));
                    }
                }
            }
            return;
        }

        if let Some((layer_id, session)) = self.active_tool_session.take() {
            let mut target = recomposite_target!(self, ctx);
            let outcome = commit_tool_session_and_recomposite(
                layer_id,
                session,
                &mut target,
                &mut self.history,
            );
            if let Some(picked) = outcome.picked_color {
                self.studio.picker.primary = picked;
                self.studio.picker.set_bridge_t(0.0);
                self.set_status("Picked color into Primary swatch.".to_string());
            }
            if outcome.stroked {
                self.studio.readback_mut().bump_total_strokes();
            }
            if outcome.mutated {
                self.autosave_dirty = true;
                self.broadcast_layer_tiles(layer_id, &outcome.touched_tiles);
                self.maybe_capture_timelapse();
            }
        }
    }

    pub(super) fn commit_select_drag(&mut self, drag: SelectDrag) {
        let opts = self.studio.select_options;
        let mut new_mask = match opts.shape {
            SelectShape::Rect => SelectionMask::from_rect(drag.start, drag.curr),
            SelectShape::Ellipse => {
                SelectionMask::from_ellipse(drag.start, drag.curr, opts.anti_alias)
            }
            SelectShape::Lasso => SelectionMask::from_polygon(&drag.points, opts.anti_alias),
            SelectShape::MagicWand => {
                let seed = (drag.curr.x.floor() as i32, drag.curr.y.floor() as i32);
                if let Some(layer) = self.doc.find_layer(self.doc.active_layer)
                    && let LayerKind::Raster(grid) = &layer.kind
                {
                    SelectionMask::from_magic_wand(
                        grid,
                        seed,
                        self.doc.width,
                        self.doc.height,
                        opts.wand_tolerance,
                    )
                } else {
                    SelectionMask::empty()
                }
            }
        };
        if opts.feather_px > 0.0 {
            new_mask.feather(opts.feather_px);
        }
        self.selection.combine(&new_mask, opts.op);
    }

    pub(super) fn flush_stroke_dabs(&mut self, include_tail: bool, ctx: &mut EditorGpuCtx<'_>) {
        let dab_t0 = Instant::now();
        let Some(stroke) = &mut self.active_brush else {
            return;
        };
        let params = &self.studio.brush;
        let dyn_cfg = dab_dynamics_from_brush(&self.studio.brush_dynamics);
        let dyn_render = &self.studio.brush_dynamics;
        let secondary = self.studio.picker.secondary;
        let layer_id = stroke.tx.layer_id;
        let alpha_lock = stroke.alpha_lock;

        let expanded = {
            let grid_ref = self.doc.find_layer(layer_id).and_then(|l| match &l.kind {
                LayerKind::Raster(g) => Some(g),
                LayerKind::Group { .. } | LayerKind::Adjustment(_) => None,
            });
            expand_dabs(
                &stroke.engine,
                params,
                &dyn_cfg,
                &mut stroke.reservoir,
                [secondary.r, secondary.g, secondary.b],
                grid_ref,
                include_tail,
                &mut stroke.expansion,
                |pos| self.studio.ruler.transform_symmetry_points(pos),
            )
        };
        if expanded.dabs.is_empty() {
            return;
        }

        // Snapshot pre-stroke tiles in HistoryBuilder before GPU writes/readback.
        let candidate_tiles = TileGrid::touched_tiles(&expanded.dabs);
        let render_opts = DabRenderOptions {
            alpha_lock,
            anti_alias: dyn_render.anti_alias,
            grain_moving: dyn_render.grain_moving,
            grain_invert: dyn_render.grain_invert,
            grain_scale: dyn_render.grain_scale,
            grain_depth: dyn_render.grain_depth,
            grain_contrast: dyn_render.grain_contrast,
            wet_edges: dyn_render.wet_edges,
        };
        let touched = if let Some(layer) = self.doc.find_layer_mut(layer_id)
            && let LayerKind::Raster(grid) = &mut layer.kind
        {
            stroke.tx.snapshot(grid, &candidate_tiles);
            ctx.paint_gpu.dispatch_dabs_on_layer_full(
                ctx.device,
                ctx.queue,
                grid,
                layer_id,
                render_opts,
                &expanded.shapes,
                &expanded.dabs,
            )
        } else {
            Vec::new()
        };

        stroke.tx.record_touched(&touched);
        self.profiler
            .add_dab_ms(dab_t0.elapsed().as_secs_f32() * 1000.0);
        if !touched.is_empty() {
            self.recomposite_tiles(Some(&touched), ctx);
        }
    }

    /// Cancels an in-progress tentative touch stroke cleanly (e.g. when multi-finger gesture starts).
    ///
    /// Pixels already applied by an aborted session (BucketFill paints at pointer-down;
    /// Eraser/Smudge/Blur/Liquify dabs during moves; brush dabs) are rolled back
    /// directly so the `UndoStack` stays untouched — a cancelled stroke leaves no
    /// history entry and no painted residue.
    pub fn cancel_stroke(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.select_drag = None;
        self.transform_drag = None;
        self.pending_tool_points.clear();
        self.brush_flush_pending = false;
        if let Some((layer_id, session)) = self.active_tool_session.take()
            // LassoFill only mutates the grid inside `end()` and Eyedropper/Select/
            // Transform never mutate, so dropping those sessions needs no rollback.
            && !matches!(
                session.tool,
                ToolKind::LassoFill | ToolKind::Eyedropper | ToolKind::Select | ToolKind::Transform
            )
            && let Some(grid) = self.raster_grid_mut(layer_id)
        {
            let commit = session.end(grid);
            if let Some(entry) = commit.history_entry {
                let touched = tools_engine::HistoryStack::apply_entry(grid, &entry, true);
                let mut target = recomposite_target!(self, ctx);
                recomposite_touched_on_target(&mut target, &touched);
            }
        }
        if let Some(stroke) = self.active_brush.take() {
            let mut target = recomposite_target!(self, ctx);
            stroke.tx.cancel_on_target(&mut target);
        }
    }

    /// Undoes the latest canvas edit (`Ctrl+Z`).
    pub fn undo(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if self.floating_transform.is_some() {
            self.cancel_transform_session(ctx);
            return;
        }
        let active_id = self.doc.active_layer;
        let mut target = recomposite_target!(self, ctx);
        if let Some(outcome) =
            apply_history_dispatch_on_target(&mut target, &mut self.history, true)
        {
            self.autosave_dirty = true;
            if !outcome.recomposite_all {
                self.broadcast_layer_tiles(active_id, &outcome.touched_tiles);
            }
            self.maybe_capture_timelapse();
        }
    }

    /// Redoes the latest undone edit (`Ctrl+Y`).
    pub fn redo(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let active_id = self.doc.active_layer;
        let mut target = recomposite_target!(self, ctx);
        if let Some(outcome) =
            apply_history_dispatch_on_target(&mut target, &mut self.history, false)
        {
            self.autosave_dirty = true;
            if !outcome.recomposite_all {
                self.broadcast_layer_tiles(active_id, &outcome.touched_tiles);
            }
            self.maybe_capture_timelapse();
        }
    }

    pub fn handle_escape(&mut self, ctx: &mut EditorGpuCtx<'_>) -> bool {
        if self.text_session.is_some() {
            self.cancel_text_session(ctx);
            return true;
        }
        if self.studio.view.file_browser.take().is_some() {
            return true;
        }
        if self.studio.view.layer_context_menu.take().is_some()
            || self.studio.view.layer_rename_target.take().is_some()
            || self.studio.palettes.context_menu.take().is_some()
        {
            return true;
        }
        if self.studio.view.show_export_menu {
            self.studio.view.show_export_menu = false;
            return true;
        }
        if self.studio.view.show_shortcuts_help {
            self.studio.view.show_shortcuts_help = false;
            return true;
        }
        if self.studio.view.show_preferences_window {
            self.studio.view.show_preferences_window = false;
            return true;
        }
        if self.studio.view.show_adjustments_window {
            self.studio.view.show_adjustments_window = false;
            return true;
        }
        if self.studio.view.show_timelapse_window {
            self.studio.view.show_timelapse_window = false;
            return true;
        }
        if self.studio.view.show_brush_editor {
            self.studio.view.show_brush_editor = false;
            return true;
        }
        if self.floating_transform.is_some() {
            self.cancel_transform_session(ctx);
            return true;
        }
        if !self.selection.is_empty() {
            self.selection.clear();
            return true;
        }
        false
    }

    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        if self.is_modal_open() {
            return;
        }
        self.camera.pan[0] += dx;
        self.camera.pan[1] += dy;
    }

    /// Zooms the canvas camera around `(screen_x, screen_y)`.
    pub fn zoom_at(&mut self, screen_x: f32, screen_y: f32, factor: f32) {
        if self.is_modal_open() {
            return;
        }
        self.camera.zoom_at(screen_x, screen_y, factor);
    }

    /// Rotates the canvas viewport around `(screen_x, screen_y)`.
    pub fn rotate_at(&mut self, screen_x: f32, screen_y: f32, delta_rad: f32) {
        if self.is_modal_open() {
            return;
        }
        self.camera.rotate_at(screen_x, screen_y, delta_rad);
    }

    /// Sets the bottom/status feedback banner message through [`ToastChannel`].
    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.studio.readback_mut().toast_mut().set(msg);
    }

    pub fn build_overlay(&self) -> CanvasOverlay {
        let to_screen = |c: Vec2| self.camera.canvas_to_screen(c);

        let mut lasso_screen_pts = Vec::new();
        let mut select_rect_screen = None;
        let mut select_is_ellipse = false;

        if let Some((_, session)) = &self.active_tool_session {
            lasso_screen_pts = session
                .lasso_preview()
                .iter()
                .copied()
                .map(to_screen)
                .collect();
        } else if let Some(drag) = &self.select_drag {
            match self.studio.select_options.shape {
                SelectShape::Rect => {
                    select_rect_screen = Some((to_screen(drag.start), to_screen(drag.curr)));
                }
                SelectShape::Ellipse => {
                    select_rect_screen = Some((to_screen(drag.start), to_screen(drag.curr)));
                    select_is_ellipse = true;
                }
                SelectShape::Lasso => {
                    lasso_screen_pts = drag.points.iter().copied().map(to_screen).collect();
                }
                SelectShape::MagicWand => {}
            }
        }

        let selection_bounds_screen = self.selection.bounds().map(|[x0, y0, x1, y1]| {
            (
                to_screen(Vec2::new(x0 as f32, y0 as f32)),
                to_screen(Vec2::new(x1 as f32, y1 as f32)),
            )
        });

        let (
            transform_corners_screen,
            transform_rotate_handle_screen,
            transform_active,
            transform_translate,
            transform_scale,
            transform_rotation_deg,
        ) = if let Some((_, ft)) = &self.floating_transform {
            let corners = ft.transformed_corners().map(to_screen);
            let rot_handle = compute_transform_rotate_handle_screen(corners, self.last_ppp);
            (
                Some(corners),
                Some(rot_handle),
                true,
                [ft.params.translate.x, ft.params.translate.y],
                [ft.params.scale.x, ft.params.scale.y],
                ft.params.rotation_rad.to_degrees(),
            )
        } else {
            (None, None, false, [0.0, 0.0], [1.0, 1.0], 0.0)
        };

        let show_brush_ring = self.studio.preferences.show_brush_cursor_ring
            && matches!(
                self.studio.readback().active_tool(),
                ToolKind::Brush
                    | ToolKind::Eraser
                    | ToolKind::Smudge
                    | ToolKind::Blur
                    | ToolKind::Liquify
            );
        let raw_r = if self.studio.readback().active_tool() == ToolKind::Brush {
            self.studio.brush.radius_px
        } else {
            self.studio.tool_params.radius_px
        };

        let [doc_w, doc_h] = self.studio.readback().document_size();
        let guide_segments_screen: Vec<_> = self
            .studio
            .ruler
            .guide_segments(doc_w as f32, doc_h as f32)
            .into_iter()
            .map(|seg| {
                (
                    to_screen(Vec2::from_array(seg.a)),
                    to_screen(Vec2::from_array(seg.b)),
                    seg.kind,
                )
            })
            .collect();
        let vanishing_points_screen: Vec<_> = if self.studio.ruler.enabled {
            self.studio
                .ruler
                .active_vanishing_points()
                .iter()
                .map(|&vp| to_screen(Vec2::from_array(vp)))
                .collect()
        } else {
            Vec::new()
        };

        let (text_box_corners_screen, text_caret_screen, text_caret_bottom_screen) =
            if let Some(session) = &self.text_session {
                let [x0, y0, x1, y1] = session.box_bbox();
                let corners = [
                    to_screen(Vec2::new(x0, y0)),
                    to_screen(Vec2::new(x1, y0)),
                    to_screen(Vec2::new(x1, y1)),
                    to_screen(Vec2::new(x0, y1)),
                ];
                let [caret_x, caret_top, caret_bottom] = session.caret_rect();
                (
                    Some(corners),
                    Some(to_screen(Vec2::new(caret_x, caret_top))),
                    Some(to_screen(Vec2::new(caret_x, caret_bottom))),
                )
            } else {
                (None, None, None)
            };

        let pulled_string_tether = if !self.is_3d_paint_viewport_active()
            && let Some(stroke) = &self.active_brush
            && let Some((anchor_c, raw_c, radius_c)) = stroke.stabilizer.tether()
        {
            Some((
                to_screen(anchor_c),
                to_screen(raw_c),
                radius_c * self.camera.zoom,
            ))
        } else {
            None
        };

        CanvasOverlay {
            cursor_screen_pos: self.cursor_screen_pos,
            brush_screen_radius: raw_r * self.camera.zoom,
            show_brush_ring,
            pulled_string_tether,
            lasso_screen_pts,
            select_rect_screen,
            select_is_ellipse,
            selection_bounds_screen,
            transform_corners_screen,
            transform_rotate_handle_screen,
            transform_active,
            transform_translate,
            transform_scale,
            transform_rotation_deg,
            undo_count: self.history.undo_len(),
            redo_count: self.history.redo_len(),
            has_clipboard: self.clipboard.is_some(),
            hovered_drop_label: self
                .hovered_drop_file
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().into_owned()),
            guide_segments_screen,
            vanishing_points_screen,
            text_box_corners_screen,
            text_caret_screen,
            text_caret_bottom_screen,
            remote_cursors: self
                .collab
                .remote_cursors
                .values()
                .filter(|c| {
                    c.frame == self.active_anim_frame && !self.is_3d_paint_viewport_active()
                })
                .map(|c| crate::studio_state::RemoteCursorOverlay {
                    name: c.name.clone(),
                    color_rgb: c.color_rgb,
                    screen_pos: to_screen(Vec2::new(c.canvas_pos[0], c.canvas_pos[1])),
                })
                .collect(),
            profiler: self.profiler.snapshot(),
        }
    }

    pub fn apply_ui_actions(&mut self, actions: UiActions, ctx: &mut EditorGpuCtx<'_>) {
        if let Some(toast_cmd) = actions.status_toast {
            match toast_cmd {
                Some(msg) => self.set_status(msg),
                None => self.studio.readback_mut().toast_mut().clear(),
            }
        }
        if let Some(idx) = actions.remove_recent_slop
            && self.studio.readback_mut().remove_recent_slop_at(idx)
        {
            save_recent_slop_files(self.studio.readback().recent_slop_files());
        }
        if let Some(idx) = actions.remove_recent_3dslop
            && self.studio.readback_mut().remove_recent_3dslop_at(idx)
        {
            save_recent_3dslop_files(self.studio.readback().recent_3dslop_files());
        }
        if let Some(next_tool) = actions.set_tool {
            self.set_active_tool(next_tool, ctx);
        }
        let mut need_recomposite = actions.recomposite_all;
        for cmd in actions.layer_commands {
            if self.apply_layer_command(cmd, ctx) {
                need_recomposite = true;
            }
        }
        if let Some(size_px) = actions.text_set_size_px {
            self.studio.readback_mut().set_text_size_px_clamped(size_px);
            self.apply_text_spec_change(|session, grid| session.set_font_size(grid, size_px), ctx);
        }
        if let Some(line_height) = actions.text_set_line_height {
            self.studio
                .readback_mut()
                .set_text_line_height_clamped(line_height);
            self.apply_text_spec_change(
                |session, grid| session.set_line_height(grid, line_height),
                ctx,
            );
        }
        if let Some(letter_spacing) = actions.text_set_letter_spacing_px {
            self.studio
                .readback_mut()
                .set_text_letter_spacing_clamped(letter_spacing);
            self.apply_text_spec_change(
                |session, grid| session.set_letter_spacing(grid, letter_spacing),
                ctx,
            );
        }
        if let Some(align) = actions.text_set_align {
            self.studio.readback_mut().set_text_align(align);
            self.apply_text_spec_change(|session, grid| session.set_align(grid, align), ctx);
        }
        if actions.text_toggle_wrap {
            let next_enabled = !self.studio.readback().text_wrap_enabled();
            let width = self.studio.readback().text_wrap_width_px();
            self.studio.readback_mut().set_text_wrap(next_enabled, None);
            self.apply_text_spec_change(
                |session, grid| {
                    let enabled = session.spec().max_width_px.is_none();
                    let w = session.spec().max_width_px.unwrap_or(width);
                    session.set_wrap(grid, enabled, w)
                },
                ctx,
            );
        }
        if let Some(width_px) = actions.text_set_wrap_width_px {
            self.studio
                .readback_mut()
                .set_text_wrap(true, Some(width_px));
            self.apply_text_spec_change(
                |session, grid| session.set_wrap(grid, true, width_px),
                ctx,
            );
        }
        if actions.text_use_default_font {
            self.ensure_default_text_rasterizer();
            if let Some(rasterizer) = self.default_text_font.clone() {
                self.apply_text_spec_change(
                    move |session, grid| {
                        session.set_font(rasterizer, None);
                        session.refresh_preview(grid)
                    },
                    ctx,
                );
            }
        }
        if actions.text_apply {
            self.commit_text_session(ctx);
        }
        if actions.text_cancel {
            self.cancel_text_session(ctx);
        }
        if actions.text_open_font_dialog {
            self.open_file_dialog_or_browser(DialogKind::OpenFontFile, "");
        }
        if let Some(path) = actions.load_font_file {
            self.load_font_file(std::path::Path::new(&path), ctx);
        }
        if actions.undo {
            self.undo(ctx);
        }
        if actions.redo {
            self.redo(ctx);
        }
        if actions.copy_canvas {
            self.copy_canvas(ctx);
        }
        if actions.cut_canvas {
            self.cut_canvas(ctx);
        }
        if actions.paste_clipboard {
            self.paste_canvas(false, ctx);
        }
        if actions.select_all {
            self.selection = SelectionMask::select_all(self.doc.width, self.doc.height);
        }
        if actions.clear_selection {
            self.selection.clear();
        }
        if actions.invert_selection {
            self.selection.invert(self.doc.width, self.doc.height);
        }
        if let Some(radius) = actions.feather_selection {
            self.selection.feather(radius);
        }
        if let Some(delta) = actions.expand_selection {
            self.selection.expand_contract(delta);
        }
        if actions.delete_selected {
            self.delete_selected_pixels(ctx);
        }
        if actions.fill_selection && !self.selection.is_empty() {
            let active_id = self.doc.active_layer;
            if !self.collab.can_edit_layer(active_id) {
                self.set_status(
                    "Layer is owned by another artist — select one of your layers".to_string(),
                );
            } else {
                let picked = self.studio.picker.picked_color();
                let mut fill_touched = Vec::new();
                if let Some(layer) = self.doc.find_layer_mut(active_id) {
                    let alpha_lock = layer.alpha_lock;
                    if let LayerKind::Raster(grid) = &mut layer.kind
                        && let Some(bounds) = self.selection.bounds()
                    {
                        let coords = tools_engine::tiles_in_radius(
                            Vec2::new(
                                (bounds[0] + bounds[2]) as f32 * 0.5,
                                (bounds[1] + bounds[3]) as f32 * 0.5,
                            ),
                            ((bounds[2] - bounds[0]).max(bounds[3] - bounds[1]) as f32) * 0.75
                                + 2.0,
                        );
                        let mut builder = HistoryBuilder::new("Fill Selection", active_id.0);
                        builder.snapshot_many(grid, &coords);
                        let touched = self.selection.fill_selected(
                            grid,
                            [picked.r, picked.g, picked.b, picked.a],
                            alpha_lock,
                        );
                        if !touched.is_empty() {
                            self.history.push(builder.finish(grid));
                            fill_touched = touched;
                        }
                    }
                }
                if !fill_touched.is_empty() {
                    self.recomposite_tiles(Some(&fill_touched), ctx);
                    self.broadcast_layer_tiles(active_id, &fill_touched);
                }
            }
        }

        if actions.begin_transform {
            self.begin_transform_session();
        }
        if actions.flip_transform_h
            && let Some((layer_id, ft)) = &mut self.floating_transform
        {
            ft.flip_horizontal();
            if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let touched = ft.preview_into(grid);
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
        if actions.flip_transform_v
            && let Some((layer_id, ft)) = &mut self.floating_transform
        {
            ft.flip_vertical();
            if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let touched = ft.preview_into(grid);
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
        if actions.rotate_transform_90
            && let Some((layer_id, ft)) = &mut self.floating_transform
        {
            ft.params.rotation_rad += std::f32::consts::FRAC_PI_2;
            if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let touched = ft.preview_into(grid);
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
        if actions.reset_transform
            && let Some((layer_id, ft)) = &mut self.floating_transform
        {
            ft.reset();
            if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let touched = ft.preview_into(grid);
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
        if let Some((tr, sc, deg)) = actions.update_transform
            && let Some((layer_id, ft)) = &mut self.floating_transform
        {
            ft.params.translate = Vec2::new(tr[0], tr[1]);
            ft.params.scale = Vec2::new(sc[0], sc[1]);
            ft.params.rotation_rad = deg.to_radians();
            if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let touched = ft.preview_into(grid);
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
        if actions.commit_transform {
            self.commit_transform_session(ctx);
        }
        if actions.cancel_transform {
            self.cancel_transform_session(ctx);
        }

        if actions.clear_canvas {
            let active_id = self.doc.active_layer;
            if !self.collab.can_edit_layer(active_id) {
                self.set_status(
                    "Layer is owned by another artist — select one of your layers".to_string(),
                );
            } else {
                let mut cleared_coords = Vec::new();
                if let Some(layer) = self.doc.find_layer_mut(active_id)
                    && let LayerKind::Raster(grid) = &mut layer.kind
                {
                    let existing: Vec<TileCoord> = grid.tiles().keys().copied().collect();
                    let mut builder = HistoryBuilder::new("Clear Layer", active_id.0);
                    builder.snapshot_many(grid, &existing);
                    grid.clear();
                    self.history.push(builder.finish(grid));
                    cleared_coords = existing;
                }
                self.broadcast_layer_tiles(active_id, &cleared_coords);
                ctx.paint_gpu.clear_gpu_tiles();
                need_recomposite = true;
            }
        }
        if actions.dry_paint {
            let active_id = self.doc.active_layer;
            if !self.collab.can_edit_layer(active_id) {
                self.set_status(
                    "Layer is owned by another artist — select one of your layers".to_string(),
                );
            } else {
                let mut dried_coords = Vec::new();
                if let Some(grid) = self.doc.active_raster_mut() {
                    dried_coords = grid.tiles().keys().copied().collect();
                    grid.dry_all();
                }
                self.broadcast_layer_tiles(active_id, &dried_coords);
                need_recomposite = true;
            }
        }
        if let Some(corr) = actions.apply_correction {
            let active_id = self.doc.active_layer;
            let mut corrected_coords = Vec::new();
            if let Some(layer) = self.doc.find_layer_mut(active_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let existing: Vec<TileCoord> = grid.tiles().keys().copied().collect();
                let mut builder = HistoryBuilder::new("Value Correction", active_id.0);
                builder.snapshot_many(grid, &existing);
                apply_correction_to_grid(&corr, grid);
                self.history.push(builder.finish(grid));
                corrected_coords = existing;
                need_recomposite = true;
                self.set_status("Applied value correction.".to_string());
            } else {
                self.set_status("Select a raster layer to apply value correction.".to_string());
            }
            if !corrected_coords.is_empty() {
                self.broadcast_layer_tiles(active_id, &corrected_coords);
                self.maybe_capture_timelapse();
            }
        }
        if let Some(path) = actions.save_psd {
            self.save_psd_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.load_psd {
            self.load_psd_path(std::path::Path::new(&path), ctx);
            need_recomposite = true;
        }
        if let Some(path) = actions.load_aseprite {
            self.load_aseprite_path(std::path::Path::new(&path), ctx);
            need_recomposite = true;
        }
        if let Some(path) = actions.save_slop {
            self.save_slop_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.load_slop {
            self.load_slop_path(std::path::Path::new(&path), ctx);
            need_recomposite = true;
        }
        if let Some(path) = actions.save_3dslop {
            self.save_3dslop_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.load_3dslop {
            self.load_3dslop_path(std::path::Path::new(&path), ctx);
            need_recomposite = true;
        }
        if let Some(path) = actions.save_3d_render_png {
            self.save_3d_render_png_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.save_gif {
            self.save_3d_turntable_gif_path(std::path::Path::new(&path));
        }
        if actions.export_3d_png_sequence {
            self.export_3d_png_sequence_now();
        }
        if actions.new_3dslop_demo {
            let mannequin = builtin_mannequin();
            self.create_new_3dslop_from_mesh(mannequin, "mannequin", ctx);
            need_recomposite = true;
        }
        if actions.reset_camera_3d_tex {
            self.studio.camera_3d.frame_mesh(&self.mesh_3d);
        }
        if let Some(path) = actions.export_layers_zip {
            self.export_layers_zip_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.load_model_3d {
            if self.studio.studio_mode == StudioMode::TexturePaint3D
                || self.studio.view.show_home_screen
            {
                self.new_3dslop_from_model_path(std::path::Path::new(&path), ctx);
                need_recomposite = true;
            } else {
                self.load_model_3d_path(std::path::Path::new(&path), ctx);
            }
        }
        if let Some(path) = actions.import_canvas_image {
            self.import_image_to_canvas_path(std::path::Path::new(&path), ctx);
        }
        if let Some(path) = actions.load_reference_image {
            self.load_reference_image_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.load_ref_panel {
            self.load_ref_panel_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.save_ref_panel {
            self.save_ref_panel_path(std::path::Path::new(&path));
        }
        if actions.reference_to_canvas {
            self.reference_to_canvas_layer(ctx);
        }
        if actions.open_canvas_image_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::ImportCanvasImage, "");
        }
        if actions.open_reference_image_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenReferenceImage, "");
        }
        if actions.open_ref_panel_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenRefPanel, "board.sloppanel");
        }
        if actions.save_ref_panel_dialog && self.pending_dialog.is_none() {
            let default_name = if self.studio.reference_board.board_name.is_empty() {
                "board.sloppanel".to_string()
            } else {
                self.studio.reference_board.board_name.clone()
            };
            self.open_file_dialog_or_browser(DialogKind::SaveRefPanel, &default_name);
        }
        if actions.open_brush_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().brush_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::OpenBrush, &p);
        }
        if actions.open_brush_dir_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().brush_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::PickBrushDir, &p);
        }
        if actions.save_brush_dialog && self.pending_dialog.is_none() {
            let default_name = self.default_active_brush_export_name();
            self.open_file_dialog_or_browser(DialogKind::SaveBrush, &default_name);
        }
        if actions.save_brush_pack_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::SaveBrushPack, "brushes.slopbrush");
        }
        if let Some(ref path_str) = actions.export_brush {
            self.export_active_brush_path(std::path::Path::new(path_str));
        }
        if let Some(ref path_str) = actions.export_brush_pack {
            self.export_brush_pack_path(std::path::Path::new(path_str));
        }
        if actions.open_psd_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().psd_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::OpenPsd, &p);
        }
        if actions.open_aseprite_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenAseprite, "sprite.aseprite");
        }
        if actions.save_psd_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().psd_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::SavePsd, &p);
        }
        if actions.save_png_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().png_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::SavePng, &p);
        }
        if let Some(ref path_str) = actions.save_png {
            self.save_png_path(std::path::Path::new(path_str));
        }
        if let Some([w, h]) = actions.new_canvas {
            self.reset_new_canvas(w, h, ctx);
        }
        if actions.recent_slop_changed {
            save_recent_slop_files(self.studio.readback().recent_slop_files());
        }
        if actions.recent_3dslop_changed {
            save_recent_3dslop_files(self.studio.readback().recent_3dslop_files());
        }
        if actions.palettes_changed {
            save_palettes_to_disk(&self.studio.palettes.decks);
        }
        if actions.open_slop_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().slop_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::OpenSlop, &p);
        }
        if actions.save_slop_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().slop_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::SaveSlop, &p);
        }
        if actions.open_3dslop_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().slop3d_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::Open3dSlop, &p);
        }
        if actions.save_3dslop_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().slop3d_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::Save3dSlop, &p);
        }
        if actions.new_3dslop_model_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::New3dSlopModel, "");
        }
        if actions.save_3d_render_png_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().png_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::Save3dRenderPng, &p);
        }
        if actions.save_gif_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().gif_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::SaveGif, &p);
        }
        if actions.timelapse_toggle_record {
            self.timelapse.config.enabled = !self.timelapse.config.enabled;
            self.timelapse.config.max_dim = self.studio.timelapse_max_dim.clamp(128, 1920);
            self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
            if self.timelapse.config.enabled {
                let _ = self.timelapse.capture_document(&self.doc);
                self.set_status("Timelapse recording started.".to_string());
            } else {
                self.set_status("Timelapse recording paused.".to_string());
            }
            self.sync_timelapse_snapshot();
        }
        if actions.timelapse_capture_now {
            self.timelapse.config.max_dim = self.studio.timelapse_max_dim.clamp(128, 1920);
            self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
            if self.timelapse.capture_document(&self.doc) {
                self.set_status(format!(
                    "Captured timelapse frame #{}.",
                    self.timelapse.frame_count()
                ));
            } else {
                self.set_status("Canvas unchanged since last timelapse frame.".to_string());
            }
            self.sync_timelapse_snapshot();
        }
        if actions.timelapse_clear {
            self.timelapse.clear();
            self.sync_timelapse_snapshot();
            self.set_status("Cleared recorded timelapse frames.".to_string());
        }
        if actions.save_timelapse_mp4_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::SaveTimelapseMp4, "timelapse.mp4");
        }
        if actions.save_timelapse_gif_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::SaveTimelapseGif, "timelapse.gif");
        }
        if let Some(path) = actions.save_timelapse_mp4 {
            self.save_timelapse_mp4_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.save_timelapse_gif {
            self.save_timelapse_gif_path(std::path::Path::new(&path));
        }
        if actions.export_layers_zip_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().export_zip_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::ExportLayersZip, &p);
        }
        if actions.open_model_3d_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenModel3d, "");
        }
        if actions.reset_mannequin_3d {
            self.mesh_3d = builtin_mannequin();
            self.studio.selected_joint_idx = 0;
            self.studio.camera_3d.enabled = true;
            if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
            }
            self.set_status("Reset 3D Artist Mannequin".to_string());
        }
        if actions.reset_pose_3d {
            self.mesh_3d.skeleton.reset_pose();
            if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
            }
        }
        if actions.apply_action_ik_3d {
            if self.mesh_3d.skeleton.joints.len() >= 15 {
                let _ = self.mesh_3d.skeleton.solve_two_bone_ik(
                    6,
                    7,
                    8,
                    Vec3::new(0.42, 1.38, 0.30),
                    Vec3::new(0.0, -0.3, -1.0),
                );
                let _ = self.mesh_3d.skeleton.solve_two_bone_ik(
                    9,
                    10,
                    11,
                    Vec3::new(-0.18, 0.28, 0.35),
                    Vec3::new(0.0, 0.4, 1.0),
                );
                if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                    ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
                }
                self.studio.camera_3d.enabled = true;
            }
        } else if (actions.pose_3d_dirty || actions.mesh_3d_dirty)
            && let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut()
        {
            ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
        }
        if actions.compute_auto_ao {
            let t0 = Instant::now();
            self.mesh_3d
                .compute_ambient_occlusion(self.studio.ao_quality_samples);
            if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
            }
            let ms = t0.elapsed().as_millis();
            self.set_status(format!(
                "Calculated Auto AO ({} verts, {} samples in {} ms)",
                self.mesh_3d.vertex_ao.len(),
                self.studio.ao_quality_samples,
                ms
            ));
        }
        if actions.clear_auto_ao {
            self.mesh_3d.clear_ambient_occlusion();
            if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
            }
            self.set_status("Cleared baked Auto AO".to_string());
        }
        if actions.pick_anim_dir_dialog && self.pending_dialog.is_none() {
            let p = self.studio.anim_export_dir.clone();
            self.open_file_dialog_or_browser(DialogKind::PickAnimDir, &p);
        }
        if actions.autosave_now {
            self.perform_autosave(true);
        }
        if let Some(idx) = actions.select_brush_preset {
            self.studio.view.brush_rename_target = None;
            self.apply_brush_preset(idx, ctx);
        }
        if actions.save_brush_settings {
            self.save_brush_library_to_disk();
        }
        if actions.duplicate_brush_preset {
            self.studio.sync_active_brush_preset();
            if let Some(new_idx) = self.studio.duplicate_active_brush_preset() {
                self.apply_brush_preset(new_idx, ctx);
                self.save_brush_library_to_disk();
            }
        }
        if let Some((idx, new_name)) = actions.rename_brush_preset
            && self.studio.rename_brush_preset(idx, &new_name)
        {
            self.studio.view.brush_rename_target = None;
            self.save_brush_library_to_disk();
            self.set_status(format!("Renamed brush to \"{}\".", new_name.trim()));
        }
        if let Some(idx) = actions.delete_brush_preset {
            self.studio.view.brush_rename_target = None;
            self.delete_brush_preset(idx, ctx);
        }
        if let Some(pack_src) = actions.delete_brush_pack {
            self.delete_brush_pack(&pack_src, ctx);
        }
        if let Some(path) = actions.import_brush {
            let clean = path.trim().trim_matches('"').trim_matches('\'');
            self.import_brush_path(std::path::Path::new(clean), ctx);
        }
        if let Some(path) = actions.load_brush_tip_image {
            let clean = path.trim().trim_matches('"').trim_matches('\'');
            self.load_custom_brush_tip_path(std::path::Path::new(clean), ctx);
        }
        if let Some(path) = actions.load_brush_grain_image {
            let clean = path.trim().trim_matches('"').trim_matches('\'');
            self.load_custom_brush_grain_path(std::path::Path::new(clean), ctx);
        }
        if actions.open_brush_tip_image_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenBrushTipImage, "");
        }
        if actions.open_brush_grain_image_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenBrushGrainImage, "");
        }
        if actions.reset_brush_tip {
            self.reset_brush_tip(ctx);
        }
        if actions.reset_brush_grain {
            self.reset_brush_grain(ctx);
        }

        // Phase C.2: canvas background controls.
        if let Some(mode) = actions.set_canvas_bg_mode {
            self.set_canvas_bg_mode(mode, ctx);
        }
        if let Some(tint) = actions.set_canvas_bg_tint {
            self.set_canvas_bg_tint(tint, ctx);
        }
        if let Some(scale) = actions.set_canvas_bg_tile_scale {
            self.set_canvas_bg_tile_scale(scale, ctx);
        }
        if let Some(tooth) = actions.set_canvas_bg_paper_tooth {
            self.set_canvas_bg_paper_tooth(tooth, ctx);
        }
        if actions.open_canvas_bg_texture_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenCanvasBgTexture, "");
        }
        if let Some(path) = actions.load_canvas_bg_texture {
            let clean = path.trim().trim_matches('"').trim_matches('\'');
            self.load_canvas_bg_texture_path(std::path::Path::new(clean), ctx);
        }

        if actions.toggle_anim_play {
            if self.timeline.playback.playing {
                self.timeline.playback.pause();
            } else {
                self.last_anim_tick = Instant::now();
                self.timeline.playback.play();
            }
        }
        if actions.stop_anim {
            self.timeline.playback.stop();
            self.switch_anim_frame(0, ctx);
            need_recomposite = true;
        }
        if let Some(frame) = actions.jump_anim_frame {
            self.switch_anim_frame(frame, ctx);
            need_recomposite = true;
        }
        if actions.add_anim_keyframe {
            self.add_anim_keyframe_cel(ctx);
            self.collab.send_op(collab_proto::CollabOp::Timeline(
                collab_proto::CollabTimelineOp::AddKeyframe {
                    frame: self.active_anim_frame,
                },
            ));
            need_recomposite = true;
        }
        if actions.extend_anim_timeline {
            self.timeline.total_frames = self.timeline.total_frames.saturating_add(1);
            self.collab.send_op(collab_proto::CollabOp::Timeline(
                collab_proto::CollabTimelineOp::ExtendTimeline,
            ));
        }
        if actions.delete_anim_frame {
            let frame = self.active_anim_frame;
            self.delete_active_anim_frame(ctx);
            self.collab.send_op(collab_proto::CollabOp::Timeline(
                collab_proto::CollabTimelineOp::DeleteFrame { frame },
            ));
            need_recomposite = true;
        }
        if actions.adjust_anim_hold != 0 {
            let delta = actions.adjust_anim_hold;
            self.adjust_active_cel_hold(delta);
            self.collab.send_op(collab_proto::CollabOp::Timeline(
                collab_proto::CollabTimelineOp::AdjustHold {
                    frame: self.active_anim_frame,
                    delta,
                },
            ));
            need_recomposite = true;
        }
        if actions.sync_anim_frame {
            need_recomposite = true;
        }
        if actions.export_png_sequence {
            self.export_anim_png_sequence();
        }
        if actions.export_sprite_sheet {
            self.export_anim_sprite_sheet();
        }
        self.handle_collab_actions(
            actions.collab_host_room,
            actions.collab_join_room,
            actions.collab_leave_room,
            actions.collab_kick_peer,
            actions.collab_set_locked,
            actions.collab_reassign_layer,
        );
        self.studio.collab = self.collab.ui_snapshot();

        self.sync_viewport_size(ctx.viewport);
        self.sync_history_memory_budget();
        ctx.paint_gpu
            .set_desk_color(self.studio.preferences.theme.desk_linear_rgb());

        if actions.reset_view {
            self.fit_camera_to_viewport(ctx.viewport);
        }

        if need_recomposite {
            self.autosave_dirty = true;
            self.recomposite_tiles(None, ctx);
        }

        let ws_digest = encode_workspace_layout(&self.studio);
        if ws_digest != self.last_workspace_digest {
            save_workspace_layout_str(&ws_digest);
            self.last_workspace_digest = ws_digest;
        }
    }
}
