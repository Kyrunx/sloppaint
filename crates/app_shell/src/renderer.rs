//! Cross-platform `wgpu` renderer shell combining [`GpuShell`] and
//! [`EditorState`] with thin `winit` + `egui` frame wiring.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use glam::Vec2;
use tools_engine::ToolKind;
use winit::window::Window;

use crate::AppError;
use crate::editor_state::{EditorGpuCtx, EditorState};
use crate::gpu_shell::GpuShell;
use crate::ui::{StudioMode, UiActions, draw_studio_ui};

macro_rules! edit_ctx {
    ($self:expr) => {
        EditorGpuCtx {
            device: &$self.gpu.device,
            queue: &$self.gpu.queue,
            paint_gpu: &mut $self.gpu.paint_gpu,
            ref_3d_gpu: Some(&mut $self.gpu.ref_3d_gpu),
            viewport: [$self.gpu.width, $self.gpu.height],
        }
    };
}

/// Thin window-coupled shell pairing [`GpuShell`] with window-free [`EditorState`].
pub struct Renderer {
    gpu: GpuShell,
    editor: EditorState,
}

impl Renderer {
    /// Creates the GPU shell, loads persisted studio config, and initializes editor state.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Surface`], [`AppError::NoAdapter`],
    /// [`AppError::Device`], or [`AppError::NoSurfaceFormat`] if GPU setup fails.
    pub fn new(window: Arc<Window>) -> Result<Self, AppError> {
        let size = window.inner_size();
        let initial_vp = [size.width.max(1), size.height.max(1)];
        let mut editor = EditorState::new_in_memory(initial_vp);
        editor.load_persisted_workspace(initial_vp);
        let [doc_w, doc_h] = editor.studio.readback().document_size();
        let mut gpu = GpuShell::new_for_window(
            window,
            doc_w,
            doc_h,
            editor.studio.presets.first(),
            &editor.mesh_3d,
        )?;
        let max_dim = gpu.max_gpu_tex_dim();
        {
            let mut ctx = EditorGpuCtx {
                device: &gpu.device,
                queue: &gpu.queue,
                paint_gpu: &mut gpu.paint_gpu,
                ref_3d_gpu: Some(&mut gpu.ref_3d_gpu),
                viewport: [gpu.width, gpu.height],
            };
            editor.install_initial_gpu(max_dim, &mut ctx);
        }
        Ok(Self { gpu, editor })
    }

    /// Finishes or cancels any active stroke/tool drag cleanly before backgrounding.
    pub fn cancel_or_end_active_input(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.cancel_or_end_active_input(&mut ctx);
    }

    /// Drops the OS swapchain surface before Android/iOS destroys the native window on suspend,
    /// keeping the `Device`, `Queue`, canvas tiles, and GPU pipelines alive in memory.
    pub fn suspend_surface(&mut self) {
        self.cancel_or_end_active_input();
        self.gpu.suspend_surface();
    }

    /// Rebuilds the swapchain surface on resume or swapchain loss using the existing `wgpu::Instance`
    /// and re-uploads/recomposites canvas tiles cleanly so backgrounded Android/GLES devices never clear artwork.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Surface`] or [`AppError::NoSurfaceFormat`] if surface creation fails.
    pub fn recreate_surface(&mut self, window: Arc<Window>) -> Result<(), AppError> {
        self.suspend_surface();
        self.gpu.recreate_surface(window)?;
        let mut ctx = edit_ctx!(self);
        self.editor.recomposite_tiles(None, &mut ctx);
        Ok(())
    }

