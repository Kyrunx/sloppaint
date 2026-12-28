//! Window-free canvas editor state: document layers, timeline, history,
//! active brush/tool/text/transform sessions, and GPU-delegated editing ops.
//!
//! Separated from [`crate::gpu_shell::GpuShell`] and `Renderer` so editing
//! invariants (undo/redo ordering, stroke cancellation, readback error safety,
//! frame-doc swaps) can be constructed and verified cleanly in headless GPU tests.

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

macro_rules! recomposite_target {
    ($self:expr, $ctx:expr) => {
        RecompositeTarget {
            device: $ctx.device,
            queue: $ctx.queue,
            paint_gpu: $ctx.paint_gpu,
            doc: &mut $self.doc,
            timeline: &$self.timeline,
            active_anim_frame: $self.active_anim_frame,
            frame_docs: &mut $self.frame_docs,
            profiler: &mut $self.profiler,
            tex_3d_paint_dirty: &mut $self.tex_3d_paint_dirty,
        }
    };
}

mod animation;
mod collab;
mod document;
mod input;
mod io;
mod layers;
mod paint_3d;
mod tools;

/// Headless-compatible GPU backend handles passed into [`EditorState`] mutating operations.
pub(crate) struct EditorGpuCtx<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub paint_gpu: &'a mut PaintGpuPipeline,
    pub ref_3d_gpu: Option<&'a mut Ref3dGpuPipeline>,
    pub viewport: [u32; 2],
}

impl<'a> EditorGpuCtx<'a> {
    #[cfg(test)]
    pub(crate) fn headless(
        device: &'a wgpu::Device,
        queue: &'a wgpu::Queue,
        paint_gpu: &'a mut PaintGpuPipeline,
        viewport: [u32; 2],
    ) -> Self {
        Self {
            device,
            queue,
            paint_gpu,
            ref_3d_gpu: None,
            viewport,
        }
    }
}

/// Bundled fallback font for the Text tool (DejaVu Sans; license text in
/// `crates/app_shell/src/fonts/LICENSE-DejaVu.txt`).
pub(super) const DEFAULT_TEXT_FONT_BYTES: &[u8] = include_bytes!("../fonts/DejaVuSans.ttf");

pub(super) fn default_brush_library_path() -> Option<std::path::PathBuf> {
    if let Some(dir) = crate::mobile::internal_config_dir() {
        return Some(dir.join("brushes.slopb"));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("APPDATA")
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".config"))
        })?;
    Some(base.join("sloppaint").join("brushes.slopb"))
}

pub(super) fn default_recent_slop_path() -> Option<std::path::PathBuf> {
    default_brush_library_path().and_then(|p| p.parent().map(|d| d.join("recent_slop.txt")))
}

pub(super) fn load_recent_slop_files() -> Vec<String> {
    let Some(path) = default_recent_slop_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(10)
        .map(str::to_string)
        .collect()
}

