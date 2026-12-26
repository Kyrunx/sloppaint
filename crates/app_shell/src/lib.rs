//! Cross-platform application shell: `winit` event loop + `wgpu` wet-paint
//! renderer + `egui` UI overlay.
//!
//! Desktop entry point: [`run_desktop`].
//! Mobile entry points: [`mobile_stubs::android_main`] (Android) and
//! [`mobile_stubs::run_ios`] (iOS).

pub mod app_icon;
pub mod collab;
pub(crate) mod editor_state;
pub(crate) mod gpu_shell;
pub(crate) mod history;
pub mod launcher_previews;
pub mod mobile_stubs;
pub mod native_dialog;
pub mod paint_gpu;
pub mod profiling;
pub mod ref_3d_gpu;
pub mod ref_panel;
pub mod renderer;
pub(crate) mod studio_state;
pub mod text_session;
pub mod ui;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use winit::application::ApplicationHandler;
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use crate::mobile_stubs::{GestureOutput, TouchGestureRecognizer};
use crate::renderer::Renderer;
use crate::studio_state::ImeTracker;

/// Brand display font (Mango Fill, CC0) used for the sloppaint wordmark and headings.
const BRAND_FONT_BYTES: &[u8] = include_bytes!("fonts/MangoFill.otf");

/// Creates the shared egui context with sloppaint's brand font installed as a
/// named [`egui::FontFamily`] (see [`crate::ui::brand_font`]).
pub(crate) fn sloppaint_egui_context() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.add_font(egui::FontInsert::new(
        crate::ui::BRAND_FONT_NAME,
        egui::FontData::from_static(BRAND_FONT_BYTES),
        vec![egui::InsertFontFamily {
            family: egui::FontFamily::Name(crate::ui::BRAND_FONT_NAME.into()),
            priority: egui::FontPriority::Highest,
        }],
    ));
    ctx
}

