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
}

/// GPU resources for studio-lit 3D reference overlays composited onto the viewport.
pub struct Ref3dGpuPipeline {
    pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    vertex_buf: wgpu::Buffer,
    index_buf: wgpu::Buffer,
    index_count: u32,
    depth_view: wgpu::TextureView,
    depth_size: [u32; 2],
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
            source: wgpu::ShaderSource::Wgsl(
                include_str!("../shaders/reference_3d.wgsl").into(),
            ),
        });

        let init_uni = Ref3dUniform {
            mvp: [0.0; 16],
            light_dir_opacity: [0.45, 0.78, 0.42, 0.72],
            base_color: initial_mesh.material_color,
        };
        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ref_3d_uniform_buf"),
            contents: bytemuck::bytes_of(&init_uni),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ref_3d_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ref_3d_bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ref_3d_layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let v_attrs = wgpu::vertex_attr_array![
            0 => Float32x3,
            1 => Float32x3,
            2 => Float32x2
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
        let vertex_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ref_3d_vb"),
            contents: bytemuck::cast_slice(&verts),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });
        let index_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ref_3d_ib"),
            contents: bytemuck::cast_slice(&initial_mesh.indices),
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        });

        let w = width.max(1);
        let h = height.max(1);
        let depth_view = create_depth_view(device, w, h);

        Self {
            pipeline,
            uniform_buf,
            bind_group,
            vertex_buf,
            index_buf,
            index_count: initial_mesh.indices.len() as u32,
            depth_view,
            depth_size: [w, h],
        }
    }

    /// Re-uploads deformed vertex/index buffers after skeleton posing or model import.
    pub fn upload_mesh(&mut self, device: &wgpu::Device, _queue: &wgpu::Queue, mesh: &Mesh3D) {
        let verts = mesh.posed_vertices();
        self.vertex_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ref_3d_vb"),
            contents: bytemuck::cast_slice(&verts),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });
        self.index_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ref_3d_ib"),
            contents: bytemuck::cast_slice(&mesh.indices),
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        });
        self.index_count = mesh.indices.len() as u32;
    }

    /// Renders the 3D mesh over `target_view` using depth testing and studio shading.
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
            base_color,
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
    fn ref_3d_uniform_is_96_bytes_and_renders_headlessly() {
        assert_eq!(std::mem::size_of::<Ref3dUniform>(), 96);
        let Some((_guard, device, queue)) = crate::paint_gpu::tests::create_headless_gpu() else {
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
        pipe.render(&device, &queue, &mut enc, &view, 256, 256, &cam, mesh.material_color);
        queue.submit(Some(enc.finish()));
    }
}
