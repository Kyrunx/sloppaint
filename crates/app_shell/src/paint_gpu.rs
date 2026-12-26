//! GPU compute wet-paint pipeline (`paint_dab.wgsl`), multi-layer tile
//! compositor (`layer_composite.wgsl`), and viewport renderer (`canvas_compose.wgsl`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use bytemuck::{Pod, Zeroable};
use layer_psd::{BlendMode, Document, Layer, LayerId, LayerKind, ValueCorrection};
use paint_core::wet_paint::{BrushDabGpu, SurfaceMedium};
use paint_core::{TILE_SIZE, TileCoord, TileGrid};
use wgpu::util::DeviceExt;

const PAINT_DAB_SHADER: &str = include_str!("../shaders/paint_dab.wgsl");
const CANVAS_COMPOSE_SHADER: &str = include_str!("../shaders/canvas_compose.wgsl");
const LAYER_COMPOSITE_SHADER: &str = include_str!("../shaders/layer_composite.wgsl");

const TILE_PIXEL_COUNT: usize = (TILE_SIZE * TILE_SIZE) as usize;
const TILE_BUFFER_BYTES: u64 = (TILE_PIXEL_COUNT * std::mem::size_of::<[f32; 4]>()) as u64;

/// 2D viewport camera transforming between canvas pixels and screen pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera2D {
    /// Screen-space offset of canvas origin `(0, 0)` in physical pixels.
    pub pan: [f32; 2],
    /// Zoom scale (`1.0` = 1 canvas pixel per physical pixel).
    pub zoom: f32,
    /// Viewport rotation angle in radians around the transformed canvas origin.
    pub rotation_rad: f32,
}

impl Default for Camera2D {
    fn default() -> Self {
        Self {
            pan: [40.0, 40.0],
            zoom: 1.0,
            rotation_rad: 0.0,
        }
    }
}

impl Camera2D {
    fn rotate_vec(v: glam::Vec2, angle: f32) -> glam::Vec2 {
        let (s, c) = angle.sin_cos();
        glam::Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
    }

    /// Centers the document edge-to-edge (`0 px` margin) within `(view_w, view_h)` pixels.
    #[must_use]
    pub fn fit_document(view_w: u32, view_h: u32, doc_w: u32, doc_h: u32) -> Self {
        Self::fit_document_with_margin(view_w, view_h, doc_w, doc_h, 0)
    }

    /// Centers the document within `(view_w, view_h)` pixels leaving `margin_px` on each side
    /// (`0` = full edge-to-edge fit).
    #[must_use]
    pub fn fit_document_with_margin(
        view_w: u32,
        view_h: u32,
        doc_w: u32,
        doc_h: u32,
        margin_px: u32,
    ) -> Self {
        let vw = view_w.max(1) as f32;
        let vh = view_h.max(1) as f32;
        let dw = doc_w.max(1) as f32;
        let dh = doc_h.max(1) as f32;
        let max_margin = (vw.min(vh) * 0.45).max(0.0);
        let m = (margin_px as f32).min(max_margin);
        let avail_w = (vw - 2.0 * m).max(1.0);
        let avail_h = (vh - 2.0 * m).max(1.0);
        let zoom = (avail_w / dw).min(avail_h / dh).clamp(0.01, 64.0);
        let pan_x = (vw - dw * zoom) * 0.5;
        let pan_y = (vh - dh * zoom) * 0.5;
        Self {
            pan: [pan_x, pan_y],
            zoom,
            rotation_rad: 0.0,
        }
    }

    /// Converts canvas pixel coordinates into physical screen coordinates.
    #[must_use]
    pub fn canvas_to_screen(self, pt: glam::Vec2) -> [f32; 2] {
        let r = Self::rotate_vec(pt * self.zoom, self.rotation_rad);
        [r.x + self.pan[0], r.y + self.pan[1]]
    }

    /// Converts screen physical coordinates to canvas pixel coordinates.
    #[must_use]
    pub fn screen_to_canvas(self, sx: f32, sy: f32) -> glam::Vec2 {
        let rel = glam::Vec2::new(
            (sx - self.pan[0]) / self.zoom,
            (sy - self.pan[1]) / self.zoom,
        );
        Self::rotate_vec(rel, -self.rotation_rad)
    }

    /// Zooms around a fixed screen-space pivot point `(sx, sy)`.
    pub fn zoom_at(&mut self, sx: f32, sy: f32, factor: f32) {
        let before = self.screen_to_canvas(sx, sy);
        self.zoom = (self.zoom * factor).clamp(0.01, 64.0);
        let rs = Self::rotate_vec(before * self.zoom, self.rotation_rad);
        self.pan[0] = sx - rs.x;
        self.pan[1] = sy - rs.y;
    }

    /// Rotates the viewport camera cleanly around a screen-space pivot `(sx, sy)`.
    pub fn rotate_at(&mut self, sx: f32, sy: f32, delta_rad: f32) {
        let before = self.screen_to_canvas(sx, sy);
        self.rotation_rad = (self.rotation_rad + delta_rad).rem_euclid(std::f32::consts::TAU);
        let rs = Self::rotate_vec(before * self.zoom, self.rotation_rad);
        self.pan[0] = sx - rs.x;
        self.pan[1] = sy - rs.y;
    }
}

/// Uniform block for `paint_dab.wgsl` (48 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct DabBatchParams {
    pub tile_origin_x: i32,
    pub tile_origin_y: i32,
    pub dab_count: u32,
    pub flags: u32,
    pub tip_width: u32,
    pub tip_height: u32,
    pub grain_width: u32,
    pub grain_height: u32,
    pub grain_scale: f32,
    pub grain_depth: f32,
    pub grain_contrast: f32,
    pub wet_edges: f32,
}

/// Per-dab shape vector uploaded alongside [`BrushDabGpu`] (`angle_rad`, `roundness`, `flip_flags`, `reserved`).
pub type DabShapeGpu = [f32; 4];

/// Grain and shader options passed per brush stroke batch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DabRenderOptions {
    pub alpha_lock: bool,
    pub anti_alias: bool,
    pub grain_moving: bool,
    pub grain_invert: bool,
    pub grain_scale: f32,
    pub grain_depth: f32,
    pub grain_contrast: f32,
    pub wet_edges: f32,
}

impl Default for DabRenderOptions {
    fn default() -> Self {
        Self {
            alpha_lock: false,
            anti_alias: true,
            grain_moving: false,
            grain_invert: false,
            grain_scale: 1.0,
            grain_depth: 0.0,
            grain_contrast: 1.0,
            wet_edges: 0.0,
        }
    }
}

/// Uniform block for `layer_composite.wgsl` (48 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct CompositeParams {
    pub blend_mode: u32,
    pub opacity: f32,
    pub flags: u32,
    pub adj_kind: u32,
    pub adj_p0: [f32; 4],
    pub adj_p1: [f32; 4],
}

/// Converts impasto lighting azimuth (`0..360` deg) and elevation (`5..89` deg) into a unit direction vector.
#[must_use]
pub fn impasto_light_dir_from_angles(azimuth_deg: f32, elevation_deg: f32) -> [f32; 3] {
    let az = azimuth_deg.to_radians();
    let el = elevation_deg.clamp(5.0, 89.0).to_radians();
    let cos_el = el.cos();
    [cos_el * az.cos(), cos_el * az.sin(), el.sin()]
}

/// Uniform block for `canvas_compose.wgsl` (112 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct CanvasUniforms {
    pub viewport_size: [f32; 2],
    pub camera_pan: [f32; 2],
    pub camera_zoom: f32,
    pub tile_size: f32,
    pub document_width: f32,
    pub document_height: f32,
    pub impasto_strength: f32,
    pub is_srgb_surface: u32,
    pub camera_cos_rot: f32,
    pub camera_sin_rot: f32,
    // Phase C.2 canvas background; field order mirrors the WGSL struct so the
    // 112-byte block stays layout-identical (see `gpu_uniform_layouts_match_wgsl`).
    pub bg_mode: u32,
    pub bg_tile_scale: f32,
    pub bg_paper_tooth: f32,
    pub desk_r: f32,
    pub bg_tint: [f32; 4],
    pub bg_tex_size: [f32; 2],
    pub desk_gb: [f32; 2],
    pub impasto_light_dir: [f32; 3],
    pub _pad_light: f32,
}

/// Background parameters filled from `layer_psd::Document::background` and
/// folded into [`CanvasUniforms`] each frame (Phase C.2).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct CanvasBgParams {
    /// `0` checkerboard, `1` solid tint, `2` tiled texture.
    pub mode: u32,
    /// Canvas pixels per texture repeat (tiled mode).
    pub tile_scale: f32,
    /// Impasto tooth coupling strength (tiled mode).
    pub paper_tooth: f32,
    /// Linear-RGBA tint.
    pub tint: [f32; 4],
    /// Tiled texture pixel dimensions (for the `bg_tex_size` uniform).
    pub tex_size: [f32; 2],
}

impl Default for CanvasBgParams {
    fn default() -> Self {
        Self {
            mode: 0,
            tile_scale: 1.0,
            paper_tooth: 0.0,
            tint: [1.0, 1.0, 1.0, 1.0],
            tex_size: [1.0, 1.0],
        }
    }
}

/// Per-tile origin uniform for `canvas_compose.wgsl` (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct TilePush {
    pub tile_origin_x: f32,
    pub tile_origin_y: f32,
    pub _pad0: f32,
    pub _pad1: f32,
}

struct LayerTileBuffers {
    pixel_buf: wgpu::Buffer,
    medium_buf: wgpu::Buffer,
}

struct ComposedTile {
    pixel_buf: wgpu::Buffer,
    medium_buf: wgpu::Buffer,
    pixel_tex: wgpu::Texture,
    medium_tex: wgpu::Texture,
    tile_bind_group: wgpu::BindGroup,
    push_bind_group: wgpu::BindGroup,
}

/// Errors returned when reading GPU tile buffers back to CPU storage.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadbackError {
    #[error("GPU readback buffer map failed: {0}")]
    BufferMap(String),
    #[error("GPU readback channel closed unexpectedly")]
    ChannelClosed,
    #[error("GPU readback staging buffer size overflow")]
    BufferOverflow,
}

/// Owns all GPU compute and render pipelines for tiled multi-layer wet painting.
struct ScratchTileBuffers {
    pixel_buf: wgpu::Buffer,
    medium_buf: wgpu::Buffer,
}

fn create_scratch_tile_pair(device: &wgpu::Device, depth: usize) -> ScratchTileBuffers {
    let usage =
        wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST;
    ScratchTileBuffers {
        pixel_buf: device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(&format!("scratch_stack_{depth}_px")),
            size: TILE_BUFFER_BYTES,
            usage,
            mapped_at_creation: false,
        }),
        medium_buf: device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(&format!("scratch_stack_{depth}_med")),
            size: TILE_BUFFER_BYTES,
            usage,
            mapped_at_creation: false,
        }),
    }
}

/// Computes the maximum number of simultaneous scratch tile buffer pairs needed to
/// composite `layers` with arbitrary group nesting and clipping-mask stacks.
fn max_composite_scratch_depth(layers: &[Layer]) -> usize {
    let mut max_needed = 0usize;
    let mut i = 0;
    while i < layers.len() {
        let base = &layers[i];
        let mut clip_end = i + 1;
        while clip_end < layers.len() && layers[clip_end].clipping_mask {
            clip_end += 1;
        }
        let has_clips = clip_end > i + 1;
        let base_is_group = matches!(base.kind, LayerKind::Group { .. });
        let base_uses_scratch = has_clips || base_is_group;

        if let LayerKind::Group { children } = &base.kind {
            max_needed = max_needed.max(1 + max_composite_scratch_depth(children));
        } else if has_clips {
            max_needed = max_needed.max(1);
        }

        if base_uses_scratch {
            for clipped in &layers[(i + 1)..clip_end] {
                if let LayerKind::Group { children } = &clipped.kind {
                    max_needed = max_needed.max(2 + max_composite_scratch_depth(children));
                }
            }
        }
        i = clip_end;
    }
    max_needed
}

pub struct PaintGpuPipeline {
    compute_pipeline: wgpu::ComputePipeline,
    compute_bgl: wgpu::BindGroupLayout,
    composite_pipeline: wgpu::ComputePipeline,
    composite_bgl: wgpu::BindGroupLayout,
    bg_pipeline: wgpu::RenderPipeline,
    tile_pipeline: wgpu::RenderPipeline,
    canvas_bgl: wgpu::BindGroupLayout,
    canvas_uniform_buf: wgpu::Buffer,
    canvas_bind_group: wgpu::BindGroup,
    tile_tex_bgl: wgpu::BindGroupLayout,
    tile_push_bgl: wgpu::BindGroupLayout,
    bg_sampler: wgpu::Sampler,
    bg_texture: wgpu::Texture,
    bg_texture_view: wgpu::TextureView,
    bg_params: CanvasBgParams,
    desk_color: [f32; 3],
    layer_tiles: HashMap<(LayerId, TileCoord), LayerTileBuffers>,
    composed_tiles: HashMap<TileCoord, ComposedTile>,
    scratch_stack: Vec<ScratchTileBuffers>,
    dummy_zero_buf: wgpu::Buffer,
    tip_mask_buf: wgpu::Buffer,
    tip_width: u32,
    tip_height: u32,
    grain_mask_buf: wgpu::Buffer,
    grain_width: u32,
    grain_height: u32,
    is_srgb_surface: bool,
    evicted_tile_count: u64,
}