    /// Rebuilds the full `wgpu` instance/adapter/device and GPU pipelines after catastrophic
    /// device loss while keeping the CPU document, animation timeline, undo stack, and studio state intact.
    ///
    /// # Errors
    ///
    /// Returns an [`AppError`] if GPU initialization still fails.
    pub fn rebuild_gpu_for_window(&mut self, window: Arc<Window>) -> Result<(), AppError> {
        self.suspend_surface();
        let [doc_w, doc_h] = self.editor.studio.readback().document_size();
        let active_preset = self
            .editor
            .studio
            .active_preset
            .and_then(|idx| self.editor.studio.presets.get(idx));
        self.gpu
            .rebuild_for_window(window, doc_w, doc_h, active_preset, &self.editor.mesh_3d)?;
        self.editor.studio.max_gpu_tex_dim = self.gpu.max_gpu_tex_dim();
        self.editor.tex_3d_paint_dirty = true;
        let mut ctx = edit_ctx!(self);
        self.editor.recomposite_tiles(None, &mut ctx);
        Ok(())
    }

    /// Updates swapchain size after window resize (including screen rotation).
    pub fn resize(&mut self, width: u32, height: u32) {
        self.gpu.resize(width, height);
        self.editor
            .sync_viewport_size([self.gpu.width, self.gpu.height]);
    }

    /// Toggles the Studio Preferences window (`Ctrl+,`).
    pub fn toggle_preferences_window(&mut self) {
        self.editor.studio.view.show_preferences_window =
            !self.editor.studio.view.show_preferences_window;
    }

    /// Mouse wheel / trackpad zoom speed multiplier from user preferences.
    #[must_use]
    pub fn wheel_zoom_speed(&self) -> f32 {
        self.editor
            .studio
            .preferences
            .wheel_zoom_speed
            .clamp(0.4, 2.5)
    }

    /// Whether 2-finger tap undo and 3-finger tap redo touch gestures are enabled in preferences.
    #[must_use]
    pub fn touch_undo_redo_enabled(&self) -> bool {
        self.editor.studio.preferences.touch_undo_redo_gestures
    }

    /// Switches active tool, committing any open stroke/session or beginning transform when needed.
    pub fn set_active_tool(&mut self, next: ToolKind) {
        let mut ctx = edit_ctx!(self);
        self.editor.set_active_tool(next, &mut ctx);
    }

    /// Updates latest cursor position for live brush ring preview.
    pub fn set_cursor_pos(&mut self, screen_pos: [f32; 2]) {
        self.editor.set_cursor_pos(screen_pos);
    }

    /// `true` while an interactive text-editing session is live.
    #[must_use]
    pub fn is_editing(&self) -> bool {
        self.editor.is_editing()
    }

    /// Starts a text-editing session at `screen_pos` when the Text tool is active.
    pub fn try_begin_text_session(&mut self, screen_pos: [f32; 2]) -> bool {
        let mut ctx = edit_ctx!(self);
        self.editor.try_begin_text_session(screen_pos, &mut ctx)
    }

    /// Inserts IME/keyboard text at the caret and re-composites the preview.
    pub fn text_insert(&mut self, text: &str) {
        let mut ctx = edit_ctx!(self);
        self.editor.text_insert(text, &mut ctx);
    }

    /// Deletes the character before the caret.
    pub fn text_backspace(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.text_backspace(&mut ctx);
    }

    /// Deletes the character at the caret.
    pub fn text_delete_forward(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.text_delete_forward(&mut ctx);
    }

    /// Moves the caret by `delta` characters.
    pub fn text_move_caret(&mut self, delta: isize) {
        self.editor.text_move_caret(delta);
    }

    /// Moves the caret to the buffer start.
    pub fn text_caret_home(&mut self) {
        self.editor.text_caret_home();
    }

    /// Moves the caret to the buffer end.
    pub fn text_caret_end(&mut self) {
        self.editor.text_caret_end();
    }

    /// Applies the live text session: pushes one undo entry, stores the spec on the layer, and re-composites.
    pub fn commit_text_session(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.commit_text_session(&mut ctx);
    }

    /// Cancels the live text session, restoring the pre-session pixels.
    pub fn cancel_text_session(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.cancel_text_session(&mut ctx);
    }

