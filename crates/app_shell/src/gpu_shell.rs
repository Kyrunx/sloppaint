//! Owns `wgpu` instance/adapter/device/queue/swapchain surface and GPU pipelines.
//!
//! Separated from document/editing state ([`crate::editor_state::EditorState`]) so window lifecycle,
//! so window lifecycle, swapchain recreation, and device recovery stay isolated
//! from canvas editing logic.

use std::sync::Arc;

use brush_io::ImportedBrush;
use rulers_3d::Mesh3D;
use winit::window::Window;

use crate::AppError;
use crate::paint_gpu::PaintGpuPipeline;
use crate::ref_3d_gpu::Ref3dGpuPipeline;

/// Clamps surface dimensions to at least 1x1 (wgpu forbids zero-sized swap chains).
pub(crate) fn clamp_size(width: u32, height: u32) -> (u32, u32) {
    (width.max(1), height.max(1))
}

/// Picks a gamma-space surface format preferred by `egui-wgpu`, falling back
/// to sRGB or the first supported format.
fn choose_format(
    surface: &wgpu::Surface<'_>,
    adapter: &wgpu::Adapter,
) -> Result<wgpu::TextureFormat, AppError> {
    let caps = surface.get_capabilities(adapter);
    caps.formats
        .iter()
        .copied()
        .find(|f| *f == wgpu::TextureFormat::Bgra8Unorm || *f == wgpu::TextureFormat::Rgba8Unorm)
        .or_else(|| {
            caps.formats.iter().copied().find(|f| {
                *f == wgpu::TextureFormat::Bgra8UnormSrgb
                    || *f == wgpu::TextureFormat::Rgba8UnormSrgb
            })
        })
        .or_else(|| caps.formats.first().copied())
        .ok_or(AppError::NoSurfaceFormat)
}

fn request_compatible_adapter(
    instance: &wgpu::Instance,
    surface: &wgpu::Surface<'_>,
) -> Result<wgpu::Adapter, AppError> {
    let attempts = [
        (wgpu::PowerPreference::HighPerformance, false),
        (wgpu::PowerPreference::LowPower, false),
        (wgpu::PowerPreference::LowPower, true),
    ];
    for (power_preference, force_fallback_adapter) in attempts {
        if let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference,
                force_fallback_adapter,
                compatible_surface: Some(surface),
                apply_limit_buckets: false,
            }))
        {
            return Ok(adapter);
        }
    }
    Err(AppError::NoAdapter)
}

/// Manages the window-bound `wgpu` device, swapchain surface, and GPU pipelines.
pub(crate) struct GpuShell {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    surface: Option<wgpu::Surface<'static>>,
    pub surface_format: wgpu::TextureFormat,
    pub paint_gpu: PaintGpuPipeline,
    pub ref_3d_gpu: Ref3dGpuPipeline,
    pub egui_renderer: egui_wgpu::Renderer,
    pub width: u32,
    pub height: u32,
}

impl GpuShell {
    /// Creates a new `wgpu` instance, swapchain surface, device, pipelines, and egui renderer.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Surface`], [`AppError::NoAdapter`],
    /// [`AppError::Device`], or [`AppError::NoSurfaceFormat`] if GPU setup fails.
    pub fn new_for_window(
        window: Arc<Window>,
        doc_w: u32,
        doc_h: u32,
        initial_preset: Option<&ImportedBrush>,
        mesh_3d: &Mesh3D,
    ) -> Result<Self, AppError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(Arc::clone(&window))?;
        let adapter = request_compatible_adapter(&instance, &surface)?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;

        let size = window.inner_size();
        let (width, height) = clamp_size(size.width, size.height);
        let surface_format = choose_format(&surface, &adapter)?;
        let mut paint_gpu =
            PaintGpuPipeline::new(&device, &queue, surface_format, width, height, doc_w, doc_h);
        if let Some(first) = initial_preset {
            paint_gpu.set_brush_tip(&device, first.tip.as_ref());
            paint_gpu.set_brush_grain(&device, first.texture.as_ref());
        }
        let ref_3d_gpu = Ref3dGpuPipeline::new(&device, surface_format, width, height, mesh_3d);
        let egui_renderer = egui_wgpu::Renderer::new(
            &device,
            surface_format,
            egui_wgpu::RendererOptions::default(),
        );