pub(super) fn save_recent_slop_files(paths: &[String]) {
    let Some(path) = default_recent_slop_path() else {
        return;
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = paths.join("\n");
    let _ = std::fs::write(path, body);
}

pub(super) fn default_recent_3dslop_path() -> Option<std::path::PathBuf> {
    default_brush_library_path().and_then(|p| p.parent().map(|d| d.join("recent_3dslop.txt")))
}

pub(super) fn load_recent_3dslop_files() -> Vec<String> {
    let Some(path) = default_recent_3dslop_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(10)
        .map(str::to_string)
        .collect()
}

pub(super) fn save_recent_3dslop_files(paths: &[String]) {
    let Some(path) = default_recent_3dslop_path() else {
        return;
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = paths.join("\n");
    let _ = std::fs::write(path, body);
}

pub(super) fn default_palettes_path() -> Option<std::path::PathBuf> {
    default_brush_library_path().and_then(|p| p.parent().map(|d| d.join("palettes.sloppal")))
}

pub(super) fn load_palettes_from_disk() -> Vec<ColorPalette> {
    let Some(path) = default_palettes_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    decode_palettes_file(&text)
}

pub(super) fn save_palettes_to_disk(palettes: &[ColorPalette]) {
    let Some(path) = default_palettes_path() else {
        return;
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, encode_palettes_file(palettes));
}

pub(super) fn default_workspace_layout_path() -> Option<std::path::PathBuf> {
    default_brush_library_path().and_then(|p| p.parent().map(|d| d.join("workspace.slopws")))
}

pub(super) fn load_workspace_layout_into(studio: &mut StudioState) -> String {
    if let Some(path) = default_workspace_layout_path()
        && let Ok(text) = std::fs::read_to_string(path)
    {
        apply_workspace_layout(studio, &text);
    }
    encode_workspace_layout(studio)
}

pub(super) fn save_workspace_layout_str(encoded: &str) {
    let Some(path) = default_workspace_layout_path() else {
        return;
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, encoded);
}

pub(super) fn default_autosave_slop_path() -> std::path::PathBuf {
    if let Some(dir) = crate::mobile::preferred_app_data_dir() {
        return dir.join("autosave.slop");
    }
    if let Some(dir) =
        default_brush_library_path().and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        return dir.join("autosave.slop");
    }
    std::path::PathBuf::from("autosave.slop")
}

pub(super) fn default_session_flag_path(autosave_path: &std::path::Path) -> std::path::PathBuf {
    autosave_path.with_file_name("active_session.flag")
}

pub(super) fn write_slop_project_atomic(
    project: &SlopProject,
    target: &std::path::Path,
) -> Result<(), String> {
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = target.with_extension("slop.tmp");
    save_slop_project(project, &tmp).map_err(|e| e.to_string())?;
    if std::fs::rename(&tmp, target).is_err() {
        save_slop_project(project, target).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

pub(super) fn can_draw_at_canvas_pos(doc_size: [u32; 2], canvas_pos: Vec2, tool: ToolKind) -> bool {
    if matches!(tool, ToolKind::Transform) {
        return true;
    }
    let w = doc_size[0] as f32;
    let h = doc_size[1] as f32;
    canvas_pos.x >= 0.0 && canvas_pos.y >= 0.0 && canvas_pos.x < w && canvas_pos.y < h
}

pub(super) struct DecodedImageRgba {
    width: u32,
    height: u32,
    linear: Vec<[f32; 4]>,
    srgb: Vec<u8>,
}

pub(super) fn write_linear_image_centered(
    grid: &mut TileGrid,
    doc_size: [u32; 2],
    img_size: [u32; 2],
    pixels: &[[f32; 4]],
    offset: [i32; 2],
) {
    let [doc_w, doc_h] = doc_size;
    let [img_w, img_h] = img_size;
    let [off_x, off_y] = offset;
    for y in 0..img_h {
        let cy = off_y + y as i32;
        if cy < 0 || cy >= doc_h as i32 {
            continue;
        }
        let row_off = (y as usize) * (img_w as usize);
        for x in 0..img_w {
            let cx = off_x + x as i32;
            if cx < 0 || cx >= doc_w as i32 {
                continue;
            }
            if let Some(&px) = pixels.get(row_off + x as usize)
                && px[3] > 0.0
            {
                grid.set_pixel(cx, cy, px);
            }
        }
    }
}

pub(super) fn decode_image_file_rgba(
    path: &std::path::Path,
    max_fit: [u32; 2],
) -> Result<DecodedImageRgba, String> {
    let reader = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut dyn_img = reader.decode().map_err(|e| e.to_string())?;
    let max_w = max_fit[0].clamp(64, 4096);
    let max_h = max_fit[1].clamp(64, 4096);
    if dyn_img.width() > max_w || dyn_img.height() > max_h {
        dyn_img = dyn_img.resize(max_w, max_h, image::imageops::FilterType::Triangle);
    }
    let rgba8 = dyn_img.to_rgba8();
    let (width, height) = rgba8.dimensions();
    if width == 0 || height == 0 {
        return Err(format!("image dimensions {width}x{height} invalid"));
    }
    let srgb = rgba8.into_raw();
    let linear: Vec<[f32; 4]> = srgb
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            let lin = paint_pigment::LinearRgba::from_srgb_u8(c[0], c[1], c[2], c[3]);
            [lin.r, lin.g, lin.b, lin.a]
        })
        .collect();
    Ok(DecodedImageRgba {
        width,
        height,
        linear,
        srgb,
    })
}

pub(super) struct ActiveBrushStroke {
    alpha_lock: bool,
    engine: StrokeEngine,
    reservoir: BrushReservoir,
    stabilizer: StrokeStabilizer,
    last_pressure: f32,
    last_tilt: [f32; 2],
    last_timestamp_ms: u64,
    expansion: DabExpansionState,
    tx: EditTransaction,
}

#[derive(Debug)]
pub(super) struct SelectDrag {
    start: Vec2,
    curr: Vec2,
    points: Vec<Vec2>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TransformHandle {
    Corner(usize),
    Edge(usize),
    Rotate,
    Move,
}

#[derive(Clone, Debug)]
pub(super) struct TransformDrag {
    handle: TransformHandle,
    last_canvas: Vec2,
    start_params: TransformParams,
    anchor_world: Vec2,
    src_size: Vec2,
    axis_u: Vec2,
    axis_v: Vec2,
    center_world: Vec2,
    start_pointer_angle: f32,
}

pub(super) fn compute_transform_rotate_handle_screen(
    corners_s: [[f32; 2]; 4],
    ppp: f32,
) -> [f32; 2] {
    let top_mid = Vec2::new(
        (corners_s[0][0] + corners_s[1][0]) * 0.5,
        (corners_s[0][1] + corners_s[1][1]) * 0.5,
    );
    let bot_mid = Vec2::new(
        (corners_s[2][0] + corners_s[3][0]) * 0.5,
        (corners_s[2][1] + corners_s[3][1]) * 0.5,
    );
    let up = top_mid - bot_mid;
    let dir = if up.length_squared() > 1e-4 {
        up.normalize()
    } else {
        Vec2::new(0.0, -1.0)
    };
    let offset = 28.0 * ppp.max(0.5);
    let p = top_mid + dir * offset;
    [p.x, p.y]
}

pub(super) fn hit_test_transform_handle(
    screen_pos: [f32; 2],
    corners_s: [[f32; 2]; 4],
    rot_handle_s: [f32; 2],
    ppp: f32,
) -> TransformHandle {
    let ppp = ppp.max(0.5);
    let edge_w = Vec2::new(
        corners_s[1][0] - corners_s[0][0],
        corners_s[1][1] - corners_s[0][1],
    )
    .length();
    let edge_h = Vec2::new(
        corners_s[3][0] - corners_s[0][0],
        corners_s[3][1] - corners_s[0][1],
    )
    .length();
    let min_dim = edge_w.min(edge_h);
    let box_hit_r = (14.0 * ppp).min((min_dim * 0.35).max(6.0 * ppp));
    let rot_hit_r = 16.0 * ppp;

    let pt = Vec2::new(screen_pos[0], screen_pos[1]);
    let mut best_handle = TransformHandle::Move;
    let mut best_d2 = f32::INFINITY;

    let mut check = |candidate: [f32; 2], radius: f32, handle: TransformHandle| {
        let d2 = pt.distance_squared(Vec2::new(candidate[0], candidate[1]));
        if d2 <= radius * radius && d2 < best_d2 {
            best_d2 = d2;
            best_handle = handle;
        }
    };

    check(rot_handle_s, rot_hit_r, TransformHandle::Rotate);
    for (idx, c) in corners_s.iter().enumerate() {
        check(*c, box_hit_r, TransformHandle::Corner(idx));
    }
    let edges_s = [
        [
            (corners_s[0][0] + corners_s[1][0]) * 0.5,
            (corners_s[0][1] + corners_s[1][1]) * 0.5,
        ],
        [
            (corners_s[1][0] + corners_s[2][0]) * 0.5,
            (corners_s[1][1] + corners_s[2][1]) * 0.5,
        ],
        [
            (corners_s[2][0] + corners_s[3][0]) * 0.5,
            (corners_s[2][1] + corners_s[3][1]) * 0.5,
        ],
        [
            (corners_s[3][0] + corners_s[0][0]) * 0.5,
            (corners_s[3][1] + corners_s[0][1]) * 0.5,
        ],
    ];
    for (idx, e) in edges_s.iter().enumerate() {
        check(*e, box_hit_r, TransformHandle::Edge(idx));
    }
    best_handle
}

pub(super) fn clamp_nonzero_scale(raw: f32, fallback_sign_ref: f32) -> f32 {
    if !raw.is_finite() {
        return 1.0;
    }
    if raw.abs() < 0.05 {
        let s = if raw != 0.0 {
            raw.signum()
        } else if fallback_sign_ref < 0.0 {
            -1.0
        } else {
            1.0
        };
        0.05 * s
    } else {
        raw.clamp(-50.0, 50.0)
    }
}

pub(super) fn begin_transform_drag(
    ft: &FloatingTransform,
    camera: &Camera2D,
    screen_pos: [f32; 2],
    canvas_pos: Vec2,
    ppp: f32,
) -> TransformDrag {
    let corners_c = ft.transformed_corners();
    let corners_s = corners_c.map(|c| camera.canvas_to_screen(c));
    let rot_s = compute_transform_rotate_handle_screen(corners_s, ppp);
    let handle = hit_test_transform_handle(screen_pos, corners_s, rot_s, ppp);

    let [x0, y0, x1, y1] = ft.src_bounds;
    let src_size = Vec2::new((x1 - x0).max(1) as f32, (y1 - y0).max(1) as f32);
    let (s_sin, s_cos) = ft.params.rotation_rad.sin_cos();
    let axis_u = Vec2::new(s_cos, s_sin);
    let axis_v = Vec2::new(-s_sin, s_cos);
    let center_world = ft.src_center() + ft.params.translate;

    let anchor_world = match handle {
        TransformHandle::Corner(i) => corners_c[(i + 2) % 4],
        TransformHandle::Edge(0) => (corners_c[2] + corners_c[3]) * 0.5,
        TransformHandle::Edge(1) => (corners_c[3] + corners_c[0]) * 0.5,
        TransformHandle::Edge(2) => (corners_c[0] + corners_c[1]) * 0.5,
        TransformHandle::Edge(3) => (corners_c[1] + corners_c[2]) * 0.5,
        TransformHandle::Edge(_) | TransformHandle::Rotate | TransformHandle::Move => center_world,
    };
    let v_start = canvas_pos - center_world;
    let start_pointer_angle = if v_start.length_squared() > 1e-4 {
        v_start.y.atan2(v_start.x)
    } else {
        0.0
    };

    TransformDrag {
        handle,
        last_canvas: canvas_pos,
        start_params: ft.params,
        anchor_world,
        src_size,
        axis_u,
        axis_v,
        center_world,
        start_pointer_angle,
    }
}

pub(super) fn update_transform_drag(
    drag: &mut TransformDrag,
    ft: &mut FloatingTransform,
    canvas_pos: Vec2,
) {
    if !canvas_pos.x.is_finite() || !canvas_pos.y.is_finite() {
        return;
    }
    let src_c = ft.src_center();
    match drag.handle {
        TransformHandle::Move => {
            let delta = canvas_pos - drag.last_canvas;
            drag.last_canvas = canvas_pos;
            ft.params.translate += delta;
        }
        TransformHandle::Rotate => {
            let v = canvas_pos - drag.center_world;
            if v.length_squared() > 1e-4 {
                let angle = v.y.atan2(v.x);
                ft.params.rotation_rad =
                    drag.start_params.rotation_rad + (angle - drag.start_pointer_angle);
            }
        }
        TransformHandle::Corner(i) => {
            const SIGNS: [(f32, f32); 4] = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
            let (su, sv) = SIGNS[i % 4];
            let delta = canvas_pos - drag.anchor_world;
            let raw_sx = drag.axis_u.dot(delta) / (su * drag.src_size.x);
            let raw_sy = drag.axis_v.dot(delta) / (sv * drag.src_size.y);
            let new_sx = clamp_nonzero_scale(raw_sx, drag.start_params.scale.x);
            let new_sy = clamp_nonzero_scale(raw_sy, drag.start_params.scale.y);
            let new_center = drag.anchor_world
                + drag.axis_u * (su * 0.5 * drag.src_size.x * new_sx)
                + drag.axis_v * (sv * 0.5 * drag.src_size.y * new_sy);
            ft.params.scale = Vec2::new(new_sx, new_sy);
            ft.params.translate = new_center - src_c;
        }
        TransformHandle::Edge(e) => {
            let delta = canvas_pos - drag.anchor_world;
            match e {
                0 | 2 => {
                    let sv = if e == 0 { -1.0 } else { 1.0 };
                    let raw_sy = drag.axis_v.dot(delta) / (sv * drag.src_size.y);
                    let new_sy = clamp_nonzero_scale(raw_sy, drag.start_params.scale.y);
                    let new_center =
                        drag.anchor_world + drag.axis_v * (sv * 0.5 * drag.src_size.y * new_sy);
                    ft.params.scale.y = new_sy;
                    ft.params.translate = new_center - src_c;
                }
                1 | 3 => {
                    let su = if e == 3 { -1.0 } else { 1.0 };
                    let raw_sx = drag.axis_u.dot(delta) / (su * drag.src_size.x);
                    let new_sx = clamp_nonzero_scale(raw_sx, drag.start_params.scale.x);
                    let new_center =
                        drag.anchor_world + drag.axis_u * (su * 0.5 * drag.src_size.x * new_sx);
                    ft.params.scale.x = new_sx;
                    ft.params.translate = new_center - src_c;
                }
                _ => {}
            }
        }
    }
}

/// Window-free editor state holding document layers, history, timeline,
/// selections, active tool/text/transform sessions, and workspace config.
pub(crate) struct EditorState {
    pub doc: Document,
    pub camera: Camera2D,
    pub studio: StudioState,
    pub mesh_3d: Mesh3D,
    snap_lock: SnapStrokeLock,
    pub selection: SelectionMask,
    pub history: StudioHistory,
    pub frame_histories: BTreeMap<u32, StudioHistory>,
    last_workspace_digest: String,
    pub timeline: Timeline,
    pub frame_docs: BTreeMap<u32, Document>,
    pub active_anim_frame: u32,
    last_anim_tick: Instant,
    autosave_dirty: bool,
    last_autosave_at: Instant,
    active_brush: Option<ActiveBrushStroke>,
    active_tool_session: Option<(LayerId, ToolSession)>,
    text_session: Option<ActiveTextSession>,
    project_fonts: BTreeMap<u64, Vec<u8>>,
    default_text_font: Option<TextRasterizer>,
    select_drag: Option<SelectDrag>,
    floating_transform: Option<(LayerId, FloatingTransform)>,
    transform_drag: Option<TransformDrag>,
    transform_preview_dirty: bool,
    pub last_ppp: f32,
    pending_tool_points: Vec<Vec2>,
    brush_flush_pending: bool,
    clipboard: Option<CanvasClipboard>,
    cursor_screen_pos: Option<[f32; 2]>,
    hovered_drop_file: Option<std::path::PathBuf>,
    pending_dialog: Option<PendingDialog>,
    pub profiler: FrameProfiler,
    pub tex_3d_paint_dirty: bool,
    last_3d_uv_pos: Option<Vec2>,
    model_3d_source: String,
    collab: crate::collab::CollabClient,
    timelapse: anim_timeline::TimelapseRecorder,
}

impl EditorState {
    /// Creates an in-memory [`EditorState`] without performing filesystem I/O.
    #[must_use]
    pub fn new_in_memory(viewport: [u32; 2]) -> Self {
        let studio = StudioState::default();
        let [doc_w, doc_h] = studio.readback().document_size();
        let doc = Document::new_clamped(doc_w, doc_h);
        let mut timeline = Timeline::new_clamped(4, 12.0);
        let track_id = timeline.tracks[0].id;
        let _ = timeline.add_cel(track_id, 0, 1, Some(doc.active_layer));
        let camera = Camera2D::fit_document(viewport[0], viewport[1], doc_w, doc_h);
        Self {
            doc,
            camera,
            studio,
            mesh_3d: builtin_mannequin(),
            snap_lock: SnapStrokeLock::default(),
            selection: SelectionMask::empty(),
            history: StudioHistory::default(),
            frame_histories: BTreeMap::new(),
            last_workspace_digest: String::new(),
            timeline,
            frame_docs: BTreeMap::new(),
            active_anim_frame: 0,
            last_anim_tick: Instant::now(),
            autosave_dirty: false,
            last_autosave_at: Instant::now(),
            active_brush: None,
            active_tool_session: None,
            text_session: None,
            project_fonts: BTreeMap::new(),
            default_text_font: None,
            select_drag: None,
            floating_transform: None,
            transform_drag: None,
            transform_preview_dirty: false,
            last_ppp: 1.0,
            pending_tool_points: Vec::new(),
            brush_flush_pending: false,
            clipboard: None,
            cursor_screen_pos: None,
            hovered_drop_file: None,
            pending_dialog: None,
            profiler: FrameProfiler::default(),
            tex_3d_paint_dirty: false,
            last_3d_uv_pos: None,
            model_3d_source: "mannequin".to_string(),
            collab: crate::collab::CollabClient::new(),
            timelapse: anim_timeline::TimelapseRecorder::default(),
        }
    }

    /// Loads persisted brush presets, recents, palettes, workspace layout, and paths from disk.
    pub fn load_persisted_workspace(&mut self, viewport: [u32; 2]) {
        if let Some(lib_path) = default_brush_library_path()
            && let Ok(saved) = brush_io::load_brush_library(&lib_path)
            && !saved.is_empty()
        {
            let mut presets = Vec::with_capacity(saved.len());
            let mut sources = Vec::with_capacity(saved.len());
            for (preset, src) in saved {
                presets.push(preset);
                sources.push(src);
            }
            for starter in crate::studio_state::builtin_starter_presets() {
                if !presets.iter().any(|p| p.name == starter.name) {
                    presets.push(starter);
                    sources.push(None);
                }
            }
            self.studio.brush = presets[0].params;
            self.studio.brush_dynamics = presets[0].dynamics.clone();
            self.studio.presets = presets;
            self.studio.preset_sources = sources;
            self.studio.active_preset = Some(0);
        }
        self.studio
            .readback_mut()
            .set_recent_slop_files(load_recent_slop_files());
        self.studio
            .readback_mut()
            .set_recent_3dslop_files(load_recent_3dslop_files());
        let saved_palettes = load_palettes_from_disk();
        if !saved_palettes.is_empty() {
            self.studio.palettes.decks = saved_palettes;
            self.studio.ensure_valid_palette_index();
        }
        self.last_workspace_digest = load_workspace_layout_into(&mut self.studio);
        if let Some(app_dir) = crate::mobile::preferred_app_data_dir() {
            self.studio
                .readback_mut()
                .set_slop_path(app_dir.join("project.slop").display().to_string());
            self.studio
                .readback_mut()
                .set_slop3d_path(app_dir.join("model.3dslop").display().to_string());
            self.studio
                .readback_mut()
                .set_gif_path(app_dir.join("turntable.gif").display().to_string());
            self.studio
                .readback_mut()
                .set_psd_path(app_dir.join("artwork.psd").display().to_string());
            self.studio
                .readback_mut()
                .set_export_zip_path(app_dir.join("layers.zip").display().to_string());
            self.studio.anim_export_dir = app_dir.join("anim_export").display().to_string();
        }
        self.studio
            .readback_mut()
            .set_autosave_path(default_autosave_slop_path().display().to_string());
        self.sync_viewport_size(viewport);
        self.sync_history_memory_budget();
        let [doc_w, doc_h] = self.studio.readback().document_size();
        if [self.doc.width, self.doc.height] != [doc_w, doc_h] {
            let doc = Document::new_clamped(doc_w, doc_h);
            let mut timeline = Timeline::new_clamped(4, 12.0);
            let track_id = timeline.tracks[0].id;
            let _ = timeline.add_cel(track_id, 0, 1, Some(doc.active_layer));
            self.doc = doc;
            self.timeline = timeline;
        }
        self.fit_camera_to_viewport(viewport);
    }

    /// Updates the physical viewport size on readback and auto-rotates/resizes the
    /// Home Launcher's "Screen" canvas preset whenever `home_use_screen_size` is active.
    pub fn sync_viewport_size(&mut self, viewport: [u32; 2]) {
        let w = viewport[0].max(1);
        let h = viewport[1].max(1);
        self.studio.readback_mut().set_viewport_size([w, h]);
        if self.studio.view.home_use_screen_size {
            self.studio.home_preset_w = w.clamp(64, 8192);
            self.studio.home_preset_h = h.clamp(64, 8192);
        }
    }

    /// Fits `self.camera` to `viewport` honoring `preferences.fit_mode` (`Full` vs `Margin (N)`).
    pub fn fit_camera_to_viewport(&mut self, viewport: [u32; 2]) {
        let [dw, dh] = self.studio.readback().document_size();
        let margin = self.studio.preferences.effective_fit_margin_px();
        self.camera = Camera2D::fit_document_with_margin(viewport[0], viewport[1], dw, dh, margin);
    }

    fn sync_history_memory_budget(&mut self) {
        let max_bytes = (self.studio.preferences.undo_memory_limit_mb.clamp(64, 2048) as usize)
            .saturating_mul(1024 * 1024);
        self.history.set_max_bytes(max_bytes);
        for hist in self.frame_histories.values_mut() {
            hist.set_max_bytes(max_bytes);
        }
    }

    /// Applies GPU texture-size limits, uploads active brush masks, and restores any interrupted session.
    pub fn install_initial_gpu(&mut self, max_gpu_tex_dim: u32, ctx: &mut EditorGpuCtx<'_>) {
        self.studio.max_gpu_tex_dim = max_gpu_tex_dim.max(256);
        if let Some(first) = self.studio.presets.first() {
            ctx.paint_gpu.set_brush_tip(ctx.device, first.tip.as_ref());
            ctx.paint_gpu
                .set_brush_grain(ctx.device, first.texture.as_ref());
        }
        self.try_restore_interrupted_session(ctx);
    }

    /// Runs per-frame pre-UI polling, animation frame stepping, and interactive work flushes.
    pub fn tick_and_flush_before_ui(&mut self, ctx: &mut EditorGpuCtx<'_>) -> bool {
        let _ = self.poll_file_dialog(ctx);
        self.poll_collab_events(ctx);
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.last_anim_tick)
            .as_secs_f32();
        self.last_anim_tick = now;
        if let Some(new_frame) = self.timeline.tick(dt) {
            self.switch_anim_frame(new_frame, ctx);
            self.recomposite_tiles(None, ctx);
        }
        self.flush_pending_interactive_work(ctx);
        self.sync_text_ui_state();
        self.studio.collab = self.collab.ui_snapshot();
        self.timeline.playback.playing
    }
}

pub(super) fn dab_dynamics_from_brush(d: &brush_io::BrushDynamics) -> DabDynamics {
    DabDynamics {
        stabilization: d.stabilization,
        count: d.count,
        count_jitter: d.count_jitter,
        scatter: d.scatter,
        scatter_both_axes: d.scatter_both_axes,
        size_jitter: d.size_jitter,
        opacity_jitter: d.opacity_jitter,
        flow_jitter: d.flow_jitter,
        taper_start: d.taper_start,
        taper_end: d.taper_end,
        taper_size: d.taper_size,
        taper_opacity: d.taper_opacity,
        angle_deg: d.angle_deg,
        follow_direction: d.follow_direction,
        angle_jitter_deg: d.angle_jitter_deg,
        roundness: d.roundness,
        roundness_jitter: d.roundness_jitter,
        min_roundness: d.min_roundness,
        flip_x: d.flip_x,
        flip_y: d.flip_y,
        flip_x_jitter: d.flip_x_jitter,
        flip_y_jitter: d.flip_y_jitter,
        secondary_color_mix: d.secondary_color_mix,
        hue_jitter: d.hue_jitter,
        saturation_jitter: d.saturation_jitter,
        brightness_jitter: d.brightness_jitter,
        pressure_curves: d.pressure_curves,
        tilt: d.tilt,
    }
}

pub(super) struct RecompositeTarget<'a> {
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    paint_gpu: &'a mut PaintGpuPipeline,
    doc: &'a mut Document,
    timeline: &'a Timeline,
    active_anim_frame: u32,
    frame_docs: &'a mut BTreeMap<u32, Document>,
    profiler: &'a mut FrameProfiler,
    tex_3d_paint_dirty: &'a mut bool,
}