    /// Loads a user font file into the project font table.
    pub fn load_font_file(&mut self, path: &Path) {
        let mut ctx = edit_ctx!(self);
        self.editor.load_font_file(path, &mut ctx);
    }

    /// Returns `true` when the Home launcher or in-app file explorer modal blocks canvas input.
    #[must_use]
    pub fn is_modal_open(&self) -> bool {
        self.editor.is_modal_open()
    }

    /// Returns `true` when `canvas_pos` lies inside `[0, document_width) x [0, document_height)`.
    #[must_use]
    pub fn is_inside_canvas(&self, canvas_pos: Vec2) -> bool {
        self.editor.is_inside_canvas(canvas_pos)
    }

    /// Begins a tool interaction at `screen_pos`.
    pub fn begin_stroke(&mut self, screen_pos: [f32; 2], pressure: f32, timestamp_ms: u64) {
        let mut ctx = edit_ctx!(self);
        self.editor
            .begin_stroke(screen_pos, pressure, timestamp_ms, &mut ctx);
    }

    /// Returns `true` when painting directly onto the 3D mesh surface (`.3dslop` mode in 3D view).
    #[must_use]
    pub fn is_3d_paint_viewport_active(&self) -> bool {
        self.editor.is_3d_paint_viewport_active()
    }

    /// Orbits or pans the 3D viewport camera (`pan = false` -> orbit, `pan = true` -> screen pan).
    pub fn orbit_or_pan_3d(&mut self, dx: f32, dy: f32, pan: bool) {
        self.editor.orbit_or_pan_3d(dx, dy, pan);
    }

    /// Zooms the 3D texture-painting camera by multiplicative factor.
    pub fn zoom_3d(&mut self, factor: f32) {
        self.editor.zoom_3d(factor);
    }

    /// Begins a stylus/touch interaction supplying normalized tilt axes (`[-1.0, 1.0]`).
    pub fn begin_stroke_with_tilt(
        &mut self,
        screen_pos: [f32; 2],
        pressure: f32,
        tilt: [f32; 2],
        timestamp_ms: u64,
    ) {
        let mut ctx = edit_ctx!(self);
        self.editor
            .begin_stroke_with_tilt(screen_pos, pressure, tilt, timestamp_ms, &mut ctx);
    }

    /// Advances an active tool drag at `screen_pos`.
    pub fn move_stroke(&mut self, screen_pos: [f32; 2], pressure: f32, timestamp_ms: u64) {
        let mut ctx = edit_ctx!(self);
        self.editor
            .move_stroke(screen_pos, pressure, timestamp_ms, &mut ctx);
    }

    /// Advances an active stylus/touch drag supplying normalized tilt axes.
    pub fn move_stroke_with_tilt(
        &mut self,
        screen_pos: [f32; 2],
        pressure: f32,
        tilt: [f32; 2],
        timestamp_ms: u64,
    ) {
        let mut ctx = edit_ctx!(self);
        self.editor
            .move_stroke_with_tilt(screen_pos, pressure, tilt, timestamp_ms, &mut ctx);
    }

    /// Finishes the active stroke/tool/selection drag and commits undo history.
    pub fn end_stroke(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.end_stroke(&mut ctx);
    }

    /// Cancels an in-progress tentative touch stroke cleanly.
    pub fn cancel_stroke(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.cancel_stroke(&mut ctx);
    }

    /// Undoes the latest canvas edit (`Ctrl+Z`).
    pub fn undo(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.undo(&mut ctx);
    }

    /// Redoes the latest undone edit (`Ctrl+Y`).
    pub fn redo(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.redo(&mut ctx);
    }

    /// Deletes pixels inside the active selection (`Delete` key / UI button).
    pub fn delete_selected_pixels(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.delete_selected_pixels(&mut ctx);
    }

    /// Selects the full canvas (`Ctrl+A`).
    pub fn select_all(&mut self) {
        self.editor.select_all();
    }