impl PaintGpuPipeline {
    /// Creates all compute and render pipelines for the given swapchain format.
    #[must_use]
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface_format: wgpu::TextureFormat,
        viewport_w: u32,
        viewport_h: u32,
        doc_w: u32,
        doc_h: u32,
    ) -> Self {
        let is_srgb_surface = surface_format.is_srgb();

        let compute_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("paint_dab.wgsl"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(PAINT_DAB_SHADER)),
        });

        let compute_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("paint_dab_bgl"),
            entries: &[
                bgl_buffer(
                    0,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Uniform,
                ),
                bgl_buffer(
                    1,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Storage { read_only: true },
                ),
                bgl_buffer(
                    2,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Storage { read_only: false },
                ),
                bgl_buffer(
                    3,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Storage { read_only: false },
                ),
                bgl_buffer(
                    4,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Storage { read_only: true },
                ),
                bgl_buffer(
                    5,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Storage { read_only: true },
                ),
                bgl_buffer(
                    6,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Storage { read_only: true },
                ),
            ],
        });

        let compute_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("paint_dab_layout"),
            bind_group_layouts: &[Some(&compute_bgl)],
            immediate_size: 0,
        });

        let compute_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("paint_dab_pipeline"),
            layout: Some(&compute_layout),
            module: &compute_shader,
            entry_point: Some("cs_paint_dab"),
            compilation_options: Default::default(),
            cache: None,
        });

        let composite_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("layer_composite.wgsl"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(LAYER_COMPOSITE_SHADER)),
        });

        let composite_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layer_composite_bgl"),
            entries: &[
                bgl_buffer(
                    0,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Uniform,
                ),
                bgl_buffer(
                    1,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Storage { read_only: false },
                ),
                bgl_buffer(
                    2,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Storage { read_only: true },
                ),
                bgl_buffer(
                    3,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Storage { read_only: true },
                ),
                bgl_buffer(
                    4,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::BufferBindingType::Storage { read_only: false },
                ),
            ],
        });

        let composite_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("layer_composite_layout"),
            bind_group_layouts: &[Some(&composite_bgl)],
            immediate_size: 0,
        });

        let composite_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("layer_composite_pipeline"),
            layout: Some(&composite_layout),
            module: &composite_shader,
            entry_point: Some("cs_composite_layer"),
            compilation_options: Default::default(),
            cache: None,
        });

        let compose_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("canvas_compose.wgsl"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(CANVAS_COMPOSE_SHADER)),
        });

        let canvas_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("canvas_uniform_bgl"),
            entries: &[
                bgl_buffer(
                    0,
                    wgpu::ShaderStages::VERTEX_FRAGMENT,
                    wgpu::BufferBindingType::Uniform,
                ),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let tile_tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tile_tex_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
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

        let tile_push_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tile_push_bgl"),
            entries: &[bgl_buffer(
                0,
                wgpu::ShaderStages::VERTEX,
                wgpu::BufferBindingType::Uniform,
            )],
        });

        let bg_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("canvas_bg_layout"),
            bind_group_layouts: &[Some(&canvas_bgl)],
            immediate_size: 0,
        });

        let bg_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("canvas_bg_pipeline"),
            layout: Some(&bg_layout),
            vertex: wgpu::VertexState {
                module: &compose_shader,
                entry_point: Some("vs_bg"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &compose_shader,
                entry_point: Some("fs_bg"),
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

        let tile_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("canvas_tile_layout"),
            bind_group_layouts: &[Some(&canvas_bgl), Some(&tile_tex_bgl), Some(&tile_push_bgl)],
            immediate_size: 0,
        });

        let tile_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("canvas_tile_pipeline"),
            layout: Some(&tile_layout),
            vertex: wgpu::VertexState {
                module: &compose_shader,
                entry_point: Some("vs_tile"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &compose_shader,
                entry_point: Some("fs_tile"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let cam = Camera2D::fit_document(viewport_w, viewport_h, doc_w, doc_h);
        let default_desk = [0.018f32, 0.020, 0.024];
        let init_uniforms = CanvasUniforms {
            viewport_size: [viewport_w.max(1) as f32, viewport_h.max(1) as f32],
            camera_pan: cam.pan,
            camera_zoom: cam.zoom,
            tile_size: TILE_SIZE as f32,
            document_width: doc_w as f32,
            document_height: doc_h as f32,
            impasto_strength: 0.65,
            is_srgb_surface: u32::from(is_srgb_surface),
            camera_cos_rot: 1.0,
            camera_sin_rot: 0.0,
            bg_mode: 0,
            bg_tile_scale: 1.0,
            bg_paper_tooth: 0.0,
            desk_r: default_desk[0],
            bg_tint: [1.0, 1.0, 1.0, 1.0],
            bg_tex_size: [1.0, 1.0],
            desk_gb: [default_desk[1], default_desk[2]],
            impasto_light_dir: impasto_light_dir_from_angles(230.0, 38.0),
            _pad_light: 0.0,
        };

        let canvas_uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("canvas_uniform_buf"),
            contents: bytemuck::bytes_of(&init_uniforms),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let make_scratch = |label: &str| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: TILE_BUFFER_BYTES,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };

        let bg_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("bg_sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let (bg_texture, bg_texture_view) =
            create_bg_texture(device, queue, "bg_texture_fallback", None);
        let canvas_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("canvas_uniform_bg"),
            layout: &canvas_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: canvas_uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&bg_texture_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&bg_sampler),
                },
            ],
        });

        let tip_mask_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("default_tip_mask"),
            contents: bytemuck::cast_slice(&[1.0f32]),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let (grain_mask_buf, grain_width, grain_height) = create_default_grain_buffer(device);

        Self {
            compute_pipeline,
            compute_bgl,
            composite_pipeline,
            composite_bgl,
            bg_pipeline,
            tile_pipeline,
            canvas_bgl,
            canvas_uniform_buf,
            canvas_bind_group,
            tile_tex_bgl,
            tile_push_bgl,
            bg_sampler,
            bg_texture,
            bg_texture_view,
            bg_params: CanvasBgParams::default(),
            desk_color: default_desk,
            layer_tiles: HashMap::new(),
            composed_tiles: HashMap::new(),
            scratch_stack: vec![
                create_scratch_tile_pair(device, 0),
                create_scratch_tile_pair(device, 1),
            ],
            dummy_zero_buf: make_scratch("dummy_zero"),
            tip_mask_buf,
            tip_width: 0,
            tip_height: 0,
            grain_mask_buf,
            grain_width,
            grain_height,
            is_srgb_surface,
            evicted_tile_count: 0,
        }
    }

    /// Updates viewport/camera uniforms before rendering.
    pub fn update_uniforms(
        &self,
        queue: &wgpu::Queue,
        viewport_size: [u32; 2],
        camera: Camera2D,
        doc_size: [u32; 2],
        impasto_strength: f32,
        impasto_light_dir: [f32; 3],
    ) {
        let (sin_rot, cos_rot) = camera.rotation_rad.sin_cos();
        let uniforms = CanvasUniforms {
            viewport_size: [
                viewport_size[0].max(1) as f32,
                viewport_size[1].max(1) as f32,
            ],
            camera_pan: camera.pan,
            camera_zoom: camera.zoom,
            tile_size: TILE_SIZE as f32,
            document_width: doc_size[0] as f32,
            document_height: doc_size[1] as f32,
            impasto_strength,
            is_srgb_surface: u32::from(self.is_srgb_surface),
            camera_cos_rot: cos_rot,
            camera_sin_rot: sin_rot,
            bg_mode: self.bg_params.mode,
            bg_tile_scale: self.bg_params.tile_scale,
            bg_paper_tooth: self.bg_params.paper_tooth,
            desk_r: self.desk_color[0],
            bg_tint: self.bg_params.tint,
            bg_tex_size: self.bg_params.tex_size,
            desk_gb: [self.desk_color[1], self.desk_color[2]],
            impasto_light_dir,
            _pad_light: 0.0,
        };
        queue.write_buffer(&self.canvas_uniform_buf, 0, bytemuck::bytes_of(&uniforms));
    }

    /// Sets the linear-RGB workspace desk surround color rendered outside canvas bounds.
    pub fn set_desk_color(&mut self, linear_rgb: [f32; 3]) {
        self.desk_color = [
            linear_rgb[0].clamp(0.0, 1.0),
            linear_rgb[1].clamp(0.0, 1.0),
            linear_rgb[2].clamp(0.0, 1.0),
        ];
    }

    /// Sets the canvas background uniform parameters and (for the tiled mode)
    /// uploads or clears the background texture. Call this whenever
    /// `Document::background` changes; the parameters are folded into
    /// [`CanvasUniforms`] on the next [`Self::update_uniforms`].
    ///
    /// `texture` is `(srgb_rgba, width, height)` for [`CanvasBackground::TiledTexture`];
    /// pass `None` for the checkerboard/solid modes (which restore the 1x1 white
    /// fallback so the group-0 binding is never empty).
    pub fn set_canvas_background(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        params: CanvasBgParams,
        texture: Option<(&[u8], u32, u32)>,
    ) {
        let (bg_texture, bg_texture_view) = create_bg_texture(device, queue, "bg_texture", texture);
        let canvas_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("canvas_uniform_bg"),
            layout: &self.canvas_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.canvas_uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&bg_texture_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.bg_sampler),
                },
            ],
        });
        self.bg_texture = bg_texture;
        self.bg_texture_view = bg_texture_view;
        self.canvas_bind_group = canvas_bind_group;
        self.bg_params = params;
    }

    /// Updates only the background uniform parameters (mode/tint/tile scale/
    /// paper tooth) without touching the bound texture. Use this for tint,
    /// tile-scale, and tooth edits where the texture pixels are unchanged —
    /// it avoids re-uploading the texture every slider frame. Use
    /// [`Self::set_canvas_background`] when the texture itself changes.
    pub fn update_canvas_bg_params(&mut self, params: CanvasBgParams) {
        self.bg_params = params;
    }

    /// Returns total allocated GPU tile slots (per-layer tiles + composed cache tiles) for profiling.
    #[must_use]
    pub fn gpu_tile_count(&self) -> usize {
        self.layer_tiles.len() + self.composed_tiles.len()
    }

    /// Returns exact allocated GPU tile VRAM in bytes across layer and composed caches.
    #[must_use]
    pub fn gpu_vram_bytes(&self) -> u64 {
        // Each LayerTileBuffers owns pixel + medium buffers (2 * TILE_BUFFER_BYTES).
        // Each ComposedTile owns 2 storage buffers + 2 Rgba32Float textures (4 * TILE_BUFFER_BYTES).
        let layer_bytes = (self.layer_tiles.len() as u64) * 2 * TILE_BUFFER_BYTES;
        let composed_bytes = (self.composed_tiles.len() as u64) * 4 * TILE_BUFFER_BYTES;
        layer_bytes + composed_bytes
    }

    /// Cumulative GPU tile buffers evicted by undo clears, layer deletions, or frame changes.
    #[must_use]
    pub fn evicted_tile_count(&self) -> u64 {
        self.evicted_tile_count
    }

    /// Uploads an imported grayscale brush tip alpha mask (or clears back to procedural circle).
    pub fn set_brush_tip(&mut self, device: &wgpu::Device, tip: Option<&brush_io::TipBitmap>) {
        let max_bytes = device.limits().max_storage_buffer_binding_size as usize;
        if let Some(bmp) = tip
            && bmp.width > 0
            && bmp.height > 0
            && bmp.width.saturating_mul(bmp.height) as usize == bmp.alpha.len()
            && !bmp.alpha.is_empty()
            && bmp.alpha.len().saturating_mul(4) <= max_bytes
        {
            self.tip_mask_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("brush_tip_mask"),
                contents: bytemuck::cast_slice(&bmp.alpha),
                usage: wgpu::BufferUsages::STORAGE,
            });
            self.tip_width = bmp.width;
            self.tip_height = bmp.height;
        } else {
            self.tip_mask_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("default_tip_mask"),
                contents: bytemuck::cast_slice(&[1.0f32]),
                usage: wgpu::BufferUsages::STORAGE,
            });
            self.tip_width = 0;
            self.tip_height = 0;
        }
    }

    /// Uploads an imported grayscale paper/grain texture (or restores procedural cold-press paper grain).
    pub fn set_brush_grain(&mut self, device: &wgpu::Device, grain: Option<&brush_io::TipBitmap>) {
        let max_bytes = device.limits().max_storage_buffer_binding_size as usize;
        if let Some(bmp) = grain
            && bmp.width > 0
            && bmp.height > 0
            && bmp.width.saturating_mul(bmp.height) as usize == bmp.alpha.len()
            && !bmp.alpha.is_empty()
            && bmp.alpha.len().saturating_mul(4) <= max_bytes
        {
            self.grain_mask_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("brush_grain_mask"),
                contents: bytemuck::cast_slice(&bmp.alpha),
                usage: wgpu::BufferUsages::STORAGE,
            });
            self.grain_width = bmp.width;
            self.grain_height = bmp.height;
        } else {
            let (buf, w, h) = create_default_grain_buffer(device);
            self.grain_mask_buf = buf;
            self.grain_width = w;
            self.grain_height = h;
        }
    }

    /// Clears all GPU layer and composited tile caches.
    pub fn clear_gpu_tiles(&mut self) {
        self.layer_tiles.clear();
        self.composed_tiles.clear();
    }

    fn ensure_layer_tile(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layer_id: LayerId,
        coord: TileCoord,
        grid: &mut TileGrid,
    ) {
        let cpu_tile = grid.get_or_create_tile(coord);
        let needs_upload =
            !self.layer_tiles.contains_key(&(layer_id, coord)) || cpu_tile.is_dirty();

        let entry = self
            .layer_tiles
            .entry((layer_id, coord))
            .or_insert_with(|| LayerTileBuffers {
                pixel_buf: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("layer_pixel_buf"),
                    size: TILE_BUFFER_BYTES,
                    usage: wgpu::BufferUsages::STORAGE
                        | wgpu::BufferUsages::COPY_SRC
                        | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                medium_buf: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("layer_medium_buf"),
                    size: TILE_BUFFER_BYTES,
                    usage: wgpu::BufferUsages::STORAGE
                        | wgpu::BufferUsages::COPY_SRC
                        | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
            });

        if needs_upload {
            queue.write_buffer(&entry.pixel_buf, 0, bytemuck::cast_slice(cpu_tile.pixels()));
            queue.write_buffer(
                &entry.medium_buf,
                0,
                bytemuck::cast_slice(cpu_tile.medium()),
            );
            cpu_tile.mark_clean();
        }
    }

    fn ensure_composed_tile(&mut self, device: &wgpu::Device, coord: TileCoord) {
        self.composed_tiles.entry(coord).or_insert_with(|| {
            let pixel_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("composed_pixel_buf"),
                size: TILE_BUFFER_BYTES,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let medium_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("composed_medium_buf"),
                size: TILE_BUFFER_BYTES,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let tex_desc = wgpu::TextureDescriptor {
                label: Some("composed_tile_tex"),
                size: wgpu::Extent3d {
                    width: TILE_SIZE,
                    height: TILE_SIZE,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            };
            let pixel_tex = device.create_texture(&tex_desc);
            let medium_tex = device.create_texture(&tex_desc);

            let pixel_view = pixel_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let medium_view = medium_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let tile_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("composed_tile_tex_bg"),
                layout: &self.tile_tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&pixel_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&medium_view),
                    },
                ],
            });

            let push = TilePush {
                tile_origin_x: (coord.x * TILE_SIZE as i32) as f32,
                tile_origin_y: (coord.y * TILE_SIZE as i32) as f32,
                _pad0: 0.0,
                _pad1: 0.0,
            };
            let push_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("composed_tile_push_buf"),
                contents: bytemuck::bytes_of(&push),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let push_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("composed_tile_push_bg"),
                layout: &self.tile_push_bgl,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: push_buf.as_entire_binding(),
                }],
            });

            ComposedTile {
                pixel_buf,
                medium_buf,
                pixel_tex,
                medium_tex,
                tile_bind_group,
                push_bind_group,
            }
        });
    }

    /// Namespaced GPU [`LayerId`] used for external onion-skin ghost layers.
    pub(crate) fn onion_layer_id(frame_tag: u32, layer_id: LayerId) -> LayerId {
        LayerId(0x8000_0000_0000_0000 | (u64::from(frame_tag) << 32) | (layer_id.0 & 0xFFFF_FFFF))
    }

    /// Uploads any dirty CPU tiles from an external (onion-skin) frame's layer slice under
    /// unique namespaced GPU IDs so per-frame documents with identical `LayerId`s do not collide.
    pub fn sync_external_onion_layers(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame_tag: u32,
        layers: &mut [Layer],
    ) -> Vec<LayerId> {
        let mut out_ids = Vec::new();
        self.sync_onion_slice_recursive(device, queue, frame_tag, layers, &mut out_ids);
        out_ids
    }

    fn sync_onion_slice_recursive(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame_tag: u32,
        layers: &mut [Layer],
        out_ids: &mut Vec<LayerId>,
    ) {
        for layer in layers {
            if !layer.visible || layer.opacity <= 0.001 {
                continue;
            }
            match &mut layer.kind {
                LayerKind::Raster(grid) => {
                    let ghost_id = Self::onion_layer_id(frame_tag, layer.id);
                    let coords: Vec<TileCoord> = grid.tiles().keys().copied().collect();
                    for coord in coords {
                        self.ensure_layer_tile(device, queue, ghost_id, coord, grid);
                    }
                    out_ids.push(ghost_id);
                }
                LayerKind::Group { children } => {
                    self.sync_onion_slice_recursive(device, queue, frame_tag, children, out_ids);
                }
                LayerKind::Adjustment(_) => {}
            }
        }
    }

    fn sync_layers_slice(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layers: &mut [Layer],
        filter: Option<&[TileCoord]>,
    ) {
        for layer in layers {
            match &mut layer.kind {
                LayerKind::Raster(grid) => {
                    if let Some(coords) = filter {
                        for &coord in coords {
                            if grid.get_tile(coord).is_some() {
                                self.ensure_layer_tile(device, queue, layer.id, coord, grid);
                            } else {
                                // Remove stale GPU tile cleared by undo/delete/cut so compositor wipes it cleanly.
                                if self.layer_tiles.remove(&(layer.id, coord)).is_some() {
                                    self.evicted_tile_count += 1;
                                }
                            }
                        }
                    } else {
                        let before_len = self.layer_tiles.len();
                        self.layer_tiles.retain(|(lid, coord), _| {
                            *lid != layer.id || grid.get_tile(*coord).is_some()
                        });
                        let dropped = before_len.saturating_sub(self.layer_tiles.len());
                        self.evicted_tile_count += dropped as u64;
                        let coords: Vec<TileCoord> = grid.tiles().keys().copied().collect();
                        for coord in coords {
                            self.ensure_layer_tile(device, queue, layer.id, coord, grid);
                        }
                    }
                }
                LayerKind::Group { children } => {
                    self.sync_layers_slice(device, queue, children, filter);
                }
                LayerKind::Adjustment(_) => {}
            }
        }
    }

    /// Single-grid compatibility helper used by unit tests (`LayerId(0)`).
    pub fn dispatch_dabs(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        grid: &mut TileGrid,
        dabs: &[BrushDabGpu],
    ) -> Vec<TileCoord> {
        let touched = self.dispatch_dabs_on_layer(device, queue, grid, LayerId(0), false, dabs);
        if touched.is_empty() {
            return touched;
        }

        // Mirror single-layer output directly into `composed_tiles` for direct `render_canvas`.
        for &coord in &touched {
            self.ensure_composed_tile(device, coord);
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("single_layer_compose_copy"),
        });
        let tex_extent = wgpu::Extent3d {
            width: TILE_SIZE,
            height: TILE_SIZE,
            depth_or_array_layers: 1,
        };
        let copy_layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(TILE_SIZE * 16),
            rows_per_image: Some(TILE_SIZE),
        };
        for &coord in &touched {
            if let (Some(src), Some(dst)) = (
                self.layer_tiles.get(&(LayerId(0), coord)),
                self.composed_tiles.get(&coord),
            ) {
                encoder.copy_buffer_to_buffer(
                    &src.pixel_buf,
                    0,
                    &dst.pixel_buf,
                    0,
                    TILE_BUFFER_BYTES,
                );
                encoder.copy_buffer_to_buffer(
                    &src.medium_buf,
                    0,
                    &dst.medium_buf,
                    0,
                    TILE_BUFFER_BYTES,
                );
                encoder.copy_buffer_to_texture(
                    wgpu::TexelCopyBufferInfo {
                        buffer: &dst.pixel_buf,
                        layout: copy_layout,
                    },
                    dst.pixel_tex.as_image_copy(),
                    tex_extent,
                );
                encoder.copy_buffer_to_texture(
                    wgpu::TexelCopyBufferInfo {
                        buffer: &dst.medium_buf,
                        layout: copy_layout,
                    },
                    dst.medium_tex.as_image_copy(),
                    tex_extent,
                );
            }
        }
        queue.submit([encoder.finish()]);
        touched
    }

    /// Dispatches a batch of [`BrushDabGpu`]s onto `layer_id`'s `grid`.
    pub fn dispatch_dabs_on_layer(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        grid: &mut TileGrid,
        layer_id: LayerId,
        alpha_lock: bool,
        dabs: &[BrushDabGpu],
    ) -> Vec<TileCoord> {
        self.dispatch_dabs_on_layer_with_shape(
            device, queue, grid, layer_id, alpha_lock, 0.0, 1.0, dabs,
        )
    }

    /// Dispatches a batch of [`BrushDabGpu`]s onto `layer_id` with uniform tip rotation and roundness.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_dabs_on_layer_with_shape(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        grid: &mut TileGrid,
        layer_id: LayerId,
        alpha_lock: bool,
        tip_angle_rad: f32,
        tip_roundness: f32,
        dabs: &[BrushDabGpu],
    ) -> Vec<TileCoord> {
        let shapes = vec![[tip_angle_rad, tip_roundness.clamp(0.02, 1.0), 0.0, 0.0]; dabs.len()];
        let opts = DabRenderOptions {
            alpha_lock,
            ..Default::default()
        };
        self.dispatch_dabs_on_layer_full(device, queue, grid, layer_id, opts, &shapes, dabs)
    }

    /// Dispatches a batch of [`BrushDabGpu`]s + per-dab [`DabShapeGpu`] attributes + grain options onto `layer_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_dabs_on_layer_full(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        grid: &mut TileGrid,
        layer_id: LayerId,
        opts: DabRenderOptions,
        shapes: &[DabShapeGpu],
        dabs: &[BrushDabGpu],
    ) -> Vec<TileCoord> {
        if dabs.is_empty() {
            return Vec::new();
        }
        let bound_scale = if self.tip_width > 0 && self.tip_height > 0 {
            std::f32::consts::SQRT_2
        } else {
            1.0
        };
        let touched = if bound_scale > 1.0 {
            let expanded: Vec<BrushDabGpu> = dabs
                .iter()
                .map(|d| BrushDabGpu {
                    radius: d.radius.max(0.0) * bound_scale,
                    ..*d
                })
                .collect();
            TileGrid::touched_tiles(&expanded)
        } else {
            TileGrid::touched_tiles(dabs)
        };
        if touched.is_empty() {
            return Vec::new();
        }
        for &coord in &touched {
            self.ensure_layer_tile(device, queue, layer_id, coord, grid);
        }

        let padded_shapes: Vec<DabShapeGpu> = if shapes.len() == dabs.len() {
            shapes.to_vec()
        } else {
            vec![[0.0, 1.0, 0.0, 0.0]; dabs.len()]
        };

        let mut flags = u32::from(opts.alpha_lock);
        if opts.grain_moving {
            flags |= 2;
        }
        if opts.grain_invert {
            flags |= 4;
        }
        if !opts.anti_alias {
            flags |= 8;
        }

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("paint_dab_encoder"),
        });
        let wg = TILE_SIZE / 8;
        let single_tile = touched.len() == 1;
        let shared_dab_buf = if single_tile {
            Some(
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("dab_batch_buf"),
                    contents: bytemuck::cast_slice(dabs),
                    usage: wgpu::BufferUsages::STORAGE,
                }),
            )
        } else {
            None
        };
        let shared_shape_buf = if single_tile {
            Some(
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("dab_shape_buf"),
                    contents: bytemuck::cast_slice(&padded_shapes),
                    usage: wgpu::BufferUsages::STORAGE,
                }),
            )
        } else {
            None
        };

        for &coord in &touched {
            let Some(gpu_tile) = self.layer_tiles.get(&(layer_id, coord)) else {
                continue;
            };
            let ox = (coord.x * TILE_SIZE as i32) as f32;
            let oy = (coord.y * TILE_SIZE as i32) as f32;
            let tile_max_x = ox + TILE_SIZE as f32;
            let tile_max_y = oy + TILE_SIZE as f32;

            let owned_bufs;
            let (dab_buf_ref, shape_buf_ref, tile_dab_count) =
                if let (Some(db), Some(sb)) = (&shared_dab_buf, &shared_shape_buf) {
                    (db, sb, dabs.len() as u32)
                } else {
                    let mut tile_dabs = Vec::new();
                    let mut tile_shapes = Vec::new();
                    for (dab, shape) in dabs.iter().zip(padded_shapes.iter()) {
                        let r = dab.radius.max(0.0) * bound_scale;
                        if dab.pos[0] + r >= ox
                            && dab.pos[0] - r <= tile_max_x
                            && dab.pos[1] + r >= oy
                            && dab.pos[1] - r <= tile_max_y
                        {
                            tile_dabs.push(*dab);
                            tile_shapes.push(*shape);
                        }
                    }
                    if tile_dabs.is_empty() {
                        continue;
                    }
                    let count = tile_dabs.len() as u32;
                    let db = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("dab_batch_buf"),
                        contents: bytemuck::cast_slice(&tile_dabs),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                    let sb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("dab_shape_buf"),
                        contents: bytemuck::cast_slice(&tile_shapes),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                    owned_bufs = (db, sb);
                    (&owned_bufs.0, &owned_bufs.1, count)
                };
            let params = DabBatchParams {
                tile_origin_x: coord.x * TILE_SIZE as i32,
                tile_origin_y: coord.y * TILE_SIZE as i32,
                dab_count: tile_dab_count,
                flags,
                tip_width: self.tip_width,
                tip_height: self.tip_height,
                grain_width: self.grain_width,
                grain_height: self.grain_height,
                grain_scale: opts.grain_scale.clamp(0.1, 8.0),
                grain_depth: opts.grain_depth.clamp(0.0, 1.0),
                grain_contrast: opts.grain_contrast.clamp(0.1, 4.0),
                wet_edges: opts.wet_edges.clamp(0.0, 1.0),
            };
            let param_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("dab_batch_params"),
                contents: bytemuck::bytes_of(&params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("paint_dab_bg"),
                layout: &self.compute_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: param_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: dab_buf_ref.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: gpu_tile.pixel_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: gpu_tile.medium_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: self.tip_mask_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: self.grain_mask_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: shape_buf_ref.as_entire_binding(),
                    },
                ],
            });
            let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("paint_dab_pass"),
                timestamp_writes: None,
            });
            cpass.set_pipeline(&self.compute_pipeline);
            cpass.set_bind_group(0, &bg, &[]);
            cpass.dispatch_workgroups(wg, wg, 1);
        }

        queue.submit([encoder.finish()]);
        touched
    }

    /// Recomposites either a subset `coords` or all occupied tiles of `doc` on GPU.
    pub fn recomposite_document(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        doc: &mut Document,
        coords: Option<&[TileCoord]>,
    ) {
        self.recomposite_document_with_onion(device, queue, doc, coords, &[], true);
    }

    /// Recomposites `doc` on GPU along with optional directional onion-skin ghost slices.
    pub fn recomposite_document_with_onion(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        doc: &mut Document,
        coords: Option<&[TileCoord]>,
        onion_slices: &[anim_timeline::OnionSlice],
        onion_behind_current: bool,
    ) {
        self.sync_layers_slice(device, queue, &mut doc.layers, coords);

        let target_coords: Vec<TileCoord> = match coords {
            Some(c) => c.to_vec(),
            None => {
                let mut all = HashSet::new();
                collect_doc_tile_coords(&doc.layers, &mut all);
                if !onion_slices.is_empty() {
                    let onion_ids: HashSet<LayerId> = onion_slices
                        .iter()
                        .flat_map(|s| s.layer_ids.iter().copied())
                        .collect();
                    collect_onion_tile_coords(&doc.layers, &onion_ids, &mut all);
                    for (oid, coord) in self.layer_tiles.keys() {
                        if onion_ids.contains(oid) {
                            all.insert(*coord);
                        }
                    }
                }
                all.into_iter().collect()
            }
        };

        if coords.is_none() {
            let keep: HashSet<TileCoord> = target_coords.iter().copied().collect();
            let before_comp = self.composed_tiles.len();
            self.composed_tiles.retain(|c, _| keep.contains(c));
            self.evicted_tile_count += before_comp.saturating_sub(self.composed_tiles.len()) as u64;

            // Prune dead deleted layers or expired onion-frame layer buffers so VRAM never leaks.
            let mut active_ids = HashSet::new();
            collect_doc_layer_ids(&doc.layers, &mut active_ids);
            for slice in onion_slices {
                active_ids.extend(slice.layer_ids.iter().copied());
            }
            let before_layers = self.layer_tiles.len();
            self.layer_tiles
                .retain(|(lid, _), _| active_ids.contains(lid));
            self.evicted_tile_count += before_layers.saturating_sub(self.layer_tiles.len()) as u64;
        }

        if target_coords.is_empty() {
            return;
        }

        let needed_scratch = max_composite_scratch_depth(&doc.layers).max(2);
        while self.scratch_stack.len() < needed_scratch {
            let next_idx = self.scratch_stack.len();
            self.scratch_stack
                .push(create_scratch_tile_pair(device, next_idx));
        }

        for &coord in &target_coords {
            self.ensure_composed_tile(device, coord);
        }

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("doc_recomposite_encoder"),
        });
        let tex_extent = wgpu::Extent3d {
            width: TILE_SIZE,
            height: TILE_SIZE,
            depth_or_array_layers: 1,
        };
        let copy_layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(TILE_SIZE * 16),
            rows_per_image: Some(TILE_SIZE),
        };

        for &coord in &target_coords {
            let Some(composed) = self.composed_tiles.get(&coord) else {
                continue;
            };
            encoder.clear_buffer(&composed.pixel_buf, 0, None);
            encoder.clear_buffer(&composed.medium_buf, 0, None);

            if onion_behind_current {
                self.encode_onion_slices_for_tile(
                    device,
                    &mut encoder,
                    onion_slices,
                    coord,
                    &composed.pixel_buf,
                    &composed.medium_buf,
                );
            }

            self.encode_stack_for_tile(
                device,
                &mut encoder,
                &doc.layers,
                coord,
                &composed.pixel_buf,
                &composed.medium_buf,
                0,
            );

            if !onion_behind_current {
                self.encode_onion_slices_for_tile(
                    device,
                    &mut encoder,
                    onion_slices,
                    coord,
                    &composed.pixel_buf,
                    &composed.medium_buf,
                );
            }

            if doc.value_check_overlay {
                self.dispatch_composite_pass(
                    device,
                    &mut encoder,
                    &composed.pixel_buf,
                    &composed.medium_buf,
                    &self.dummy_zero_buf,
                    &self.dummy_zero_buf,
                    CompositeParams {
                        blend_mode: 0,
                        opacity: 1.0,
                        flags: 1, // value_check_overlay pass
                        adj_kind: 0,
                        adj_p0: [0.0; 4],
                        adj_p1: [0.0; 4],
                    },
                );
            }

            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &composed.pixel_buf,
                    layout: copy_layout,
                },
                composed.pixel_tex.as_image_copy(),
                tex_extent,
            );
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &composed.medium_buf,
                    layout: copy_layout,
                },
                composed.medium_tex.as_image_copy(),
                tex_extent,
            );
        }

        queue.submit([encoder.finish()]);
    }

    fn encode_onion_slices_for_tile(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        onion_slices: &[anim_timeline::OnionSlice],
        coord: TileCoord,
        target_px: &wgpu::Buffer,
        target_med: &wgpu::Buffer,
    ) {
        for slice in onion_slices {
            for &layer_id in &slice.layer_ids {
                let Some(gpu_tile) = self.layer_tiles.get(&(layer_id, coord)) else {
                    continue;
                };
                self.dispatch_composite_pass(
                    device,
                    encoder,
                    target_px,
                    target_med,
                    &gpu_tile.pixel_buf,
                    &gpu_tile.medium_buf,
                    CompositeParams {
                        blend_mode: 0, // Normal
                        opacity: slice.opacity,
                        flags: 8, // onion tint bit
                        adj_kind: 0,
                        adj_p0: [
                            slice.tint.r,
                            slice.tint.g,
                            slice.tint.b,
                            slice.tint_strength,
                        ],
                        adj_p1: [0.0; 4],
                    },
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_stack_for_tile(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        layers: &[Layer],
        coord: TileCoord,
        target_px: &wgpu::Buffer,
        target_med: &wgpu::Buffer,
        depth: usize,
    ) {
        let mut i = 0;
        while i < layers.len() {
            let base = &layers[i];
            let mut clip_end = i + 1;
            while clip_end < layers.len() && layers[clip_end].clipping_mask {
                clip_end += 1;
            }

            if !base.visible {
                i = clip_end;
                continue;
            }

            match &base.kind {
                LayerKind::Adjustment(corr) => {
                    if let Some(params) = adjustment_to_params(corr, base.opacity) {
                        self.dispatch_composite_pass(
                            device,
                            encoder,
                            target_px,
                            target_med,
                            &self.dummy_zero_buf,
                            &self.dummy_zero_buf,
                            params,
                        );
                    }
                }
                LayerKind::Raster(_) | LayerKind::Group { .. } => {
                    let has_clips = clip_end > i + 1;
                    if !has_clips && matches!(base.kind, LayerKind::Raster(_)) {
                        if let Some(lt) = self.layer_tiles.get(&(base.id, coord)) {
                            self.dispatch_composite_pass(
                                device,
                                encoder,
                                target_px,
                                target_med,
                                &lt.pixel_buf,
                                &lt.medium_buf,
                                CompositeParams {
                                    blend_mode: blend_mode_index(base.blend_mode),
                                    opacity: base.opacity.clamp(0.0, 1.0),
                                    flags: 0,
                                    adj_kind: 0,
                                    adj_p0: [0.0; 4],
                                    adj_p1: [0.0; 4],
                                },
                            );
                        }
                    } else if let Some(base_scratch) = self.scratch_stack.get(depth) {
                        encoder.clear_buffer(&base_scratch.pixel_buf, 0, None);
                        encoder.clear_buffer(&base_scratch.medium_buf, 0, None);

                        match &base.kind {
                            LayerKind::Raster(_) => {
                                if let Some(lt) = self.layer_tiles.get(&(base.id, coord)) {
                                    encoder.copy_buffer_to_buffer(
                                        &lt.pixel_buf,
                                        0,
                                        &base_scratch.pixel_buf,
                                        0,
                                        TILE_BUFFER_BYTES,
                                    );
                                    encoder.copy_buffer_to_buffer(
                                        &lt.medium_buf,
                                        0,
                                        &base_scratch.medium_buf,
                                        0,
                                        TILE_BUFFER_BYTES,
                                    );
                                }
                            }
                            LayerKind::Group { children } => {
                                self.encode_stack_for_tile(
                                    device,
                                    encoder,
                                    children,
                                    coord,
                                    &base_scratch.pixel_buf,
                                    &base_scratch.medium_buf,
                                    depth + 1,
                                );
                            }
                            LayerKind::Adjustment(_) => {}
                        }

                        for clipped in &layers[(i + 1)..clip_end] {
                            if !clipped.visible {
                                continue;
                            }
                            match &clipped.kind {
                                LayerKind::Raster(_) => {
                                    if let Some(lt) = self.layer_tiles.get(&(clipped.id, coord)) {
                                        self.dispatch_composite_pass(
                                            device,
                                            encoder,
                                            &base_scratch.pixel_buf,
                                            &base_scratch.medium_buf,
                                            &lt.pixel_buf,
                                            &lt.medium_buf,
                                            CompositeParams {
                                                blend_mode: blend_mode_index(clipped.blend_mode),
                                                opacity: clipped.opacity.clamp(0.0, 1.0),
                                                flags: 2, // preserve base alpha
                                                adj_kind: 0,
                                                adj_p0: [0.0; 4],
                                                adj_p1: [0.0; 4],
                                            },
                                        );
                                    }
                                }
                                LayerKind::Adjustment(corr) => {
                                    if let Some(params) =
                                        adjustment_to_params(corr, clipped.opacity)
                                    {
                                        self.dispatch_composite_pass(
                                            device,
                                            encoder,
                                            &base_scratch.pixel_buf,
                                            &base_scratch.medium_buf,
                                            &self.dummy_zero_buf,
                                            &self.dummy_zero_buf,
                                            params,
                                        );
                                    }
                                }
                                LayerKind::Group { children } => {
                                    if let Some(child_scratch) = self.scratch_stack.get(depth + 1) {
                                        encoder.clear_buffer(&child_scratch.pixel_buf, 0, None);
                                        encoder.clear_buffer(&child_scratch.medium_buf, 0, None);
                                        self.encode_stack_for_tile(
                                            device,
                                            encoder,
                                            children,
                                            coord,
                                            &child_scratch.pixel_buf,
                                            &child_scratch.medium_buf,
                                            depth + 2,
                                        );
                                        self.dispatch_composite_pass(
                                            device,
                                            encoder,
                                            &base_scratch.pixel_buf,
                                            &base_scratch.medium_buf,
                                            &child_scratch.pixel_buf,
                                            &child_scratch.medium_buf,
                                            CompositeParams {
                                                blend_mode: blend_mode_index(clipped.blend_mode),
                                                opacity: clipped.opacity.clamp(0.0, 1.0),
                                                flags: 2,
                                                adj_kind: 0,
                                                adj_p0: [0.0; 4],
                                                adj_p1: [0.0; 4],
                                            },
                                        );
                                    }
                                }
                            }
                        }

                        self.dispatch_composite_pass(
                            device,
                            encoder,
                            target_px,
                            target_med,
                            &base_scratch.pixel_buf,
                            &base_scratch.medium_buf,
                            CompositeParams {
                                blend_mode: blend_mode_index(base.blend_mode),
                                opacity: base.opacity.clamp(0.0, 1.0),
                                flags: 0,
                                adj_kind: 0,
                                adj_p0: [0.0; 4],
                                adj_p1: [0.0; 4],
                            },
                        );
                    }
                }
            }
            i = clip_end;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_composite_pass(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        accum_px: &wgpu::Buffer,
        accum_med: &wgpu::Buffer,
        src_px: &wgpu::Buffer,
        src_med: &wgpu::Buffer,
        params: CompositeParams,
    ) {
        let param_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("composite_params_buf"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("composite_bg"),
            layout: &self.composite_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: param_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: accum_px.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: src_px.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: src_med.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: accum_med.as_entire_binding(),
                },
            ],
        });
        let wg = TILE_SIZE / 8;
        let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("composite_pass"),
            timestamp_writes: None,
        });
        cpass.set_pipeline(&self.composite_pipeline);
        cpass.set_bind_group(0, &bg, &[]);
        cpass.dispatch_workgroups(wg, wg, 1);
    }

    /// Reads back GPU tile pixel and medium buffers into a CPU [`TileGrid`] in one batched GPU transfer.
    pub fn readback_layer_tiles(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layer_id: LayerId,
        grid: &mut TileGrid,
        coords: &[TileCoord],
    ) -> Result<(), ReadbackError> {
        let mut resident: Vec<(TileCoord, &LayerTileBuffers)> = Vec::new();
        for &coord in coords {
            if let Some(gpu_tile) = self.layer_tiles.get(&(layer_id, coord))
                && !resident.iter().any(|(c, _)| *c == coord)
            {
                resident.push((coord, gpu_tile));
            }
        }
        if resident.is_empty() {
            return Ok(());
        }

        let per_tile_bytes = TILE_BUFFER_BYTES
            .checked_mul(2)
            .ok_or(ReadbackError::BufferOverflow)?;
        let total_bytes = (resident.len() as u64)
            .checked_mul(per_tile_bytes)
            .ok_or(ReadbackError::BufferOverflow)?;

        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback_batched_staging"),
            size: total_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("readback_batched_encoder"),
        });
        for (idx, (_, gpu_tile)) in resident.iter().enumerate() {
            let base = (idx as u64) * per_tile_bytes;
            encoder.copy_buffer_to_buffer(
                &gpu_tile.pixel_buf,
                0,
                &staging,
                base,
                TILE_BUFFER_BYTES,
            );
            encoder.copy_buffer_to_buffer(
                &gpu_tile.medium_buf,
                0,
                &staging,
                base + TILE_BUFFER_BYTES,
                TILE_BUFFER_BYTES,
            );
        }
        queue.submit([encoder.finish()]);

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());

        match rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(ReadbackError::BufferMap(err.to_string())),
            Err(_) => return Err(ReadbackError::ChannelClosed),
        }

        let view = slice
            .get_mapped_range()
            .map_err(|err| ReadbackError::BufferMap(err.to_string()))?;
        let tile_usize = TILE_BUFFER_BYTES as usize;
        for (idx, (coord, _)) in resident.into_iter().enumerate() {
            let base = idx * tile_usize * 2;
            let px_slice: &[[f32; 4]] = bytemuck::cast_slice(&view[base..base + tile_usize]);
            let med_slice: &[SurfaceMedium] =
                bytemuck::cast_slice(&view[base + tile_usize..base + tile_usize * 2]);

            let cpu_tile = grid.get_or_create_tile(coord);
            cpu_tile.pixels_mut().copy_from_slice(px_slice);
            cpu_tile.medium_mut().copy_from_slice(med_slice);
            cpu_tile.mark_clean();
        }
        Ok(())
    }

    /// Compatibility readback helper for single-layer tests (`LayerId(0)`).
    pub fn readback_tiles(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        grid: &mut TileGrid,
        coords: &[TileCoord],
    ) -> Result<(), ReadbackError> {
        self.readback_layer_tiles(device, queue, LayerId(0), grid, coords)
    }

    /// Copies all composited GPU tiles inside `[0..doc_w, 0..doc_h]` directly into `dst_tex`
    /// without CPU readback for real-time 3D UV texture painting.
    pub fn copy_composed_to_texture(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        dst_tex: &wgpu::Texture,
        doc_w: u32,
        doc_h: u32,
    ) {
        for (&coord, tile) in &self.composed_tiles {
            if coord.x < 0 || coord.y < 0 {
                continue;
            }
            let x0 = (coord.x as u32).saturating_mul(TILE_SIZE);
            let y0 = (coord.y as u32).saturating_mul(TILE_SIZE);
            if x0 >= doc_w || y0 >= doc_h {
                continue;
            }
            let copy_w = TILE_SIZE.min(doc_w - x0);
            let copy_h = TILE_SIZE.min(doc_h - y0);
            if copy_w == 0 || copy_h == 0 {
                continue;
            }
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tile.pixel_tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: dst_tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: x0, y: y0, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width: copy_w,
                    height: copy_h,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    /// Renders the workspace background and all composited canvas tiles.
    pub fn render_canvas<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        pass.set_pipeline(&self.bg_pipeline);
        pass.set_bind_group(0, &self.canvas_bind_group, &[]);
        pass.draw(0..3, 0..1);

        if !self.composed_tiles.is_empty() {
            pass.set_pipeline(&self.tile_pipeline);
            pass.set_bind_group(0, &self.canvas_bind_group, &[]);
            for gpu_tile in self.composed_tiles.values() {
                pass.set_bind_group(1, &gpu_tile.tile_bind_group, &[]);
                pass.set_bind_group(2, &gpu_tile.push_bind_group, &[]);
                pass.draw(0..6, 0..1);
            }
        }
    }
}