/// Single edit-transaction orchestrator owning pre-edit snapshots (`HistoryBuilder`),
/// touched-tile tracking, and unified commit/cancel/recomposite side effects.
pub(super) struct EditTransaction {
    layer_id: LayerId,
    builder: HistoryBuilder,
    touched_tiles: HashSet<TileCoord>,
}

impl EditTransaction {
    fn new(label: impl Into<String>, layer_id: LayerId) -> Self {
        Self {
            layer_id,
            builder: HistoryBuilder::new(label, layer_id.0),
            touched_tiles: HashSet::new(),
        }
    }

    fn snapshot(&mut self, grid: &TileGrid, coords: &[TileCoord]) {
        self.builder.snapshot_many(grid, coords);
    }

    fn record_touched(&mut self, coords: &[TileCoord]) {
        for &coord in coords {
            self.touched_tiles.insert(coord);
        }
    }

    fn cancel_on_target(self, target: &mut RecompositeTarget<'_>) {
        let touched = {
            let Some(layer) = target.doc.find_layer_mut(self.layer_id) else {
                return;
            };
            let LayerKind::Raster(grid) = &mut layer.kind else {
                return;
            };
            self.builder.rollback(grid)
        };
        recomposite_touched_on_target(target, &touched);
    }
}

#[derive(Default)]
pub(super) struct CommitSideEffects {
    stroked: bool,
    mutated: bool,
}

#[derive(Default)]
pub(super) struct ToolSessionCommitOutcome {
    picked_color: Option<paint_pigment::LinearRgba>,
    stroked: bool,
    mutated: bool,
    touched_tiles: Vec<TileCoord>,
}

pub(super) fn recomposite_touched_on_target(
    target: &mut RecompositeTarget<'_>,
    touched: &[TileCoord],
) {
    if !touched.is_empty() {
        recomposite_tiles_with_state(target, Some(touched));
    }
}