    /// Clears any active pixel selection (`Ctrl+D`).
    pub fn clear_selection(&mut self) {
        self.editor.clear_selection();
    }

    /// Inverts the active pixel selection (`Ctrl+Shift+I`).
    pub fn invert_selection(&mut self) {
        self.editor.invert_selection();
    }

    /// Copies the active selection (or whole active layer) into the canvas clipboard (`Ctrl+C`).
    pub fn copy_canvas(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.copy_canvas(&mut ctx);
    }

    /// Cuts the active selection (or whole active layer) into clipboard with undo (`Ctrl+X`).
    pub fn cut_canvas(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.cut_canvas(&mut ctx);
    }

    /// Pastes clipboard contents onto a new layer (or active layer if `in_place`) in live Transform mode (`Ctrl+V`).
    pub fn paste_canvas(&mut self, in_place: bool) {
        let mut ctx = edit_ctx!(self);
        self.editor.paste_canvas(in_place, &mut ctx);
    }

    /// Commits any active floating transform (`Enter` key / UI Apply).
    pub fn commit_transform_session(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.commit_transform_session(&mut ctx);
    }

    /// Cancels any active floating transform (`Escape` key / UI Cancel).
    pub fn cancel_transform_session(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.cancel_transform_session(&mut ctx);
    }

    /// Scales the active brush or pixel-tool radius by `factor` (`[` / `]` shortcuts).
    pub fn adjust_brush_size(&mut self, factor: f32) {
        self.editor.adjust_brush_size(factor);
    }

    /// Saves immediately to the active `.slop` / `.3dslop` path, or opens its Save dialog.
    pub fn quick_save_slop(&mut self) {
        self.editor.quick_save_slop();
    }

    /// Opens the native / in-app Save As `.slop` or `.3dslop` dialog for the active mode.
    pub fn trigger_save_as_slop_dialog(&mut self) {
        self.editor.trigger_save_as_slop_dialog();
    }

    /// Opens the native / in-app Open `.slop` or `.3dslop` dialog for the active mode.
    pub fn trigger_open_slop_dialog(&mut self) {
        self.editor.trigger_open_slop_dialog();
    }

    /// Returns `true` if a popup, transform, or selection was active and dismissed on Escape.
    pub fn handle_escape(&mut self) -> bool {
        let mut ctx = edit_ctx!(self);
        self.editor.handle_escape(&mut ctx)
    }

