//! Offscreen/swapchain `wgpu` render pass for posed 3D reference mannequins,
//! `.obj`, and `.fbx` models (`shaders/reference_3d.wgsl`).

use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use rulers_3d::{Camera3D, GpuVertex3D, Mesh3D};
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct Ref3dUniform {
    pub mvp: [f32; 16],
    pub light_dir_opacity: [f32; 4],
    pub base_color: [f32; 4],
    pub tex_params: [f32; 4],
}

/// GPU resources for studio-lit 3D reference overlays and live painted UV models composited onto the viewport.
pub struct Ref3dGpuPipeline {
    pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    bgl: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    vertex_buf: wgpu::Buffer,
    index_buf: wgpu::Buffer,
    index_count: u32,
    depth_view: wgpu::TextureView,
    depth_size: [u32; 2],
    paint_tex: wgpu::Texture,
    paint_tex_size: [u32; 2],
}

impl Ref3dGpuPipeline {
    /// Creates pipelines and uploads `initial_mesh` to vertex/index buffers.
    pub fn new(
        device: &wgpu::Device,
        surface_format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        initial_mesh: &Mesh3D,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("reference_3d_wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/reference_3d.wgsl").into()),
        });

        let init_uni = Ref3dUniform {
            mvp: [0.0; 16],
            light_dir_opacity: [0.45, 0.78, 0.42, 0.72],
            base_color: initial_mesh.material_color,
            tex_params: [0.0, 256.0, 256.0, 1.0],
        };
        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ref_3d_uniform_buf"),
            contents: bytemuck::bytes_of(&init_uni),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let paint_tex = create_paint_texture(device, 256, 256);
        let paint_view = paint_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ref_3d_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let bind_group = create_ref3d_bind_group(device, &bgl, &uniform_buf, &paint_view);

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ref_3d_layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let v_attrs = wgpu::vertex_attr_array![
            0 => Float32x3,
            1 => Float32x3,
            2 => Float32x2,
            3 => Float32
        ];

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ref_3d_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GpuVertex3D>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &v_attrs,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let verts = initial_mesh.posed_vertices();
        let active = initial_mesh.active_indices();
        let vertex_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ref_3d_vb"),
            contents: bytemuck::cast_slice(&verts),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });
        let index_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ref_3d_ib"),
            contents: bytemuck::cast_slice(&active),
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        });

        let w = width.max(1);
        let h = height.max(1);
        let depth_view = create_depth_view(device, w, h);

        Self {
            pipeline,
            uniform_buf,
            bgl,
            bind_group,
            vertex_buf,
            index_buf,
            index_count: active.len() as u32,
            depth_view,
            depth_size: [w, h],
            paint_tex,
            paint_tex_size: [256, 256],
        }
    }

    /// Ensures the GPU painted texture matches `[tex_w, tex_h]` and clears it when recreated.
    pub fn ensure_paint_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        tex_w: u32,
        tex_h: u32,
    ) {
        let w = tex_w.clamp(64, 4096);
        let h = tex_h.clamp(64, 4096);
        if self.paint_tex_size == [w, h] {
            return;
        }
        let tex = create_paint_texture(device, w, h);
        let zero_row = vec![0u8; w as usize * 16];
        let mut init_data = Vec::with_capacity((w as usize * h as usize) * 16);
        for _ in 0..h {
            init_data.extend_from_slice(&zero_row);
        }
        queue.write_texture(
            tex.as_image_copy(),
            &init_data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 16),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.bind_group = create_ref3d_bind_group(device, &self.bgl, &self.uniform_buf, &view);
        self.paint_tex = tex;
        self.paint_tex_size = [w, h];
    }

    /// Clears all painted texels inside `paint_tex` cleanly to transparent `[0, 0, 0, 0]`.
    pub fn clear_paint_texture(&self, queue: &wgpu::Queue) {
        let [w, h] = self.paint_tex_size;
        let zeros = vec![0u8; w as usize * h as usize * 16];
        queue.write_texture(
            self.paint_tex.as_image_copy(),
            &zeros,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 16),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Target GPU texture receiving `PaintGpuPipeline` composed tile copies for 3D texture paint.
    #[must_use]
    pub fn paint_texture(&self) -> &wgpu::Texture {
        &self.paint_tex
    }

    /// Re-uploads deformed vertex/index buffers after skeleton posing, blendshapes, parts, AO, or model import.
    pub fn upload_mesh(&mut self, device: &wgpu::Device, mesh: &Mesh3D) {
        let verts = mesh.posed_vertices();
        let active = mesh.active_indices();
        self.vertex_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ref_3d_vb"),
            contents: bytemuck::cast_slice(&verts),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });
        self.index_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ref_3d_ib"),
            contents: bytemuck::cast_slice(&active),
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        });
        self.index_count = active.len() as u32;
    }

    /// Renders the 3D mesh over `target_view` using depth testing and optional painted UV texture.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        width: u32,
        height: u32,
        camera: &Camera3D,
        base_color: [f32; 4],
        use_painted_tex: bool,
        is_srgb_surface: bool,
    ) {
        if self.index_count == 0 {
            return;
        }
        let w = width.max(1);
        let h = height.max(1);
        if self.depth_size != [w, h] {
            self.depth_view = create_depth_view(device, w, h);
            self.depth_size = [w, h];
        }

        let aspect = w as f32 / h as f32;
        let mvp = camera.view_proj_matrix(aspect).to_cols_array();
        let ld = Vec3::from_array(camera.light_dir).normalize_or(Vec3::Y);
        let uni = Ref3dUniform {
            mvp,
            light_dir_opacity: [ld.x, ld.y, ld.z, camera.opacity.clamp(0.05, 1.0)],
            base_color: [
                base_color[0],
                base_color[1],
                base_color[2],
                camera.ao_strength.clamp(0.0, 1.0),
            ],
            tex_params: [
                if use_painted_tex { 1.0 } else { 0.0 },
                self.paint_tex_size[0] as f32,
                self.paint_tex_size[1] as f32,
                if is_srgb_surface { 1.0 } else { 0.0 },
            ],
        };
        queue.write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&uni));

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("reference_3d_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, w, h);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.vertex_buf.slice(..));
        pass.set_index_buffer(self.index_buf.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.index_count, 0, 0..1);
    }
}