pub(super) fn commit_entry_on_target(
    target: &mut RecompositeTarget<'_>,
    history: &mut StudioHistory,
    entry: Option<HistoryEntry>,
    touched: &[TileCoord],
) -> CommitSideEffects {
    let mutated = entry.is_some() || !touched.is_empty();
    if let Some(entry) = entry {
        history.push(entry);
    }
    let stroked = !touched.is_empty();
    recomposite_touched_on_target(target, touched);
    CommitSideEffects { stroked, mutated }
}

pub(super) fn apply_history_dispatch_on_target(
    target: &mut RecompositeTarget<'_>,
    history: &mut StudioHistory,
    undo: bool,
) -> Option<crate::history::StudioHistoryOutcome> {
    let outcome = if undo {
        history.undo_on(target.doc)
    } else {
        history.redo_on(target.doc)
    }?;
    if outcome.recomposite_all {
        recomposite_tiles_with_state(target, None);
    } else {
        recomposite_touched_on_target(target, &outcome.touched_tiles);
    }
    Some(outcome)
}

pub(super) fn finish_brush_stroke_after_readback(
    tx: EditTransaction,
    grid: &TileGrid,
    readback: Result<(), ReadbackError>,
    history: &mut StudioHistory,
) -> Result<CommitSideEffects, ReadbackError> {
    readback?;
    let touched = !tx.touched_tiles.is_empty();
    let entry = tx.builder.finish(grid);
    let has_entry = !entry.patches.is_empty();
    history.push(entry);
    Ok(CommitSideEffects {
        stroked: true,
        mutated: has_entry || touched,
    })
}

pub(super) fn commit_brush_stroke_on_target(
    stroke: ActiveBrushStroke,
    target: &mut RecompositeTarget<'_>,
    history: &mut StudioHistory,
) -> Result<CommitSideEffects, ReadbackError> {
    let coords: Vec<TileCoord> = stroke.tx.touched_tiles.iter().copied().collect();
    let Some(layer) = target.doc.find_layer_mut(stroke.tx.layer_id) else {
        return Ok(CommitSideEffects::default());
    };
    let LayerKind::Raster(grid) = &mut layer.kind else {
        return Ok(CommitSideEffects::default());
    };
    let readback = target.paint_gpu.readback_layer_tiles(
        target.device,
        target.queue,
        stroke.tx.layer_id,
        grid,
        &coords,
    );
    finish_brush_stroke_after_readback(stroke.tx, grid, readback, history)
}

pub(super) fn recomposite_tiles_with_state(
    target: &mut RecompositeTarget<'_>,
    coords: Option<&[TileCoord]>,
) {
    let compose_t0 = Instant::now();
    if target.timeline.onion_skin.enabled && !target.timeline.playback.playing {
        let raw_slices = compute_onion_slices(target.timeline, target.active_anim_frame);
        let mut resolved_slices = Vec::with_capacity(raw_slices.len());
        for slice in raw_slices {
            if slice.frame == target.active_anim_frame {
                continue;
            }
            if let Some(frame_doc) = target.frame_docs.get_mut(&slice.frame) {
                let ghost_ids = target.paint_gpu.sync_external_onion_layers(
                    target.device,
                    target.queue,
                    slice.frame,
                    &mut frame_doc.layers,
                );
                if !ghost_ids.is_empty() {
                    resolved_slices.push(OnionSlice {
                        frame: slice.frame,
                        offset: slice.offset,
                        layer_ids: ghost_ids,
                        opacity: slice.opacity,
                        tint: slice.tint,
                        tint_strength: slice.tint_strength,
                    });
                }
            }
        }
        target.paint_gpu.recomposite_document_with_onion(
            target.device,
            target.queue,
            target.doc,
            coords,
            &resolved_slices,
            target.timeline.onion_skin.behind_current,
        );
    } else {
        target
            .paint_gpu
            .recomposite_document(target.device, target.queue, target.doc, coords);
    }
    target
        .profiler
        .add_compose_ms(compose_t0.elapsed().as_secs_f32() * 1000.0);
    *target.tex_3d_paint_dirty = true;
}

pub(super) fn commit_tool_session_and_recomposite(
    layer_id: LayerId,
    session: ToolSession,
    target: &mut RecompositeTarget<'_>,
    history: &mut StudioHistory,
) -> ToolSessionCommitOutcome {
    let Some(layer) = target.doc.find_layer_mut(layer_id) else {
        return ToolSessionCommitOutcome::default();
    };
    let LayerKind::Raster(grid) = &mut layer.kind else {
        return ToolSessionCommitOutcome::default();
    };
    let commit = session.end(grid);
    let side = commit_entry_on_target(target, history, commit.history_entry, &commit.touched_tiles);
    ToolSessionCommitOutcome {
        picked_color: commit.picked_color,
        stroked: side.stroked,
        mutated: side.mutated,
        touched_tiles: commit.touched_tiles,
    }
}

#[cfg(test)]
mod tests {
    use super::collab::chunk_tile_patches;
    use super::*;

