//! wgpu renderer that draws a checkerboard to the window's surface.
//!
//! Phase 0 scope: instance/surface/adapter/device setup, a full-screen
//! triangle pipeline driven by [`shaders/checkerboard.wgsl`], resize
//! handling, and graceful surface-loss reporting. No brush strokes, no
//! color science on the GPU yet — those land in Phase 1.

use std::borrow::Cow;
use std::sync::Arc;
use wgpu::util::DeviceExt;
use winit::window::Window;

use crate::AppError;

/// WGSL shader source, compiled into the binary at build time.
const SHADER: &str = include_str!("../shaders/checkerboard.wgsl");

/// Edge length of one checker square, in physical pixels.
const CHECK_SIZE: f32 = 64.0;

/// Uniform block uploaded to the fragment stage.
///
/// Must stay layout-compatible with `Uniforms` in
/// `shaders/checkerboard.wgsl`: 16 bytes total, 4-byte alignment, with an
/// explicit padding field so the struct is `Pod` with no hidden tail.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct CheckerUniforms {
    /// Surface width in physical pixels.
    pub width: f32,
    /// Surface height in physical pixels.
    pub height: f32,
    /// Checker square edge length in physical pixels.
    pub check_size: f32,
    /// Explicit padding to reach a 16-byte multiple.
    pub _pad: f32,
}

/// Builds the uniform block for the given surface size.
#[must_use]
pub fn uniforms_for(width: u32, height: u32) -> CheckerUniforms {
    CheckerUniforms {
        width: width as f32,
        height: height as f32,
        check_size: CHECK_SIZE,
        _pad: 0.0,
    }
}

/// Clamps surface dimensions to at least 1x1 (wgpu forbids zero-sized
/// swap chains).
fn clamp_size(width: u32, height: u32) -> (u32, u32) {
    (width.max(1), height.max(1))
}

/// Picks the first sRGB surface format, falling back to the first
/// advertised format.
fn choose_format(
    surface: &wgpu::Surface<'_>,
    adapter: &wgpu::Adapter,
) -> Result<wgpu::TextureFormat, AppError> {
    let caps = surface.get_capabilities(adapter);
    caps.formats
        .iter()
        .copied()
        .find(|format| *format == wgpu::TextureFormat::Bgra8UnormSrgb)
        .or_else(|| caps.formats.first().copied())
        .ok_or(AppError::NoSurfaceFormat)
}

/// Owns all GPU resources for the checkerboard demo.
pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    surface_format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    uniform_buffer: wgpu::Buffer,
    width: u32,
    height: u32,
}

impl Renderer {
    /// Creates the instance, surface, adapter, device, and pipeline.
    ///
    /// The window is passed as an owned `Arc<Window>`: the wgpu surface
    /// keeps a reference to it (as its `SurfaceTarget`), so the returned
    /// renderer is `'static` and can be stored independently of the
    /// original window binding.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Surface`] if surface creation fails,
    /// [`AppError::NoAdapter`] if no compatible GPU adapter exists,
    /// [`AppError::Device`] if device creation fails, and
    /// [`AppError::NoSurfaceFormat`] if the surface advertises no usable
    /// format.
    pub fn new(window: Arc<Window>) -> Result<Self, AppError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(Arc::clone(&window))?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        }))
        .map_err(|_| AppError::NoAdapter)?;

        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;

        let size = window.inner_size();
        let (width, height) = clamp_size(size.width, size.height);
        let surface_format = choose_format(&surface, &adapter)?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("checkerboard.wgsl"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER)),
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("checker_pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let bind_group_layout = pipeline.get_bind_group_layout(0);
        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("checker_uniforms"),
            contents: bytemuck::bytes_of(&uniforms_for(width, height)),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("checker_bind_group"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buffer,
                    offset: 0,
                    size: None,
                }),
            }],
        });

        let mut renderer = Self {
            device,
            queue,
            surface,
            surface_format,
            pipeline,
            bind_group,
            uniform_buffer,
            width,
            height,
        };
        renderer.configure_surface();
        Ok(renderer)
    }

    /// Reconfigures the swap chain for the current surface size.
    fn configure_surface(&mut self) {
        let (width, height) = clamp_size(self.width, self.height);
        self.surface.configure(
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

    /// Updates the swap chain and uniform buffer after a window resize.
    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = clamp_size(width, height);
        if width == self.width && height == self.height {
            return;
        }
        self.width = width;
        self.height = height;
        self.queue.write_buffer(
            &self.uniform_buffer,
            0,
            bytemuck::bytes_of(&uniforms_for(width, height)),
        );
        self.configure_surface();
    }

    /// Renders one checkerboard frame and presents it.
    ///
    /// Transient surface states (timeout, occlusion, outdated config) are
    /// handled by skipping or reconfiguring the frame; only unrecoverable
    /// states are reported as errors.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::SurfaceLost`] when the surface was lost (the
    /// caller should exit) and [`AppError::SurfaceValidation`] on surface
    /// validation failure.
    pub fn render(&mut self) -> Result<(), AppError> {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.configure_surface();
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Lost => return Err(AppError::SurfaceLost),
            wgpu::CurrentSurfaceTexture::Validation => {
                return Err(AppError::SurfaceValidation);
            }
        };

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("checker_encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("checker_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.set_viewport(0.0, 0.0, self.width as f32, self.height as f32, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, self.width, self.height);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniforms_match_gpu_layout() {
        // The WGSL `Uniforms` struct is 3 f32s + 1 pad = 16 bytes.
        assert_eq!(std::mem::size_of::<CheckerUniforms>(), 16);
        assert_eq!(std::mem::align_of::<CheckerUniforms>(), 4);

        let uniforms = uniforms_for(800, 600);
        assert_eq!(uniforms.width, 800.0);
        assert_eq!(uniforms.height, 600.0);
        assert_eq!(uniforms.check_size, CHECK_SIZE);
        assert_eq!(uniforms._pad, 0.0);
    }

    #[test]
    fn clamp_size_rejects_zero() {
        assert_eq!(clamp_size(0, 0), (1, 1));
        assert_eq!(clamp_size(800, 600), (800, 600));
        assert_eq!(clamp_size(0, 600), (1, 600));
    }

    /// Headless GPU smoke test: compiles the WGSL and builds the render
    /// pipeline without a window or surface. Skips gracefully when no GPU
    /// adapter is available (e.g. CI without a GPU).
    #[test]
    fn headless_pipeline_build() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }));
        let Ok(adapter) = adapter else {
            eprintln!("headless_pipeline_build: no GPU adapter; skipping");
            return;
        };
        let Ok((device, _queue)) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        else {
            eprintln!("headless_pipeline_build: device request failed; skipping");
            return;
        };

        // This validates the WGSL (naga) and the pipeline descriptor.
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("headless-checkerboard"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER)),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("headless-pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Bgra8UnormSrgb,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let _layout = pipeline.get_bind_group_layout(0);
    }
}
