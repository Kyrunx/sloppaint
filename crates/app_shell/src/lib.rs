//! Cross-platform application shell: winit event loop hosting the wgpu
//! checkerboard renderer (Phase 0 smoke test).
//!
//! Desktop entry point: [`run_desktop`]. Mobile (Android/iOS) entry points
//! are typed stubs until Phase 1 (see [`mobile_stubs`]).

pub mod mobile_stubs;
pub mod renderer;

use std::sync::Arc;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use crate::renderer::Renderer;

/// Typed errors for the application shell.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Window creation failed (platform denied the request, etc.).
    #[error("failed to create window: {0}")]
    Window(#[from] winit::error::OsError),

    /// The winit event loop failed.
    #[error("event loop error: {0}")]
    EventLoop(#[from] winit::error::EventLoopError),

    /// Surface creation for the window failed.
    #[error("failed to create GPU surface: {0}")]
    Surface(#[from] wgpu::CreateSurfaceError),

    /// No GPU adapter compatible with the surface was found.
    #[error("no compatible GPU adapter found")]
    NoAdapter,

    /// Device creation failed (requested features/limits unsupported, etc.).
    #[error("failed to request GPU device: {0}")]
    Device(#[from] wgpu::RequestDeviceError),

    /// The surface advertises no usable texture format.
    #[error("surface has no usable texture format")]
    NoSurfaceFormat,

    /// The GPU surface was lost (device reset, etc.); the app should exit.
    #[error("GPU surface was lost")]
    SurfaceLost,

    /// The GPU surface failed validation.
    #[error("GPU surface failed validation")]
    SurfaceValidation,

    /// Mobile platforms are stubbed out until Phase 1.
    #[error("mobile platforms are stubbed out until Phase 1")]
    MobileUnsupported,
}

/// Desktop entry point: runs the winit event loop until the window is
/// closed (or Escape is pressed).
///
/// # Errors
///
/// Returns [`AppError::EventLoop`] if the event loop cannot be created or
/// fails, and [`AppError::Window`] if window creation fails. Renderer init
/// failures are logged and terminate the loop rather than being propagated.
pub fn run_desktop() -> Result<(), AppError> {
    let event_loop = winit::event_loop::EventLoop::new()?;
    let mut app = App::default();
    event_loop.run_app(&mut app)?;
    Ok(())
}

/// winit application state. The window is kept in an `Arc` so the wgpu
/// surface can own a reference to it (the surface target keeps the window
/// alive for as long as the surface exists).
#[derive(Default)]
struct App {
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let attributes = Window::default_attributes().with_title("Paint Program — Checkerboard");
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(err) => {
                log::error!("window creation failed: {err}");
                event_loop.exit();
                return;
            }
        };

        match Renderer::new(Arc::clone(&window)) {
            Ok(renderer) => {
                window.request_redraw();
                self.renderer = Some(renderer);
                self.window = Some(window);
            }
            Err(err) => {
                log::error!("renderer initialization failed: {err}");
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),

            WindowEvent::RedrawRequested => {
                if let Some(renderer) = &mut self.renderer
                    && let Err(err) = renderer.render()
                {
                    log::error!("render failed: {err}");
                    if matches!(err, AppError::SurfaceLost) {
                        event_loop.exit();
                    }
                }
            }

            WindowEvent::Resized(size) => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.resize(size.width, size.height);
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }

            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed
                    && matches!(event.logical_key, Key::Named(NamedKey::Escape)) =>
            {
                event_loop.exit();
            }

            _ => {}
        }
    }
}