    #[test]
    fn atomic_autosave_overwrites_same_file_cleanly() {
        let dir = std::env::temp_dir().join("sloppaint_autosave_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("autosave.slop");

        let mut docs1 = BTreeMap::new();
        let mut doc1 = Document::new(64, 64).unwrap();
        doc1.active_raster_mut()
            .unwrap()
            .set_pixel(2, 2, [1.0, 0.0, 0.0, 1.0]);
        docs1.insert(0, doc1);
        let p1 = SlopProject {
            width: 64,
            height: 64,
            timeline: Timeline::new(1, 12.0).unwrap(),
            frame_docs: docs1,
            export_excluded: HashSet::new(),
            fonts: BTreeMap::new(),
        };
        write_slop_project_atomic(&p1, &target).unwrap();

        let mut docs2 = BTreeMap::new();
        let mut doc2 = Document::new(128, 96).unwrap();
        doc2.active_raster_mut()
            .unwrap()
            .set_pixel(4, 4, [0.0, 0.5, 1.0, 1.0]);
        docs2.insert(0, doc2);
        let p2 = SlopProject {
            width: 128,
            height: 96,
            timeline: Timeline::new(2, 24.0).unwrap(),
            frame_docs: docs2,
            export_excluded: HashSet::new(),
            fonts: BTreeMap::new(),
        };
        write_slop_project_atomic(&p2, &target).unwrap();

        assert!(!target.with_extension("slop.tmp").exists());
        let loaded = load_slop_project(&target).unwrap();
        assert_eq!(loaded.width, 128);
        assert_eq!(loaded.height, 96);
        let LayerKind::Raster(grid) = &loaded.frame_docs.get(&0).unwrap().layers[0].kind else {
            panic!("expected raster layer");
        };
        let (coord, lx, ly) = TileGrid::canvas_to_tile(4, 4);
        let px = grid.get_tile(coord).unwrap().get_pixel(lx, ly).unwrap();
        assert!((px[2] - 1.0).abs() < 1e-4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn off_canvas_points_disallowed_for_drawing_tools() {
        let size = [1920, 1080];
        assert!(can_draw_at_canvas_pos(
            size,
            Vec2::new(0.0, 0.0),
            ToolKind::Brush
        ));
        assert!(can_draw_at_canvas_pos(
            size,
            Vec2::new(1919.5, 1079.5),
            ToolKind::Eraser
        ));
        assert!(!can_draw_at_canvas_pos(
            size,
            Vec2::new(-5.0, 100.0),
            ToolKind::Brush
        ));
        assert!(!can_draw_at_canvas_pos(
            size,
            Vec2::new(1920.0, 100.0),
            ToolKind::LassoFill
        ));
        assert!(!can_draw_at_canvas_pos(
            size,
            Vec2::new(100.0, 1085.0),
            ToolKind::BucketFill
        ));
        assert!(can_draw_at_canvas_pos(
            size,
            Vec2::new(-50.0, -50.0),
            ToolKind::Transform
        ));
    }

    #[test]
    fn decode_and_insert_png_image_populates_layer_pixels() {
        let dir = std::env::temp_dir().join("sloppaint_img_import_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img_path = dir.join("sample.png");
        let rgba = [
            255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let png_bytes = encode_rgba8_png(2, 2, &rgba).unwrap();
        std::fs::write(&img_path, png_bytes).unwrap();

        let img = decode_image_file_rgba(&img_path, [2048, 2048]).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(img.srgb.len(), 16);

        let large_path = dir.join("oversized.png");
        let large_rgba = vec![128u8; 320 * 160 * 4];
        std::fs::write(
            &large_path,
            encode_rgba8_png(320, 160, &large_rgba).unwrap(),
        )
        .unwrap();
        let scaled = decode_image_file_rgba(&large_path, [128, 128]).unwrap();
        assert!(scaled.width <= 128 && scaled.height <= 128);
        assert_eq!((scaled.width, scaled.height), (128, 64));

        let mut grid = TileGrid::new();
        write_linear_image_centered(
            &mut grid,
            [10, 10],
            [img.width, img.height],
            &img.linear,
            [4, 4],
        );
        let (coord, lx, ly) = TileGrid::canvas_to_tile(4, 4);
        let px0 = grid.get_tile(coord).unwrap().get_pixel(lx, ly).unwrap();
        assert!(px0[0] > 0.99 && px0[1] < 0.01 && px0[3] > 0.99);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_frame_history_map_and_workspace_layout_helpers_work() {
        let mut studio_a = StudioState::default();
        studio_a.view.mobile_compact_ui = Some(true);
        studio_a.view.show_tools_hud = true;
        studio_a.view.show_brush_editor = true;
        studio_a.palettes.active = 2;
        let encoded = encode_workspace_layout(&studio_a);

        let mut studio_b = StudioState::default();
        apply_workspace_layout(&mut studio_b, &encoded);
        assert_eq!(studio_b.view.mobile_compact_ui, Some(true));
        assert!(studio_b.view.show_tools_hud);
        assert!(studio_b.view.show_brush_editor);
        assert_eq!(studio_b.palettes.active, 2);

        let mut frame_histories: BTreeMap<u32, StudioHistory> = BTreeMap::new();
        let mut h0 = StudioHistory::new(16);
        let h1 = StudioHistory::new(16);
        assert_eq!(h0.undo_len(), 0);
        let mut snap_grid = TileGrid::new();
        let coord = TileCoord { x: 0, y: 0 };
        snap_grid.set_pixel(0, 0, [1.0, 0.0, 0.0, 1.0]);
        let mut hb = HistoryBuilder::new("Paint frame 0", 0);
        hb.snapshot_before(&snap_grid, coord);
        snap_grid.set_pixel(0, 0, [0.0, 1.0, 0.0, 1.0]);
        h0.push(hb.finish(&snap_grid));

        frame_histories.insert(0, h0);
        frame_histories.insert(1, h1);
        assert_eq!(
            frame_histories.get(&0).map(StudioHistory::undo_len),
            Some(1)
        );
        assert_eq!(
            frame_histories.get(&1).map(StudioHistory::undo_len),
            Some(0)
        );
    }

    #[test]
    fn transform_handle_hit_testing_scaling_and_rotation_work() {
        let mut grid = TileGrid::new();
        for y in 20..40 {
            for x in 10..30 {
                grid.set_pixel(x, y, [1.0, 0.2, 0.3, 1.0]);
            }
        }
        let mut ft = FloatingTransform::begin(1, &grid, &SelectionMask::empty()).unwrap();
        let cam = Camera2D {
            pan: [0.0, 0.0],
            zoom: 2.0,
            rotation_rad: 0.0,
        };
        let corners_c = ft.transformed_corners();
        let corners_s = corners_c.map(|c| cam.canvas_to_screen(c));
        let rot_s = compute_transform_rotate_handle_screen(corners_s, 1.0);

        // Hit-test BR corner (index 2).
        let br_s = corners_s[2];
        let mut br_drag = begin_transform_drag(&ft, &cam, br_s, corners_c[2], 1.0);
        assert_eq!(br_drag.handle, TransformHandle::Corner(2));
        // Double box size by dragging BR from (30,40) -> (50,60), keeping TL (10,20) pinned.
        update_transform_drag(&mut br_drag, &mut ft, Vec2::new(50.0, 60.0));
        let new_corners = ft.transformed_corners();
        assert!((new_corners[0] - Vec2::new(10.0, 20.0)).length() < 1e-3);
        assert!((new_corners[2] - Vec2::new(50.0, 60.0)).length() < 1e-3);
        assert!((ft.params.scale.x - 2.0).abs() < 1e-3);
        assert!((ft.params.scale.y - 2.0).abs() < 1e-3);

        // Hit-test right edge midpoint (Edge(1)) and shrink X back to original width (20px -> scale.x = 1.0).
        let cur_corners_c = ft.transformed_corners();
        let cur_corners_s = cur_corners_c.map(|c| cam.canvas_to_screen(c));
        let right_mid_s = [
            (cur_corners_s[1][0] + cur_corners_s[2][0]) * 0.5,
            (cur_corners_s[1][1] + cur_corners_s[2][1]) * 0.5,
        ];
        let right_mid_c = (cur_corners_c[1] + cur_corners_c[2]) * 0.5;
        let mut edge_drag = begin_transform_drag(&ft, &cam, right_mid_s, right_mid_c, 1.0);
        assert_eq!(edge_drag.handle, TransformHandle::Edge(1));
        update_transform_drag(&mut edge_drag, &mut ft, Vec2::new(30.0, right_mid_c.y));
        assert!((ft.params.scale.x - 1.0).abs() < 1e-3);
        assert!((ft.params.scale.y - 2.0).abs() < 1e-3);

        // Hit-test rotate handle and rotate 90 degrees clockwise.
        let rot_cur_s = compute_transform_rotate_handle_screen(
            ft.transformed_corners().map(|c| cam.canvas_to_screen(c)),
            1.0,
        );
        let rot_start_c = cam.screen_to_canvas(rot_cur_s[0], rot_cur_s[1]);
        let mut rot_drag = begin_transform_drag(&ft, &cam, rot_cur_s, rot_start_c, 1.0);
        assert_eq!(rot_drag.handle, TransformHandle::Rotate);
        let center_c = ft.src_center() + ft.params.translate;
        let v_to_right = Vec2::new(center_c.x + 50.0, center_c.y);
        update_transform_drag(&mut rot_drag, &mut ft, v_to_right);
        assert!((ft.params.rotation_rad - std::f32::consts::FRAC_PI_2).abs() < 1e-3);

        // Interior click outside handles translates without scaling/rotating.
        let _ = rot_s;
        let mut move_drag =
            begin_transform_drag(&ft, &cam, cam.canvas_to_screen(center_c), center_c, 1.0);
        assert_eq!(move_drag.handle, TransformHandle::Move);
        let prev_tr = ft.params.translate;
        update_transform_drag(&mut move_drag, &mut ft, center_c + Vec2::new(15.0, -5.0));
        assert!((ft.params.translate - (prev_tr + Vec2::new(15.0, -5.0))).length() < 1e-3);
    }

    #[test]
    fn soak_heavy_stroke_timeline_3d_and_psd_slop_round_trips() {
        let dir =
            std::env::temp_dir().join(format!("sloppaint_phase10_soak_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        // 1. Multi-frame animation + high-volume stroke soak + bounded history check
        let mut history = StudioHistory::with_limits(64, 64 * 1024 * 1024);
        let timeline = Timeline::new(8, 24.0).unwrap();
        let mut docs: BTreeMap<u32, Document> = BTreeMap::new();
        for f in 0..8u32 {
            docs.insert(f, Document::new(512, 512).unwrap());
        }

        let mut engine = StrokeEngine::default();
        for f in 0..8u32 {
            let doc = docs.get_mut(&f).unwrap();
            let lid = doc.active_layer;
            if let Some(LayerKind::Raster(grid)) = doc.find_layer_mut(lid).map(|l| &mut l.kind) {
                let mut builder = HistoryBuilder::new(format!("SoakStroke {f}"), lid.0);
                engine.clear();
                for s in 0..64 {
                    let pos =
                        Vec2::new(32.0 + s as f32 * 6.0, 64.0 + (s as f32 * 0.3).sin() * 40.0);
                    let pt = StylusPoint::new(pos, 0.7, s as u64);
                    engine.push_point(pt);
                    let coord = TileGrid::canvas_to_tile(pt.pos.x as i32, pt.pos.y as i32).0;
                    builder.snapshot_before(grid, coord);
                    grid.set_pixel(pt.pos.x as i32, pt.pos.y as i32, [0.9, 0.4, 0.2, 1.0]);
                }
                history.push(builder.finish(grid));
            }
        }
        assert!(history.total_bytes() <= 64 * 1024 * 1024);

        // 2. Repeated 3D mannequin FK/IK posing soak (no NaNs or panics across 50 poses)
        let mut mesh = builtin_mannequin();
        for i in 0..50usize {
            let a = (i as f32) * 0.15;
            if mesh.skeleton.joints.len() >= 15 {
                let _ = mesh.skeleton.solve_two_bone_ik(
                    6,
                    7,
                    8,
                    Vec3::new(0.35 + a.sin() * 0.2, 1.25 + a.cos() * 0.1, 0.25),
                    Vec3::new(0.0, -0.3, -1.0),
                );
            }
        }
        for p in &mesh.bind_positions {
            assert!(p.iter().all(|c| c.is_finite()));
        }

        // 3. Repeated .slop and .psd export/re-import round trips
        let slop_path = dir.join("soak.slop");
        let psd_path = dir.join("soak.psd");
        let base_doc = docs.get(&0).unwrap().clone();
        for _ in 0..5 {
            let proj = SlopProject {
                width: 512,
                height: 512,
                timeline: timeline.clone(),
                frame_docs: docs.clone(),
                export_excluded: HashSet::new(),
                fonts: BTreeMap::new(),
            };
            save_slop_project(&proj, &slop_path).unwrap();
            let loaded_proj = load_slop_project(&slop_path).unwrap();
            assert_eq!(loaded_proj.timeline.total_frames, 8);

            let psd_bytes = export_psd(&base_doc).unwrap();
            std::fs::write(&psd_path, &psd_bytes).unwrap();
            let imported = import_psd(&std::fs::read(&psd_path).unwrap()).unwrap();
            assert_eq!(imported.width, 512);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headless_gpu_tool_session_commit_keeps_onion_ghosts_and_marks_3d_dirty() {
        let Some((_gpu_guard, device, queue)) = crate::paint_gpu::tests::create_headless_gpu()
        else {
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

        let mut timeline = Timeline::new(3, 12.0).unwrap();
        timeline.onion_skin.enabled = true;
        timeline.onion_skin.prev_frames = 1;
        timeline.onion_skin.next_frames = 0;
        timeline.onion_skin.behind_current = true;
        timeline.onion_skin.step_mode = anim_timeline::OnionStepMode::AllFrames;

        // Frame 0 (previous frame) holds a red pixel at (20, 20) for the onion ghost.
        let mut frame0 = Document::new(256, 256).unwrap();
        let frame0_layer_id = frame0.active_layer;
        frame0
            .active_raster_mut()
            .unwrap()
            .set_pixel(20, 20, [1.0, 0.0, 0.0, 1.0]);
        let mut frame_docs = BTreeMap::new();
        frame_docs.insert(0, frame0);

        // Active frame 1 has a small green pixel at (10, 10) that Eraser will touch,
        // leaving (20, 20) uncovered on frame 1 so the onion ghost shows through.
        let mut active_doc = Document::new(256, 256).unwrap();
        let active_id = active_doc.active_layer;
        active_doc
            .active_raster_mut()
            .unwrap()
            .set_pixel(10, 10, [0.0, 1.0, 0.0, 1.0]);
        if let Some(track) = timeline.tracks.first_mut() {
            track
                .insert_cel(anim_timeline::AnimCel {
                    id: 1,
                    start_frame: 0,
                    duration: 1,
                    layer_id: Some(frame0_layer_id),
                    label: None,
                })
                .unwrap();
            track
                .insert_cel(anim_timeline::AnimCel {
                    id: 2,
                    start_frame: 1,
                    duration: 1,
                    layer_id: Some(active_id),
                    label: None,
                })
                .unwrap();
        }
        let mut history = StudioHistory::default();
        let mut profiler = FrameProfiler::default();
        let mut tex_3d_paint_dirty = false;

        // Initial recomposite populates onion ghost tile buffers.
        let mut target = RecompositeTarget {
            device: &device,
            queue: &queue,
            paint_gpu: &mut pipe,
            doc: &mut active_doc,
            timeline: &timeline,
            active_anim_frame: 1,
            frame_docs: &mut frame_docs,
            profiler: &mut profiler,
            tex_3d_paint_dirty: &mut tex_3d_paint_dirty,
        };
        recomposite_tiles_with_state(&mut target, None);
        tex_3d_paint_dirty = false;
        profiler.begin_frame();

        // Start and commit an Eraser ToolSession touching tile (0, 0).
        let session = {
            let layer = active_doc.find_layer_mut(active_id).unwrap();
            let LayerKind::Raster(grid) = &mut layer.kind else {
                panic!("expected raster layer");
            };
            let params = tools_engine::ToolParams {
                radius_px: 6.0,
                ..tools_engine::ToolParams::default()
            };
            ToolSession::begin(
                ToolKind::Eraser,
                params,
                [256, 256],
                [0.0, 0.0, 0.0, 1.0],
                active_id.0,
                Vec2::new(10.0, 10.0),
                grid,
            )
        };
        let mut target = RecompositeTarget {
            device: &device,
            queue: &queue,
            paint_gpu: &mut pipe,
            doc: &mut active_doc,
            timeline: &timeline,
            active_anim_frame: 1,
            frame_docs: &mut frame_docs,
            profiler: &mut profiler,
            tex_3d_paint_dirty: &mut tex_3d_paint_dirty,
        };
        let outcome =
            commit_tool_session_and_recomposite(active_id, session, &mut target, &mut history);
        assert!(outcome.stroked);
        assert!(outcome.mutated);
        assert!(tex_3d_paint_dirty);
        assert!(profiler.snapshot().compose_ms > 0.0);

        let coord = TileCoord { x: 0, y: 0 };
        let ghost_id = PaintGpuPipeline::onion_layer_id(0, frame0_layer_id);
        assert!(
            pipe.has_layer_tile(ghost_id, coord),
            "onion ghost tile should stay resident after tool-session commit"
        );
        let composed_px = pipe
            .readback_composed_tile_pixel(&device, &queue, coord, 20, 20)
            .expect("composed tile must exist");
        assert!(
            composed_px[3] > 0.05,
            "onion ghost alpha must remain visible in composed output after tool commit, got {composed_px:?}"
        );
    }

    #[test]
    fn brush_commit_aborts_history_push_on_readback_error() {
        let mut grid = TileGrid::new();
        let coord = TileCoord { x: 0, y: 0 };
        let mut tx = EditTransaction::new("Brush", LayerId(1));
        tx.snapshot(&grid, &[coord]);
        tx.record_touched(&[coord]);
        grid.set_pixel(10, 10, [1.0, 0.2, 0.2, 1.0]);

        let mut history = StudioHistory::default();
        let err = finish_brush_stroke_after_readback(
            tx,
            &grid,
            Err(ReadbackError::BufferMap("device lost".to_string())),
            &mut history,
        )
        .err()
        .expect("readback failure must return error");
        assert!(matches!(err, ReadbackError::BufferMap(_)));
        assert_eq!(history.undo_len(), 0);
    }

    #[test]
    fn switch_tool_mid_session_commits_open_tool_session_and_dispatches_undo() {
        let Some((_gpu_guard, device, queue)) = crate::paint_gpu::tests::create_headless_gpu()
        else {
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
        let active_id = doc.active_layer;
        let timeline = Timeline::new(1, 12.0).unwrap();
        let mut frame_docs = BTreeMap::new();
        let mut history = StudioHistory::default();
        let mut profiler = FrameProfiler::default();
        let mut tex_3d_paint_dirty = false;

        let session = {
            let layer = doc.find_layer_mut(active_id).unwrap();
            let LayerKind::Raster(grid) = &mut layer.kind else {
                panic!("expected raster layer");
            };
            ToolSession::begin(
                ToolKind::BucketFill,
                tools_engine::ToolParams::default(),
                [256, 256],
                [0.2, 0.8, 0.3, 1.0],
                active_id.0,
                Vec2::new(32.0, 32.0),
                grid,
            )
        };

        let mut target = RecompositeTarget {
            device: &device,
            queue: &queue,
            paint_gpu: &mut pipe,
            doc: &mut doc,
            timeline: &timeline,
            active_anim_frame: 0,
            frame_docs: &mut frame_docs,
            profiler: &mut profiler,
            tex_3d_paint_dirty: &mut tex_3d_paint_dirty,
        };
        let outcome =
            commit_tool_session_and_recomposite(active_id, session, &mut target, &mut history);
        assert!(outcome.mutated);
        assert_eq!(history.undo_len(), 1);
        assert!(apply_history_dispatch_on_target(&mut target, &mut history, true).is_some());
        assert_eq!(history.undo_len(), 0);
        assert_eq!(history.redo_len(), 1);
        assert!(target.doc.active_raster_mut().unwrap().tiles().is_empty());
        assert!(apply_history_dispatch_on_target(&mut target, &mut history, false).is_some());
        assert_eq!(history.undo_len(), 1);
        assert!(
            target
                .doc
                .active_raster_mut()
                .unwrap()
                .get_tile(TileCoord { x: 0, y: 0 })
                .is_some()
        );
    }

    fn setup_headless_editor_256() -> Option<(
        std::sync::MutexGuard<'static, ()>,
        wgpu::Device,
        wgpu::Queue,
        PaintGpuPipeline,
        EditorState,
    )> {
        let (guard, device, queue) = crate::paint_gpu::tests::create_headless_gpu()?;
        let mut pipe = PaintGpuPipeline::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            256,
            256,
            256,
            256,
        );
        let mut editor = EditorState::new_in_memory([256, 256]);
        let doc = Document::new(256, 256).unwrap();
        let mut timeline = Timeline::new(4, 12.0).unwrap();
        let tid = timeline.tracks[0].id;
        let _ = timeline.add_cel(tid, 0, 1, Some(doc.active_layer));
        {
            let mut ctx = EditorGpuCtx::headless(&device, &queue, &mut pipe, [256, 256]);
            editor.install_document_state(
                doc,
                timeline,
                0,
                BTreeMap::new(),
                BTreeMap::new(),
                &mut ctx,
            );
        }
        editor.camera = Camera2D {
            pan: [0.0, 0.0],
            zoom: 1.0,
            rotation_rad: 0.0,
        };
        editor.studio.brush.radius_px = 12.0;
        editor.studio.brush.opacity = 1.0;
        editor.studio.brush.flow = 1.0;
        editor.studio.picker.primary = paint_pigment::LinearRgba::from_srgb_u8(230, 40, 25, 255);
        editor.studio.picker.set_bridge_t(0.0);
        Some((guard, device, queue, pipe, editor))
    }

    fn read_active_pixel(doc: &mut Document, x: i32, y: i32) -> [f32; 4] {
        let (coord, lx, ly) = TileGrid::canvas_to_tile(x, y);
        doc.active_raster_mut()
            .and_then(|g| g.get_tile(coord))
            .and_then(|t| t.get_pixel(lx, ly).ok())
            .unwrap_or([0.0; 4])
    }

    #[test]
    fn editor_state_headless_brush_stroke_readback_undo_and_redo_ordering() {
        let Some((_guard, device, queue, mut pipe, mut editor)) = setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx::headless(&device, &queue, &mut pipe, [256, 256]);
        editor.begin_stroke([64.0, 64.0], 1.0, 10, &mut ctx);
        editor.move_stroke([96.0, 64.0], 1.0, 20, &mut ctx);
        editor.end_stroke(&mut ctx);

        assert_eq!(editor.history.undo_len(), 1);
        assert_eq!(editor.history.redo_len(), 0);
        let painted = read_active_pixel(&mut editor.doc, 64, 64);
        assert!(painted[3] > 0.2, "expected readback alpha, got {painted:?}");

        editor.undo(&mut ctx);
        assert_eq!(editor.history.undo_len(), 0);
        assert_eq!(editor.history.redo_len(), 1);
        let after_undo_cpu = read_active_pixel(&mut editor.doc, 64, 64)[3];
        assert!(
            after_undo_cpu < 0.01,
            "undo should clear CPU pixel, got {after_undo_cpu}"
        );
        let composed_undo = ctx
            .paint_gpu
            .readback_composed_tile_pixel(ctx.device, ctx.queue, TileCoord { x: 0, y: 0 }, 64, 64)
            .expect("composed tile present");
        assert!(
            composed_undo[3] < 0.01,
            "undo should re-compose GPU clear, got {composed_undo:?}"
        );

        editor.redo(&mut ctx);
        assert_eq!(editor.history.undo_len(), 1);
        assert_eq!(editor.history.redo_len(), 0);
        let after_redo_cpu = read_active_pixel(&mut editor.doc, 64, 64);
        assert!(
            after_redo_cpu[3] > 0.2,
            "redo must restore CPU pixel, got {after_redo_cpu:?}"
        );
    }

    #[test]
    fn editor_state_headless_cancel_stroke_rolls_back_brush_and_tool_session_pixels() {
        let Some((_guard, device, queue, mut pipe, mut editor)) = setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx::headless(&device, &queue, &mut pipe, [256, 256]);
        // Cancel mid-flight brush stroke leaves zero history and clean pixels.
        editor.begin_stroke([64.0, 64.0], 1.0, 10, &mut ctx);
        editor.move_stroke([80.0, 64.0], 1.0, 20, &mut ctx);
        editor.cancel_stroke(&mut ctx);
        assert!(editor.active_brush.is_none());
        assert_eq!(editor.history.undo_len(), 0);
        let brush_cancelled_cpu = read_active_pixel(&mut editor.doc, 64, 64)[3];
        assert!(
            brush_cancelled_cpu < 0.01,
            "cancelled brush left alpha {brush_cancelled_cpu}"
        );

        // Paint a permanent BucketFill stroke, then start Eraser and cancel it cleanly.
        editor.set_active_tool(ToolKind::BucketFill, &mut ctx);
        editor.begin_stroke([32.0, 32.0], 1.0, 30, &mut ctx);
        editor.end_stroke(&mut ctx);
        assert_eq!(editor.history.undo_len(), 1);

        editor.set_active_tool(ToolKind::Eraser, &mut ctx);
        editor.studio.tool_params.radius_px = 16.0;
        editor.begin_stroke([32.0, 32.0], 1.0, 40, &mut ctx);
        editor.cancel_stroke(&mut ctx);
        assert_eq!(editor.history.undo_len(), 1);
        let restored = read_active_pixel(&mut editor.doc, 32, 32);
        assert!(
            restored[3] > 0.5,
            "cancelled eraser should restore fill alpha, got {restored:?}"
        );
    }

    #[test]
    fn editor_state_headless_set_active_tool_commits_open_brush_before_switching() {
        let Some((_guard, device, queue, mut pipe, mut editor)) = setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx::headless(&device, &queue, &mut pipe, [256, 256]);
        editor.begin_stroke([64.0, 64.0], 1.0, 10, &mut ctx);
        editor.move_stroke([84.0, 64.0], 1.0, 20, &mut ctx);
        assert!(editor.active_brush.is_some());

        editor.set_active_tool(ToolKind::Eraser, &mut ctx);
        assert!(editor.active_brush.is_none());
        assert_eq!(editor.studio.readback().active_tool(), ToolKind::Eraser);
        assert_eq!(editor.history.undo_len(), 1);
        let committed = read_active_pixel(&mut editor.doc, 64, 64);
        assert!(
            committed[3] > 0.2,
            "tool switch must finish readback and commit brush"
        );
    }

    #[test]
    fn editor_state_headless_frame_doc_swap_clears_transient_sessions_and_isolates_history() {
        let Some((_guard, device, queue, mut pipe, mut editor)) = setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx::headless(&device, &queue, &mut pipe, [256, 256]);
        editor.begin_stroke([48.0, 48.0], 1.0, 10, &mut ctx);
        editor.end_stroke(&mut ctx);
        editor.selection = SelectionMask::select_all(256, 256);
        assert_eq!(editor.history.undo_len(), 1);

        editor.switch_anim_frame(1, &mut ctx);
        editor.recomposite_tiles(None, &mut ctx);
        assert_eq!(editor.active_anim_frame, 1);
        assert!(editor.selection.is_empty());
        assert_eq!(editor.history.undo_len(), 0);
        assert!(editor.frame_histories.contains_key(&0));
        assert!(editor.frame_docs.contains_key(&0));
        assert!(editor.doc.active_raster_mut().unwrap().tiles().is_empty());

        // Paint on frame 1 and swap back to frame 0; frame 0 artwork & history return intact.
        editor.begin_stroke([120.0, 120.0], 1.0, 20, &mut ctx);
        editor.end_stroke(&mut ctx);
        assert_eq!(editor.history.undo_len(), 1);

        editor.switch_anim_frame(0, &mut ctx);
        editor.recomposite_tiles(None, &mut ctx);
        assert_eq!(editor.active_anim_frame, 0);
        assert_eq!(editor.history.undo_len(), 1);
        let f0_px = read_active_pixel(&mut editor.doc, 48, 48);
        assert!(f0_px[3] > 0.2);
    }

    #[test]
    fn editor_state_headless_poll_file_dialog_rejects_mismatched_extension() {
        let Some((_guard, device, queue, mut pipe, mut editor)) = setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx::headless(&device, &queue, &mut pipe, [256, 256]);
        editor.pending_dialog = Some(PendingDialog::resolved_for_test(
            DialogKind::OpenSlop,
            Ok(Some(std::path::PathBuf::from("notes.txt"))),
        ));
        assert!(editor.poll_file_dialog(&mut ctx));
        assert!(editor.pending_dialog.is_none());
        let msg = editor
            .studio
            .readback()
            .toast()
            .current()
            .expect("mismatched extension must report status error");
        assert!(msg.contains("Unsupported file type"), "got: {msg}");
    }

    #[test]
    fn editor_state_headless_brush_to_text_to_brush_commits_text_session() {
        let Some((_guard, device, queue, mut pipe, mut editor)) = setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx::headless(&device, &queue, &mut pipe, [256, 256]);
        let mut ime = crate::studio_state::ImeTracker::new();
        assert_eq!(editor.studio.readback().active_tool(), ToolKind::Brush);
        assert!(!editor.is_editing());

        // Switch Brush -> Text via single-source tool switch rule.
        let mut a1 = UiActions {
            set_tool: Some(ToolKind::Text),
            ..Default::default()
        };
        editor.apply_ui_actions(std::mem::take(&mut a1), &mut ctx);
        assert_eq!(editor.studio.readback().active_tool(), ToolKind::Text);
        assert_eq!(ime.sync(editor.is_editing()), None);

        // Place text session inside canvas and type into it.
        assert!(editor.try_begin_text_session([40.0, 40.0], &mut ctx));
        assert!(editor.is_editing());
        assert!(editor.studio.readback().is_editing());
        assert_eq!(ime.sync(editor.is_editing()), Some(true));
        editor.text_insert("Hi", &mut ctx);

        // Switch Text -> Brush via single-source entry point: must commit session & update IME.
        let mut a2 = UiActions {
            set_tool: Some(ToolKind::Brush),
            ..Default::default()
        };
        editor.apply_ui_actions(std::mem::take(&mut a2), &mut ctx);
        assert_eq!(editor.studio.readback().active_tool(), ToolKind::Brush);
        assert!(!editor.is_editing());
        assert!(!editor.studio.readback().is_editing());
        assert_eq!(ime.sync(editor.is_editing()), Some(false));
        assert_eq!(editor.history.undo_len(), 1);
        let active_layer = editor.doc.find_layer(editor.doc.active_layer).unwrap();
        assert_eq!(
            active_layer.text_data.as_ref().map(|t| t.text.as_str()),
            Some("Hi")
        );
    }

    #[test]
    fn editor_state_headless_readback_mirrors_converge_under_clamping_and_status_updates() {
        let Some((_guard, device, queue, mut pipe, mut editor)) = setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx::headless(&device, &queue, &mut pipe, [256, 256]);
        editor.set_active_tool(ToolKind::Text, &mut ctx);
        assert!(editor.try_begin_text_session([32.0, 32.0], &mut ctx));
        editor.text_insert("A", &mut ctx);

        // Queue absurd UI values + UI toast; renderer clamps and converges readback.
        let mut actions = UiActions {
            text_set_size_px: Some(99_999.0),
            text_set_line_height: Some(0.01),
            text_set_letter_spacing_px: Some(-5000.0),
            text_toggle_wrap: true,
            text_set_wrap_width_px: Some(5.0),
            ..Default::default()
        };
        actions.push_toast("UI action toast");
        editor.apply_ui_actions(actions, &mut ctx);

        let rb = editor.studio.readback();
        assert!(rb.is_editing());
        assert_eq!(rb.text_size_px(), 512.0);
        assert_eq!(rb.text_line_height(), 0.1);
        assert_eq!(rb.text_letter_spacing_px(), -512.0);
        assert!(rb.text_wrap_enabled());
        assert_eq!(rb.text_wrap_width_px(), 5.0);
        assert_eq!(rb.toast().current(), Some("UI action toast"));

        // Dismiss toast through UiActions channel.
        let mut dismiss = UiActions::default();
        dismiss.dismiss_toast();
        editor.apply_ui_actions(dismiss, &mut ctx);
        assert_eq!(editor.studio.readback().toast().current(), None);

        // Background suspend commits open text cleanly.
        editor.cancel_or_end_active_input(&mut ctx);
        assert!(!editor.is_editing());
        assert!(!editor.studio.readback().is_editing());
        assert_eq!(editor.history.undo_len(), 1);
    }

    #[test]
    fn editor_state_headless_structural_layer_ops_and_meta_edits_are_undoable() {
        let Some((_guard, device, queue, mut pipe, mut editor)) = setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx::headless(&device, &queue, &mut pipe, [256, 256]);
        let base_id = editor.doc.active_layer;

        // Add a second raster layer and paint on it.
        editor.apply_ui_actions(
            UiActions {
                layer_commands: vec![LayerCommand::AddRasterLayer],
                ..Default::default()
            },
            &mut ctx,
        );
        let l2 = editor.doc.active_layer;
        assert_ne!(l2, base_id);
        assert_eq!(editor.doc.layers.len(), 2);
        assert_eq!(editor.history.undo_len(), 1);

        editor.begin_stroke([12.0, 12.0], 1.0, 10, &mut ctx);
        editor.move_stroke([16.0, 12.0], 1.0, 20, &mut ctx);
        editor.end_stroke(&mut ctx);
        let painted_alpha = read_active_pixel(&mut editor.doc, 12, 12)[3];
        assert!(painted_alpha > 0.2);

        // Metadata mutations: Rename, Clipping, AlphaLock, Visibility, BlendMode, Opacity drag.
        editor.apply_ui_actions(
            UiActions {
                layer_commands: vec![
                    LayerCommand::Rename {
                        id: l2,
                        new_name: "Ink".to_string(),
                    },
                    LayerCommand::ToggleClipping { id: l2 },
                    LayerCommand::ToggleAlphaLock { id: l2 },
                    LayerCommand::ToggleVisible { id: l2 },
                    LayerCommand::SetBlendMode {
                        id: l2,
                        mode: layer_psd::BlendMode::Multiply,
                    },
                    // Preview opacity drag must NOT push until commit=true.
                    LayerCommand::SetOpacity {
                        id: l2,
                        before: 1.0,
                        opacity: 0.65,
                        commit: false,
                    },
                    LayerCommand::SetOpacity {
                        id: l2,
                        before: 1.0,
                        opacity: 0.4,
                        commit: true,
                    },
                ],
                ..Default::default()
            },
            &mut ctx,
        );
        assert_eq!(editor.history.undo_len(), 8);
        {
            let layer = editor.doc.find_layer(l2).unwrap();
            assert_eq!(layer.name, "Ink");
            assert!(layer.clipping_mask);
            assert!(layer.alpha_lock);
            assert!(!layer.visible);
            assert_eq!(layer.blend_mode, layer_psd::BlendMode::Multiply);
            assert!((layer.opacity - 0.4).abs() < 1e-6);
        }

        // Delete Ink layer -> 9 steps in history.
        editor.apply_ui_actions(
            UiActions {
                layer_commands: vec![LayerCommand::DeleteLayer { id: l2 }],
                ..Default::default()
            },
            &mut ctx,
        );
        assert_eq!(editor.doc.layers.len(), 1);
        assert_eq!(editor.history.undo_len(), 9);

        // Cannot delete last remaining layer; no empty history entry pushed.
        editor.apply_ui_actions(
            UiActions {
                layer_commands: vec![LayerCommand::DeleteLayer { id: base_id }],
                ..Default::default()
            },
            &mut ctx,
        );
        assert_eq!(editor.doc.layers.len(), 1);
        assert_eq!(editor.history.undo_len(), 9);

        // Undo DeleteLayer: Ink returns with exact painted pixel AND metadata!
        editor.undo(&mut ctx);
        assert_eq!(editor.doc.layers.len(), 2);
        let restored = editor.doc.find_layer(l2).unwrap();
        assert_eq!(restored.name, "Ink");
        assert!(restored.clipping_mask);
        assert!((restored.opacity - 0.4).abs() < 1e-6);
        assert!(read_active_pixel(&mut editor.doc, 12, 12)[3] > 0.2);

        // Undo Opacity, BlendMode, Visibility, AlphaLock, Clipping, Rename, Stroke, AddRasterLayer.
        for _ in 0..8 {
            editor.undo(&mut ctx);
        }
        assert_eq!(editor.doc.layers.len(), 1);
        assert_eq!(editor.doc.active_layer, base_id);
        assert_eq!(editor.history.undo_len(), 0);
        assert_eq!(editor.history.redo_len(), 9);

        // Redo 8 steps restores Ink cleanly with its painted stroke!
        for _ in 0..8 {
            editor.redo(&mut ctx);
        }
        let redone = editor.doc.find_layer(l2).unwrap();
        assert_eq!(redone.name, "Ink");
        assert!((read_active_pixel(&mut editor.doc, 12, 12)[3] - painted_alpha).abs() < 1e-4);
        editor.redo(&mut ctx);
        assert_eq!(editor.doc.layers.len(), 1);
    }

    #[test]
    fn editor_state_headless_layer_reorder_grouping_and_interleaved_strokes_undo_chronologically() {
        let Some((_guard, device, queue, mut pipe, mut editor)) = setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx::headless(&device, &queue, &mut pipe, [256, 256]);
        let l1 = editor.doc.active_layer;

        // Step 1: add raster layer l2.
        editor.apply_ui_actions(
            UiActions {
                layer_commands: vec![LayerCommand::AddRasterLayer],
                ..Default::default()
            },
            &mut ctx,
        );
        let l2 = editor.doc.active_layer;

        // Step 2: paint stroke onto l2.
        editor.begin_stroke([40.0, 40.0], 0.8, 100, &mut ctx);
        editor.move_stroke([48.0, 40.0], 0.8, 120, &mut ctx);
        editor.end_stroke(&mut ctx);
        assert_eq!(editor.history.undo_len(), 2);
        let px_after_stroke = read_active_pixel(&mut editor.doc, 40, 40);
        assert!(px_after_stroke[3] > 0.1);

        // Step 3: group l2 onto l1.
        editor.apply_ui_actions(
            UiActions {
                layer_commands: vec![LayerCommand::GroupOnto {
                    source: l2,
                    target: l1,
                }],
                ..Default::default()
            },
            &mut ctx,
        );
        assert_eq!(editor.doc.layers.len(), 1);
        assert!(matches!(editor.doc.layers[0].kind, LayerKind::Group { .. }));
        assert_eq!(editor.history.undo_len(), 3);

        // Undo Step 3 (GroupOnto) -> unwraps [l1, l2] and keeps stroke pixels on l2!
        editor.undo(&mut ctx);
        assert_eq!(editor.doc.layers.len(), 2);
        assert_eq!(editor.doc.active_layer, l2);
        let px_after_ungroup = read_active_pixel(&mut editor.doc, 40, 40);
        assert!((px_after_ungroup[3] - px_after_stroke[3]).abs() < 1e-4);

        // Undo Step 2 (Stroke) -> clears stroke pixels on l2 while keeping l2 present!
        editor.undo(&mut ctx);
        assert_eq!(editor.doc.layers.len(), 2);
        assert!(read_active_pixel(&mut editor.doc, 40, 40)[3] < 1e-4);

        // Redo Stroke + GroupOnto -> re-applies pixels and wraps back into group!
        editor.redo(&mut ctx);
        editor.redo(&mut ctx);
        assert_eq!(editor.doc.layers.len(), 1);
        editor.doc.active_layer = l2;
        assert!(read_active_pixel(&mut editor.doc, 40, 40)[3] > 0.1);
    }

    #[test]
    fn apply_brush_preset_commits_active_text_session() {
        let Some((_gpu_guard, device, queue, mut paint_gpu, mut editor)) =
            setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx {
            device: &device,
            queue: &queue,
            paint_gpu: &mut paint_gpu,
            ref_3d_gpu: None,
            viewport: [256, 256],
        };
        editor.set_active_tool(ToolKind::Text, &mut ctx);
        editor.try_begin_text_session([64.0, 64.0], &mut ctx);
        editor.text_insert("Hi", &mut ctx);
        assert!(editor.text_session.is_some());

        editor.apply_brush_preset(0, &mut ctx);
        assert!(editor.text_session.is_none());
        assert_eq!(editor.studio.readback().active_tool(), ToolKind::Brush);
        assert!(editor.history.undo_len() >= 1);
    }

    #[test]
    fn collab_ownership_guard_and_remote_tile_delta_isolation() {
        let Some((_gpu_guard, device, queue, mut paint_gpu, mut editor)) =
            setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx {
            device: &device,
            queue: &queue,
            paint_gpu: &mut paint_gpu,
            ref_3d_gpu: None,
            viewport: [256, 256],
        };
        let host_layer = editor.doc.active_layer;
        let guest_layer = editor.doc.add_raster_layer("Guest");

        editor.collab.status = crate::collab::CollabStatus::Connected;
        editor.collab.room_code = Some(collab_proto::RoomCode([0xAA, 0xBB, 0xCC]));
        editor.collab.self_peer_id = Some(collab_proto::PeerId(2));
        editor.collab.role = Some(collab_proto::CollabRole::Guest);
        editor
            .collab
            .ownership
            .assign(host_layer.0, collab_proto::PeerId(1));
        editor
            .collab
            .ownership
            .assign(guest_layer.0, collab_proto::PeerId(2));

        assert!(!editor.collab.can_edit_layer(host_layer));
        assert!(editor.collab.can_edit_layer(guest_layer));

        // Remote TileDelta updates host_layer without pushing to guest's local UndoStack.
        let mut src_grid = TileGrid::new();
        src_grid.set_pixel(10, 12, [0.9, 0.2, 0.1, 1.0]);
        let patch = collab_proto::encode_tile_patch(
            TileCoord { x: 0, y: 0 },
            src_grid.get_tile(TileCoord { x: 0, y: 0 }),
        )
        .unwrap();
        editor.apply_remote_collab_op(
            &collab_proto::CollabOp::TileDelta {
                frame: 0,
                layer_id: host_layer.0,
                patches: vec![patch],
            },
            &mut ctx,
        );
        assert_eq!(editor.history.undo_len(), 0);
        let LayerKind::Raster(host_grid) = &editor.doc.find_layer(host_layer).unwrap().kind else {
            panic!("expected raster layer");
        };
        let px = host_grid
            .get_tile(TileCoord { x: 0, y: 0 })
            .unwrap()
            .get_pixel(10, 12)
            .unwrap();
        assert!((px[0] - 0.9).abs() < 0.01 && (px[3] - 1.0).abs() < 0.01);
    }

    #[test]
    fn guest_add_layer_is_partitioned_and_merge_down_into_host_is_blocked() {
        let Some((_gpu_guard, device, queue, mut paint_gpu, mut editor)) =
            setup_headless_editor_256()
        else {
            return;
        };
        let mut ctx = EditorGpuCtx {
            device: &device,
            queue: &queue,
            paint_gpu: &mut paint_gpu,
            ref_3d_gpu: None,
            viewport: [256, 256],
        };
        let host_layer = editor.doc.active_layer;
        editor.collab.status = crate::collab::CollabStatus::Connected;
        editor.collab.room_code = Some(collab_proto::RoomCode([0x11, 0x22, 0x33]));
        editor.collab.self_peer_id = Some(collab_proto::PeerId(2));
        editor.collab.role = Some(collab_proto::CollabRole::Guest);
        editor
            .collab
            .ownership
            .assign(host_layer.0, collab_proto::PeerId(1));

        assert!(editor.apply_layer_command(LayerCommand::AddRasterLayer, &mut ctx));
        let guest_layer = editor.doc.active_layer;
        assert_eq!(guest_layer.0 >> 32, 2);
        assert!(editor.collab.can_edit_layer(guest_layer));

        // Guest cannot merge their own layer down into the host-owned layer directly below.
        assert!(!editor.apply_layer_command(LayerCommand::MergeDown { id: guest_layer }, &mut ctx));

        // Remote MergeDown preserves the exact merged_id.
        let extra = editor.doc.add_raster_layer("Extra");
        let merged_id = collab_proto::alloc_peer_layer_id(collab_proto::PeerId(1), 77);
        editor.apply_remote_collab_op(
            &collab_proto::CollabOp::Layer {
                frame: 0,
                cmd: collab_proto::CollabLayerCmd::MergeDown {
                    id: extra.0,
                    merged_id: merged_id.0,
                },
            },
            &mut ctx,
        );
        assert!(editor.doc.find_layer(merged_id).is_some());
    }

    #[test]
    fn chunk_tile_patches_splits_by_bytes_and_count_and_keeps_oversized_single_patch() {
        let mk = |x: i32, len: usize| collab_proto::TilePatchWire {
            coord: TileCoord { x, y: 0 },
            kind: 1,
            deflated_payload: vec![0u8; len],
        };
        let patches = vec![mk(0, 100), mk(1, 100), mk(2, 500), mk(3, 50), mk(4, 50)];
        let chunks = chunk_tile_patches(patches, 260, 2);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), 2);
        assert_eq!(chunks[1].len(), 1);
        assert_eq!(chunks[1][0].deflated_payload.len(), 500);
        assert_eq!(chunks[2].len(), 2);

        let by_count = chunk_tile_patches(vec![mk(0, 4), mk(1, 4), mk(2, 4)], 1024, 2);
        assert_eq!(by_count.len(), 2);
        assert_eq!(by_count[0].len(), 2);
        assert_eq!(by_count[1].len(), 1);
    }
}