    /// Pans the canvas camera by `(dx, dy)` physical pixels.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.editor.pan_by(dx, dy);
    }

    /// Zooms the canvas camera around `(screen_x, screen_y)`.
    pub fn zoom_at(&mut self, screen_x: f32, screen_y: f32, factor: f32) {
        self.editor.zoom_at(screen_x, screen_y, factor);
    }

    /// Rotates the canvas viewport around `(screen_x, screen_y)`.
    pub fn rotate_at(&mut self, screen_x: f32, screen_y: f32, delta_rad: f32) {
        self.editor.rotate_at(screen_x, screen_y, delta_rad);
    }

    /// Sets the bottom/status feedback banner message.
    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.editor.set_status(msg);
    }

    /// Returns the next scheduled autosave deadline when autosave is enabled and unsaved edits exist.
    #[must_use]
    pub fn next_autosave_deadline(&self) -> Option<Instant> {
        self.editor.next_autosave_deadline()
    }

    /// Runs an interval autosave if enabled, dirty, due, and no active pointer stroke is mid-flight.
    pub fn maybe_autosave(&mut self) -> bool {
        self.editor.maybe_autosave()
    }

    /// Immediately writes the overwriting autosave project if autosave is enabled and dirty.
    pub fn flush_autosave_if_dirty(&mut self) -> bool {
        self.editor.flush_autosave_if_dirty()
    }

    /// Persists an active drawing session on background/suspend/low-memory.
    pub fn save_background_session(&mut self) {
        self.editor.save_background_session();
    }

    /// Clears the background session marker.
    pub fn clear_session_restore_flag(&self) {
        self.editor.clear_session_restore_flag();
    }

    /// Returns `true` when animation playback is currently running.
    #[must_use]
    pub fn is_anim_playing(&self) -> bool {
        self.editor.is_anim_playing()
    }

    /// Returns `true` when Palm Rejection (stylus-only drawing) is enabled.
    #[must_use]
    pub fn palm_rejection_enabled(&self) -> bool {
        self.editor.palm_rejection_enabled()
    }

    /// Polls any in-flight native file dialog and applies chosen paths; returns `true` if UI changed.
    pub fn poll_file_dialog(&mut self) -> bool {
        let mut ctx = edit_ctx!(self);
        self.editor.poll_file_dialog(&mut ctx)
    }

    /// Selects preset `idx` from [`StudioState::presets`] and uploads its tip and grain bitmaps to GPU.
    pub fn apply_brush_preset(&mut self, idx: usize) {
        let mut ctx = edit_ctx!(self);
        self.editor.apply_brush_preset(idx, &mut ctx);
    }

    /// Loads an image file as the active brush's custom tip mask.
    pub fn load_custom_brush_tip_path(&mut self, path: &Path) {
        let mut ctx = edit_ctx!(self);
        self.editor.load_custom_brush_tip_path(path, &mut ctx);
    }

    /// Loads an image file as the active brush's custom paper/grain texture.
    pub fn load_custom_brush_grain_path(&mut self, path: &Path) {
        let mut ctx = edit_ctx!(self);
        self.editor.load_custom_brush_grain_path(path, &mut ctx);
    }

    /// Clears the active brush's custom tip mask back to the procedural dab falloff.
    pub fn reset_brush_tip(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.reset_brush_tip(&mut ctx);
    }

    /// Clears the active brush's custom grain texture back to the procedural paper texture.
    pub fn reset_brush_grain(&mut self) {
        let mut ctx = edit_ctx!(self);
        self.editor.reset_brush_grain(&mut ctx);
    }

    /// Switches the canvas background between checkerboard (`0`), solid color (`1`), and tiled texture (`2`).
    pub fn set_canvas_bg_mode(&mut self, mode: u32) {
        let mut ctx = edit_ctx!(self);
        self.editor.set_canvas_bg_mode(mode, &mut ctx);
    }

    /// Sets the linear-RGBA tint used by the solid and tiled background modes.
    pub fn set_canvas_bg_tint(&mut self, tint: [f32; 4]) {
        let mut ctx = edit_ctx!(self);
        self.editor.set_canvas_bg_tint(tint, &mut ctx);
    }

    /// Sets how many canvas pixels one tiled-texture repeat covers (clamped >= 1).
    pub fn set_canvas_bg_tile_scale(&mut self, scale: f32) {
        let mut ctx = edit_ctx!(self);
        self.editor.set_canvas_bg_tile_scale(scale, &mut ctx);
    }

    /// Sets the paper-tooth strength `[0.0, 1.0]` coupled into impasto shading.
    pub fn set_canvas_bg_paper_tooth(&mut self, tooth: f32) {
        let mut ctx = edit_ctx!(self);
        self.editor.set_canvas_bg_paper_tooth(tooth, &mut ctx);
    }

    /// Loads an image file as the tiled canvas background texture.
    pub fn load_canvas_bg_texture_path(&mut self, path: &Path) {
        let mut ctx = edit_ctx!(self);
        self.editor.load_canvas_bg_texture_path(path, &mut ctx);
    }

    /// Removes a single brush preset by index, updating selection and GPU tip/grain masks.
    pub fn delete_brush_preset(&mut self, idx: usize) {
        let mut ctx = edit_ctx!(self);
        self.editor.delete_brush_preset(idx, &mut ctx);
    }

    /// Removes all presets imported from `source_path`, updating active selection and GPU masks.
    pub fn delete_brush_pack(&mut self, source_path: &str) {
        let mut ctx = edit_ctx!(self);
        self.editor.delete_brush_pack(source_path, &mut ctx);
    }

    /// Imports an `.abr`, `.sut`, `.brush`, or `.brushset` file from disk.
    pub fn import_brush_path(&mut self, path: &Path) {
        let mut ctx = edit_ctx!(self);
        self.editor.import_brush_path(path, &mut ctx);
    }

    /// Updates active hovered drag-and-drop file path for visual overlay feedback.
    pub fn set_hovered_drop(&mut self, path: Option<PathBuf>) {
        self.editor.set_hovered_drop(path);
    }

    /// Imports a dropped file from the OS window manager.
    pub fn import_dropped_file(&mut self, path: &Path) {
        let mut ctx = edit_ctx!(self);
        self.editor.import_dropped_file(path, &mut ctx);
    }

    /// Renders the composited multi-layer canvas and egui studio UI for one frame.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::SurfaceLost`] or [`AppError::SurfaceValidation`] on
    /// fatal swapchain errors.
    pub fn render(
        &mut self,
        window: &Window,
        egui_state: &mut egui_winit::State,
    ) -> Result<(), AppError> {
        let Some(frame) = self.gpu.current_surface_texture()? else {
            return Ok(());
        };
        let frame_t0 = Instant::now();
        self.editor.profiler.begin_frame();

        {
            let mut ctx = edit_ctx!(self);
            self.editor.tick_and_flush_before_ui(&mut ctx);
        }

        self.editor.last_ppp = (window.scale_factor() as f32).max(0.5);
        self.editor
            .sync_viewport_size([self.gpu.width, self.gpu.height]);
        let overlay = self.editor.build_overlay();
        #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
        let mut raw_input = egui_state.take_egui_input(window);
        #[cfg(target_os = "android")]
        {
            let has_paste = raw_input
                .events
                .iter()
                .any(|e| matches!(e, egui::Event::Paste(_)));
            let wants_paste = raw_input.events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::Key {
                        key: egui::Key::V,
                        pressed: true,
                        modifiers,
                        ..
                    } if modifiers.command
                )
            });
            if wants_paste
                && !has_paste
                && let Some(text) = crate::mobile_stubs::get_system_clipboard_text()
            {
                raw_input.events.push(egui::Event::Paste(text));
            }
        }
        let mut ui_actions = UiActions::default();
        let ui_t0 = Instant::now();
        let mut full_output = egui_state.egui_ctx().run_ui(raw_input, |ctx| {
            ui_actions = draw_studio_ui(
                ctx,
                &mut self.editor.studio,
                &mut self.editor.doc,
                &mut self.editor.timeline,
                &mut self.editor.mesh_3d,
                &self.editor.selection,
                &overlay,
            );
        });
        let ui_ms = ui_t0.elapsed().as_secs_f32() * 1000.0;
        #[cfg(target_os = "android")]
        for cmd in &full_output.platform_output.commands {
            if let egui::OutputCommand::CopyText(text) = cmd {
                crate::mobile_stubs::set_system_clipboard_text(text);
            }
        }
        egui_state.handle_platform_output(window, full_output.platform_output);
        {
            let mut ctx = edit_ctx!(self);
            self.editor.apply_ui_actions(ui_actions, &mut ctx);
        }
        if self.editor.timeline.playback.playing {
            window.request_redraw();
        }

        let [doc_w, doc_h] = self.editor.studio.readback().document_size();
        self.gpu
            .paint_gpu
            .set_desk_color(self.editor.studio.preferences.theme.desk_linear_rgb());
        self.gpu.paint_gpu.update_uniforms(
            &self.gpu.queue,
            [self.gpu.width, self.gpu.height],
            self.editor.camera,
            [doc_w, doc_h],
            self.editor.studio.impasto_strength,
            crate::paint_gpu::impasto_light_dir_from_angles(
                self.editor.studio.impasto_light_angle_deg,
                self.editor.studio.impasto_light_elevation_deg,
            ),
        );

        let pixels_per_point = full_output.pixels_per_point;
        let clipped_primitives = egui_state
            .egui_ctx()
            .tessellate(full_output.shapes, pixels_per_point);

        let screen_desc = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.gpu.width, self.gpu.height],
            pixels_per_point,
        };

        for (id, image_deltas) in &full_output.textures_delta.set {
            for image_delta in image_deltas {
                self.gpu.egui_renderer.update_texture(
                    &self.gpu.device,
                    &self.gpu.queue,
                    *id,
                    image_delta,
                );
            }
        }

        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("studio_frame_encoder"),
            });

        let extra_cmds = self.gpu.egui_renderer.update_buffers(
            &self.gpu.device,
            &self.gpu.queue,
            &mut encoder,
            &clipped_primitives,
            &screen_desc,
        );

        let in_3d_paint_view = self.editor.is_3d_paint_viewport_active();
        if self.editor.studio.studio_mode == StudioMode::TexturePaint3D {
            self.gpu.ref_3d_gpu.ensure_paint_texture(
                &self.gpu.device,
                &self.gpu.queue,
                doc_w,
                doc_h,
            );
            if self.editor.tex_3d_paint_dirty {
                self.gpu.ref_3d_gpu.clear_paint_texture(&self.gpu.queue);
                self.gpu.paint_gpu.copy_composed_to_texture(
                    &mut encoder,
                    self.gpu.ref_3d_gpu.paint_texture(),
                    doc_w,
                    doc_h,
                );
                self.editor.tex_3d_paint_dirty = false;
            }
        }

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("studio_canvas_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: if in_3d_paint_view { 0.015 } else { 0.0065 },
                            g: if in_3d_paint_view { 0.019 } else { 0.0095 },
                            b: if in_3d_paint_view { 0.036 } else { 0.023 },
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !in_3d_paint_view {
                pass.set_viewport(
                    0.0,
                    0.0,
                    self.gpu.width as f32,
                    self.gpu.height as f32,
                    0.0,
                    1.0,
                );
                pass.set_scissor_rect(0, 0, self.gpu.width, self.gpu.height);
                self.gpu.paint_gpu.render_canvas(&mut pass);
            }
        }

        let is_srgb = self.gpu.surface_format.is_srgb();
        if in_3d_paint_view || self.editor.studio.camera_3d.enabled {
            self.gpu.ref_3d_gpu.render(
                &self.gpu.device,
                &self.gpu.queue,
                &mut encoder,
                &view,
                self.gpu.width,
                self.gpu.height,
                &self.editor.studio.camera_3d,
                self.editor.mesh_3d.material_color,
                in_3d_paint_view,
                is_srgb,
            );
        }

        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("studio_egui_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            pass.set_viewport(
                0.0,
                0.0,
                self.gpu.width as f32,
                self.gpu.height as f32,
                0.0,
                1.0,
            );
            pass.set_scissor_rect(0, 0, self.gpu.width, self.gpu.height);
            self.gpu
                .egui_renderer
                .render(&mut pass, &clipped_primitives, &screen_desc);
        }

        let mut cmds = extra_cmds;
        cmds.push(encoder.finish());
        self.gpu.queue.submit(cmds);
        self.gpu.queue.present(frame);

        self.editor.profiler.commit_frame_with_mem(
            frame_t0.elapsed().as_secs_f32() * 1000.0,
            ui_ms,
            self.gpu.paint_gpu.gpu_tile_count(),
            self.gpu.paint_gpu.gpu_vram_bytes(),
            self.gpu.paint_gpu.evicted_tile_count(),
            self.editor.history.undo_len(),
            self.editor.history.total_bytes(),
        );

        for id in &full_output.textures_delta.free {
            self.gpu.egui_renderer.free_texture(id);
        }
        full_output.textures_delta.clear();

        Ok(())
    }
}
