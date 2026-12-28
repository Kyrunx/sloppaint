//! Tool selection, text sessions, selections, clipboard, transform, and brush presets.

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
    /// Finishes active stroke/tool drag and commits any live text session cleanly before backgrounding
    /// so suspended mobile sessions never persist orphaned preview pixels without undo/layer metadata.
    pub fn cancel_or_end_active_input(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.cursor_screen_pos = None;
        if self.active_brush.is_some()
            || self.active_tool_session.is_some()
            || self.select_drag.is_some()
        {
            self.end_stroke(ctx);
        }
        if self.text_session.is_some() {
            self.commit_text_session(ctx);
        }
        self.transform_drag = None;
        self.pending_tool_points.clear();
    }

    /// Single-source tool-switch entry point shared by keyboard shortcuts and UI dock clicks.
    /// Commits open strokes, live text sessions (`commit-on-switch`), and pending transforms.
    pub fn set_active_tool(&mut self, next: ToolKind, ctx: &mut EditorGpuCtx<'_>) {
        let prev = self.studio.readback().active_tool();
        if next != prev && (self.active_brush.is_some() || self.active_tool_session.is_some()) {
            self.end_stroke(ctx);
        }
        if self.text_session.is_some() && next != ToolKind::Text {
            self.commit_text_session(ctx);
        }
        if prev == ToolKind::Transform
            && next != ToolKind::Transform
            && self.floating_transform.is_some()
        {
            self.commit_transform_session(ctx);
        }
        self.studio.readback_mut().set_active_tool(next);
        if next == ToolKind::Transform && self.floating_transform.is_none() {
            self.begin_transform_session();
        }
    }

    /// Updates latest cursor position for live brush ring preview.
    pub fn set_cursor_pos(&mut self, screen_pos: [f32; 2]) {
        self.cursor_screen_pos = Some(screen_pos);
    }

    /// Single canonical check whether an interactive text-editing session is active.
    #[must_use]
    pub fn is_editing(&self) -> bool {
        self.text_session.is_some()
    }

    pub(super) fn ensure_default_text_rasterizer(&mut self) {
        if self.default_text_font.is_none()
            && let Ok(rasterizer) = TextRasterizer::from_font_bytes(DEFAULT_TEXT_FONT_BYTES)
        {
            self.default_text_font = Some(rasterizer);
        }
    }

    /// Starts a text-editing session at `screen_pos` when the Text tool is
    /// active. Returns `true` when a session is live afterwards (an
    /// already-running session counts as live and is kept).
    pub fn try_begin_text_session(
        &mut self,
        screen_pos: [f32; 2],
        ctx: &mut EditorGpuCtx<'_>,
    ) -> bool {
        if self.studio.readback().active_tool() != ToolKind::Text {
            return false;
        }
        if self.text_session.is_some() {
            return true;
        }
        if self.is_modal_open() || self.is_3d_paint_viewport_active() {
            return false;
        }
        let Some(canvas_pos) = self.resolve_canvas_pos(screen_pos, ctx) else {
            return false;
        };
        if !self.is_inside_canvas(canvas_pos) {
            return false;
        }
        let active_id = self.doc.active_layer;
        let layer_ready = self
            .doc
            .find_layer(active_id)
            .is_some_and(|layer| matches!(layer.kind, LayerKind::Raster(_)) && layer.visible);
        if !layer_ready {
            self.set_status("Select a visible raster layer to place text.");
            return false;
        }
        self.ensure_default_text_rasterizer();
        let Some(rasterizer) = self.default_text_font.clone() else {
            self.set_status("Bundled text font failed to load.");
            return false;
        };
        let picked = self.studio.picker.picked_color();
        let spec = self.studio.readback().text_spec_for_origin(
            [canvas_pos.x.floor(), canvas_pos.y.floor()],
            [picked.r, picked.g, picked.b, picked.a],
        );
        let session = ActiveTextSession::new(
            rasterizer,
            None,
            active_id,
            spec,
            HistoryBuilder::new("Text", active_id.0),
        );
        self.text_session = Some(session);
        self.sync_text_ui_state();
        true
    }

    /// Inserts IME/keyboard text at the caret and re-composites the preview.
    pub fn text_insert(&mut self, text: &str, ctx: &mut EditorGpuCtx<'_>) {
        if let Some(touched) =
            self.with_active_text_session(|session, grid| session.insert_str(grid, text))
            && !touched.is_empty()
        {
            self.recomposite_tiles(Some(&touched), ctx);
        }
    }

    /// Deletes the character before the caret.
    pub fn text_backspace(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if let Some(touched) =
            self.with_active_text_session(|session, grid| session.backspace(grid))
            && !touched.is_empty()
        {
            self.recomposite_tiles(Some(&touched), ctx);
        }
    }

    /// Deletes the character at the caret.
    pub fn text_delete_forward(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if let Some(touched) =
            self.with_active_text_session(|session, grid| session.delete_forward(grid))
            && !touched.is_empty()
        {
            self.recomposite_tiles(Some(&touched), ctx);
        }
    }

    /// Moves the caret by `delta` characters.
    pub fn text_move_caret(&mut self, delta: isize) {
        if let Some(session) = &mut self.text_session {
            session.move_caret(delta);
        }
    }

    /// Moves the caret to the buffer start.
    pub fn text_caret_home(&mut self) {
        if let Some(session) = &mut self.text_session {
            session.caret_home();
        }
    }

    /// Moves the caret to the buffer end.
    pub fn text_caret_end(&mut self) {
        if let Some(session) = &mut self.text_session {
            session.caret_end();
        }
    }

    /// Applies the live text session: pushes one undo entry, stores the spec
    /// on the layer, and re-composites. Empty sessions are discarded.
    pub fn commit_text_session(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let Some(session) = self.text_session.take() else {
            return;
        };
        let layer_id = session.layer_id();
        let spec = session.spec().clone();
        if spec.text.trim().is_empty() {
            self.restore_discarded_text_session(session, layer_id, ctx);
            self.sync_text_ui_state();
            return;
        }
        let entry = {
            let Some(grid) = self.raster_grid_mut(layer_id) else {
                self.sync_text_ui_state();
                return;
            };
            let Some(entry) = session.finish(grid) else {
                self.sync_text_ui_state();
                return;
            };
            entry
        };
        let coords: Vec<TileCoord> = entry.patches.iter().map(|patch| patch.coord).collect();
        if let Some(layer) = self.doc.find_layer_mut(layer_id) {
            layer.text_data = Some(spec);
        }
        let mut target = recomposite_target!(self, ctx);
        let side = commit_entry_on_target(&mut target, &mut self.history, Some(entry), &coords);
        if side.mutated {
            self.autosave_dirty = true;
            self.broadcast_layer_tiles(layer_id, &coords);
            self.maybe_capture_timelapse();
        }
        self.sync_text_ui_state();
    }

    /// Cancels the live text session, restoring the pre-session pixels.
    pub fn cancel_text_session(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let Some(session) = self.text_session.take() else {
            return;
        };
        let layer_id = session.layer_id();
        self.restore_discarded_text_session(session, layer_id, ctx);
        self.sync_text_ui_state();
    }

    /// Loads a user font file into the project font table; swaps the font of
    /// the live text session (if any) and re-renders its preview.
    pub fn load_font_file(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.set_status(format!("Cannot read font: {err}"));
                return;
            }
        };
        let Ok(rasterizer) = TextRasterizer::from_font_bytes(&bytes) else {
            self.set_status("Unsupported or corrupt font file.");
            return;
        };
        let name = rasterizer.font_name().unwrap_or("font").to_string();
        let asset_id = anim_timeline::slop_font_asset_id(&bytes);
        self.project_fonts.insert(asset_id, bytes);
        if let Some(touched) = self.with_active_text_session(|session, grid| {
            session.set_font(rasterizer, Some(asset_id));
            session.refresh_preview(grid)
        }) && !touched.is_empty()
        {
            self.recomposite_tiles(Some(&touched), ctx);
        }
        self.sync_text_ui_state();
        self.set_status(format!("Loaded font: {name}"));
    }

    pub(super) fn restore_discarded_text_session(
        &mut self,
        mut session: ActiveTextSession,
        layer_id: LayerId,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        let coords = {
            let Some(grid) = self.raster_grid_mut(layer_id) else {
                return;
            };
            session.restore_preview(grid)
        };
        let mut target = recomposite_target!(self, ctx);
        recomposite_touched_on_target(&mut target, &coords);
    }

    pub(super) fn raster_grid_mut(&mut self, id: LayerId) -> Option<&mut TileGrid> {
        let layer = self.doc.find_layer_mut(id)?;
        match &mut layer.kind {
            LayerKind::Raster(grid) => Some(grid),
            _ => None,
        }
    }

    fn with_active_text_session<R>(
        &mut self,
        f: impl FnOnce(&mut ActiveTextSession, &mut TileGrid) -> R,
    ) -> Option<R> {
        let layer_id = self
            .text_session
            .as_ref()
            .map(ActiveTextSession::layer_id)?;
        let Some(layer) = self.doc.find_layer_mut(layer_id) else {
            self.text_session = None;
            return None;
        };
        let LayerKind::Raster(grid) = &mut layer.kind else {
            self.text_session = None;
            return None;
        };
        let session = self.text_session.as_mut()?;
        Some(f(session, grid))
    }

    pub(super) fn apply_text_spec_change(
        &mut self,
        change: impl FnOnce(&mut ActiveTextSession, &mut TileGrid) -> Vec<TileCoord>,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        if let Some(touched) = self.with_active_text_session(change) {
            if !touched.is_empty() {
                self.recomposite_tiles(Some(&touched), ctx);
            }
            self.sync_text_ui_state();
        }
    }

    /// Synchronizes live text session editing/spec fields onto [`DocumentReadback`].
    pub fn sync_text_ui_state(&mut self) {
        if let Some(session) = &self.text_session {
            let spec = session.spec().clone();
            let font_name = session.font_name().unwrap_or("Default").to_string();
            self.studio
                .readback_mut()
                .sync_text_from_session(&spec, &font_name);
        } else {
            self.studio.readback_mut().clear_text_editing();
        }
    }

    /// Returns `true` when the Home launcher or in-app file explorer modal blocks canvas input.
    #[must_use]
    pub fn is_modal_open(&self) -> bool {
        self.studio.view.show_home_screen || self.studio.view.file_browser.is_some()
    }

    /// Returns `true` when `canvas_pos` lies inside `[0, document_width) x [0, document_height)`.
    #[must_use]
    pub fn is_inside_canvas(&self, canvas_pos: Vec2) -> bool {
        can_draw_at_canvas_pos(
            self.studio.readback().document_size(),
            canvas_pos,
            ToolKind::Brush,
        )
    }

    pub fn delete_selected_pixels(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if self.selection.is_empty() {
            return;
        }
        let active_id = self.doc.active_layer;
        if !self.collab.can_edit_layer(active_id) {
            self.set_status(
                "Layer is owned by another artist — select one of your layers".to_string(),
            );
            return;
        }
        let Some(bounds) = self.selection.bounds() else {
            return;
        };
        let coords = tools_engine::tiles_in_radius(
            Vec2::new(
                (bounds[0] + bounds[2]) as f32 * 0.5,
                (bounds[1] + bounds[3]) as f32 * 0.5,
            ),
            ((bounds[2] - bounds[0]).max(bounds[3] - bounds[1]) as f32) * 0.75 + 2.0,
        );
        let mut tx = EditTransaction::new("Delete Selection", active_id);
        let (entry, touched) = {
            let Some(layer) = self.doc.find_layer_mut(active_id) else {
                return;
            };
            let LayerKind::Raster(grid) = &mut layer.kind else {
                return;
            };
            tx.snapshot(grid, &coords);
            let touched = self.selection.delete_selected(grid);
            if touched.is_empty() {
                return;
            }
            (tx.builder.finish(grid), touched)
        };
        let mut target = recomposite_target!(self, ctx);
        if commit_entry_on_target(&mut target, &mut self.history, Some(entry), &touched).mutated {
            self.autosave_dirty = true;
            self.broadcast_layer_tiles(active_id, &touched);
            self.maybe_capture_timelapse();
        }
    }

    /// Selects the full canvas (`Ctrl+A`).
    pub fn select_all(&mut self) {
        self.selection = SelectionMask::select_all(self.doc.width, self.doc.height);
        self.set_status("Selected entire canvas.".to_string());
    }

    /// Clears any active pixel selection (`Ctrl+D`).
    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.set_status("Cleared selection.".to_string());
    }

    /// Inverts the active pixel selection (`Ctrl+Shift+I`).
    pub fn invert_selection(&mut self) {
        self.selection.invert(self.doc.width, self.doc.height);
    }

    /// Copies the active selection (or whole active layer) into the canvas clipboard (`Ctrl+C`).
    pub fn copy_canvas(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.flush_pending_interactive_work(ctx);
        if let Some((_, ft)) = &self.floating_transform {
            self.clipboard = Some(ft.to_clipboard());
            self.set_status("Copied floating transform pixels.".to_string());
            return;
        }
        let active_id = self.doc.active_layer;
        let Some(layer) = self.doc.find_layer(active_id) else {
            return;
        };
        let LayerKind::Raster(grid) = &layer.kind else {
            self.set_status("Select a raster layer to copy from.".to_string());
            return;
        };
        if let Some(clip) = copy_selected_pixels(grid, &self.selection) {
            let [x0, y0, x1, y1] = clip.bounds;
            self.clipboard = Some(clip);
            self.set_status(format!("Copied {}x{} region.", x1 - x0, y1 - y0));
        } else {
            self.set_status("Nothing in selection/layer to copy.".to_string());
        }
    }

    /// Cuts the active selection (or whole active layer) into clipboard with undo (`Ctrl+X`).
    pub fn cut_canvas(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.flush_pending_interactive_work(ctx);
        if self.floating_transform.is_some() {
            self.copy_canvas(ctx);
            self.cancel_transform_session(ctx);
            return;
        }
        let active_id = self.doc.active_layer;
        let Some(layer) = self.doc.find_layer_mut(active_id) else {
            return;
        };
        if !layer.visible {
            self.set_status("Select a visible raster layer to cut.".to_string());
            return;
        }
        let outcome = {
            let LayerKind::Raster(grid) = &mut layer.kind else {
                return;
            };
            cut_selected_pixels(grid, active_id.0, &self.selection)
        };
        if let Some((clip, entry, touched)) = outcome {
            let [x0, y0, x1, y1] = clip.bounds;
            self.clipboard = Some(clip);
            let mut target = recomposite_target!(self, ctx);
            if commit_entry_on_target(&mut target, &mut self.history, Some(entry), &touched).mutated
            {
                self.autosave_dirty = true;
            }
            self.set_status(format!("Cut {}x{} region.", x1 - x0, y1 - y0));
        } else {
            self.set_status("Nothing in selection/layer to cut.".to_string());
        }
    }

    /// Pastes clipboard contents onto a new layer (or active layer if `in_place`) in live Transform mode (`Ctrl+V`).
    pub fn paste_canvas(&mut self, in_place: bool, ctx: &mut EditorGpuCtx<'_>) {
        if self.floating_transform.is_some() {
            self.commit_transform_session(ctx);
        }
        let Some(clip) = self.clipboard.clone() else {
            self.set_status("Clipboard is empty.".to_string());
            return;
        };

        let prev_active = self.doc.active_layer;
        let mut created_new_layer = false;
        let target_layer_id = if in_place {
            let id = self.doc.active_layer;
            if !matches!(
                self.doc.find_layer(id).map(|l| &l.kind),
                Some(LayerKind::Raster(_))
            ) {
                created_new_layer = true;
                self.doc.add_raster_layer("Pasted Layer")
            } else {
                id
            }
        } else {
            created_new_layer = true;
            self.doc.add_raster_layer("Pasted Layer")
        };
        self.doc.active_layer = target_layer_id;
        if created_new_layer
            && let Some((parent_id, index)) = self.doc.layer_parent_and_index(target_layer_id)
            && let Some(layer) = self.doc.find_layer(target_layer_id).cloned()
        {
            self.history.push_layer(LayerHistoryOp::InsertLayer {
                parent_id,
                index,
                layer,
                prev_active,
                next_active: target_layer_id,
            });
            self.autosave_dirty = true;
        }

        if let Some(layer) = self.doc.find_layer_mut(target_layer_id)
            && let LayerKind::Raster(grid) = &mut layer.kind
            && let Some(mut ft) = FloatingTransform::from_clipboard(target_layer_id.0, grid, &clip)
        {
            let touched = ft.preview_into(grid);
            self.floating_transform = Some((target_layer_id, ft));
            self.studio
                .readback_mut()
                .set_active_tool(ToolKind::Transform);
            self.recomposite_tiles(Some(&touched), ctx);
            self.broadcast_layer_tiles(target_layer_id, &touched);
            self.set_status("Pasted pixels (drag to position, Enter to commit).".to_string());
        }
    }

    /// Commits any active floating transform (`Enter` key / UI Apply).
    pub fn commit_transform_session(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.flush_pending_interactive_work(ctx);
        let Some((layer_id, ft)) = self.floating_transform.take() else {
            return;
        };
        self.transform_drag = None;
        self.transform_preview_dirty = false;
        let Some((entry, touched)) = self.raster_grid_mut(layer_id).map(|grid| ft.commit(grid))
        else {
            return;
        };
        let mut target = recomposite_target!(self, ctx);
        if commit_entry_on_target(&mut target, &mut self.history, Some(entry), &touched).mutated {
            self.autosave_dirty = true;
            self.broadcast_layer_tiles(layer_id, &touched);
            self.maybe_capture_timelapse();
        }
    }

    /// Cancels any active floating transform (`Escape` key / UI Cancel).
    pub fn cancel_transform_session(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let Some((layer_id, ft)) = self.floating_transform.take() else {
            return;
        };
        self.transform_drag = None;
        let Some(touched) = self.raster_grid_mut(layer_id).map(|grid| ft.cancel(grid)) else {
            return;
        };
        let mut target = recomposite_target!(self, ctx);
        recomposite_touched_on_target(&mut target, &touched);
    }

    /// Scales the active brush or pixel-tool radius by `factor` (`[` / `]` shortcuts).
    pub fn adjust_brush_size(&mut self, factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        match self.studio.readback().active_tool() {
            ToolKind::Brush => {
                let next = (self.studio.brush.radius_px * factor).clamp(1.0, 128.0);
                self.studio.brush.radius_px = next;
            }
            _ => {
                let next = (self.studio.tool_params.radius_px * factor).clamp(2.0, 160.0);
                self.studio.tool_params.radius_px = next;
            }
        }
    }

    pub(super) fn begin_transform_session(&mut self) {
        let active_id = self.doc.active_layer;
        if !self.collab.can_edit_layer(active_id) {
            self.set_status(
                "Layer is owned by another artist — select one of your layers".to_string(),
            );
            return;
        }
        let Some(layer) = self.doc.find_layer(active_id) else {
            return;
        };
        let LayerKind::Raster(grid) = &layer.kind else {
            self.set_status("Select a raster layer with pixels to transform.".to_string());
            return;
        };
        if let Some(ft) = FloatingTransform::begin(active_id.0, grid, &self.selection) {
            self.floating_transform = Some((active_id, ft));
        } else {
            self.set_status("Nothing on active layer to transform.".to_string());
        }
    }

    pub fn apply_brush_preset(&mut self, idx: usize, ctx: &mut EditorGpuCtx<'_>) {
        self.studio.sync_active_brush_preset();
        let Some(preset) = self.studio.presets.get(idx).cloned() else {
            return;
        };
        self.studio.active_preset = Some(idx);
        self.studio.brush = preset.params;
        self.studio.brush_dynamics = preset.dynamics;
        self.set_active_tool(ToolKind::Brush, ctx);
        ctx.paint_gpu.set_brush_tip(ctx.device, preset.tip.as_ref());
        ctx.paint_gpu
            .set_brush_grain(ctx.device, preset.texture.as_ref());
        self.set_status(format!("Selected brush preset \"{}\"", preset.name));
    }

    /// Returns the active preset index, creating a fresh preset from the
    /// current live brush settings when none is active so custom masks have a
    /// durable home that survives preset switches and library saves.
    pub(super) fn ensure_active_preset_idx(&mut self) -> usize {
        if let Some(idx) = self.studio.active_preset
            && idx < self.studio.presets.len()
        {
            return idx;
        }
        let idx = self.studio.presets.len();
        self.studio.presets.push(brush_io::ImportedBrush {
            name: format!("Custom Brush {}", idx + 1),
            uuid: None,
            params: self.studio.brush,
            dynamics: self.studio.brush_dynamics.clone(),
            tip: None,
            texture: None,
        });
        self.studio
            .preset_sources
            .resize_with(self.studio.presets.len(), || None);
        self.studio.active_preset = Some(idx);
        idx
    }

    pub(super) fn default_active_brush_export_name(&self) -> String {
        let raw = self
            .studio
            .active_preset
            .and_then(|i| self.studio.presets.get(i))
            .map(|p| p.name.as_str())
            .unwrap_or("brush");
        let stem: String = raw
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = stem.trim_matches('_');
        let clean = if trimmed.is_empty() { "brush" } else { trimmed };
        format!("{clean}.slopbrush")
    }

    /// Exports the active brush preset (synchronizing current live sliders first)
    /// to `.slopbrush`, `.brush`, `.brushset`, or `.slopb`.
    pub fn export_active_brush_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("slopbrush")
        } else {
            path.to_path_buf()
        };
        let idx = self.ensure_active_preset_idx();
        self.studio.sync_active_brush_preset();
        let brush = self.studio.presets[idx].clone();
        match brush_io::export_brush_file(&brush, &target) {
            Ok(()) => match crate::mobile::sync_android_saved_file(&target) {
                Ok(true) => {
                    let name = target
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("brush.slopbrush");
                    self.set_status(format!("Exported brush '{name}' to Android storage"));
                }
                Ok(false) => {
                    self.set_status(format!(
                        "Exported brush '{}' to {}",
                        brush.name,
                        target.display()
                    ));
                }
                Err(err) => {
                    self.set_status(format!("Exported locally, Android write error: {err}"));
                }
            },
            Err(err) => {
                self.set_status(format!("Brush export error: {err}"));
            }
        }
    }

    /// Exports all loaded brush presets into a single `.slopbrush` or `.brushset` pack file.
    pub fn export_brush_pack_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("slopbrush")
        } else {
            path.to_path_buf()
        };
        let _ = self.ensure_active_preset_idx();
        self.studio.sync_active_brush_preset();
        let count = self.studio.presets.len();
        let pack_name = target
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("sloppaint Brushes");
        match brush_io::export_brush_pack_file(pack_name, &self.studio.presets, &target) {
            Ok(()) => match crate::mobile::sync_android_saved_file(&target) {
                Ok(true) => {
                    let name = target
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("brushes.slopbrush");
                    self.set_status(format!(
                        "Exported {count} brushes ({name}) to Android storage"
                    ));
                }
                Ok(false) => {
                    self.set_status(format!("Exported {count} brushes to {}", target.display()));
                }
                Err(err) => {
                    self.set_status(format!("Exported locally, Android write error: {err}"));
                }
            },
            Err(err) => {
                self.set_status(format!("Brush pack export error: {err}"));
            }
        }
    }

    pub(super) fn read_tip_bitmap_from_path(
        &self,
        path: &std::path::Path,
    ) -> Result<brush_io::TipBitmap, String> {
        let bytes = std::fs::read(path)
            .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
        brush_io::TipBitmap::from_image_bytes(&bytes)
            .map_err(|err| format!("failed to decode image {}: {err}", path.display()))
    }

    /// Loads an image file (PNG/JPEG/WebP/BMP) as the active brush's custom
    /// tip mask, re-uploads it to the GPU paint pipeline, and persists the
    /// brush library to disk.
    pub fn load_custom_brush_tip_path(
        &mut self,
        path: &std::path::Path,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        match self.read_tip_bitmap_from_path(path) {
            Ok(mask) => {
                let idx = self.ensure_active_preset_idx();
                self.studio.presets[idx].set_custom_tip(Some(mask));
                let tip = self.studio.presets[idx].tip.clone();
                ctx.paint_gpu.set_brush_tip(ctx.device, tip.as_ref());
                self.save_brush_library_to_disk();
                self.set_status(format!("Custom brush tip loaded from {}", path.display()));
            }
            Err(err) => {
                self.set_status(err);
            }
        }
    }

    /// Loads an image file (PNG/JPEG/WebP/BMP) as the active brush's custom
    /// paper/grain texture, re-uploads it to the GPU paint pipeline, and
    /// persists the brush library to disk.
    pub fn load_custom_brush_grain_path(
        &mut self,
        path: &std::path::Path,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        match self.read_tip_bitmap_from_path(path) {
            Ok(mask) => {
                let idx = self.ensure_active_preset_idx();
                self.studio.presets[idx].set_custom_grain(Some(mask));
                let grain = self.studio.presets[idx].texture.clone();
                ctx.paint_gpu.set_brush_grain(ctx.device, grain.as_ref());
                self.save_brush_library_to_disk();
                self.set_status(format!("Custom brush grain loaded from {}", path.display()));
            }
            Err(err) => {
                self.set_status(err);
            }
        }
    }

    /// Clears the active brush's custom tip mask back to the procedural dab
    /// falloff and rebinds the default GPU tip buffer.
    pub fn reset_brush_tip(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if let Some(idx) = self
            .studio
            .active_preset
            .filter(|i| *i < self.studio.presets.len())
        {
            self.studio.presets[idx].set_custom_tip(None);
        }
        ctx.paint_gpu.set_brush_tip(ctx.device, None);
        self.set_status("Brush tip reset to procedural default".to_string());
    }

    /// Clears the active brush's custom grain texture back to the procedural
    /// paper texture and rebinds the default GPU grain buffer.
    pub fn reset_brush_grain(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if let Some(idx) = self
            .studio
            .active_preset
            .filter(|i| *i < self.studio.presets.len())
        {
            self.studio.presets[idx].set_custom_grain(None);
        }
        ctx.paint_gpu.set_brush_grain(ctx.device, None);
        self.set_status("Brush grain reset to procedural default".to_string());
    }

    // ---- Phase C.2: canvas background controls -----------------------------
}