        let shell = Self {
            instance,
            adapter,
            device,
            queue,
            surface: Some(surface),
            surface_format,
            paint_gpu,
            ref_3d_gpu,
            egui_renderer,
            width,
            height,
        };
        shell.configure_surface();
        Ok(shell)
    }

    #[must_use]
    pub fn max_gpu_tex_dim(&self) -> u32 {
        self.device.limits().max_texture_dimension_2d.max(256)
    }

    /// Drops the swapchain surface cleanly after GPU work settles while keeping pipelines alive.
    pub fn suspend_surface(&mut self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        self.surface = None;
    }

    /// Rebuilds the swapchain surface for `window` using the existing `wgpu::Instance`.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Surface`] or [`AppError::NoSurfaceFormat`] if surface creation fails.
    pub fn recreate_surface(&mut self, window: Arc<Window>) -> Result<(), AppError> {
        let size = window.inner_size();
        let (width, height) = clamp_size(size.width, size.height);
        self.width = width;
        self.height = height;
        let surface = self.instance.create_surface(window)?;
        let caps = surface.get_capabilities(&self.adapter);
        if caps.formats.is_empty() {
            return Err(AppError::NoSurfaceFormat);
        }
        self.surface = Some(surface);
        self.configure_surface();
        self.paint_gpu.clear_gpu_tiles();
        Ok(())
    }

    /// Rebuilds the full `wgpu` instance/adapter/device and GPU pipelines after device loss.
    ///
    /// # Errors
    ///
    /// Returns an [`AppError`] if GPU initialization still fails.
    pub fn rebuild_for_window(
        &mut self,
        window: Arc<Window>,
        doc_w: u32,
        doc_h: u32,
        active_preset: Option<&ImportedBrush>,
        mesh_3d: &Mesh3D,
    ) -> Result<(), AppError> {
        let rebuilt = Self::new_for_window(window, doc_w, doc_h, active_preset, mesh_3d)?;
        *self = rebuilt;
        Ok(())
    }

    pub fn configure_surface(&self) {
        let Some(surface) = &self.surface else {
            return;
        };
        let (width, height) = clamp_size(self.width, self.height);
        surface.configure(
            &self.device,
            &wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format: self.surface_format,
                color_space: wgpu::SurfaceColorSpace::Auto,
                width,
                height,
                present_mode: wgpu::PresentMode::Fifo,
                desired_maximum_frame_latency: 2,
                alpha_mode: wgpu::CompositeAlphaMode::Auto,
                view_formats: vec![],
            },
        );
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = clamp_size(width, height);
        if width == self.width && height == self.height {
            return;
        }
        self.width = width;
        self.height = height;
        self.configure_surface();
    }

    /// Acquires the next swapchain frame texture, reconfiguring on `Outdated`.
    ///
    /// Returns `Ok(None)` when the surface is suspended, timed out, occluded, or outdated.
    pub fn current_surface_texture(&self) -> Result<Option<wgpu::SurfaceTexture>, AppError> {
        let Some(surface) = &self.surface else {
            return Ok(None);
        };
        match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => Ok(Some(texture)),
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                Ok(None)
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.configure_surface();
                Ok(None)
            }
            wgpu::CurrentSurfaceTexture::Lost => Err(AppError::SurfaceLost),
            wgpu::CurrentSurfaceTexture::Validation => Err(AppError::SurfaceValidation),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::clamp_size;

    #[test]
    fn clamp_size_rejects_zero() {
        assert_eq!(clamp_size(0, 0), (1, 1));
        assert_eq!(clamp_size(800, 600), (800, 600));
        assert_eq!(clamp_size(1280, 0), (1280, 1));
        assert_eq!(clamp_size(0, 720), (1, 720));
    }
}