fn create_paint_texture(device: &wgpu::Device, w: u32, h: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("ref_3d_paint_tex"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn create_ref3d_bind_group(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    paint_view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("ref_3d_bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(paint_view),
            },
        ],
    })
}

fn create_depth_view(device: &wgpu::Device, w: u32, h: u32) -> wgpu::TextureView {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("ref_3d_depth_tex"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    tex.create_view(&wgpu::TextureViewDescriptor::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rulers_3d::builtin_mannequin;

    #[test]
    fn ref_3d_uniform_is_112_bytes_and_renders_headlessly() {
        assert_eq!(std::mem::size_of::<Ref3dUniform>(), 112);
        assert_eq!(std::mem::offset_of!(Ref3dUniform, mvp), 0);
        assert_eq!(std::mem::offset_of!(Ref3dUniform, light_dir_opacity), 64);
        assert_eq!(std::mem::offset_of!(Ref3dUniform, base_color), 80);
        assert_eq!(std::mem::offset_of!(Ref3dUniform, tex_params), 96);
        let wgsl = include_str!("../shaders/reference_3d.wgsl");
        let start = wgsl.find("struct RefUniform").unwrap();
        let body_start = wgsl[start..].find('{').unwrap() + start + 1;
        let body_end = wgsl[body_start..].find('}').unwrap() + body_start;
        let fields: Vec<String> = wgsl[body_start..body_end]
            .lines()
            .filter_map(|line| {
                let code = line.split("//").next().unwrap_or("").trim();
                Some(code.split_once(':')?.0.trim().to_string())
            })
            .collect();
        assert_eq!(
            fields,
            ["mvp", "light_dir_opacity", "base_color", "tex_params"]
        );

        let Some((_guard, device, queue)) = crate::paint_gpu::tests::create_headless_gpu() else {
            eprintln!("[WARN] No headless GPU adapter for ref_3d test");
            assert!(std::env::var_os("SLOPPAINT_REQUIRE_GPU").is_none());
            return;
        };
        let mesh = builtin_mannequin();
        let mut pipe = Ref3dGpuPipeline::new(
            &device,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            256,
            256,
            &mesh,
        );
        let color_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ref_3d_test_target"),
            size: wgpu::Extent3d {
                width: 256,
                height: 256,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let cam = Camera3D {
            enabled: true,
            ..Camera3D::default()
        };
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        pipe.render(
            &device,
            &queue,
            &mut enc,
            &view,
            256,
            256,
            &cam,
            mesh.material_color,
            true,
            true,
        );
        queue.submit(Some(enc.finish()));
    }

    #[test]
    fn cpu_and_gpu_3d_render_match_painted_mannequin_within_tolerance() {
        let Some((_guard, device, queue)) = crate::paint_gpu::tests::create_headless_gpu() else {
            eprintln!("[WARN] No headless GPU adapter for 3D CPU/GPU parity test");
            assert!(std::env::var_os("SLOPPAINT_REQUIRE_GPU").is_none());
            return;
        };
        let mesh = builtin_mannequin();
        let mut cam = Camera3D {
            enabled: true,
            opacity: 1.0,
            ..Camera3D::default()
        };
        cam.yaw_deg = 25.0;

        // Paint a colorful gradient across the 64x64 UV texture in both sRGB (CPU) and Linear (GPU).
        let (tw, th) = (64u32, 64u32);
        let mut srgb_tex = Vec::with_capacity((tw * th * 4) as usize);
        let mut linear_tex = Vec::with_capacity((tw * th) as usize);
        for y in 0..th {
            for x in 0..tw {
                let r = ((x * 4).min(255)) as u8;
                let g = ((y * 4).min(255)) as u8;
                let b = 210u8;
                let a = 220u8;
                srgb_tex.extend_from_slice(&[r, g, b, a]);
                linear_tex.push([
                    paint_pigment::srgb_to_linear(f32::from(r) / 255.0),
                    paint_pigment::srgb_to_linear(f32::from(g) / 255.0),
                    paint_pigment::srgb_to_linear(f32::from(b) / 255.0),
                    f32::from(a) / 255.0,
                ]);
            }
        }

        let (rw, rh) = (128u32, 128u32);
        let cpu_rgba = rulers_3d::render_mesh_to_rgba(&mesh, &cam, &srgb_tex, tw, th, rw, rh);

        // GPU pass uses non-sRGB Rgba8Unorm with `is_srgb_surface = false` so shader runs
        // `linear_to_srgb_channel` directly and readback matches CPU sRGB bytes without conversion.
        let mut pipe =
            Ref3dGpuPipeline::new(&device, wgpu::TextureFormat::Rgba8Unorm, rw, rh, &mesh);
        pipe.ensure_paint_texture(&device, &queue, tw, th);
        queue.write_texture(
            pipe.paint_texture().as_image_copy(),
            bytemuck::cast_slice(&linear_tex),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(tw * 16),
                rows_per_image: Some(th),
            },
            wgpu::Extent3d {
                width: tw,
                height: th,
                depth_or_array_layers: 1,
            },
        );
        let color_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ref_3d_parity_target"),
            size: wgpu::Extent3d {
                width: rw,
                height: rh,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        // Seed background identically to `render_mesh_to_rgba`'s [14, 18, 32, 255] clear.
        let bg_clear = [14u8, 18, 32, 255].repeat((rw * rh) as usize);
        queue.write_texture(
            color_tex.as_image_copy(),
            &bg_clear,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(rw * 4),
                rows_per_image: Some(rh),
            },
            wgpu::Extent3d {
                width: rw,
                height: rh,
                depth_or_array_layers: 1,
            },
        );
        let view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        pipe.render(
            &device,
            &queue,
            &mut enc,
            &view,
            rw,
            rh,
            &cam,
            mesh.material_color,
            true,
            false,
        );

        let padded_bpr = ((rw * 4).div_ceil(256)) * 256;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ref_3d_parity_readback"),
            size: u64::from(padded_bpr) * u64::from(rh),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        enc.copy_texture_to_buffer(
            color_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(rh),
                },
            },
            wgpu::Extent3d {
                width: rw,
                height: rh,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(Some(enc.finish()));
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().unwrap().unwrap();
        let mapped = slice.get_mapped_range().unwrap();

        let is_bg = |p: &[u8]| p[0] == 14 && p[1] == 18 && p[2] == 32;
        let mut intersection = 0u64;
        let mut union_cnt = 0u64;
        let mut interior_samples = 0u64;
        let mut total_abs_err = 0u64;

        for y in 1..(rh - 1) {
            for x in 1..(rw - 1) {
                let ci = ((y * rw + x) * 4) as usize;
                let gi = (y * padded_bpr + x * 4) as usize;
                let cp = &cpu_rgba[ci..ci + 4];
                let gp = &mapped[gi..gi + 4];
                let c_fg = !is_bg(cp);
                let g_fg = !is_bg(gp);
                if c_fg && g_fg {
                    intersection += 1;
                }
                if c_fg || g_fg {
                    union_cnt += 1;
                }
                // Check interior pixels (where all 4 cardinal neighbors are foreground in both).
                let n_ok = [(-1i32, 0), (1, 0), (0, -1), (0, 1)]
                    .iter()
                    .all(|&(dx, dy)| {
                        let nx = (x as i32 + dx) as u32;
                        let ny = (y as i32 + dy) as u32;
                        let nci = ((ny * rw + nx) * 4) as usize;
                        let ngi = (ny * padded_bpr + nx * 4) as usize;
                        !is_bg(&cpu_rgba[nci..nci + 4]) && !is_bg(&mapped[ngi..ngi + 4])
                    });
                if c_fg && g_fg && n_ok {
                    interior_samples += 1;
                    for ch in 0..3 {
                        total_abs_err += u64::from(cp[ch].abs_diff(gp[ch]));
                    }
                }
            }
        }
        let iou = intersection as f64 / union_cnt.max(1) as f64;
        assert!(iou > 0.90, "silhouette IoU too low: {iou:.3}");
        assert!(
            interior_samples > 100,
            "too few interior samples: {interior_samples}"
        );
        let mean_err = total_abs_err as f64 / (interior_samples * 3) as f64;
        assert!(
            mean_err < 3.0,
            "CPU vs GPU 3D shading diverged: mean RGB diff = {mean_err:.2} / 255"
        );
    }
}