fn bgl_buffer(
    binding: u32,
    visibility: wgpu::ShaderStages,
    ty: wgpu::BufferBindingType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn collect_doc_layer_ids(layers: &[Layer], out: &mut HashSet<LayerId>) {
    for layer in layers {
        out.insert(layer.id);
        if let LayerKind::Group { children } = &layer.kind {
            collect_doc_layer_ids(children, out);
        }
    }
}

fn collect_doc_tile_coords(layers: &[Layer], out: &mut HashSet<TileCoord>) {
    for layer in layers {
        if !layer.visible {
            continue;
        }
        match &layer.kind {
            LayerKind::Raster(grid) => {
                for &coord in grid.tiles().keys() {
                    out.insert(coord);
                }
            }
            LayerKind::Group { children } => collect_doc_tile_coords(children, out),
            LayerKind::Adjustment(_) => {}
        }
    }
}

fn collect_onion_tile_coords(
    layers: &[Layer],
    onion_ids: &HashSet<LayerId>,
    out: &mut HashSet<TileCoord>,
) {
    for layer in layers {
        match &layer.kind {
            LayerKind::Raster(grid) if onion_ids.contains(&layer.id) => {
                for &coord in grid.tiles().keys() {
                    out.insert(coord);
                }
            }
            LayerKind::Group { children } => collect_onion_tile_coords(children, onion_ids, out),
            _ => {}
        }
    }
}

fn blend_mode_index(mode: BlendMode) -> u32 {
    match mode {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
        BlendMode::Screen => 2,
        BlendMode::Overlay => 3,
        BlendMode::Darken => 4,
        BlendMode::Lighten => 5,
        BlendMode::ColorDodge => 6,
        BlendMode::ColorBurn => 7,
        BlendMode::LinearDodge => 8,
        BlendMode::LinearBurn => 9,
        BlendMode::SoftLight => 10,
        BlendMode::HardLight => 11,
        BlendMode::LinearLight => 12,
        BlendMode::Difference => 13,
        BlendMode::Exclusion => 14,
        BlendMode::Hue => 15,
        BlendMode::Saturation => 16,
        BlendMode::Color => 17,
        BlendMode::Luminosity => 18,
    }
}

fn adjustment_to_params(corr: &ValueCorrection, opacity: f32) -> Option<CompositeParams> {
    let op = opacity.clamp(0.0, 1.0);
    match corr {
        ValueCorrection::BrightnessContrast {
            brightness,
            contrast,
        } => Some(CompositeParams {
            blend_mode: 0,
            opacity: op,
            flags: 4,
            adj_kind: 0,
            adj_p0: [*brightness, *contrast, 0.0, 0.0],
            adj_p1: [0.0; 4],
        }),
        ValueCorrection::Levels {
            in_black,
            gamma,
            in_white,
            out_black,
            out_white,
        } => Some(CompositeParams {
            blend_mode: 0,
            opacity: op,
            flags: 4,
            adj_kind: 1,
            adj_p0: [*in_black, *gamma, *in_white, *out_black],
            adj_p1: [*out_white, 0.0, 0.0, 0.0],
        }),
        ValueCorrection::GrayscaleValueMap => Some(CompositeParams {
            blend_mode: 0,
            opacity: op,
            flags: 4,
            adj_kind: 2,
            adj_p0: [0.0; 4],
            adj_p1: [0.0; 4],
        }),
        ValueCorrection::HueSaturation {
            hue_deg,
            saturation,
            lightness,
        } => Some(CompositeParams {
            blend_mode: 0,
            opacity: op,
            flags: 4,
            adj_kind: 3,
            adj_p0: [*hue_deg, *saturation, *lightness, 0.0],
            adj_p1: [0.0; 4],
        }),
        ValueCorrection::ToneCurve { points } => {
            let pts: [[f32; 2]; 4] = if points.len() == 4 {
                [points[0], points[1], points[2], points[3]]
            } else if points.is_empty() {
                [[0.0, 0.0], [0.33, 0.33], [0.67, 0.67], [1.0, 1.0]]
            } else if points.len() < 4 {
                let last = points[points.len() - 1];
                [
                    points[0],
                    points.get(1).copied().unwrap_or(last),
                    points.get(2).copied().unwrap_or(last),
                    last,
                ]
            } else {
                // Sample arbitrary curves at 4 evenly spaced inputs to match GPU fixed uniform block.
                core::array::from_fn(|i| {
                    let x = i as f32 / 3.0;
                    let y = layer_psd::apply_correction(corr, [x, x, x, 1.0])[0];
                    [x, y]
                })
            };
            Some(CompositeParams {
                blend_mode: 0,
                opacity: op,
                flags: 4,
                adj_kind: 4,
                adj_p0: [
                    pts[0][0].clamp(0.0, 1.0),
                    pts[0][1].clamp(0.0, 1.0),
                    pts[1][0].clamp(0.0, 1.0),
                    pts[1][1].clamp(0.0, 1.0),
                ],
                adj_p1: [
                    pts[2][0].clamp(0.0, 1.0),
                    pts[2][1].clamp(0.0, 1.0),
                    pts[3][0].clamp(0.0, 1.0),
                    pts[3][1].clamp(0.0, 1.0),
                ],
            })
        }
        _ => None,
    }
}

/// Creates the tiled-background texture. `None` (or a zero-length slice)
/// yields a 1x1 opaque-white fallback so non-textured background modes always
/// have a valid, neutral binding. Pixels are 8-bit sRGB RGBA; the `Rgba8UnormSrgb`
/// format lets the GPU convert to linear on sample.
fn create_bg_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    rgba: Option<(&[u8], u32, u32)>,
) -> (wgpu::Texture, wgpu::TextureView) {
    let (width, height, data): (u32, u32, &[u8]) = match rgba {
        Some((pixels, w, h)) if !pixels.is_empty() && w > 0 && h > 0 => (w, h, pixels),
        _ => (1, 1, &[255u8, 255, 255, 255]),
    };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

fn create_default_grain_buffer(device: &wgpu::Device) -> (wgpu::Buffer, u32, u32) {
    let w = 32u32;
    let h = 32u32;
    let mut data = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let mut v = ((x.wrapping_mul(374_761_393)) ^ (y.wrapping_mul(668_265_263)))
                .wrapping_mul(1_274_126_177);
            v ^= v >> 16;
            let noise = (v & 0xFF) as f32 / 255.0;
            let wave = (x as f32 * 0.39).sin() * (y as f32 * 0.39).cos() * 0.15 + 0.5;
            data.push((noise * 0.65 + wave * 0.35).clamp(0.0, 1.0));
        }
    }
    let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("default_coldpress_grain"),
        contents: bytemuck::cast_slice(&data),
        usage: wgpu::BufferUsages::STORAGE,
    });
    (buf, w, h)
}