/// Typed errors for the application shell.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Window creation failed.
    #[error("failed to create window: {0}")]
    Window(#[from] winit::error::OsError),

    /// The winit event loop failed.
    #[error("event loop error: {0}")]
    EventLoop(#[from] winit::error::EventLoopError),

    /// Surface creation for the window failed.
    #[error("failed to create GPU surface: {0}")]
    Surface(#[from] wgpu::CreateSurfaceError),

    /// No compatible GPU adapter was found.
    #[error("no compatible GPU adapter found")]
    NoAdapter,

    /// Device creation failed.
    #[error("failed to request GPU device: {0}")]
    Device(#[from] wgpu::RequestDeviceError),

    /// The surface advertises no usable texture format.
    #[error("surface has no usable texture format")]
    NoSurfaceFormat,

    /// The GPU surface was lost.
    #[error("GPU surface was lost")]
    SurfaceLost,

    /// The GPU surface failed validation.
    #[error("GPU surface failed validation")]
    SurfaceValidation,

    /// Requested mobile entrypoint is only active on that mobile OS target.
    #[error("mobile entrypoint unavailable on this host OS")]
    MobileUnsupported,
}

/// Desktop entry point: runs the winit event loop until closed.
///
/// # Errors
///
/// Returns [`AppError::EventLoop`] if event loop creation or execution fails.
pub fn run_desktop() -> Result<(), AppError> {
    let event_loop = winit::event_loop::EventLoop::new()?;
    let mut app = App::new();
    event_loop.run_app(&mut app)?;
    Ok(())
}

/// Shared cross-platform `winit` application handler used by desktop, Android, and iOS.
pub(crate) struct App {
    // Drop GPU/egui state before the backing Window handle on shutdown.
    renderer: Option<Renderer>,
    egui_state: Option<egui_winit::State>,
    window: Option<Arc<Window>>,
    start_time: Instant,
    pointer_pos: [f32; 2],
    painting: bool,
    panning: bool,
    space_held: bool,
    suspended: bool,
    modifiers: winit::keyboard::ModifiersState,
    gesture: TouchGestureRecognizer,
    ui_touch_ids: HashSet<u64>,
    ime: ImeTracker,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    #[must_use]
    pub fn new() -> Self {
        Self {
            window: None,
            renderer: None,
            egui_state: None,
            start_time: Instant::now(),
            pointer_pos: [0.0, 0.0],
            painting: false,
            panning: false,
            space_held: false,
            suspended: false,
            modifiers: winit::keyboard::ModifiersState::empty(),
            gesture: TouchGestureRecognizer::default(),
            ui_touch_ids: HashSet::new(),
            ime: ImeTracker::new(),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.start_time.elapsed().as_millis() as u64
    }

    /// Synchronizes platform IME permission with `renderer.is_editing()`.
    /// Must run after every UI-swallowed event and every render pass so sessions started
    /// or ended by UI actions/toolbar buttons update OS IME immediately.
    fn sync_ime_allowed(&mut self) {
        if let (Some(window), Some(renderer)) = (&self.window, &self.renderer)
            && let Some(next) = self.ime.sync(renderer.is_editing())
        {
            window.set_ime_allowed(next);
        }
    }

    fn recover_window_surface(&mut self, window: &Arc<Window>) {
        let Some(renderer) = &mut self.renderer else {
            return;
        };
        if let Err(err) = renderer.recreate_surface(Arc::clone(window)) {
            log::warn!("surface recreation failed ({err}); rebuilding GPU pipelines");
            if let Err(rebuild_err) = renderer.rebuild_gpu_for_window(Arc::clone(window)) {
                log::error!("GPU recovery failed: {rebuild_err}");
                return;
            }
            let egui_ctx = sloppaint_egui_context();
            self.egui_state = Some(egui_winit::State::new(
                egui_ctx,
                egui::ViewportId::ROOT,
                window,
                Some(window.scale_factor() as f32),
                None,
                None,
            ));
        }
        window.request_redraw();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.suspended = false;
        if let Some(window) = self.window.clone() {
            // Mobile & desktop wake/resume: recreate swapchain surface (or rebuild GPU if device lost).
            self.recover_window_surface(&window);
            return;
        }

        let mut attributes = Window::default_attributes().with_title("sloppaint");
        if let Some(icon) = crate::app_icon::window_icon() {
            attributes = attributes.with_window_icon(Some(icon));
        }
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(err) => {
                log::error!("window creation failed: {err}");
                event_loop.exit();
                return;
            }
        };

        let egui_ctx = sloppaint_egui_context();
        let egui_state = egui_winit::State::new(
            egui_ctx,
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );

        match Renderer::new(Arc::clone(&window)) {
            Ok(renderer) => {
                window.request_redraw();
                self.renderer = Some(renderer);
                self.egui_state = Some(egui_state);
                self.window = Some(window);
            }
            Err(err) => {
                log::error!("renderer initialization failed: {err}");
                event_loop.exit();
            }
        }
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.suspended = true;
        self.painting = false;
        self.panning = false;
        self.space_held = false;
        self.gesture.reset();
        self.ui_touch_ids.clear();
        if let Some(renderer) = &mut self.renderer {
            // Commits open strokes and any live text session cleanly before persisting background state.
            renderer.cancel_or_end_active_input();
            renderer.save_background_session();
            renderer.suspend_surface();
        }
        self.sync_ime_allowed();
        event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
    }

    fn memory_warning(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(renderer) = &mut self.renderer {
            renderer.save_background_session();
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(renderer) = &mut self.renderer {
            #[cfg(any(target_os = "android", target_os = "ios"))]
            renderer.save_background_session();
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                let _ = renderer.flush_autosave_if_dirty();
                renderer.clear_session_restore_flag();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let is_pointer_release = matches!(
            event,
            WindowEvent::MouseInput {
                state: ElementState::Released,
                ..
            } | WindowEvent::Touch(winit::event::Touch {
                phase: TouchPhase::Ended | TouchPhase::Cancelled,
                ..
            })
        );
        let is_pointer_press_or_wheel = matches!(
            event,
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                ..
            } | WindowEvent::MouseWheel { .. }
                | WindowEvent::Touch(winit::event::Touch {
                    phase: TouchPhase::Started,
                    ..
                })
        );
        let active_canvas_drag = self.painting || self.panning || self.gesture.is_dragging();
        let never_swallow = is_never_swallowed_window_event(&event);
        let modal_open = self.renderer.as_ref().is_some_and(Renderer::is_modal_open);
        let is_modal_blocked_input = modal_open
            && matches!(
                event,
                WindowEvent::MouseInput { .. }
                    | WindowEvent::CursorMoved { .. }
                    | WindowEvent::MouseWheel { .. }
                    | WindowEvent::Touch(_)
            );

        if should_forward_to_egui(active_canvas_drag, is_pointer_release)
            && let (Some(window), Some(egui_state)) = (&self.window, &mut self.egui_state)
        {
            let response = egui_state.on_window_event(window, &event);
            if response.repaint {
                window.request_redraw();
            }
            if is_modal_blocked_input {
                if let WindowEvent::Touch(ref touch) = event
                    && matches!(touch.phase, TouchPhase::Ended | TouchPhase::Cancelled)
                {
                    self.ui_touch_ids.remove(&touch.id);
                }
                return;
            }
            let ctx = egui_state.egui_ctx();
            let ppp = ctx.pixels_per_point().max(1.0);
            let mut touch_hit_ui = false;
            let event_pos_pt = match &event {
                WindowEvent::Touch(touch) => Some(egui::pos2(
                    touch.location.x as f32 / ppp,
                    touch.location.y as f32 / ppp,
                )),
                WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::CursorMoved { .. } => Some(egui::pos2(
                    self.pointer_pos[0] / ppp,
                    self.pointer_pos[1] / ppp,
                )),
                _ => None,
            };
            let pos_over_ui = event_pos_pt.is_some_and(|p| is_pos_over_egui(ctx, p));
            if let WindowEvent::Touch(touch) = &event {
                if touch.phase == TouchPhase::Started {
                    if pos_over_ui || ctx.egui_wants_pointer_input() {
                        self.ui_touch_ids.insert(touch.id);
                    }
                    touch_hit_ui = self.ui_touch_ids.contains(&touch.id);
                } else if matches!(touch.phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                    touch_hit_ui = self.ui_touch_ids.remove(&touch.id);
                } else {
                    touch_hit_ui = self.ui_touch_ids.contains(&touch.id);
                }
            }
            let over_ui_area =
                ctx.is_pointer_over_egui() || ctx.egui_wants_pointer_input() || pos_over_ui;
            if should_swallow_for_ui(
                active_canvas_drag,
                never_swallow,
                is_pointer_press_or_wheel,
                response.consumed || touch_hit_ui,
                over_ui_area,
            ) {
                self.sync_ime_allowed();
                return;
            }
        } else if is_modal_blocked_input {
            self.sync_ime_allowed();
            return;
        }

        self.sync_ime_allowed();
        let ts = self.elapsed_ms();
        let Some(renderer) = &mut self.renderer else {
            return;
        };

        match event {
            WindowEvent::CloseRequested => {
                renderer.clear_session_restore_flag();
                event_loop.exit();
            }

            WindowEvent::RedrawRequested => {
                if self.suspended {
                    return;
                }
                if let (Some(window), Some(egui_state)) =
                    (self.window.clone(), &mut self.egui_state)
                    && let Err(err) = renderer.render(&window, egui_state)
                {
                    log::error!("render failed: {err}");
                    if matches!(err, AppError::SurfaceLost | AppError::SurfaceValidation) {
                        self.recover_window_surface(&window);
                    }
                }
                // Re-sync IME after render in case UI actions (e.g. Apply/Cancel/tool-switch)
                // opened or ended the text session during the frame.
                self.sync_ime_allowed();
            }

            WindowEvent::Resized(size) => {
                if !self.suspended {
                    renderer.resize(size.width, size.height);
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }

            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if !self.suspended {
                    if let Some(egui_state) = &self.egui_state {
                        egui_state
                            .egui_ctx()
                            .set_pixels_per_point((scale_factor as f32).max(0.5));
                    }
                    if let Some(window) = &self.window {
                        let size = window.inner_size();
                        renderer.resize(size.width, size.height);
                        window.request_redraw();
                    }
                }
            }

            WindowEvent::Focused(focused) => {
                if !focused {
                    let was_painting = self.painting;
                    self.space_held = false;
                    self.panning = false;
                    self.painting = false;
                    self.modifiers = winit::keyboard::ModifiersState::empty();
                    self.gesture.reset();
                    self.ui_touch_ids.clear();
                    if was_painting {
                        renderer.end_stroke();
                    }
                } else if !self.suspended
                    && let Some(window) = &self.window
                {
                    window.request_redraw();
                }
            }

            WindowEvent::HoveredFile(path) => {
                renderer.set_hovered_drop(Some(path));
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }

            WindowEvent::HoveredFileCancelled => {
                renderer.set_hovered_drop(None);
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }

            WindowEvent::DroppedFile(path) => {
                renderer.set_hovered_drop(None);
                renderer.import_dropped_file(&path);
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }

            WindowEvent::ModifiersChanged(new_mods) => {
                self.modifiers = new_mods.state();
            }

            WindowEvent::KeyboardInput { event, .. } => {
                if renderer.is_editing() {
                    // While a text session is live, every key belongs to it.
                    if event.state == ElementState::Pressed {
                        match &event.logical_key {
                            Key::Character(s) => {
                                let blocked_mods = self.modifiers.control_key()
                                    || self.modifiers.super_key()
                                    || self.modifiers.alt_key();
                                if !blocked_mods {
                                    renderer.text_insert(s);
                                }
                            }
                            Key::Named(NamedKey::Enter) => {
                                if self.modifiers.shift_key() {
                                    renderer.text_insert("\n");
                                } else {
                                    renderer.commit_text_session();
                                }
                            }
                            Key::Named(NamedKey::Escape) => renderer.cancel_text_session(),
                            Key::Named(NamedKey::Backspace) => renderer.text_backspace(),
                            Key::Named(NamedKey::Delete) => renderer.text_delete_forward(),
                            Key::Named(NamedKey::ArrowLeft) => renderer.text_move_caret(-1),
                            Key::Named(NamedKey::ArrowRight) => renderer.text_move_caret(1),
                            Key::Named(NamedKey::Home) => renderer.text_caret_home(),
                            Key::Named(NamedKey::End) => renderer.text_caret_end(),
                            _ => {}
                        }
                    }
                } else if matches!(event.logical_key, Key::Named(NamedKey::Space))
                    || event.logical_key == Key::Character(" ".into())
                {
                    self.space_held = event.state == ElementState::Pressed;
                } else if event.state == ElementState::Pressed {
                    let ctrl = self.modifiers.control_key() || self.modifiers.super_key();
                    match &event.logical_key {
                        Key::Character(s) if ctrl && s.eq_ignore_ascii_case("z") => {
                            if self.modifiers.shift_key() {
                                renderer.redo();
                            } else {
                                renderer.undo();
                            }
                        }
                        Key::Character(s) if ctrl && s.eq_ignore_ascii_case("y") => {
                            renderer.redo();
                        }
                        Key::Character(s) if ctrl && s.eq_ignore_ascii_case("c") => {
                            renderer.copy_canvas();
                        }
                        Key::Character(s) if ctrl && s.eq_ignore_ascii_case("x") => {
                            renderer.cut_canvas();
                        }
                        Key::Character(s) if ctrl && s.eq_ignore_ascii_case("v") => {
                            renderer.paste_canvas(self.modifiers.shift_key());
                        }
                        Key::Character(s) if ctrl && s.eq_ignore_ascii_case("a") => {
                            renderer.select_all();
                        }
                        Key::Character(s) if ctrl && s.eq_ignore_ascii_case("d") => {
                            renderer.clear_selection();
                        }
                        Key::Character(s)
                            if ctrl
                                && self.modifiers.shift_key()
                                && s.eq_ignore_ascii_case("s") =>
                        {
                            renderer.trigger_save_as_slop_dialog();
                        }
                        Key::Character(s) if ctrl && s.eq_ignore_ascii_case("s") => {
                            renderer.quick_save_slop();
                        }
                        Key::Character(s) if ctrl && s.eq_ignore_ascii_case("o") => {
                            renderer.trigger_open_slop_dialog();
                        }
                        Key::Character(s)
                            if ctrl
                                && self.modifiers.shift_key()
                                && s.eq_ignore_ascii_case("i") =>
                        {
                            renderer.invert_selection();
                        }
                        Key::Character(s) if ctrl && s.as_str() == "," => {
                            renderer.toggle_preferences_window();
                        }
                        Key::Character(s) if s.as_str() == "[" => {
                            renderer.adjust_brush_size(1.0 / 1.15);
                        }
                        Key::Character(s) if s.as_str() == "]" => {
                            renderer.adjust_brush_size(1.15);
                        }
                        Key::Character(s) if !ctrl && s.eq_ignore_ascii_case("b") => {
                            renderer.set_active_tool(tools_engine::ToolKind::Brush);
                        }
                        Key::Character(s) if !ctrl && s.eq_ignore_ascii_case("e") => {
                            renderer.set_active_tool(tools_engine::ToolKind::Eraser);
                        }
                        Key::Character(s) if !ctrl && s.eq_ignore_ascii_case("s") => {
                            renderer.set_active_tool(tools_engine::ToolKind::Smudge);
                        }
                        Key::Character(s) if !ctrl && s.eq_ignore_ascii_case("u") => {
                            renderer.set_active_tool(tools_engine::ToolKind::Blur);
                        }
                        Key::Character(s) if !ctrl && s.eq_ignore_ascii_case("q") => {
                            renderer.set_active_tool(tools_engine::ToolKind::Liquify);
                        }
                        Key::Character(s) if !ctrl && s.eq_ignore_ascii_case("l") => {
                            renderer.set_active_tool(tools_engine::ToolKind::LassoFill);
                        }
                        Key::Character(s) if !ctrl && s.eq_ignore_ascii_case("m") => {
                            renderer.set_active_tool(tools_engine::ToolKind::Select);
                        }
                        Key::Character(s) if ctrl && s.eq_ignore_ascii_case("t") => {
                            renderer.set_active_tool(tools_engine::ToolKind::Transform);
                        }
                        Key::Character(s) if !ctrl && s.eq_ignore_ascii_case("t") => {
                            renderer.set_active_tool(tools_engine::ToolKind::Text);
                            renderer.try_begin_text_session(self.pointer_pos);
                        }
                        Key::Character(s) if !ctrl && s.eq_ignore_ascii_case("i") => {
                            renderer.set_active_tool(tools_engine::ToolKind::Eyedropper);
                        }
                        Key::Character(s) if !ctrl && s.eq_ignore_ascii_case("g") => {
                            renderer.set_active_tool(tools_engine::ToolKind::BucketFill);
                        }
                        Key::Named(NamedKey::Enter) => {
                            renderer.commit_transform_session();
                        }
                        Key::Named(NamedKey::Delete | NamedKey::Backspace) => {
                            renderer.delete_selected_pixels();
                        }
                        Key::Named(NamedKey::Escape) if !renderer.handle_escape() => {
                            event_loop.exit();
                        }
                        _ => {}
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }

            WindowEvent::Ime(ime) => {
                // Deliberate scope choice: `Ime::Preedit` composition underlines are intentionally
                // ignored because `TextBoxSpec` stores plain committed UTF-8 without transient
                // preedit styling; finalized strings arrive via `Ime::Commit`.
                if let Ime::Commit(text) = ime
                    && renderer.is_editing()
                {
                    renderer.text_insert(&text);
                }
            }

            WindowEvent::CursorMoved { position, .. } => {
                let prev = self.pointer_pos;
                let curr = [position.x as f32, position.y as f32];
                self.pointer_pos = curr;
                renderer.set_cursor_pos(curr);

                if self.panning {
                    let dx = curr[0] - prev[0];
                    let dy = curr[1] - prev[1];
                    if renderer.is_3d_paint_viewport_active() {
                        let pan_mode = self.modifiers.shift_key() || self.modifiers.alt_key();
                        renderer.orbit_or_pan_3d(dx, dy, pan_mode);
                    } else {
                        renderer.pan_by(dx, dy);
                    }
                } else if self.painting {
                    renderer.move_stroke(curr, 1.0, ts);
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }

            WindowEvent::MouseInput { state, button, .. } => {
                match (button, state) {
                    (MouseButton::Left, ElementState::Pressed) if !self.space_held => {
                        if !renderer.try_begin_text_session(self.pointer_pos) {
                            self.painting = true;
                            renderer.begin_stroke(self.pointer_pos, 1.0, ts);
                        }
                    }
                    (MouseButton::Left, ElementState::Pressed) if self.space_held => {
                        self.panning = true;
                    }
                    (MouseButton::Right, ElementState::Pressed)
                        if renderer.is_3d_paint_viewport_active() =>
                    {
                        self.panning = true;
                    }
                    (MouseButton::Middle, ElementState::Pressed) => {
                        self.panning = true;
                    }
                    (
                        MouseButton::Left | MouseButton::Right | MouseButton::Middle,
                        ElementState::Released,
                    ) => {
                        if self.painting {
                            renderer.end_stroke();
                        }
                        self.painting = false;
                        self.panning = false;
                    }
                    _ => {}
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }

            WindowEvent::MouseWheel { delta, .. } => {
                let scroll_y = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 40.0,
                    MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
                };
                let factor =
                    (1.0 + scroll_y * 0.0035 * renderer.wheel_zoom_speed()).clamp(0.35, 2.5);
                if renderer.is_3d_paint_viewport_active() {
                    renderer.zoom_3d(factor);
                } else {
                    renderer.zoom_at(self.pointer_pos[0], self.pointer_pos[1], factor);
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }

            WindowEvent::Touch(touch) => {
                self.gesture.palm_rejection = renderer.palm_rejection_enabled();
                let gesture_out = self.gesture.on_touch(&touch, ts);
                if let Some(pos) = primary_touch_pointer_pos(&gesture_out) {
                    self.pointer_pos = pos;
                    renderer.set_cursor_pos(pos);
                }
                match gesture_out {
                    GestureOutput::None => {}
                    GestureOutput::BeginStroke { pos, stylus } => {
                        if !renderer.try_begin_text_session(pos) {
                            self.painting = true;
                            renderer.begin_stroke_with_tilt(
                                pos,
                                stylus.pressure,
                                [stylus.tilt_x, stylus.tilt_y],
                                ts,
                            );
                        }
                    }
                    GestureOutput::MoveStroke { pos, stylus } => {
                        renderer.move_stroke_with_tilt(
                            pos,
                            stylus.pressure,
                            [stylus.tilt_x, stylus.tilt_y],
                            ts,
                        );
                    }
                    GestureOutput::EndStroke => {
                        self.painting = false;
                        renderer.end_stroke();
                    }
                    GestureOutput::CancelStrokeForGesture => {
                        self.painting = false;
                        renderer.cancel_stroke();
                    }
                    GestureOutput::ViewportTransform {
                        pan,
                        pivot,
                        zoom_factor,
                        rotate_rad,
                    } => {
                        if renderer.is_3d_paint_viewport_active() {
                            renderer.orbit_or_pan_3d(pan[0], pan[1], false);
                            renderer.zoom_3d(zoom_factor);
                        } else {
                            renderer.pan_by(pan[0], pan[1]);
                            renderer.zoom_at(pivot[0], pivot[1], zoom_factor);
                            renderer.rotate_at(pivot[0], pivot[1], rotate_rad);
                        }
                    }
                    GestureOutput::TwoFingerTapUndo => {
                        if self.painting {
                            self.painting = false;
                            renderer.cancel_stroke();
                        }
                        if renderer.touch_undo_redo_enabled()
                            && should_allow_touch_history_shortcut(renderer.is_editing())
                        {
                            renderer.undo();
                            renderer.set_status("2-Finger Tap: Undo".to_string());
                        }
                    }
                    GestureOutput::ThreeFingerTapRedo => {
                        if self.painting {
                            self.painting = false;
                            renderer.cancel_stroke();
                        }
                        if renderer.touch_undo_redo_enabled()
                            && should_allow_touch_history_shortcut(renderer.is_editing())
                        {
                            renderer.redo();
                            renderer.set_status("3-Finger Tap: Redo".to_string());
                        }
                    }
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }

            _ => {}
        }
        self.sync_ime_allowed();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.suspended {
            event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
            return;
        }
        if let (Some(window), Some(renderer)) = (&self.window, &mut self.renderer) {
            let dialog_done = renderer.poll_file_dialog();
            let autosaved = renderer.maybe_autosave();
            if dialog_done || autosaved || renderer.is_anim_playing() {
                window.request_redraw();
            }
            if let Some(deadline) = renderer.next_autosave_deadline() {
                event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(deadline));
            } else {
                event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
            }
        }
    }
}

fn is_pos_over_egui(ctx: &egui::Context, pos_pt: egui::Pos2) -> bool {
    let Some(layer) = ctx.layer_id_at(pos_pt) else {
        return false;
    };
    if layer.order == egui::Order::Background {
        let central: Option<egui::Rect> =
            ctx.data(|d| d.get_temp(egui::Id::unique("sloppaint_central_rect")));
        central.is_some_and(|r| !r.contains(pos_pt))
    } else {
        true
    }
}

fn should_forward_to_egui(active_canvas_drag: bool, is_pointer_release: bool) -> bool {
    !active_canvas_drag || is_pointer_release
}

fn should_allow_touch_history_shortcut(text_session_active: bool) -> bool {
    !text_session_active
}

fn primary_touch_pointer_pos(output: &GestureOutput) -> Option<[f32; 2]> {
    match *output {
        GestureOutput::BeginStroke { pos, .. } | GestureOutput::MoveStroke { pos, .. } => Some(pos),
        GestureOutput::None
        | GestureOutput::EndStroke
        | GestureOutput::CancelStrokeForGesture
        | GestureOutput::ViewportTransform { .. }
        | GestureOutput::TwoFingerTapUndo
        | GestureOutput::ThreeFingerTapRedo => None,
    }
}

fn should_swallow_for_ui(
    active_canvas_drag: bool,
    is_redraw_or_resize: bool,
    is_pointer_press_or_wheel: bool,
    egui_consumed: bool,
    over_ui_area: bool,
) -> bool {
    !active_canvas_drag
        && !is_redraw_or_resize
        && (egui_consumed || (is_pointer_press_or_wheel && over_ui_area))
}

fn is_never_swallowed_window_event(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::RedrawRequested
            | WindowEvent::Resized(_)
            | WindowEvent::ScaleFactorChanged { .. }
            | WindowEvent::Focused(_)
            | WindowEvent::ModifiersChanged(_)
            | WindowEvent::DroppedFile(_)
            | WindowEvent::HoveredFile(_)
            | WindowEvent::HoveredFileCancelled
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_release_reaches_egui_without_blocking_canvas_end_stroke() {
        assert!(should_forward_to_egui(true, true));
        assert!(!should_forward_to_egui(true, false));
        // Even if egui consumed the release event, canvas must still receive it to finish the drag.
        assert!(!should_swallow_for_ui(true, false, false, true, true));
    }

    #[test]
    fn pointer_press_over_ui_swallows_canvas_tool() {
        assert!(should_swallow_for_ui(false, false, true, false, true));
        assert!(should_swallow_for_ui(false, false, true, true, false));
        assert!(!should_swallow_for_ui(false, false, true, false, false));
        assert!(!should_swallow_for_ui(false, true, true, true, true));
    }

    #[test]
    fn lifecycle_events_are_never_swallowed_by_ui() {
        assert!(is_never_swallowed_window_event(&WindowEvent::Focused(
            false
        )));
        assert!(is_never_swallowed_window_event(&WindowEvent::Focused(true)));
        assert!(is_never_swallowed_window_event(
            &WindowEvent::RedrawRequested
        ));
        assert!(is_never_swallowed_window_event(
            &WindowEvent::HoveredFileCancelled
        ));
    }

    #[test]
    fn touch_history_shortcut_blocked_during_text_session() {
        assert!(should_allow_touch_history_shortcut(false));
        assert!(!should_allow_touch_history_shortcut(true));
    }

    #[test]
    fn ime_tracker_emits_only_on_edit_state_transitions() {
        let mut tracker = ImeTracker::new();
        assert!(!tracker.is_allowed());
        assert_eq!(tracker.sync(false), None);
        assert_eq!(tracker.sync(true), Some(true));
        assert!(tracker.is_allowed());
        assert_eq!(tracker.sync(true), None);
        assert_eq!(tracker.sync(false), Some(false));
        assert!(!tracker.is_allowed());
        assert_eq!(tracker.sync(false), None);
    }

    #[test]
    fn primary_touch_updates_pointer_pos_only_on_primary_stroke_events() {
        use winit::dpi::PhysicalPosition;
        use winit::event::{DeviceId, Force, Touch, TouchPhase};

        let mut rec = TouchGestureRecognizer::default();
        let down = Touch {
            device_id: DeviceId::dummy(),
            phase: TouchPhase::Started,
            location: PhysicalPosition::new(312.5, 428.0),
            force: None,
            id: 1,
        };
        let out_down = rec.on_touch(&down, 10);
        assert_eq!(primary_touch_pointer_pos(&out_down), Some([312.5, 428.0]));

        let mv = Touch {
            device_id: DeviceId::dummy(),
            phase: TouchPhase::Moved,
            location: PhysicalPosition::new(340.0, 450.0),
            force: None,
            id: 1,
        };
        let out_mv = rec.on_touch(&mv, 20);
        assert_eq!(primary_touch_pointer_pos(&out_mv), Some([340.0, 450.0]));

        let up = Touch {
            device_id: DeviceId::dummy(),
            phase: TouchPhase::Ended,
            location: PhysicalPosition::new(340.0, 450.0),
            force: None,
            id: 1,
        };
        let out_up = rec.on_touch(&up, 30);
        assert_eq!(primary_touch_pointer_pos(&out_up), None);

        // Palm resting with palm rejection enabled must not hijack pointer position.
        rec.palm_rejection = true;
        let palm = Touch {
            device_id: DeviceId::dummy(),
            phase: TouchPhase::Started,
            location: PhysicalPosition::new(10.0, 10.0),
            force: Some(Force::Normalized(1.0)),
            id: 2,
        };
        let out_palm = rec.on_touch(&palm, 40);
        assert_eq!(primary_touch_pointer_pos(&out_palm), None);
        assert_eq!(
            primary_touch_pointer_pos(&GestureOutput::TwoFingerTapUndo),
            None
        );
    }
}