#[cfg(test)]
impl PaintGpuPipeline {
    pub(crate) fn has_layer_tile(&self, layer_id: LayerId, coord: TileCoord) -> bool {
        self.layer_tiles.contains_key(&(layer_id, coord))
    }

    pub(crate) fn readback_composed_tile_pixel(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        coord: TileCoord,
        lx: u32,
        ly: u32,
    ) -> Option<[f32; 4]> {
        let composed = self.composed_tiles.get(&coord)?;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("test_composed_readback"),
            size: TILE_BUFFER_BYTES,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("test_composed_readback_enc"),
        });
        encoder.copy_buffer_to_buffer(&composed.pixel_buf, 0, &staging, 0, TILE_BUFFER_BYTES);
        queue.submit([encoder.finish()]);
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().ok()?.ok()?;
        let view = slice.get_mapped_range().ok()?;
        let floats: &[[f32; 4]] = bytemuck::cast_slice(&view);
        Some(floats[(ly * TILE_SIZE + lx) as usize])
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    static GPU_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(crate) fn create_headless_gpu() -> Option<(
        std::sync::MutexGuard<'static, ()>,
        wgpu::Device,
        wgpu::Queue,
    )> {
        let guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .ok()?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
        Some((guard, device, queue))
    }

    fn parse_wgsl_struct_fields(wgsl: &str, struct_name: &str) -> Vec<String> {
        let header = format!("struct {struct_name}");
        let start = wgsl
            .find(&header)
            .expect("expected WGSL struct declaration");
        let body_start = wgsl[start..].find('{').expect("struct opening brace") + start + 1;
        let body_end = wgsl[body_start..].find('}').expect("struct closing brace") + body_start;
        wgsl[body_start..body_end]
            .lines()
            .filter_map(|line| {
                let code = line.split("//").next().unwrap_or("").trim();
                let (name, _ty) = code.split_once(':')?;
                Some(name.trim().to_string())
            })
            .collect()
    }

    #[test]
    fn gpu_uniform_layouts_match_wgsl() {
        assert_eq!(std::mem::size_of::<DabBatchParams>(), 48);
        assert_eq!(std::mem::offset_of!(DabBatchParams, tile_origin_x), 0);
        assert_eq!(std::mem::offset_of!(DabBatchParams, tile_origin_y), 4);
        assert_eq!(std::mem::offset_of!(DabBatchParams, dab_count), 8);
        assert_eq!(std::mem::offset_of!(DabBatchParams, flags), 12);
        assert_eq!(std::mem::offset_of!(DabBatchParams, tip_width), 16);
        assert_eq!(std::mem::offset_of!(DabBatchParams, tip_height), 20);
        assert_eq!(std::mem::offset_of!(DabBatchParams, grain_width), 24);
        assert_eq!(std::mem::offset_of!(DabBatchParams, grain_height), 28);
        assert_eq!(std::mem::offset_of!(DabBatchParams, grain_scale), 32);
        assert_eq!(std::mem::offset_of!(DabBatchParams, grain_depth), 36);
        assert_eq!(std::mem::offset_of!(DabBatchParams, grain_contrast), 40);
        assert_eq!(std::mem::offset_of!(DabBatchParams, wet_edges), 44);
        assert_eq!(
            parse_wgsl_struct_fields(PAINT_DAB_SHADER, "DabBatchParams"),
            [
                "tile_origin_x",
                "tile_origin_y",
                "dab_count",
                "flags",
                "tip_width",
                "tip_height",
                "grain_width",
                "grain_height",
                "grain_scale",
                "grain_depth",
                "grain_contrast",
                "wet_edges",
            ]
        );

        assert_eq!(std::mem::size_of::<CompositeParams>(), 48);
        assert_eq!(std::mem::offset_of!(CompositeParams, blend_mode), 0);
        assert_eq!(std::mem::offset_of!(CompositeParams, opacity), 4);
        assert_eq!(std::mem::offset_of!(CompositeParams, flags), 8);
        assert_eq!(std::mem::offset_of!(CompositeParams, adj_kind), 12);
        assert_eq!(std::mem::offset_of!(CompositeParams, adj_p0), 16);
        assert_eq!(std::mem::offset_of!(CompositeParams, adj_p1), 32);
        assert_eq!(
            parse_wgsl_struct_fields(LAYER_COMPOSITE_SHADER, "CompositeParams"),
            [
                "blend_mode",
                "opacity",
                "flags",
                "adj_kind",
                "adj_p0",
                "adj_p1"
            ]
        );

        assert_eq!(std::mem::size_of::<CanvasUniforms>(), 112);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, viewport_size), 0);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, camera_pan), 8);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, camera_zoom), 16);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, tile_size), 20);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, document_width), 24);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, document_height), 28);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, impasto_strength), 32);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, is_srgb_surface), 36);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, camera_cos_rot), 40);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, camera_sin_rot), 44);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, bg_mode), 48);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, bg_tile_scale), 52);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, bg_paper_tooth), 56);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, desk_r), 60);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, bg_tint), 64);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, bg_tex_size), 80);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, desk_gb), 88);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, impasto_light_dir), 96);
        assert_eq!(std::mem::offset_of!(CanvasUniforms, _pad_light), 108);
        assert_eq!(
            parse_wgsl_struct_fields(CANVAS_COMPOSE_SHADER, "CanvasUniforms"),
            [
                "viewport_size",
                "camera_pan",
                "camera_zoom",
                "tile_size",
                "document_width",
                "document_height",
                "impasto_strength",
                "is_srgb_surface",
                "camera_cos_rot",
                "camera_sin_rot",
                "bg_mode",
                "bg_tile_scale",
                "bg_paper_tooth",
                "desk_r",
                "bg_tint",
                "bg_tex_size",
                "desk_gb",
                "impasto_light_dir",
                "_pad_light",
            ]
        );

        assert_eq!(std::mem::size_of::<TilePush>(), 16);
        assert_eq!(std::mem::offset_of!(TilePush, tile_origin_x), 0);
        assert_eq!(std::mem::offset_of!(TilePush, tile_origin_y), 4);
        assert_eq!(std::mem::offset_of!(TilePush, _pad0), 8);
        assert_eq!(std::mem::offset_of!(TilePush, _pad1), 12);
        assert_eq!(
            parse_wgsl_struct_fields(CANVAS_COMPOSE_SHADER, "TilePush"),
            ["tile_origin_x", "tile_origin_y", "_pad0", "_pad1"]
        );

        assert_eq!(std::mem::size_of::<BrushDabGpu>(), 48);
        assert_eq!(std::mem::offset_of!(BrushDabGpu, pos), 0);
        assert_eq!(std::mem::offset_of!(BrushDabGpu, radius), 8);
        assert_eq!(std::mem::offset_of!(BrushDabGpu, hardness), 12);
        assert_eq!(std::mem::offset_of!(BrushDabGpu, color), 16);
        assert_eq!(std::mem::offset_of!(BrushDabGpu, flow), 32);
        assert_eq!(std::mem::offset_of!(BrushDabGpu, wetness), 36);
        assert_eq!(std::mem::offset_of!(BrushDabGpu, impasto), 40);
        assert_eq!(std::mem::offset_of!(BrushDabGpu, pickup_mix), 44);

        assert_eq!(std::mem::size_of::<SurfaceMedium>(), 16);
        assert_eq!(std::mem::offset_of!(SurfaceMedium, wetness), 0);
        assert_eq!(std::mem::offset_of!(SurfaceMedium, impasto), 4);
        assert_eq!(std::mem::offset_of!(SurfaceMedium, pigment_load), 8);
        assert_eq!(std::mem::offset_of!(SurfaceMedium, _pad), 12);
    }

    #[test]
    fn fit_document_full_and_margin_modes_reach_exact_screen_edges() {
        // 1) Full fit (0 px margin): 1920x1080 canvas in 1920x1080 viewport reaches all 4 edges.
        let full_exact = Camera2D::fit_document(1920, 1080, 1920, 1080);
        assert!((full_exact.zoom - 1.0).abs() < 1e-6);
        assert_eq!(full_exact.pan, [0.0, 0.0]);

        // Aspect-mismatched full fit: 1000x500 canvas in 2000x1200 viewport touches left/right edges (0..2000)
        // and centers vertically at y = 100..1100.
        let full_wide = Camera2D::fit_document_with_margin(2000, 1200, 1000, 500, 0);
        assert!((full_wide.zoom - 2.0).abs() < 1e-6);
        assert!((full_wide.pan[0] - 0.0).abs() < 1e-5);
        assert!((full_wide.pan[1] - 100.0).abs() < 1e-5);

        // 2) Margin (N = 40 px): 1000x500 canvas in 2000x1200 viewport fits inside 1920x1120 -> zoom 1.92, pan_x = 40.
        let margin_cam = Camera2D::fit_document_with_margin(2000, 1200, 1000, 500, 40);
        assert!((margin_cam.zoom - 1.92).abs() < 1e-6);
        assert!((margin_cam.pan[0] - 40.0).abs() < 1e-4);
        let right_edge = margin_cam.canvas_to_screen(glam::Vec2::new(1000.0, 0.0))[0];
        assert!((right_edge - 1960.0).abs() < 1e-3);
    }

    #[test]
    fn tiles_touched_spans_negative_and_boundary_tiles() {
        let dab = BrushDabGpu {
            pos: [0.0, 0.0],
            radius: 10.0,
            hardness: 0.8,
            color: [1.0, 0.0, 0.0, 1.0],
            flow: 1.0,
            wetness: 0.5,
            impasto: 0.5,
            pickup_mix: 0.5,
        };
        let mut coords = TileGrid::touched_tiles(&[dab]);
        coords.sort_by_key(|c| (c.x, c.y));
        assert_eq!(
            coords,
            vec![
                TileCoord { x: -1, y: -1 },
                TileCoord { x: -1, y: 0 },
                TileCoord { x: 0, y: -1 },
                TileCoord { x: 0, y: 0 },
            ]
        );
    }

    #[test]
    fn headless_gpu_wet_mix_blue_and_yellow_yields_green() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            800,
            600,
            1024,
            1024,
        );
        let mut grid = TileGrid::new();
        let blue_dab = BrushDabGpu {
            pos: [64.5, 64.5],
            radius: 16.0,
            hardness: 1.0,
            color: [0.02, 0.08, 0.85, 1.0],
            flow: 1.0,
            wetness: 1.0,
            impasto: 0.5,
            pickup_mix: 0.8,
        };
        let yellow_dab = BrushDabGpu {
            pos: [64.5, 64.5],
            radius: 16.0,
            hardness: 1.0,
            color: [0.95, 0.85, 0.02, 1.0],
            flow: 0.55,
            wetness: 1.0,
            impasto: 0.5,
            pickup_mix: 0.8,
        };

        let touched = pipe.dispatch_dabs(&device, &queue, &mut grid, &[blue_dab]);
        pipe.dispatch_dabs(&device, &queue, &mut grid, &[yellow_dab]);
        pipe.readback_tiles(&device, &queue, &mut grid, &touched)
            .unwrap();

        let tile = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        let px = tile.get_pixel(64, 64).unwrap();
        let chroma = px[0].max(px[1]).max(px[2]) - px[0].min(px[1]).min(px[2]);
        assert!(
            px[1] > px[0] && px[1] > px[2] && px[1] > 0.25 && chroma > 0.15,
            "expected vivid bright green (not grey): {px:?}, chroma={chroma}"
        );
    }

    #[test]
    fn headless_gpu_incremental_stroke_leaves_trail() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8Unorm,
            800,
            600,
            1920,
            1080,
        );
        let mut grid = TileGrid::new();
        for x in [40.0f32, 90.0, 140.0] {
            let dab = BrushDabGpu {
                pos: [x, 80.0],
                radius: 12.0,
                hardness: 0.8,
                color: [0.02, 0.08, 0.85, 1.0],
                flow: 0.54,
                wetness: 0.3,
                impasto: 0.54,
                pickup_mix: 0.3,
            };
            pipe.dispatch_dabs(&device, &queue, &mut grid, &[dab]);
        }

        pipe.readback_tiles(&device, &queue, &mut grid, &[TileCoord { x: 0, y: 0 }])
            .unwrap();
        let tile = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        for x in [40u32, 90, 140] {
            let px = tile.get_pixel(x, 80).unwrap();
            assert!(px[3] > 0.4, "expected dab at x={x} to persist, got {px:?}");
        }
    }

    #[test]
    fn headless_gpu_render_canvas_outputs_full_trail() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8Unorm,
            256,
            256,
            256,
            256,
        );
        pipe.update_uniforms(
            &queue,
            [256, 256],
            Camera2D {
                pan: [0.0, 0.0],
                zoom: 1.0,
                rotation_rad: 0.0,
            },
            [256, 256],
            0.0,
            impasto_light_dir_from_angles(230.0, 38.0),
        );
        let mut grid = TileGrid::new();
        for x in [40.0f32, 100.0, 160.0] {
            let dab = BrushDabGpu {
                pos: [x, 128.0],
                radius: 14.0,
                hardness: 1.0,
                color: [0.02, 0.08, 0.95, 1.0],
                flow: 1.0,
                wetness: 0.2,
                impasto: 0.2,
                pickup_mix: 0.2,
            };
            pipe.dispatch_dabs(&device, &queue, &mut grid, &[dab]);
        }

        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen_rt"),
            size: wgpu::Extent3d {
                width: 256,
                height: 256,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rt_readback"),
            size: 256 * 256 * 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("offscreen_pass"),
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
            pipe.render_canvas(&mut pass);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256 * 4),
                    rows_per_image: Some(256),
                },
            },
            wgpu::Extent3d {
                width: 256,
                height: 256,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        assert!(matches!(rx.recv(), Ok(Ok(()))));
        let view = slice.get_mapped_range().unwrap();
        for x in [40usize, 100, 160] {
            let off = (128 * 256 + x) * 4;
            let (r, g, b) = (view[off], view[off + 1], view[off + 2]);
            assert!(b > r + 100 && b > g + 80, "x={x} rgb=({r},{g},{b})");
        }
    }

    /// Renders a 256x256 offscreen canvas and returns the mapped RGBA8 bytes
    /// plus a helper closure for reading a pixel at `(x, y)`.
    #[cfg(test)]
    fn render_canvas_to_rgba8(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipe: &PaintGpuPipeline,
    ) -> (
        wgpu::Buffer,
        std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    ) {
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("bg_test_rt"),
            size: wgpu::Extent3d {
                width: 256,
                height: 256,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bg_test_readback"),
            size: 256 * 256 * 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bg_test_pass"),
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
            pipe.render_canvas(&mut pass);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256 * 4),
                    rows_per_image: Some(256),
                },
            },
            wgpu::Extent3d {
                width: 256,
                height: 256,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        (staging, rx)
    }

    /// Phase C.2: a solid-color canvas background fills the document with the
    /// tint. Fully saturated red is exact through the linear->sRGB encode
    /// regardless of the surface format.
    #[test]
    fn headless_gpu_canvas_background_solid_color_renders() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8Unorm,
            256,
            256,
            256,
            256,
        );
        pipe.set_canvas_background(
            &device,
            &queue,
            CanvasBgParams {
                mode: 1,
                tile_scale: 1.0,
                paper_tooth: 0.0,
                tint: [1.0, 0.0, 0.0, 1.0],
                tex_size: [1.0, 1.0],
            },
            None,
        );
        pipe.update_uniforms(
            &queue,
            [256, 256],
            Camera2D {
                pan: [0.0, 0.0],
                zoom: 1.0,
                rotation_rad: 0.0,
            },
            [256, 256],
            0.0,
            impasto_light_dir_from_angles(230.0, 38.0),
        );

        let (staging, rx) = render_canvas_to_rgba8(&device, &queue, &pipe);
        assert!(matches!(rx.recv(), Ok(Ok(()))));
        let view = staging.slice(..).get_mapped_range().unwrap();
        // Sample several points across the document; all should be solid red.
        for (x, y) in [(128usize, 128usize), (10, 10), (250, 250)] {
            let off = (y * 256 + x) * 4;
            let (r, g, b, a) = (view[off], view[off + 1], view[off + 2], view[off + 3]);
            assert!(
                r > 250 && g < 5 && b < 5 && a > 250,
                "expected solid red bg at ({x},{y}), got ({r},{g},{b},{a})"
            );
        }
    }

    /// Phase C.2: a tiled-texture canvas background samples the uploaded texture
    /// (Repeat addressing) multiplied by its tint. A fully red 2x2 texture with
    /// a white tint yields a red-dominant fill, proving the texture binding is
    /// live (a missing texture would fall back to white, failing the g/b checks).
    #[test]
    fn headless_gpu_canvas_background_tiled_texture_renders() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8Unorm,
            256,
            256,
            256,
            256,
        );
        // 2x2 fully opaque red sRGB texture.
        let rgba: Vec<u8> = (0..4).flat_map(|_| [255u8, 0, 0, 255]).collect();
        pipe.set_canvas_background(
            &device,
            &queue,
            CanvasBgParams {
                mode: 2,
                tile_scale: 128.0,
                paper_tooth: 0.0,
                tint: [1.0, 1.0, 1.0, 1.0],
                tex_size: [2.0, 2.0],
            },
            Some((&rgba, 2, 2)),
        );
        pipe.update_uniforms(
            &queue,
            [256, 256],
            Camera2D {
                pan: [0.0, 0.0],
                zoom: 1.0,
                rotation_rad: 0.0,
            },
            [256, 256],
            0.0,
            impasto_light_dir_from_angles(230.0, 38.0),
        );

        let (staging, rx) = render_canvas_to_rgba8(&device, &queue, &pipe);
        assert!(matches!(rx.recv(), Ok(Ok(()))));
        let view = staging.slice(..).get_mapped_range().unwrap();
        for (x, y) in [(128usize, 128usize), (10, 10), (250, 250)] {
            let off = (y * 256 + x) * 4;
            let (r, g, b) = (view[off], view[off + 1], view[off + 2]);
            assert!(
                r > 200 && g < 50 && b < 50,
                "expected red tiled bg at ({x},{y}), got ({r},{g},{b})"
            );
        }
    }

    #[test]
    fn headless_gpu_background_texture_heightmap_shades_impasto() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8Unorm,
            256,
            256,
            256,
            256,
        );
        // Build a 16x16 vertical ridge texture: dark on x < 8, bright on x >= 8.
        // At x = 7 -> 8 (falling to rising transition), dh_dx = b_c - b_r < 0;
        // at x = 15 -> 0 (wrap transition), dh_dx = b_c - b_r > 0.
        // Since light_dir.x < 0 (-0.5), negative dh_dx catches light and positive dh_dx falls into shadow.
        let mut bg_rgba = vec![0u8; 16 * 16 * 4];
        for y in 0..16 {
            for x in 0..16 {
                let v = if x >= 8 { 245u8 } else { 25u8 };
                let off = (y * 16 + x) * 4;
                bg_rgba[off..off + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }

        // Upload a completely flat, opaque mid-gray raster layer (zero medium height)
        // so ANY shading variation comes strictly from the background height-map solver.
        let mut doc = Document::new_clamped(64, 64);
        let active_id = doc.active_layer;
        if let Some(layer) = doc.find_layer_mut(active_id)
            && let LayerKind::Raster(grid) = &mut layer.kind
        {
            for y in 0..64 {
                for x in 0..64 {
                    grid.set_pixel(x, y, [0.35, 0.35, 0.35, 1.0]);
                }
            }
        }
        pipe.recomposite_document(&device, &queue, &mut doc, None);

        let cam = Camera2D {
            pan: [0.0, 0.0],
            zoom: 1.0,
            rotation_rad: 0.0,
        };

        // 1) With paper_tooth = 0.0, the painted surface must render completely uniform.
        pipe.set_canvas_background(
            &device,
            &queue,
            CanvasBgParams {
                mode: 2,
                tile_scale: 16.0,
                paper_tooth: 0.0,
                tint: [1.0, 1.0, 1.0, 1.0],
                tex_size: [16.0, 16.0],
            },
            Some((&bg_rgba, 16, 16)),
        );
        pipe.update_uniforms(
            &queue,
            [256, 256],
            cam,
            [64, 64],
            0.65,
            impasto_light_dir_from_angles(230.0, 38.0),
        );
        let (staging0, rx0) = render_canvas_to_rgba8(&device, &queue, &pipe);
        assert!(matches!(rx0.recv(), Ok(Ok(()))));
        let view0 = staging0.slice(..).get_mapped_range().unwrap();
        let flat_lit = view0[(16 * 256 + 7) * 4];
        let flat_shd = view0[(16 * 256 + 15) * 4];
        assert_eq!(flat_lit, flat_shd, "tooth=0 must not modulate flat paint");
        drop(view0);

        // 2) With paper_tooth = 1.2, the rising height edge (x=7) catches light while
        // the falling wrap edge (x=15) is shadowed.
        pipe.update_canvas_bg_params(CanvasBgParams {
            mode: 2,
            tile_scale: 16.0,
            paper_tooth: 1.2,
            tint: [1.0, 1.0, 1.0, 1.0],
            tex_size: [16.0, 16.0],
        });
        pipe.update_uniforms(
            &queue,
            [256, 256],
            cam,
            [64, 64],
            0.65,
            impasto_light_dir_from_angles(230.0, 38.0),
        );
        let (staging1, rx1) = render_canvas_to_rgba8(&device, &queue, &pipe);
        assert!(matches!(rx1.recv(), Ok(Ok(()))));
        let view1 = staging1.slice(..).get_mapped_range().unwrap();
        let tooth_lit = view1[(16 * 256 + 7) * 4];
        let tooth_shd = view1[(16 * 256 + 15) * 4];
        assert!(
            tooth_lit > tooth_shd + 12,
            "expected height-map impasto highlight > shadow, got lit={tooth_lit}, shd={tooth_shd}"
        );
    }

    #[test]
    fn headless_gpu_overlapping_yellow_dabs_do_not_turn_gray() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8Unorm,
            800,
            600,
            1920,
            1080,
        );
        let mut grid = TileGrid::new();
        let yellow = paint_pigment::LinearRgba::from_srgb_u8(244, 212, 28, 255);
        for step in 0..25 {
            let dab = BrushDabGpu {
                pos: [50.0 + step as f32 * 4.5, 100.0],
                radius: 18.0,
                hardness: 0.8,
                color: [yellow.r, yellow.g, yellow.b, 1.0],
                flow: 0.85,
                wetness: 0.3,
                impasto: 0.85,
                pickup_mix: 0.3,
            };
            pipe.dispatch_dabs(&device, &queue, &mut grid, &[dab]);
        }
        pipe.readback_tiles(&device, &queue, &mut grid, &[TileCoord { x: 0, y: 0 }])
            .unwrap();
        let tile = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        let px = tile.get_pixel(100, 100).unwrap();
        assert!(px[0] > 0.75 && px[1] > 0.55 && px[2] < 0.05, "{px:?}");
    }

    #[test]
    fn headless_gpu_pickup_mix_controls_wet_surface_blending() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8Unorm,
            800,
            600,
            1024,
            1024,
        );
        let mut grid = TileGrid::new();
        let blue = [0.02, 0.08, 0.85, 1.0];
        let yellow = [0.95, 0.85, 0.02, 1.0];

        for x in [40.5, 120.5, 200.5] {
            pipe.dispatch_dabs(
                &device,
                &queue,
                &mut grid,
                &[BrushDabGpu {
                    pos: [x, 60.5],
                    radius: 14.0,
                    hardness: 1.0,
                    color: blue,
                    flow: 1.0,
                    wetness: 1.0,
                    impasto: 0.5,
                    pickup_mix: 0.0,
                }],
            );
        }

        pipe.dispatch_dabs(
            &device,
            &queue,
            &mut grid,
            &[
                BrushDabGpu {
                    pos: [40.5, 60.5],
                    radius: 14.0,
                    hardness: 1.0,
                    color: yellow,
                    flow: 0.5,
                    wetness: 1.0,
                    impasto: 0.5,
                    pickup_mix: 0.0,
                },
                BrushDabGpu {
                    pos: [120.5, 60.5],
                    radius: 14.0,
                    hardness: 1.0,
                    color: yellow,
                    flow: 0.5,
                    wetness: 1.0,
                    impasto: 0.5,
                    pickup_mix: 0.5,
                },
                BrushDabGpu {
                    pos: [200.5, 60.5],
                    radius: 14.0,
                    hardness: 1.0,
                    color: yellow,
                    flow: 0.5,
                    wetness: 1.0,
                    impasto: 0.5,
                    pickup_mix: 1.0,
                },
            ],
        );
        pipe.readback_tiles(&device, &queue, &mut grid, &[TileCoord { x: 0, y: 0 }])
            .unwrap();
        let tile = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        let no_pickup = tile.get_pixel(40, 60).unwrap();
        let mid_pickup = tile.get_pixel(120, 60).unwrap();
        let full_pickup = tile.get_pixel(200, 60).unwrap();
        assert!(
            mid_pickup[2] > no_pickup[2] && full_pickup[2] > mid_pickup[2] + 0.05,
            "no={no_pickup:?} mid={mid_pickup:?} full={full_pickup:?}"
        );
    }

    #[test]
    fn headless_gpu_multi_layer_multiply_and_clipping_mask_compose() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut doc = Document::new(256, 256).unwrap();
        let _base_id = doc.active_layer;
        if let Some(grid) = doc.active_raster_mut() {
            grid.set_pixel(10, 10, [1.0, 1.0, 1.0, 1.0]);
        }
        let clip_id = doc.add_raster_layer("Multiply Clip");
        if let Some(layer) = doc.find_layer_mut(clip_id) {
            layer.blend_mode = BlendMode::Multiply;
            layer.clipping_mask = true;
            if let LayerKind::Raster(grid) = &mut layer.kind {
                grid.set_pixel(10, 10, [0.5, 0.25, 0.25, 1.0]);
                grid.set_pixel(20, 20, [0.5, 0.25, 0.25, 1.0]);
            }
        }

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8Unorm,
            256,
            256,
            256,
            256,
        );
        pipe.recomposite_document(&device, &queue, &mut doc, None);
        let composed = pipe.composed_tiles.get(&TileCoord { x: 0, y: 0 }).unwrap();

        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("comp_readback"),
            size: TILE_BUFFER_BYTES,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_buffer_to_buffer(&composed.pixel_buf, 0, &staging, 0, TILE_BUFFER_BYTES);
        queue.submit([encoder.finish()]);

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        assert!(matches!(rx.recv(), Ok(Ok(()))));
        let view = slice.get_mapped_range().unwrap();
        let px_slice: &[[f32; 4]] = bytemuck::cast_slice(&view);
        let at_10 = px_slice[10 * 256 + 10];
        let at_20 = px_slice[20 * 256 + 20];
        assert!((at_10[0] - 0.5).abs() < 1e-4 && (at_10[1] - 0.25).abs() < 1e-4);
        assert_eq!(
            at_20[3], 0.0,
            "clipped pixel outside base must stay transparent"
        );
    }

    #[test]
    fn headless_gpu_tip_bitmap_and_roundness_shape_dab() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8Unorm,
            256,
            256,
            256,
            256,
        );
        // 3x3 tip bitmap: center texel is transparent (0.0), corners/edges opaque (1.0).
        let tip = brush_io::TipBitmap::new(3, 3, vec![1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0])
            .unwrap();
        pipe.set_brush_tip(&device, Some(&tip));

        let mut grid = TileGrid::new();
        let dab = BrushDabGpu {
            pos: [64.5, 64.5],
            radius: 12.0,
            hardness: 1.0,
            color: [0.9, 0.2, 0.1, 1.0],
            flow: 1.0,
            wetness: 0.2,
            impasto: 0.4,
            pickup_mix: 0.0,
        };
        let touched = pipe.dispatch_dabs_on_layer_with_shape(
            &device,
            &queue,
            &mut grid,
            LayerId(0),
            false,
            0.0,
            1.0,
            &[dab],
        );
        pipe.readback_tiles(&device, &queue, &mut grid, &touched)
            .unwrap();
        let tile = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        let center = tile.get_pixel(64, 64).unwrap();
        let ring = tile.get_pixel(74, 64).unwrap();
        assert!(
            center[3] < 0.05,
            "center cutout expected transparent, got {center:?}"
        );
        assert!(
            ring[3] > 0.7,
            "outer tip ring expected opaque, got {ring:?}"
        );

        // Now verify roundness squashes Y extent when set to 0.25 (at a fresh center).
        let mut grid2 = TileGrid::new();
        pipe.clear_gpu_tiles();
        pipe.set_brush_tip(&device, None);
        let oval_dab = BrushDabGpu {
            pos: [64.5, 64.5],
            ..dab
        };
        let touched2 = pipe.dispatch_dabs_on_layer_with_shape(
            &device,
            &queue,
            &mut grid2,
            LayerId(0),
            false,
            0.0,
            0.25,
            &[oval_dab],
        );
        pipe.readback_tiles(&device, &queue, &mut grid2, &touched2)
            .unwrap();
        let tile2 = grid2.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        let along_x = tile2.get_pixel(72, 64).unwrap();
        let along_y = tile2.get_pixel(64, 72).unwrap();
        assert!(
            along_x[3] > 0.8,
            "oval x axis should stay painted: {along_x:?}"
        );
        assert!(along_y[3] < 0.01, "oval y axis should clip: {along_y:?}");
    }

    #[test]
    fn headless_gpu_onion_skin_tints_adjacent_frame() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut doc = Document::new(256, 256).unwrap();
        let f1 = doc.active_layer;
        if let Some(grid) = doc.active_raster_mut() {
            grid.set_pixel(12, 12, [1.0, 1.0, 1.0, 1.0]);
        }
        if let Some(layer) = doc.find_layer_mut(f1) {
            layer.visible = false;
        }
        let f2 = doc.add_raster_layer("Frame 2");
        if let Some(LayerKind::Raster(g)) = doc.find_layer_mut(f2).map(|l| &mut l.kind) {
            g.set_pixel(30, 12, [0.9, 0.9, 0.2, 1.0]);
        }

        let onion_slice = anim_timeline::OnionSlice {
            frame: 0,
            offset: -1,
            opacity: 0.5,
            tint: paint_pigment::LinearRgba {
                r: 0.1,
                g: 0.6,
                b: 1.0,
                a: 1.0,
            },
            tint_strength: 1.0,
            layer_ids: vec![f1],
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8Unorm,
            256,
            256,
            256,
            256,
        );
        pipe.recomposite_document_with_onion(
            &device,
            &queue,
            &mut doc,
            None,
            std::slice::from_ref(&onion_slice),
            true,
        );
        let composed = pipe.composed_tiles.get(&TileCoord { x: 0, y: 0 }).unwrap();

        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("onion_readback"),
            size: TILE_BUFFER_BYTES,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_buffer_to_buffer(&composed.pixel_buf, 0, &staging, 0, TILE_BUFFER_BYTES);
        queue.submit([encoder.finish()]);

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        assert!(matches!(rx.recv(), Ok(Ok(()))));
        let view = slice.get_mapped_range().unwrap();
        let px_slice: &[[f32; 4]] = bytemuck::cast_slice(&view);
        let ghost_px = px_slice[12 * 256 + 12];
        let active_px = px_slice[12 * 256 + 30];
        assert!(
            ghost_px[2] > ghost_px[0] + 0.5 && (ghost_px[3] - 0.5).abs() < 0.05,
            "{ghost_px:?}"
        );
        assert!(active_px[0] > 0.8 && active_px[3] > 0.95, "{active_px:?}");

        // Verify onion ghost still renders even when active layer has zero tiles yet.
        let mut empty_active_doc = Document::new(256, 256).unwrap();
        let e1 = empty_active_doc.active_layer;
        if let Some(grid) = empty_active_doc.active_raster_mut() {
            grid.set_pixel(12, 12, [1.0, 1.0, 1.0, 1.0]);
        }
        if let Some(layer) = empty_active_doc.find_layer_mut(e1) {
            layer.visible = false;
        }
        let _e2 = empty_active_doc.add_raster_layer("Empty Frame 2");
        let empty_slice = anim_timeline::OnionSlice {
            layer_ids: vec![e1],
            ..onion_slice
        };
        pipe.clear_gpu_tiles();
        pipe.recomposite_document_with_onion(
            &device,
            &queue,
            &mut empty_active_doc,
            None,
            &[empty_slice],
            true,
        );
        assert!(pipe.composed_tiles.contains_key(&TileCoord { x: 0, y: 0 }));
    }

    #[test]
    fn headless_gpu_grain_texture_modulates_dab() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8Unorm,
            256,
            256,
            256,
            256,
        );
        // High-contrast 2x2 checkerboard grain: (0,0)=0.0, (1,0)=1.0, (0,1)=1.0, (1,1)=0.0
        let grain = brush_io::TipBitmap::new(2, 2, vec![0.0, 1.0, 1.0, 0.0]).unwrap();
        pipe.set_brush_grain(&device, Some(&grain));

        let mut grid = TileGrid::new();
        let dab = BrushDabGpu {
            pos: [64.5, 64.5],
            radius: 16.0,
            hardness: 1.0,
            color: [0.9, 0.1, 0.1, 1.0],
            flow: 1.0,
            wetness: 0.1,
            impasto: 0.2,
            pickup_mix: 0.0,
        };
        let opts = DabRenderOptions {
            grain_depth: 1.0,
            grain_scale: 1.0, // maps 1 texel = 1px at native texture size
            grain_contrast: 2.0,
            ..Default::default()
        };
        let touched = pipe.dispatch_dabs_on_layer_full(
            &device,
            &queue,
            &mut grid,
            LayerId(0),
            opts,
            &[[0.0, 1.0, 0.0, 0.0]],
            &[dab],
        );
        pipe.readback_tiles(&device, &queue, &mut grid, &touched)
            .unwrap();
        let tile = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        let p00 = tile.get_pixel(64, 64).unwrap();
        let p10 = tile.get_pixel(65, 64).unwrap();
        assert!(
            (p00[3] - p10[3]).abs() > 0.2,
            "grain should modulate texels: {p00:?} vs {p10:?}"
        );
    }

    #[test]
    fn headless_gpu_wet_mix_red_and_blue_yields_vivid_purple() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            800,
            600,
            1024,
            1024,
        );
        let mut grid = TileGrid::new();
        let red_dab = BrushDabGpu {
            pos: [64.5, 64.5],
            radius: 16.0,
            hardness: 1.0,
            color: [0.80, 0.03, 0.03, 1.0],
            flow: 1.0,
            wetness: 1.0,
            impasto: 0.4,
            pickup_mix: 0.7,
        };
        let blue_dab = BrushDabGpu {
            pos: [64.5, 64.5],
            radius: 16.0,
            hardness: 1.0,
            color: [0.02, 0.08, 0.85, 1.0],
            flow: 0.5,
            wetness: 1.0,
            impasto: 0.4,
            pickup_mix: 0.7,
        };

        let touched = pipe.dispatch_dabs(&device, &queue, &mut grid, &[red_dab]);
        pipe.dispatch_dabs(&device, &queue, &mut grid, &[blue_dab]);
        pipe.readback_tiles(&device, &queue, &mut grid, &touched)
            .unwrap();

        let tile = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        let px = tile.get_pixel(64, 64).unwrap();
        let chroma = px[0].max(px[1]).max(px[2]) - px[0].min(px[1]).min(px[2]);
        assert!(
            px[0] > px[1] && px[2] > px[1] && chroma > 0.15,
            "expected vivid purple (not dark teal/grey): {px:?}, chroma={chroma}"
        );
    }

    #[test]
    fn headless_gpu_coral_and_sky_blue_over_transparent_stay_vivid() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };

        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            800,
            600,
            1024,
            1024,
        );
        let mut grid = TileGrid::new();
        // Also seed a near-transparent black fringe pixel at (64, 64) to verify dst.a<=0.01 guard.
        grid.set_pixel(64, 64, [0.0, 0.0, 0.0, 0.005]);

        let coral_dab = BrushDabGpu {
            pos: [64.5, 64.5],
            radius: 16.0,
            hardness: 0.7,
            color: [1.0, 0.16, 0.14, 0.9],
            flow: 0.5,
            wetness: 0.8,
            impasto: 0.3,
            pickup_mix: 0.6,
        };
        let sky_dab = BrushDabGpu {
            pos: [64.5, 64.5],
            radius: 16.0,
            hardness: 0.7,
            color: [0.04, 0.48, 1.0, 0.75],
            flow: 0.65,
            wetness: 0.8,
            impasto: 0.3,
            pickup_mix: 0.6,
        };

        let touched = pipe.dispatch_dabs(&device, &queue, &mut grid, &[coral_dab]);
        pipe.dispatch_dabs(&device, &queue, &mut grid, &[sky_dab]);
        pipe.readback_tiles(&device, &queue, &mut grid, &touched)
            .unwrap();

        let tile = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        let px = tile.get_pixel(64, 64).unwrap();
        let luma = 0.2126 * px[0] + 0.7152 * px[1] + 0.0722 * px[2];
        assert!(luma > 0.25, "coral+sky mix collapsed dark grey: {px:?}");
    }

    #[test]
    fn headless_gpu_external_onion_frames_do_not_collide_with_layer_ids() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            512,
            512,
            256,
            256,
        );
        let mut frame0 = Document::new(256, 256).unwrap();
        let mut frame1 = Document::new(256, 256).unwrap();
        // Both frames allocate LayerId(1), with distinct content at pixel (16, 16).
        if let Some(LayerKind::Raster(g)) = frame0
            .find_layer_mut(frame0.active_layer)
            .map(|l| &mut l.kind)
        {
            g.set_pixel(16, 16, [0.9, 0.1, 0.1, 1.0]);
        }
        if let Some(LayerKind::Raster(g)) = frame1
            .find_layer_mut(frame1.active_layer)
            .map(|l| &mut l.kind)
        {
            g.set_pixel(16, 16, [0.1, 0.2, 0.9, 1.0]);
        }
        let ghost_ids = pipe.sync_external_onion_layers(&device, &queue, 0, &mut frame0.layers);
        assert_eq!(ghost_ids.len(), 1);
        assert_ne!(ghost_ids[0], frame1.active_layer);

        let slice = anim_timeline::OnionSlice {
            frame: 0,
            offset: -1,
            layer_ids: ghost_ids,
            opacity: 0.5,
            tint: paint_pigment::LinearRgba {
                r: 0.9,
                g: 0.1,
                b: 0.1,
                a: 1.0,
            },
            tint_strength: 0.35,
        };
        pipe.recomposite_document_with_onion(&device, &queue, &mut frame1, None, &[slice], true);
        // Active document's LayerId(1) remains intact in CPU grid and distinct GPU key.
        let tile = frame1
            .find_layer(frame1.active_layer)
            .and_then(|l| match &l.kind {
                LayerKind::Raster(g) => g.get_tile(TileCoord { x: 0, y: 0 }),
                _ => None,
            })
            .unwrap();
        let px = tile.get_pixel(16, 16).unwrap();
        assert!((px[2] - 0.9).abs() < 1e-4);
    }

    #[test]
    fn headless_gpu_undo_of_newly_created_tile_clears_composed_gpu_buffer() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            512,
            512,
            256,
            256,
        );
        let mut doc = Document::new(256, 256).unwrap();
        let coord = TileCoord { x: 0, y: 0 };
        let layer_id = doc.active_layer;

        // Paint on previously empty tile, then recomposite.
        if let Some(grid) = doc.active_raster_mut() {
            grid.set_pixel(12, 12, [0.9, 0.2, 0.1, 1.0]);
        }
        pipe.recomposite_document(&device, &queue, &mut doc, Some(&[coord]));
        assert!(pipe.layer_tiles.contains_key(&(layer_id, coord)));

        // Undo removes the tile from CPU `TileGrid` (`before == None`).
        if let Some(grid) = doc.active_raster_mut() {
            grid.remove_tile(coord);
        }
        pipe.recomposite_document(&device, &queue, &mut doc, Some(&[coord]));
        assert!(!pipe.layer_tiles.contains_key(&(layer_id, coord)));

        // Verify composed GPU pixel buffer at (12, 12) was cleared back to 0 alpha.
        let composed = pipe.composed_tiles.get(&coord).unwrap();
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("undo_test_readback"),
            size: TILE_BUFFER_BYTES,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("undo_test_readback_enc"),
        });
        encoder.copy_buffer_to_buffer(&composed.pixel_buf, 0, &staging, 0, TILE_BUFFER_BYTES);
        queue.submit([encoder.finish()]);
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().unwrap().unwrap();
        let view = slice.get_mapped_range().unwrap();
        let floats: &[[f32; 4]] = bytemuck::cast_slice(&view);
        let px = floats[(12 * TILE_SIZE + 12) as usize];
        assert!(
            px[3] <= 1e-5,
            "expected cleared alpha after undo, got {px:?}"
        );
    }

    #[test]
    fn all_four_live_wgsl_shaders_validate_cleanly() {
        let Some((_gpu_guard, device, _queue)) = create_headless_gpu() else {
            eprintln!(
                "[WARN] No headless GPU adapter found; skipping device shader validation (set SLOPPAINT_REQUIRE_GPU=1 to require GPU)."
            );
            assert!(
                std::env::var_os("SLOPPAINT_REQUIRE_GPU").is_none(),
                "SLOPPAINT_REQUIRE_GPU set but no GPU adapter is available"
            );
            return;
        };
        let shaders = [
            ("paint_dab.wgsl", PAINT_DAB_SHADER),
            ("canvas_compose.wgsl", CANVAS_COMPOSE_SHADER),
            ("layer_composite.wgsl", LAYER_COMPOSITE_SHADER),
            (
                "reference_3d.wgsl",
                include_str!("../shaders/reference_3d.wgsl"),
            ),
        ];
        for (name, source) in shaders {
            let _module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        }
    }

    #[test]
    fn gpu_soak_deleted_layers_and_expired_onion_frames_evict_dead_tiles() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            512,
            512,
            512,
            512,
        );
        let mut doc = Document::new(512, 512).unwrap();
        if let Some(g) = doc.active_raster_mut() {
            g.set_pixel(10, 10, [0.8, 0.2, 0.1, 1.0]);
        }
        pipe.recomposite_document(&device, &queue, &mut doc, None);

        // Simulate 16 transient layers created + deleted over time, plus 20 expired onion frames.
        for i in 0..16 {
            let lid = doc.add_raster_layer(format!("Temp {i}"));
            if let Some(layer) = doc.find_layer_mut(lid)
                && let LayerKind::Raster(g) = &mut layer.kind
            {
                g.set_pixel(280, 280, [0.1, 0.9, 0.2, 1.0]);
            }
            pipe.recomposite_document(&device, &queue, &mut doc, None);
            let _ = doc.remove_layer(lid);
        }
        for frame in 100..120u64 {
            let mut onion_grid = TileGrid::new();
            onion_grid.set_pixel(30, 30, [0.2, 0.3, 0.9, 1.0]);
            let oid = LayerId(frame);
            pipe.sync_layers_slice(
                &device,
                &queue,
                &mut [Layer {
                    id: oid,
                    name: "Onion".to_string(),
                    visible: true,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    alpha_lock: false,
                    clipping_mask: false,
                    wetness_locked: false,
                    text_data: None,
                    kind: LayerKind::Raster(onion_grid),
                }],
                None,
            );
            let slice = anim_timeline::OnionSlice {
                frame: frame as u32,
                offset: -1,
                opacity: 0.3,
                tint: paint_pigment::LinearRgba {
                    r: 0.2,
                    g: 0.5,
                    b: 1.0,
                    a: 1.0,
                },
                tint_strength: 1.0,
                layer_ids: vec![oid],
            };
            pipe.recomposite_document_with_onion(
                &device,
                &queue,
                &mut doc,
                None,
                std::slice::from_ref(&slice),
                true,
            );
        }
        pipe.recomposite_document(&device, &queue, &mut doc, None);
        assert!(pipe.evicted_tile_count() >= 30);
        // Only the live base layer's single tile + single composed tile should remain!
        assert_eq!(pipe.gpu_tile_count(), 2);
    }

    #[test]
    fn gpu_soak_high_volume_dab_dispatch_stays_bounded() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            1024,
            1024,
            1024,
            1024,
        );
        let mut doc = Document::new(1024, 1024).unwrap();
        let active_id = doc.active_layer;

        let mut dabs = Vec::with_capacity(2_000);
        for i in 0..2_000usize {
            let t = i as f32 / 2_000.0;
            dabs.push(BrushDabGpu {
                pos: [
                    64.0 + t * 880.0,
                    128.0 + (t * 25.0).sin() * 96.0 + t * 700.0,
                ],
                radius: 14.0,
                hardness: 0.7,
                color: [0.95, 0.35, 0.2, 0.45],
                flow: 0.65,
                wetness: 0.4,
                impasto: 0.3,
                pickup_mix: 0.25,
            });
        }
        let coords: Vec<TileCoord> = if let Some(grid) = doc.active_raster_mut() {
            let touched = TileGrid::touched_tiles(&dabs);
            pipe.dispatch_dabs_on_layer(&device, &queue, grid, active_id, false, &dabs);
            touched
        } else {
            Vec::new()
        };
        pipe.recomposite_document(&device, &queue, &mut doc, Some(&coords));
        assert!(pipe.gpu_tile_count() <= 32);
        assert!(pipe.gpu_vram_bytes() > 0);
    }

    #[test]
    fn headless_gpu_text_restore_reuploads_clean_tile_and_clears_preview() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            256,
            256,
            256,
            256,
        );
        let mut doc = Document::new(256, 256).unwrap();
        let layer_id = doc.active_layer;
        let coord = TileCoord { x: 0, y: 0 };

        // Paint a single anchor pixel on tile (0, 0) and sync to GPU so the tile
        // transitions to `dirty == false` before starting text editing.
        doc.active_raster_mut()
            .unwrap()
            .set_pixel(10, 10, [0.2, 0.6, 0.9, 1.0]);
        pipe.recomposite_document(&device, &queue, &mut doc, Some(&[coord]));
        assert!(
            !doc.active_raster_mut()
                .unwrap()
                .get_tile(coord)
                .unwrap()
                .is_dirty()
        );

        let rasterizer =
            tools_engine::TextRasterizer::from_font_bytes(include_bytes!("fonts/DejaVuSans.ttf"))
                .unwrap();
        let spec = tools_engine::TextBoxSpec {
            origin_px: [40.0, 40.0],
            font_size_px: 32.0,
            color: [1.0, 0.0, 0.0, 1.0],
            ..Default::default()
        };
        let mut session = crate::text_session::ActiveTextSession::new(
            rasterizer,
            None,
            layer_id,
            spec,
            tools_engine::HistoryBuilder::new("Text", layer_id.0),
        );

        let touched = {
            let grid = doc.active_raster_mut().unwrap();
            session.insert_str(grid, "M")
        };
        assert!(!touched.is_empty());
        pipe.recomposite_document(&device, &queue, &mut doc, Some(&touched));

        // Locate a rasterized text pixel away from (10, 10) to prove preview hit GPU.
        let text_px_pos = (35u32..100)
            .flat_map(|y| (35u32..100).map(move |x| (x, y)))
            .find(|&(x, y)| {
                pipe.readback_composed_tile_pixel(&device, &queue, coord, x, y)
                    .is_some_and(|p| p[3] > 0.1)
            })
            .expect("expected visible preview pixel on GPU");

        // Cancel/restore preview and recomposite: restored clean tile must re-upload.
        let restored = {
            let grid = doc.active_raster_mut().unwrap();
            let coords = session.restore_preview(grid);
            assert!(grid.get_tile(coord).unwrap().is_dirty());
            coords
        };
        pipe.recomposite_document(&device, &queue, &mut doc, Some(&restored));

        let cleared_px = pipe
            .readback_composed_tile_pixel(&device, &queue, coord, text_px_pos.0, text_px_pos.1)
            .expect("composed tile must exist");
        assert!(
            cleared_px[3] <= 1e-5,
            "ghost text preview remained on GPU after cancel: {cleared_px:?}"
        );
    }

    #[test]
    fn headless_gpu_batched_readback_handles_multiple_tiles_and_missing_coords() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            512,
            512,
            512,
            512,
        );
        let mut grid = TileGrid::new();
        let dabs = [
            BrushDabGpu {
                pos: [50.5, 50.5],
                radius: 10.0,
                hardness: 1.0,
                color: [1.0, 0.1, 0.1, 1.0],
                flow: 1.0,
                wetness: 0.6,
                impasto: 0.2,
                pickup_mix: 0.0,
            },
            BrushDabGpu {
                pos: [300.5, 300.5],
                radius: 10.0,
                hardness: 1.0,
                color: [0.1, 0.9, 0.2, 1.0],
                flow: 1.0,
                wetness: 0.6,
                impasto: 0.2,
                pickup_mix: 0.0,
            },
        ];
        let touched = pipe.dispatch_dabs(&device, &queue, &mut grid, &dabs);
        let mut query = touched;
        query.push(TileCoord { x: 99, y: 99 }); // absent on GPU, skipped cleanly
        query.push(TileCoord { x: 0, y: 0 }); // duplicate coord deduplicated
        pipe.readback_tiles(&device, &queue, &mut grid, &query)
            .unwrap();

        let t0 = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        let t1 = grid.get_tile(TileCoord { x: 1, y: 1 }).unwrap();
        assert!(t0.get_pixel(50, 50).unwrap()[0] > 0.8);
        assert!(t1.get_pixel(44, 44).unwrap()[1] > 0.7);
        assert!(!t0.is_dirty() && !t1.is_dirty());
        assert!(grid.get_tile(TileCoord { x: 99, y: 99 }).is_none());
    }

    #[test]
    fn cpu_and_gpu_2d_compositor_match_across_19_blends_adjustments_and_clipping() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            eprintln!("[WARN] No headless GPU adapter for 2D compositor parity test");
            assert!(std::env::var_os("SLOPPAINT_REQUIRE_GPU").is_none());
            return;
        };
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            256,
            256,
            256,
            256,
        );
        let mut doc = Document::new(256, 256).unwrap();
        let base_id = doc.active_layer;

        let modes = [
            BlendMode::Normal,
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::Overlay,
            BlendMode::Darken,
            BlendMode::Lighten,
            BlendMode::ColorDodge,
            BlendMode::ColorBurn,
            BlendMode::LinearDodge,
            BlendMode::LinearBurn,
            BlendMode::SoftLight,
            BlendMode::HardLight,
            BlendMode::LinearLight,
            BlendMode::Difference,
            BlendMode::Exclusion,
            BlendMode::Hue,
            BlendMode::Saturation,
            BlendMode::Color,
            BlendMode::Luminosity,
        ];
        if let Some(base) = doc.find_layer_mut(base_id)
            && let LayerKind::Raster(grid) = &mut base.kind
        {
            for col in 0..modes.len() {
                grid.set_pixel((col * 2) as i32, 8, [0.64, 0.36, 0.24, 0.90]);
            }
            // Column 40: clipping mask over opaque base; Column 42: left transparent to verify clip mask hide.
            grid.set_pixel(40, 8, [0.72, 0.44, 0.20, 0.85]);
            // Columns 44..=48: tested with global Adjustments stacked at end (we isolate in row 20 below).
        }

        // Stack all 19 blend modes independently on columns `col * 2`, row `8`.
        for (idx, mode) in modes.iter().enumerate() {
            let lid = doc.add_raster_layer(format!("Blend_{idx}"));
            if let Some(layer) = doc.find_layer_mut(lid) {
                layer.blend_mode = *mode;
                layer.opacity = 0.78;
                if let LayerKind::Raster(grid) = &mut layer.kind {
                    grid.set_pixel((idx * 2) as i32, 8, [0.22, 0.74, 0.48, 0.82]);
                }
            }
        }

        // Add base + clipped child for columns 40 (inside base alpha) and 42 (outside base alpha).
        let clip_base = doc.add_raster_layer("ClipBase");
        if let Some(layer) = doc.find_layer_mut(clip_base)
            && let LayerKind::Raster(grid) = &mut layer.kind
        {
            grid.set_pixel(40, 16, [0.60, 0.30, 0.80, 0.70]);
        }
        let clip_child = doc.add_raster_layer("ClipChild");
        if let Some(layer) = doc.find_layer_mut(clip_child) {
            layer.clipping_mask = true;
            layer.blend_mode = BlendMode::HardLight;
            layer.opacity = 0.65;
            if let LayerKind::Raster(grid) = &mut layer.kind {
                grid.set_pixel(40, 16, [0.90, 0.25, 0.15, 0.95]);
                grid.set_pixel(42, 16, [0.90, 0.25, 0.15, 0.95]);
            }
        }

        // Add row 24 pixels before stacking BrightnessContrast, Levels, and HueSaturation adjustments.
        let adj_base = doc.add_raster_layer("AdjBase");
        if let Some(layer) = doc.find_layer_mut(adj_base)
            && let LayerKind::Raster(grid) = &mut layer.kind
        {
            grid.set_pixel(44, 24, [0.45, 0.55, 0.65, 0.92]);
        }
        for (name, corr, op) in [
            (
                "BC",
                layer_psd::ValueCorrection::BrightnessContrast {
                    brightness: 0.12,
                    contrast: 0.25,
                },
                0.75,
            ),
            (
                "Lvl",
                layer_psd::ValueCorrection::Levels {
                    in_black: 0.08,
                    gamma: 1.4,
                    in_white: 0.92,
                    out_black: 0.0,
                    out_white: 1.0,
                },
                0.85,
            ),
            (
                "HSL",
                layer_psd::ValueCorrection::HueSaturation {
                    hue_deg: 45.0,
                    saturation: 0.25,
                    lightness: 0.05,
                },
                0.6,
            ),
        ] {
            let aid = doc.add_adjustment_layer(name, corr);
            if let Some(layer) = doc.find_layer_mut(aid) {
                layer.opacity = op;
            }
        }

        let cpu = doc.flatten_rgba();
        let coord = TileCoord { x: 0, y: 0 };
        pipe.recomposite_document(&device, &queue, &mut doc, Some(&[coord]));

        let mut check_points: Vec<(u32, u32, String)> = modes
            .iter()
            .enumerate()
            .map(|(i, m)| ((i * 2) as u32, 8, format!("blend={m:?}")))
            .collect();
        check_points.push((40, 16, "clip_inside".to_string()));
        check_points.push((42, 16, "clip_outside".to_string()));
        check_points.push((44, 24, "adjustments".to_string()));

        for (x, y, label) in check_points {
            let gpu_px = pipe
                .readback_composed_tile_pixel(&device, &queue, coord, x, y)
                .unwrap_or([0.0; 4]);
            let cpu_px = cpu[(y * 256 + x) as usize];
            for ch in 0..4 {
                assert!(
                    (gpu_px[ch] - cpu_px[ch]).abs() < 2e-3,
                    "2D CPU/GPU mismatch ({label}) at ({x},{y}) ch {ch}: cpu={cpu_px:?}, gpu={gpu_px:?}"
                );
            }
        }
    }

    #[test]
    fn headless_gpu_square_tip_bitmap_preserves_corners_unrotated_and_rotated() {
        let Some((_gpu_guard, device, queue)) = create_headless_gpu() else {
            return;
        };
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8Unorm,
            256,
            256,
            256,
            256,
        );
        let tip = brush_io::TipBitmap::new(4, 4, vec![1.0; 16]).unwrap();
        pipe.set_brush_tip(&device, Some(&tip));

        let dab = BrushDabGpu {
            pos: [128.0, 128.0],
            radius: 20.0,
            hardness: 1.0,
            color: [1.0, 0.2, 0.1, 1.0],
            flow: 1.0,
            wetness: 0.0,
            impasto: 0.0,
            pickup_mix: 0.0,
        };

        // Unrotated square tip: corner at (128+17, 128+17) has dist ~24.0 > r=20.0, <= 20*sqrt(2).
        let mut grid_unrot = TileGrid::new();
        pipe.dispatch_dabs_on_layer_with_shape(
            &device,
            &queue,
            &mut grid_unrot,
            LayerId(1),
            false,
            0.0,
            1.0,
            &[dab],
        );
        pipe.readback_layer_tiles(
            &device,
            &queue,
            LayerId(1),
            &mut grid_unrot,
            &[TileCoord { x: 0, y: 0 }],
        )
        .unwrap();
        let corner_unrot = grid_unrot
            .get_tile(TileCoord { x: 0, y: 0 })
            .unwrap()
            .get_pixel(145, 145)
            .unwrap();
        assert!(
            corner_unrot[3] > 0.9,
            "unrotated square tip corner clipped: {corner_unrot:?}"
        );

        // Rotated 45 deg: corner along +X at (128+24, 128) has dist ~24.0 > r=20.0, <= 20*sqrt(2).
        let mut grid_rot = TileGrid::new();
        pipe.dispatch_dabs_on_layer_with_shape(
            &device,
            &queue,
            &mut grid_rot,
            LayerId(2),
            false,
            std::f32::consts::FRAC_PI_4,
            1.0,
            &[dab],
        );
        pipe.readback_layer_tiles(
            &device,
            &queue,
            LayerId(2),
            &mut grid_rot,
            &[TileCoord { x: 0, y: 0 }],
        )
        .unwrap();
        let corner_rot = grid_rot
            .get_tile(TileCoord { x: 0, y: 0 })
            .unwrap()
            .get_pixel(152, 128)
            .unwrap();
        assert!(
            corner_rot[3] > 0.9,
            "rotated square tip corner clipped: {corner_rot:?}"
        );
    }

    #[test]
    fn group_blend_mode_clipping_nested_and_clipped_child_match_cpu() {
        let Some((_guard, device, queue)) = create_headless_gpu() else {
            eprintln!("skipping headless GPU test: no adapter");
            return;
        };
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            256,
            256,
            256,
            256,
        );

        let coord = TileCoord { x: 0, y: 0 };
        let fill_rect =
            |grid: &mut TileGrid, x0: i32, y0: i32, x1: i32, y1: i32, rgba: [f32; 4]| {
                for y in y0..y1 {
                    for x in x0..x1 {
                        grid.set_pixel(x, y, rgba);
                    }
                }
            };

        // Backdrop raster layer (solid light gray-blue).
        let mut bg_grid = TileGrid::new();
        fill_rect(&mut bg_grid, 0, 0, 128, 128, [0.8, 0.7, 0.6, 1.0]);
        let mut bg = Layer::new_raster(LayerId(1), "BG");
        bg.kind = LayerKind::Raster(bg_grid);

        // Nested group inside outer group: tests depth >= 2 AND clipping INSIDE a group.
        let mut inner_base_grid = TileGrid::new();
        fill_rect(&mut inner_base_grid, 0, 0, 80, 80, [0.9, 0.4, 0.2, 1.0]);
        let mut inner_base = Layer::new_raster(LayerId(2), "InnerBase");
        inner_base.kind = LayerKind::Raster(inner_base_grid);

        let mut inner_clip_grid = TileGrid::new();
        fill_rect(&mut inner_clip_grid, 40, 0, 120, 80, [0.2, 0.8, 0.3, 1.0]);
        let mut inner_clip = Layer::new_raster(LayerId(3), "InnerClip");
        inner_clip.clipping_mask = true;
        inner_clip.blend_mode = BlendMode::Normal;
        inner_clip.opacity = 0.7;
        inner_clip.kind = LayerKind::Raster(inner_clip_grid);

        let inner_group = Layer::new_group(LayerId(4), "InnerGroup", vec![inner_base, inner_clip]);

        let mut outer_group = Layer::new_group(LayerId(5), "OuterGroup", vec![inner_group]);
        outer_group.blend_mode = BlendMode::Multiply;
        outer_group.opacity = 0.8;

        // Layer clipped onto the OUTER group.
        let mut grp_clip_grid = TileGrid::new();
        fill_rect(&mut grp_clip_grid, 0, 40, 128, 120, [0.1, 0.2, 0.9, 1.0]);
        let mut grp_clip = Layer::new_raster(LayerId(6), "ClipOnGroup");
        grp_clip.clipping_mask = true;
        grp_clip.blend_mode = BlendMode::Screen;
        grp_clip.opacity = 0.6;
        grp_clip.kind = LayerKind::Raster(grp_clip_grid);

        let mut doc = Document::new(256, 256).unwrap();
        doc.layers = vec![bg, outer_group, grp_clip];
        assert!(max_composite_scratch_depth(&doc.layers) >= 2);

        let cpu_rgba = doc.flatten_rgba();
        pipe.recomposite_document(&device, &queue, &mut doc, Some(&[coord]));

        let composed = pipe.composed_tiles.get(&coord).unwrap();
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("grp_test_readback"),
            size: TILE_BUFFER_BYTES,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        enc.copy_buffer_to_buffer(&composed.pixel_buf, 0, &readback, 0, TILE_BUFFER_BYTES);
        queue.submit([enc.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().unwrap().unwrap();
        let data = slice.get_mapped_range().unwrap();
        let gpu_px: &[[f32; 4]] = bytemuck::cast_slice(&data);

        // Check 4 quadrants:
        // (10,10): InnerBase multiplied onto BG
        // (50,10): InnerClip over InnerBase inside nested group, multiplied onto BG
        // (50,50): ClipOnGroup screened onto nested group, multiplied onto BG
        // (100,100): BG untouched outside group bounds
        for &(x, y, label) in &[
            (10usize, 10usize, "inner_base"),
            (50, 10, "inner_clip_inside_group"),
            (50, 50, "clip_on_outer_group"),
            (100, 100, "outside_group"),
        ] {
            let g = gpu_px[y * TILE_SIZE as usize + x];
            let c = cpu_rgba[y * 256 + x];
            for ch in 0..4 {
                assert!(
                    (g[ch] - c[ch]).abs() < 0.02,
                    "{label} ch {ch} mismatch: gpu={g:?} cpu={c:?}"
                );
            }
        }
        drop(data);
        readback.unmap();
    }

    #[test]
    fn tone_curve_adjustment_matches_cpu_on_gpu() {
        let Some((_guard, device, queue)) = create_headless_gpu() else {
            eprintln!("skipping headless GPU test: no adapter");
            return;
        };
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            256,
            256,
            256,
            256,
        );
        let coord = TileCoord { x: 0, y: 0 };
        let mut base_grid = TileGrid::new();
        for x in 0..16i32 {
            let v = x as f32 / 15.0;
            base_grid.set_pixel(x, 0, [v, (1.0 - v) * 0.8, 0.25 + v * 0.5, 1.0]);
        }
        let mut base = Layer::new_raster(LayerId(1), "Base");
        base.kind = LayerKind::Raster(base_grid);

        let curve = ValueCorrection::ToneCurve {
            points: vec![[0.0, 0.05], [0.3, 0.12], [0.7, 0.88], [1.0, 0.96]],
        };
        let mut adj = Layer::new_adjustment(LayerId(2), "Curves", curve);
        adj.opacity = 0.85;

        let mut doc = Document::new(256, 256).unwrap();
        doc.layers = vec![base, adj];
        let cpu_rgba = doc.flatten_rgba();
        pipe.recomposite_document(&device, &queue, &mut doc, Some(&[coord]));

        let composed = pipe.composed_tiles.get(&coord).unwrap();
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("curve_test_readback"),
            size: TILE_BUFFER_BYTES,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        enc.copy_buffer_to_buffer(&composed.pixel_buf, 0, &readback, 0, TILE_BUFFER_BYTES);
        queue.submit([enc.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().unwrap().unwrap();
        let data = slice.get_mapped_range().unwrap();
        let gpu_px: &[[f32; 4]] = bytemuck::cast_slice(&data);

        for x in 0..16usize {
            let g = gpu_px[x];
            let c = cpu_rgba[x];
            for ch in 0..4 {
                assert!(
                    (g[ch] - c[ch]).abs() < 0.02,
                    "tone_curve x={x} ch={ch} mismatch: gpu={g:?} cpu={c:?}"
                );
            }
        }
        drop(data);
        readback.unmap();
    }
}
