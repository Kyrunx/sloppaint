//! Window-free canvas editor state: document layers, timeline, history,
//! active brush/tool/text/transform sessions, and GPU-delegated editing ops.
//!
//! Separated from [`crate::gpu_shell::GpuShell`] and `Renderer` so editing
//! invariants (undo/redo ordering, stroke cancellation, readback error safety,
//! frame-doc swaps) can be constructed and verified cleanly in headless GPU tests.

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
const DEFAULT_TEXT_FONT_BYTES: &[u8] = include_bytes!("fonts/DejaVuSans.ttf");

fn default_brush_library_path() -> Option<std::path::PathBuf> {
    if let Some(dir) = crate::mobile_stubs::internal_config_dir() {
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

fn default_recent_slop_path() -> Option<std::path::PathBuf> {
    default_brush_library_path().and_then(|p| p.parent().map(|d| d.join("recent_slop.txt")))
}

fn load_recent_slop_files() -> Vec<String> {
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

fn save_recent_slop_files(paths: &[String]) {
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

fn default_recent_3dslop_path() -> Option<std::path::PathBuf> {
    default_brush_library_path().and_then(|p| p.parent().map(|d| d.join("recent_3dslop.txt")))
}

fn load_recent_3dslop_files() -> Vec<String> {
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

fn save_recent_3dslop_files(paths: &[String]) {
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

fn default_palettes_path() -> Option<std::path::PathBuf> {
    default_brush_library_path().and_then(|p| p.parent().map(|d| d.join("palettes.sloppal")))
}

fn load_palettes_from_disk() -> Vec<ColorPalette> {
    let Some(path) = default_palettes_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    decode_palettes_file(&text)
}

fn save_palettes_to_disk(palettes: &[ColorPalette]) {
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

fn default_workspace_layout_path() -> Option<std::path::PathBuf> {
    default_brush_library_path().and_then(|p| p.parent().map(|d| d.join("workspace.slopws")))
}

fn load_workspace_layout_into(studio: &mut StudioState) -> String {
    if let Some(path) = default_workspace_layout_path()
        && let Ok(text) = std::fs::read_to_string(path)
    {
        apply_workspace_layout(studio, &text);
    }
    encode_workspace_layout(studio)
}

fn save_workspace_layout_str(encoded: &str) {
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

fn default_autosave_slop_path() -> std::path::PathBuf {
    if let Some(dir) = crate::mobile_stubs::preferred_app_data_dir() {
        return dir.join("autosave.slop");
    }
    if let Some(dir) =
        default_brush_library_path().and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        return dir.join("autosave.slop");
    }
    std::path::PathBuf::from("autosave.slop")
}

fn default_session_flag_path(autosave_path: &std::path::Path) -> std::path::PathBuf {
    autosave_path.with_file_name("active_session.flag")
}

fn write_slop_project_atomic(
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

fn can_draw_at_canvas_pos(doc_size: [u32; 2], canvas_pos: Vec2, tool: ToolKind) -> bool {
    if matches!(tool, ToolKind::Transform) {
        return true;
    }
    let w = doc_size[0] as f32;
    let h = doc_size[1] as f32;
    canvas_pos.x >= 0.0 && canvas_pos.y >= 0.0 && canvas_pos.x < w && canvas_pos.y < h
}

struct DecodedImageRgba {
    width: u32,
    height: u32,
    linear: Vec<[f32; 4]>,
    srgb: Vec<u8>,
}

fn write_linear_image_centered(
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

fn decode_image_file_rgba(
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

struct ActiveBrushStroke {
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
struct SelectDrag {
    start: Vec2,
    curr: Vec2,
    points: Vec<Vec2>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransformHandle {
    Corner(usize),
    Edge(usize),
    Rotate,
    Move,
}

#[derive(Clone, Debug)]
struct TransformDrag {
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

fn compute_transform_rotate_handle_screen(corners_s: [[f32; 2]; 4], ppp: f32) -> [f32; 2] {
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

fn hit_test_transform_handle(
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

fn clamp_nonzero_scale(raw: f32, fallback_sign_ref: f32) -> f32 {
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

fn begin_transform_drag(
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

fn update_transform_drag(drag: &mut TransformDrag, ft: &mut FloatingTransform, canvas_pos: Vec2) {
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
        if let Some(app_dir) = crate::mobile_stubs::preferred_app_data_dir() {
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

    fn ensure_default_text_rasterizer(&mut self) {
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

    fn restore_discarded_text_session(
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

    fn raster_grid_mut(&mut self, id: LayerId) -> Option<&mut TileGrid> {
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

    fn apply_text_spec_change(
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

    /// Begins a tool interaction at `screen_pos`.
    pub fn begin_stroke(
        &mut self,
        screen_pos: [f32; 2],
        pressure: f32,
        timestamp_ms: u64,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        self.begin_stroke_with_tilt(screen_pos, pressure, [0.0, 0.0], timestamp_ms, ctx);
    }

    /// Returns `true` when painting directly onto the 3D mesh surface (`.3dslop` mode in 3D view).
    #[must_use]
    pub fn is_3d_paint_viewport_active(&self) -> bool {
        self.studio.studio_mode == StudioMode::TexturePaint3D && !self.studio.tex_paint_show_uv_2d
    }

    /// Orbits or pans the 3D viewport camera (`pan = false` -> orbit, `pan = true` -> screen pan).
    pub fn orbit_or_pan_3d(&mut self, dx: f32, dy: f32, pan: bool) {
        if self.is_modal_open() || !self.is_3d_paint_viewport_active() {
            return;
        }
        if pan {
            self.studio.camera_3d.pan_screen(dx, dy);
        } else {
            self.studio.camera_3d.orbit_by(dx, dy);
        }
    }

    /// Zooms the 3D texture-painting camera by multiplicative factor.
    pub fn zoom_3d(&mut self, factor: f32) {
        if self.is_modal_open() || !self.is_3d_paint_viewport_active() {
            return;
        }
        self.studio.camera_3d.zoom_by(factor);
    }

    fn resolve_canvas_pos(&self, screen_pos: [f32; 2], ctx: &EditorGpuCtx<'_>) -> Option<Vec2> {
        if self.is_3d_paint_viewport_active() {
            let hit = self.mesh_3d.raycast_screen_to_uv(
                screen_pos,
                [ctx.viewport[0].max(1) as f32, ctx.viewport[1].max(1) as f32],
                &self.studio.camera_3d,
            )?;
            let [doc_w, doc_h] = self.studio.readback().document_size();
            let u = hit.uv[0].rem_euclid(1.0);
            let v = 1.0 - hit.uv[1].rem_euclid(1.0);
            Some(Vec2::new(
                (u * doc_w as f32).clamp(0.0, (doc_w.saturating_sub(1)) as f32),
                (v * doc_h as f32).clamp(0.0, (doc_h.saturating_sub(1)) as f32),
            ))
        } else {
            Some(self.camera.screen_to_canvas(screen_pos[0], screen_pos[1]))
        }
    }

    /// Begins a stylus/touch interaction supplying normalized tilt axes (`[-1.0, 1.0]`).
    pub fn begin_stroke_with_tilt(
        &mut self,
        screen_pos: [f32; 2],
        pressure: f32,
        tilt: [f32; 2],
        timestamp_ms: u64,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        if self.is_modal_open() {
            return;
        }
        self.cursor_screen_pos = Some(screen_pos);
        let Some(canvas_pos) = self.resolve_canvas_pos(screen_pos, ctx) else {
            self.last_3d_uv_pos = None;
            return;
        };
        if self.is_3d_paint_viewport_active() {
            self.last_3d_uv_pos = Some(canvas_pos);
        }
        if !can_draw_at_canvas_pos(
            self.studio.readback().document_size(),
            canvas_pos,
            self.studio.readback().active_tool(),
        ) {
            return;
        }
        let active_tool = self.studio.readback().active_tool();
        if self.collab.is_connected() {
            self.collab.send_presence(
                [canvas_pos.x, canvas_pos.y],
                self.active_anim_frame,
                tool_kind_to_wire(active_tool),
                self.doc.active_layer.0,
            );
            if active_tool != ToolKind::Select
                && active_tool != ToolKind::Eyedropper
                && !self.collab.can_edit_layer(self.doc.active_layer)
            {
                self.set_status(
                    "Layer is owned by another artist — select one of your layers".to_string(),
                );
                return;
            }
        }
        self.snap_lock = SnapStrokeLock {
            anchor: Some(canvas_pos),
            locked_dir: None,
        };

        if self.studio.readback().active_tool() == ToolKind::Select {
            self.select_drag = Some(SelectDrag {
                start: canvas_pos,
                curr: canvas_pos,
                points: vec![canvas_pos],
            });
            return;
        }

        if self.studio.readback().active_tool() == ToolKind::Transform {
            if self.floating_transform.is_none() {
                self.begin_transform_session();
            }
            if let Some((_, ft)) = &self.floating_transform {
                self.transform_drag = Some(begin_transform_drag(
                    ft,
                    &self.camera,
                    screen_pos,
                    canvas_pos,
                    self.last_ppp,
                ));
            }
            return;
        }

        let active_id = self.doc.active_layer;
        let Some(layer) = self.doc.find_layer(active_id) else {
            return;
        };
        if !matches!(layer.kind, LayerKind::Raster(_)) || !layer.visible {
            self.set_status("Select a visible raster layer to use this tool.".to_string());
            return;
        }
        let alpha_lock = layer.alpha_lock;

        if self.studio.readback().active_tool() == ToolKind::Brush {
            let picked = self.studio.picker.picked_color();
            let mut reservoir = BrushReservoir::new();
            reservoir.load([picked.r, picked.g, picked.b, picked.a], 1.0);
            let clamped_pressure = pressure.clamp(0.05, 1.0);
            let mut engine = StrokeEngine::new();
            engine.push_point(StylusPoint {
                pos: canvas_pos,
                pressure: clamped_pressure,
                tilt: Vec2::new(tilt[0], tilt[1]),
                timestamp_ms,
            });
            let canvas_per_screen_px = if self.is_3d_paint_viewport_active() {
                1.0
            } else {
                1.0 / self.camera.zoom.max(0.05)
            };
            let stabilizer = StrokeStabilizer::new(
                canvas_pos,
                self.studio.brush_dynamics.smoothing_mode,
                self.studio.brush_dynamics.stabilization,
                canvas_per_screen_px,
            );
            self.active_brush = Some(ActiveBrushStroke {
                alpha_lock,
                engine,
                reservoir,
                stabilizer,
                last_pressure: clamped_pressure,
                last_tilt: tilt,
                last_timestamp_ms: timestamp_ms,
                expansion: {
                    let mut st = DabExpansionState::new(
                        (timestamp_ms as u32)
                            ^ (self.studio.readback().total_strokes() as u32)
                                .wrapping_mul(2_654_435_761),
                    );
                    st.tilt = tilt;
                    st
                },
                tx: EditTransaction::new("Brush", active_id),
            });
            self.flush_stroke_dabs(false, ctx);
            return;
        }

        // All other `tools_engine` tools (Eraser, Smudge, Blur, Liquify, LassoFill, Eyedropper, BucketFill).
        let picked = self.studio.picker.picked_color();
        let mut params = self.studio.tool_params;
        params.alpha_lock = alpha_lock;
        let doc_size = self.studio.readback().document_size();
        let tool = self.studio.readback().active_tool();

        if let Some(layer) = self.doc.find_layer_mut(active_id)
            && let LayerKind::Raster(grid) = &mut layer.kind
        {
            let session = ToolSession::begin(
                tool,
                params,
                doc_size,
                [picked.r, picked.g, picked.b, picked.a],
                active_id.0,
                canvas_pos,
                grid,
            );
            let touched: Vec<TileCoord> = grid.dirty_tiles();
            self.active_tool_session = Some((active_id, session));
            if !touched.is_empty() {
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
    }

    /// Advances an active tool drag at `screen_pos`.
    pub fn move_stroke(
        &mut self,
        screen_pos: [f32; 2],
        pressure: f32,
        timestamp_ms: u64,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        self.move_stroke_with_tilt(screen_pos, pressure, [0.0, 0.0], timestamp_ms, ctx);
    }

    /// Advances an active stylus/touch drag supplying normalized tilt axes.
    pub fn move_stroke_with_tilt(
        &mut self,
        screen_pos: [f32; 2],
        pressure: f32,
        tilt: [f32; 2],
        timestamp_ms: u64,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        if self.is_modal_open() {
            return;
        }
        self.cursor_screen_pos = Some(screen_pos);
        let Some(canvas_pos) = self.resolve_canvas_pos(screen_pos, ctx) else {
            if self.is_3d_paint_viewport_active()
                && (self.active_brush.is_some() || self.active_tool_session.is_some())
            {
                self.end_stroke(ctx);
            }
            self.last_3d_uv_pos = None;
            return;
        };
        if self.is_3d_paint_viewport_active() {
            let seam_jump = (self.studio.readback().document_size()[0]
                .max(self.studio.readback().document_size()[1])
                as f32
                * 0.22)
                .max(48.0);
            if let Some(prev_uv) = self.last_3d_uv_pos
                && prev_uv.distance(canvas_pos) > seam_jump
            {
                if self.active_brush.is_some() || self.active_tool_session.is_some() {
                    self.end_stroke(ctx);
                }
                self.last_3d_uv_pos = Some(canvas_pos);
                self.begin_stroke_with_tilt(screen_pos, pressure, tilt, timestamp_ms, ctx);
                return;
            }
            if self.active_brush.is_none() && self.active_tool_session.is_none() {
                self.last_3d_uv_pos = Some(canvas_pos);
                self.begin_stroke_with_tilt(screen_pos, pressure, tilt, timestamp_ms, ctx);
                return;
            }
            self.last_3d_uv_pos = Some(canvas_pos);
        }

        if self.collab.is_connected() {
            self.collab.send_presence(
                [canvas_pos.x, canvas_pos.y],
                self.active_anim_frame,
                tool_kind_to_wire(self.studio.readback().active_tool()),
                self.doc.active_layer.0,
            );
        }

        if let Some(drag) = &mut self.select_drag {
            drag.curr = canvas_pos;
            if drag
                .points
                .last()
                .is_none_or(|p| p.distance_squared(canvas_pos) >= 4.0)
            {
                drag.points.push(canvas_pos);
            }
            return;
        }

        if let (Some(drag), Some((_layer_id, ft))) =
            (&mut self.transform_drag, &mut self.floating_transform)
        {
            update_transform_drag(drag, ft, canvas_pos);
            self.transform_preview_dirty = true;
            return;
        }

        if let Some(stroke) = &mut self.active_brush {
            let anchor = self.snap_lock.anchor.unwrap_or(stroke.stabilizer.anchor());
            let snapped =
                self.studio
                    .ruler
                    .snap_stroke_point(anchor, canvas_pos, &mut self.snap_lock);
            let clamped_pressure = pressure.clamp(0.05, 1.0);
            stroke.last_pressure = clamped_pressure;
            stroke.last_tilt = tilt;
            stroke.last_timestamp_ms = timestamp_ms;
            stroke.expansion.tilt = tilt;
            let stabilized_pts = stroke.stabilizer.update(snapped);
            if stabilized_pts.is_empty() {
                return;
            }
            for pos in stabilized_pts {
                stroke.engine.push_point(StylusPoint {
                    pos,
                    pressure: clamped_pressure,
                    tilt: Vec2::new(tilt[0], tilt[1]),
                    timestamp_ms,
                });
            }
            // Coalesce high-frequency touch/stylus move events into one GPU submit per frame.
            self.brush_flush_pending = true;
            return;
        }

        if self.active_tool_session.is_some() {
            let anchor = self.snap_lock.anchor.unwrap_or(canvas_pos);
            let target_pos =
                self.studio
                    .ruler
                    .snap_stroke_point(anchor, canvas_pos, &mut self.snap_lock);
            let push = match self.studio.readback().active_tool() {
                ToolKind::LassoFill => self
                    .pending_tool_points
                    .last()
                    .is_none_or(|p| p.distance_squared(target_pos) >= 9.0),
                _ => self
                    .pending_tool_points
                    .last()
                    .is_none_or(|p| p.distance_squared(target_pos) >= 6.25),
            };
            if push {
                self.pending_tool_points.push(target_pos);
            }
        }
    }

    /// Coalesces and executes queued high-frequency drag updates once per frame.
    pub fn flush_pending_interactive_work(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if self.brush_flush_pending {
            self.brush_flush_pending = false;
            self.flush_stroke_dabs(false, ctx);
        }
        if !self.pending_tool_points.is_empty() {
            let points = std::mem::take(&mut self.pending_tool_points);
            if let Some((layer_id, session)) = &mut self.active_tool_session {
                let mut touched_set = HashSet::new();
                if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                    && let LayerKind::Raster(grid) = &mut layer.kind
                {
                    for pt in points {
                        for c in session.move_to(pt, grid) {
                            touched_set.insert(c);
                        }
                    }
                }
                if !touched_set.is_empty() {
                    let touched: Vec<TileCoord> = touched_set.into_iter().collect();
                    self.recomposite_tiles(Some(&touched), ctx);
                }
            }
        }

        if self.transform_preview_dirty {
            self.transform_preview_dirty = false;
            if let Some((layer_id, ft)) = &mut self.floating_transform {
                let touched = if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                    && let LayerKind::Raster(grid) = &mut layer.kind
                {
                    ft.preview_into(grid)
                } else {
                    Vec::new()
                };
                if !touched.is_empty() {
                    self.recomposite_tiles(Some(&touched), ctx);
                }
            }
        }
    }

    /// Finishes the active stroke/tool/selection drag and commits undo history.
    pub fn end_stroke(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.flush_pending_interactive_work(ctx);

        if let Some(drag) = self.select_drag.take() {
            self.commit_select_drag(drag);
            return;
        }

        if self.transform_drag.take().is_some() {
            return;
        }

        if let Some(stroke) = &mut self.active_brush {
            self.brush_flush_pending = false;
            let tail = stroke.stabilizer.finish();
            let pressure = stroke.last_pressure;
            let tilt = stroke.last_tilt;
            let ts = stroke.last_timestamp_ms;
            for pos in tail {
                stroke.engine.push_point(StylusPoint {
                    pos,
                    pressure,
                    tilt: Vec2::new(tilt[0], tilt[1]),
                    timestamp_ms: ts,
                });
            }
            self.flush_stroke_dabs(true, ctx);
            if let Some(stroke) = self.active_brush.take() {
                let stroke_layer = stroke.tx.layer_id;
                let stroke_coords: Vec<TileCoord> =
                    stroke.tx.touched_tiles.iter().copied().collect();
                let mut target = recomposite_target!(self, ctx);
                match commit_brush_stroke_on_target(stroke, &mut target, &mut self.history) {
                    Ok(side) => {
                        if side.stroked {
                            self.studio.readback_mut().bump_total_strokes();
                        }
                        if side.mutated {
                            self.autosave_dirty = true;
                            self.broadcast_layer_tiles(stroke_layer, &stroke_coords);
                            self.maybe_capture_timelapse();
                        }
                    }
                    Err(err) => {
                        self.set_status(format!("Brush readback failed (undo skipped): {err}"));
                    }
                }
            }
            return;
        }

        if let Some((layer_id, session)) = self.active_tool_session.take() {
            let mut target = recomposite_target!(self, ctx);
            let outcome = commit_tool_session_and_recomposite(
                layer_id,
                session,
                &mut target,
                &mut self.history,
            );
            if let Some(picked) = outcome.picked_color {
                self.studio.picker.primary = picked;
                self.studio.picker.set_bridge_t(0.0);
                self.set_status("Picked color into Primary swatch.".to_string());
            }
            if outcome.stroked {
                self.studio.readback_mut().bump_total_strokes();
            }
            if outcome.mutated {
                self.autosave_dirty = true;
                self.broadcast_layer_tiles(layer_id, &outcome.touched_tiles);
                self.maybe_capture_timelapse();
            }
        }
    }

    fn commit_select_drag(&mut self, drag: SelectDrag) {
        let opts = self.studio.select_options;
        let mut new_mask = match opts.shape {
            SelectShape::Rect => SelectionMask::from_rect(drag.start, drag.curr),
            SelectShape::Ellipse => {
                SelectionMask::from_ellipse(drag.start, drag.curr, opts.anti_alias)
            }
            SelectShape::Lasso => SelectionMask::from_polygon(&drag.points, opts.anti_alias),
            SelectShape::MagicWand => {
                let seed = (drag.curr.x.floor() as i32, drag.curr.y.floor() as i32);
                if let Some(layer) = self.doc.find_layer(self.doc.active_layer)
                    && let LayerKind::Raster(grid) = &layer.kind
                {
                    SelectionMask::from_magic_wand(
                        grid,
                        seed,
                        self.doc.width,
                        self.doc.height,
                        opts.wand_tolerance,
                    )
                } else {
                    SelectionMask::empty()
                }
            }
        };
        if opts.feather_px > 0.0 {
            new_mask.feather(opts.feather_px);
        }
        self.selection.combine(&new_mask, opts.op);
    }

    fn flush_stroke_dabs(&mut self, include_tail: bool, ctx: &mut EditorGpuCtx<'_>) {
        let dab_t0 = Instant::now();
        let Some(stroke) = &mut self.active_brush else {
            return;
        };
        let params = &self.studio.brush;
        let dyn_cfg = dab_dynamics_from_brush(&self.studio.brush_dynamics);
        let dyn_render = &self.studio.brush_dynamics;
        let secondary = self.studio.picker.secondary;
        let layer_id = stroke.tx.layer_id;
        let alpha_lock = stroke.alpha_lock;

        let expanded = {
            let grid_ref = self.doc.find_layer(layer_id).and_then(|l| match &l.kind {
                LayerKind::Raster(g) => Some(g),
                LayerKind::Group { .. } | LayerKind::Adjustment(_) => None,
            });
            expand_dabs(
                &stroke.engine,
                params,
                &dyn_cfg,
                &mut stroke.reservoir,
                [secondary.r, secondary.g, secondary.b],
                grid_ref,
                include_tail,
                &mut stroke.expansion,
                |pos| self.studio.ruler.transform_symmetry_points(pos),
            )
        };
        if expanded.dabs.is_empty() {
            return;
        }

        // Snapshot pre-stroke tiles in HistoryBuilder before GPU writes/readback.
        let candidate_tiles = TileGrid::touched_tiles(&expanded.dabs);
        let render_opts = DabRenderOptions {
            alpha_lock,
            anti_alias: dyn_render.anti_alias,
            grain_moving: dyn_render.grain_moving,
            grain_invert: dyn_render.grain_invert,
            grain_scale: dyn_render.grain_scale,
            grain_depth: dyn_render.grain_depth,
            grain_contrast: dyn_render.grain_contrast,
            wet_edges: dyn_render.wet_edges,
        };
        let touched = if let Some(layer) = self.doc.find_layer_mut(layer_id)
            && let LayerKind::Raster(grid) = &mut layer.kind
        {
            stroke.tx.snapshot(grid, &candidate_tiles);
            ctx.paint_gpu.dispatch_dabs_on_layer_full(
                ctx.device,
                ctx.queue,
                grid,
                layer_id,
                render_opts,
                &expanded.shapes,
                &expanded.dabs,
            )
        } else {
            Vec::new()
        };

        stroke.tx.record_touched(&touched);
        self.profiler
            .add_dab_ms(dab_t0.elapsed().as_secs_f32() * 1000.0);
        if !touched.is_empty() {
            self.recomposite_tiles(Some(&touched), ctx);
        }
    }

    /// Cancels an in-progress tentative touch stroke cleanly (e.g. when multi-finger gesture starts).
    ///
    /// Pixels already applied by an aborted session (BucketFill paints at pointer-down;
    /// Eraser/Smudge/Blur/Liquify dabs during moves; brush dabs) are rolled back
    /// directly so the `UndoStack` stays untouched — a cancelled stroke leaves no
    /// history entry and no painted residue.
    pub fn cancel_stroke(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.select_drag = None;
        self.transform_drag = None;
        self.pending_tool_points.clear();
        self.brush_flush_pending = false;
        if let Some((layer_id, session)) = self.active_tool_session.take()
            // LassoFill only mutates the grid inside `end()` and Eyedropper/Select/
            // Transform never mutate, so dropping those sessions needs no rollback.
            && !matches!(
                session.tool,
                ToolKind::LassoFill | ToolKind::Eyedropper | ToolKind::Select | ToolKind::Transform
            )
            && let Some(grid) = self.raster_grid_mut(layer_id)
        {
            let commit = session.end(grid);
            if let Some(entry) = commit.history_entry {
                let touched = tools_engine::HistoryStack::apply_entry(grid, &entry, true);
                let mut target = recomposite_target!(self, ctx);
                recomposite_touched_on_target(&mut target, &touched);
            }
        }
        if let Some(stroke) = self.active_brush.take() {
            let mut target = recomposite_target!(self, ctx);
            stroke.tx.cancel_on_target(&mut target);
        }
    }

    /// Undoes the latest canvas edit (`Ctrl+Z`).
    pub fn undo(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if self.floating_transform.is_some() {
            self.cancel_transform_session(ctx);
            return;
        }
        let active_id = self.doc.active_layer;
        let mut target = recomposite_target!(self, ctx);
        if let Some(outcome) =
            apply_history_dispatch_on_target(&mut target, &mut self.history, true)
        {
            self.autosave_dirty = true;
            if !outcome.recomposite_all {
                self.broadcast_layer_tiles(active_id, &outcome.touched_tiles);
            }
            self.maybe_capture_timelapse();
        }
    }

    /// Redoes the latest undone edit (`Ctrl+Y`).
    pub fn redo(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let active_id = self.doc.active_layer;
        let mut target = recomposite_target!(self, ctx);
        if let Some(outcome) =
            apply_history_dispatch_on_target(&mut target, &mut self.history, false)
        {
            self.autosave_dirty = true;
            if !outcome.recomposite_all {
                self.broadcast_layer_tiles(active_id, &outcome.touched_tiles);
            }
            self.maybe_capture_timelapse();
        }
    }

    /// Deletes pixels inside the active selection (`Delete` key / UI button).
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

    /// Saves immediately to the active `.slop` / `.3dslop` path, or opens its Save dialog.
    pub fn quick_save_slop(&mut self) {
        if self.pending_dialog.is_some() {
            return;
        }
        if self.studio.studio_mode == StudioMode::TexturePaint3D {
            let path_str = self.studio.readback().slop3d_path().trim().to_string();
            if path_str.is_empty() {
                self.open_file_dialog_or_browser(DialogKind::Save3dSlop, "model.3dslop");
            } else {
                self.save_3dslop_path(std::path::Path::new(&path_str));
            }
            return;
        }
        let path_str = self.studio.readback().slop_path().trim().to_string();
        if path_str.is_empty() {
            self.open_file_dialog_or_browser(DialogKind::SaveSlop, "project.slop");
        } else {
            self.save_slop_path(std::path::Path::new(&path_str));
        }
    }

    /// Opens the native / in-app Save As `.slop` or `.3dslop` dialog for the active mode.
    pub fn trigger_save_as_slop_dialog(&mut self) {
        if self.pending_dialog.is_none() {
            if self.studio.studio_mode == StudioMode::TexturePaint3D {
                let p = self.studio.readback().slop3d_path().to_string();
                self.open_file_dialog_or_browser(DialogKind::Save3dSlop, &p);
            } else {
                let p = self.studio.readback().slop_path().to_string();
                self.open_file_dialog_or_browser(DialogKind::SaveSlop, &p);
            }
        }
    }

    /// Opens the native / in-app Open `.slop` or `.3dslop` dialog for the active mode.
    pub fn trigger_open_slop_dialog(&mut self) {
        if self.pending_dialog.is_none() {
            if self.studio.studio_mode == StudioMode::TexturePaint3D {
                let p = self.studio.readback().slop3d_path().to_string();
                self.open_file_dialog_or_browser(DialogKind::Open3dSlop, &p);
            } else {
                let p = self.studio.readback().slop_path().to_string();
                self.open_file_dialog_or_browser(DialogKind::OpenSlop, &p);
            }
        }
    }

    /// Returns `true` if a popup, transform, or selection was active and dismissed on Escape.
    pub fn handle_escape(&mut self, ctx: &mut EditorGpuCtx<'_>) -> bool {
        if self.text_session.is_some() {
            self.cancel_text_session(ctx);
            return true;
        }
        if self.studio.view.file_browser.take().is_some() {
            return true;
        }
        if self.studio.view.layer_context_menu.take().is_some()
            || self.studio.view.layer_rename_target.take().is_some()
            || self.studio.palettes.context_menu.take().is_some()
        {
            return true;
        }
        if self.studio.view.show_export_menu {
            self.studio.view.show_export_menu = false;
            return true;
        }
        if self.studio.view.show_shortcuts_help {
            self.studio.view.show_shortcuts_help = false;
            return true;
        }
        if self.studio.view.show_preferences_window {
            self.studio.view.show_preferences_window = false;
            return true;
        }
        if self.studio.view.show_adjustments_window {
            self.studio.view.show_adjustments_window = false;
            return true;
        }
        if self.studio.view.show_timelapse_window {
            self.studio.view.show_timelapse_window = false;
            return true;
        }
        if self.studio.view.show_brush_editor {
            self.studio.view.show_brush_editor = false;
            return true;
        }
        if self.floating_transform.is_some() {
            self.cancel_transform_session(ctx);
            return true;
        }
        if !self.selection.is_empty() {
            self.selection.clear();
            return true;
        }
        false
    }

    fn begin_transform_session(&mut self) {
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

    /// Pans the canvas camera by `(dx, dy)` physical pixels.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        if self.is_modal_open() {
            return;
        }
        self.camera.pan[0] += dx;
        self.camera.pan[1] += dy;
    }

    /// Zooms the canvas camera around `(screen_x, screen_y)`.
    pub fn zoom_at(&mut self, screen_x: f32, screen_y: f32, factor: f32) {
        if self.is_modal_open() {
            return;
        }
        self.camera.zoom_at(screen_x, screen_y, factor);
    }

    /// Rotates the canvas viewport around `(screen_x, screen_y)`.
    pub fn rotate_at(&mut self, screen_x: f32, screen_y: f32, delta_rad: f32) {
        if self.is_modal_open() {
            return;
        }
        self.camera.rotate_at(screen_x, screen_y, delta_rad);
    }

    /// Sets the bottom/status feedback banner message through [`ToastChannel`].
    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.studio.readback_mut().toast_mut().set(msg);
    }

    pub fn build_overlay(&self) -> CanvasOverlay {
        let to_screen = |c: Vec2| self.camera.canvas_to_screen(c);

        let mut lasso_screen_pts = Vec::new();
        let mut select_rect_screen = None;
        let mut select_is_ellipse = false;

        if let Some((_, session)) = &self.active_tool_session {
            lasso_screen_pts = session
                .lasso_preview()
                .iter()
                .copied()
                .map(to_screen)
                .collect();
        } else if let Some(drag) = &self.select_drag {
            match self.studio.select_options.shape {
                SelectShape::Rect => {
                    select_rect_screen = Some((to_screen(drag.start), to_screen(drag.curr)));
                }
                SelectShape::Ellipse => {
                    select_rect_screen = Some((to_screen(drag.start), to_screen(drag.curr)));
                    select_is_ellipse = true;
                }
                SelectShape::Lasso => {
                    lasso_screen_pts = drag.points.iter().copied().map(to_screen).collect();
                }
                SelectShape::MagicWand => {}
            }
        }

        let selection_bounds_screen = self.selection.bounds().map(|[x0, y0, x1, y1]| {
            (
                to_screen(Vec2::new(x0 as f32, y0 as f32)),
                to_screen(Vec2::new(x1 as f32, y1 as f32)),
            )
        });

        let (
            transform_corners_screen,
            transform_rotate_handle_screen,
            transform_active,
            transform_translate,
            transform_scale,
            transform_rotation_deg,
        ) = if let Some((_, ft)) = &self.floating_transform {
            let corners = ft.transformed_corners().map(to_screen);
            let rot_handle = compute_transform_rotate_handle_screen(corners, self.last_ppp);
            (
                Some(corners),
                Some(rot_handle),
                true,
                [ft.params.translate.x, ft.params.translate.y],
                [ft.params.scale.x, ft.params.scale.y],
                ft.params.rotation_rad.to_degrees(),
            )
        } else {
            (None, None, false, [0.0, 0.0], [1.0, 1.0], 0.0)
        };

        let show_brush_ring = self.studio.preferences.show_brush_cursor_ring
            && matches!(
                self.studio.readback().active_tool(),
                ToolKind::Brush
                    | ToolKind::Eraser
                    | ToolKind::Smudge
                    | ToolKind::Blur
                    | ToolKind::Liquify
            );
        let raw_r = if self.studio.readback().active_tool() == ToolKind::Brush {
            self.studio.brush.radius_px
        } else {
            self.studio.tool_params.radius_px
        };

        let [doc_w, doc_h] = self.studio.readback().document_size();
        let guide_segments_screen: Vec<_> = self
            .studio
            .ruler
            .guide_segments(doc_w as f32, doc_h as f32)
            .into_iter()
            .map(|seg| {
                (
                    to_screen(Vec2::from_array(seg.a)),
                    to_screen(Vec2::from_array(seg.b)),
                    seg.kind,
                )
            })
            .collect();
        let vanishing_points_screen: Vec<_> = if self.studio.ruler.enabled {
            self.studio
                .ruler
                .active_vanishing_points()
                .iter()
                .map(|&vp| to_screen(Vec2::from_array(vp)))
                .collect()
        } else {
            Vec::new()
        };

        let (text_box_corners_screen, text_caret_screen, text_caret_bottom_screen) =
            if let Some(session) = &self.text_session {
                let [x0, y0, x1, y1] = session.box_bbox();
                let corners = [
                    to_screen(Vec2::new(x0, y0)),
                    to_screen(Vec2::new(x1, y0)),
                    to_screen(Vec2::new(x1, y1)),
                    to_screen(Vec2::new(x0, y1)),
                ];
                let [caret_x, caret_top, caret_bottom] = session.caret_rect();
                (
                    Some(corners),
                    Some(to_screen(Vec2::new(caret_x, caret_top))),
                    Some(to_screen(Vec2::new(caret_x, caret_bottom))),
                )
            } else {
                (None, None, None)
            };

        let pulled_string_tether = if !self.is_3d_paint_viewport_active()
            && let Some(stroke) = &self.active_brush
            && let Some((anchor_c, raw_c, radius_c)) = stroke.stabilizer.tether()
        {
            Some((
                to_screen(anchor_c),
                to_screen(raw_c),
                radius_c * self.camera.zoom,
            ))
        } else {
            None
        };

        CanvasOverlay {
            cursor_screen_pos: self.cursor_screen_pos,
            brush_screen_radius: raw_r * self.camera.zoom,
            show_brush_ring,
            pulled_string_tether,
            lasso_screen_pts,
            select_rect_screen,
            select_is_ellipse,
            selection_bounds_screen,
            transform_corners_screen,
            transform_rotate_handle_screen,
            transform_active,
            transform_translate,
            transform_scale,
            transform_rotation_deg,
            undo_count: self.history.undo_len(),
            redo_count: self.history.redo_len(),
            has_clipboard: self.clipboard.is_some(),
            hovered_drop_label: self
                .hovered_drop_file
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().into_owned()),
            guide_segments_screen,
            vanishing_points_screen,
            text_box_corners_screen,
            text_caret_screen,
            text_caret_bottom_screen,
            remote_cursors: self
                .collab
                .remote_cursors
                .values()
                .filter(|c| {
                    c.frame == self.active_anim_frame && !self.is_3d_paint_viewport_active()
                })
                .map(|c| crate::studio_state::RemoteCursorOverlay {
                    name: c.name.clone(),
                    color_rgb: c.color_rgb,
                    screen_pos: to_screen(Vec2::new(c.canvas_pos[0], c.canvas_pos[1])),
                })
                .collect(),
            profiler: self.profiler.snapshot(),
        }
    }

    pub fn apply_ui_actions(&mut self, actions: UiActions, ctx: &mut EditorGpuCtx<'_>) {
        if let Some(toast_cmd) = actions.status_toast {
            match toast_cmd {
                Some(msg) => self.set_status(msg),
                None => self.studio.readback_mut().toast_mut().clear(),
            }
        }
        if let Some(idx) = actions.remove_recent_slop
            && self.studio.readback_mut().remove_recent_slop_at(idx)
        {
            save_recent_slop_files(self.studio.readback().recent_slop_files());
        }
        if let Some(idx) = actions.remove_recent_3dslop
            && self.studio.readback_mut().remove_recent_3dslop_at(idx)
        {
            save_recent_3dslop_files(self.studio.readback().recent_3dslop_files());
        }
        if let Some(next_tool) = actions.set_tool {
            self.set_active_tool(next_tool, ctx);
        }
        let mut need_recomposite = actions.recomposite_all;
        for cmd in actions.layer_commands {
            if self.apply_layer_command(cmd, ctx) {
                need_recomposite = true;
            }
        }
        if let Some(size_px) = actions.text_set_size_px {
            self.studio.readback_mut().set_text_size_px_clamped(size_px);
            self.apply_text_spec_change(|session, grid| session.set_font_size(grid, size_px), ctx);
        }
        if let Some(line_height) = actions.text_set_line_height {
            self.studio
                .readback_mut()
                .set_text_line_height_clamped(line_height);
            self.apply_text_spec_change(
                |session, grid| session.set_line_height(grid, line_height),
                ctx,
            );
        }
        if let Some(letter_spacing) = actions.text_set_letter_spacing_px {
            self.studio
                .readback_mut()
                .set_text_letter_spacing_clamped(letter_spacing);
            self.apply_text_spec_change(
                |session, grid| session.set_letter_spacing(grid, letter_spacing),
                ctx,
            );
        }
        if let Some(align) = actions.text_set_align {
            self.studio.readback_mut().set_text_align(align);
            self.apply_text_spec_change(|session, grid| session.set_align(grid, align), ctx);
        }
        if actions.text_toggle_wrap {
            let next_enabled = !self.studio.readback().text_wrap_enabled();
            let width = self.studio.readback().text_wrap_width_px();
            self.studio.readback_mut().set_text_wrap(next_enabled, None);
            self.apply_text_spec_change(
                |session, grid| {
                    let enabled = session.spec().max_width_px.is_none();
                    let w = session.spec().max_width_px.unwrap_or(width);
                    session.set_wrap(grid, enabled, w)
                },
                ctx,
            );
        }
        if let Some(width_px) = actions.text_set_wrap_width_px {
            self.studio
                .readback_mut()
                .set_text_wrap(true, Some(width_px));
            self.apply_text_spec_change(
                |session, grid| session.set_wrap(grid, true, width_px),
                ctx,
            );
        }
        if actions.text_use_default_font {
            self.ensure_default_text_rasterizer();
            if let Some(rasterizer) = self.default_text_font.clone() {
                self.apply_text_spec_change(
                    move |session, grid| {
                        session.set_font(rasterizer, None);
                        session.refresh_preview(grid)
                    },
                    ctx,
                );
            }
        }
        if actions.text_apply {
            self.commit_text_session(ctx);
        }
        if actions.text_cancel {
            self.cancel_text_session(ctx);
        }
        if actions.text_open_font_dialog {
            self.open_file_dialog_or_browser(DialogKind::OpenFontFile, "");
        }
        if let Some(path) = actions.load_font_file {
            self.load_font_file(std::path::Path::new(&path), ctx);
        }
        if actions.undo {
            self.undo(ctx);
        }
        if actions.redo {
            self.redo(ctx);
        }
        if actions.copy_canvas {
            self.copy_canvas(ctx);
        }
        if actions.cut_canvas {
            self.cut_canvas(ctx);
        }
        if actions.paste_clipboard {
            self.paste_canvas(false, ctx);
        }
        if actions.select_all {
            self.selection = SelectionMask::select_all(self.doc.width, self.doc.height);
        }
        if actions.clear_selection {
            self.selection.clear();
        }
        if actions.invert_selection {
            self.selection.invert(self.doc.width, self.doc.height);
        }
        if let Some(radius) = actions.feather_selection {
            self.selection.feather(radius);
        }
        if let Some(delta) = actions.expand_selection {
            self.selection.expand_contract(delta);
        }
        if actions.delete_selected {
            self.delete_selected_pixels(ctx);
        }
        if actions.fill_selection && !self.selection.is_empty() {
            let active_id = self.doc.active_layer;
            if !self.collab.can_edit_layer(active_id) {
                self.set_status(
                    "Layer is owned by another artist — select one of your layers".to_string(),
                );
            } else {
                let picked = self.studio.picker.picked_color();
                let mut fill_touched = Vec::new();
                if let Some(layer) = self.doc.find_layer_mut(active_id) {
                    let alpha_lock = layer.alpha_lock;
                    if let LayerKind::Raster(grid) = &mut layer.kind
                        && let Some(bounds) = self.selection.bounds()
                    {
                        let coords = tools_engine::tiles_in_radius(
                            Vec2::new(
                                (bounds[0] + bounds[2]) as f32 * 0.5,
                                (bounds[1] + bounds[3]) as f32 * 0.5,
                            ),
                            ((bounds[2] - bounds[0]).max(bounds[3] - bounds[1]) as f32) * 0.75
                                + 2.0,
                        );
                        let mut builder = HistoryBuilder::new("Fill Selection", active_id.0);
                        builder.snapshot_many(grid, &coords);
                        let touched = self.selection.fill_selected(
                            grid,
                            [picked.r, picked.g, picked.b, picked.a],
                            alpha_lock,
                        );
                        if !touched.is_empty() {
                            self.history.push(builder.finish(grid));
                            fill_touched = touched;
                        }
                    }
                }
                if !fill_touched.is_empty() {
                    self.recomposite_tiles(Some(&fill_touched), ctx);
                    self.broadcast_layer_tiles(active_id, &fill_touched);
                }
            }
        }

        if actions.begin_transform {
            self.begin_transform_session();
        }
        if actions.flip_transform_h
            && let Some((layer_id, ft)) = &mut self.floating_transform
        {
            ft.flip_horizontal();
            if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let touched = ft.preview_into(grid);
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
        if actions.flip_transform_v
            && let Some((layer_id, ft)) = &mut self.floating_transform
        {
            ft.flip_vertical();
            if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let touched = ft.preview_into(grid);
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
        if actions.rotate_transform_90
            && let Some((layer_id, ft)) = &mut self.floating_transform
        {
            ft.params.rotation_rad += std::f32::consts::FRAC_PI_2;
            if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let touched = ft.preview_into(grid);
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
        if actions.reset_transform
            && let Some((layer_id, ft)) = &mut self.floating_transform
        {
            ft.reset();
            if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let touched = ft.preview_into(grid);
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
        if let Some((tr, sc, deg)) = actions.update_transform
            && let Some((layer_id, ft)) = &mut self.floating_transform
        {
            ft.params.translate = Vec2::new(tr[0], tr[1]);
            ft.params.scale = Vec2::new(sc[0], sc[1]);
            ft.params.rotation_rad = deg.to_radians();
            if let Some(layer) = self.doc.find_layer_mut(*layer_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let touched = ft.preview_into(grid);
                self.recomposite_tiles(Some(&touched), ctx);
            }
        }
        if actions.commit_transform {
            self.commit_transform_session(ctx);
        }
        if actions.cancel_transform {
            self.cancel_transform_session(ctx);
        }

        if actions.clear_canvas {
            let active_id = self.doc.active_layer;
            if !self.collab.can_edit_layer(active_id) {
                self.set_status(
                    "Layer is owned by another artist — select one of your layers".to_string(),
                );
            } else {
                let mut cleared_coords = Vec::new();
                if let Some(layer) = self.doc.find_layer_mut(active_id)
                    && let LayerKind::Raster(grid) = &mut layer.kind
                {
                    let existing: Vec<TileCoord> = grid.tiles().keys().copied().collect();
                    let mut builder = HistoryBuilder::new("Clear Layer", active_id.0);
                    builder.snapshot_many(grid, &existing);
                    grid.clear();
                    self.history.push(builder.finish(grid));
                    cleared_coords = existing;
                }
                self.broadcast_layer_tiles(active_id, &cleared_coords);
                ctx.paint_gpu.clear_gpu_tiles();
                need_recomposite = true;
            }
        }
        if actions.dry_paint {
            let active_id = self.doc.active_layer;
            if !self.collab.can_edit_layer(active_id) {
                self.set_status(
                    "Layer is owned by another artist — select one of your layers".to_string(),
                );
            } else {
                let mut dried_coords = Vec::new();
                if let Some(grid) = self.doc.active_raster_mut() {
                    dried_coords = grid.tiles().keys().copied().collect();
                    grid.dry_all();
                }
                self.broadcast_layer_tiles(active_id, &dried_coords);
                need_recomposite = true;
            }
        }
        if let Some(corr) = actions.apply_correction {
            let active_id = self.doc.active_layer;
            let mut corrected_coords = Vec::new();
            if let Some(layer) = self.doc.find_layer_mut(active_id)
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                let existing: Vec<TileCoord> = grid.tiles().keys().copied().collect();
                let mut builder = HistoryBuilder::new("Value Correction", active_id.0);
                builder.snapshot_many(grid, &existing);
                apply_correction_to_grid(&corr, grid);
                self.history.push(builder.finish(grid));
                corrected_coords = existing;
                need_recomposite = true;
                self.set_status("Applied value correction.".to_string());
            } else {
                self.set_status("Select a raster layer to apply value correction.".to_string());
            }
            if !corrected_coords.is_empty() {
                self.broadcast_layer_tiles(active_id, &corrected_coords);
                self.maybe_capture_timelapse();
            }
        }
        if let Some(path) = actions.save_psd {
            self.save_psd_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.load_psd {
            self.load_psd_path(std::path::Path::new(&path), ctx);
            need_recomposite = true;
        }
        if let Some(path) = actions.load_aseprite {
            self.load_aseprite_path(std::path::Path::new(&path), ctx);
            need_recomposite = true;
        }
        if let Some(path) = actions.save_slop {
            self.save_slop_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.load_slop {
            self.load_slop_path(std::path::Path::new(&path), ctx);
            need_recomposite = true;
        }
        if let Some(path) = actions.save_3dslop {
            self.save_3dslop_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.load_3dslop {
            self.load_3dslop_path(std::path::Path::new(&path), ctx);
            need_recomposite = true;
        }
        if let Some(path) = actions.save_3d_render_png {
            self.save_3d_render_png_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.save_gif {
            self.save_3d_turntable_gif_path(std::path::Path::new(&path));
        }
        if actions.export_3d_png_sequence {
            self.export_3d_png_sequence_now();
        }
        if actions.new_3dslop_demo {
            let mannequin = builtin_mannequin();
            self.create_new_3dslop_from_mesh(mannequin, "mannequin", ctx);
            need_recomposite = true;
        }
        if actions.reset_camera_3d_tex {
            self.studio.camera_3d.frame_mesh(&self.mesh_3d);
        }
        if let Some(path) = actions.export_layers_zip {
            self.export_layers_zip_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.load_model_3d {
            if self.studio.studio_mode == StudioMode::TexturePaint3D
                || self.studio.view.show_home_screen
            {
                self.new_3dslop_from_model_path(std::path::Path::new(&path), ctx);
                need_recomposite = true;
            } else {
                self.load_model_3d_path(std::path::Path::new(&path), ctx);
            }
        }
        if let Some(path) = actions.import_canvas_image {
            self.import_image_to_canvas_path(std::path::Path::new(&path), ctx);
        }
        if let Some(path) = actions.load_reference_image {
            self.load_reference_image_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.load_ref_panel {
            self.load_ref_panel_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.save_ref_panel {
            self.save_ref_panel_path(std::path::Path::new(&path));
        }
        if actions.reference_to_canvas {
            self.reference_to_canvas_layer(ctx);
        }
        if actions.open_canvas_image_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::ImportCanvasImage, "");
        }
        if actions.open_reference_image_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenReferenceImage, "");
        }
        if actions.open_ref_panel_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenRefPanel, "board.sloppanel");
        }
        if actions.save_ref_panel_dialog && self.pending_dialog.is_none() {
            let default_name = if self.studio.reference_board.board_name.is_empty() {
                "board.sloppanel".to_string()
            } else {
                self.studio.reference_board.board_name.clone()
            };
            self.open_file_dialog_or_browser(DialogKind::SaveRefPanel, &default_name);
        }
        if actions.open_brush_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().brush_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::OpenBrush, &p);
        }
        if actions.open_brush_dir_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().brush_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::PickBrushDir, &p);
        }
        if actions.save_brush_dialog && self.pending_dialog.is_none() {
            let default_name = self.default_active_brush_export_name();
            self.open_file_dialog_or_browser(DialogKind::SaveBrush, &default_name);
        }
        if actions.save_brush_pack_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::SaveBrushPack, "brushes.slopbrush");
        }
        if let Some(ref path_str) = actions.export_brush {
            self.export_active_brush_path(std::path::Path::new(path_str));
        }
        if let Some(ref path_str) = actions.export_brush_pack {
            self.export_brush_pack_path(std::path::Path::new(path_str));
        }
        if actions.open_psd_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().psd_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::OpenPsd, &p);
        }
        if actions.open_aseprite_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenAseprite, "sprite.aseprite");
        }
        if actions.save_psd_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().psd_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::SavePsd, &p);
        }
        if actions.save_png_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().png_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::SavePng, &p);
        }
        if let Some(ref path_str) = actions.save_png {
            self.save_png_path(std::path::Path::new(path_str));
        }
        if let Some([w, h]) = actions.new_canvas {
            self.reset_new_canvas(w, h, ctx);
        }
        if actions.recent_slop_changed {
            save_recent_slop_files(self.studio.readback().recent_slop_files());
        }
        if actions.recent_3dslop_changed {
            save_recent_3dslop_files(self.studio.readback().recent_3dslop_files());
        }
        if actions.palettes_changed {
            save_palettes_to_disk(&self.studio.palettes.decks);
        }
        if actions.open_slop_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().slop_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::OpenSlop, &p);
        }
        if actions.save_slop_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().slop_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::SaveSlop, &p);
        }
        if actions.open_3dslop_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().slop3d_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::Open3dSlop, &p);
        }
        if actions.save_3dslop_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().slop3d_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::Save3dSlop, &p);
        }
        if actions.new_3dslop_model_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::New3dSlopModel, "");
        }
        if actions.save_3d_render_png_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().png_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::Save3dRenderPng, &p);
        }
        if actions.save_gif_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().gif_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::SaveGif, &p);
        }
        if actions.timelapse_toggle_record {
            self.timelapse.config.enabled = !self.timelapse.config.enabled;
            self.timelapse.config.max_dim = self.studio.timelapse_max_dim.clamp(128, 1920);
            self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
            if self.timelapse.config.enabled {
                let _ = self.timelapse.capture_document(&self.doc);
                self.set_status("Timelapse recording started.".to_string());
            } else {
                self.set_status("Timelapse recording paused.".to_string());
            }
            self.sync_timelapse_snapshot();
        }
        if actions.timelapse_capture_now {
            self.timelapse.config.max_dim = self.studio.timelapse_max_dim.clamp(128, 1920);
            self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
            if self.timelapse.capture_document(&self.doc) {
                self.set_status(format!(
                    "Captured timelapse frame #{}.",
                    self.timelapse.frame_count()
                ));
            } else {
                self.set_status("Canvas unchanged since last timelapse frame.".to_string());
            }
            self.sync_timelapse_snapshot();
        }
        if actions.timelapse_clear {
            self.timelapse.clear();
            self.sync_timelapse_snapshot();
            self.set_status("Cleared recorded timelapse frames.".to_string());
        }
        if actions.save_timelapse_mp4_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::SaveTimelapseMp4, "timelapse.mp4");
        }
        if actions.save_timelapse_gif_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::SaveTimelapseGif, "timelapse.gif");
        }
        if let Some(path) = actions.save_timelapse_mp4 {
            self.save_timelapse_mp4_path(std::path::Path::new(&path));
        }
        if let Some(path) = actions.save_timelapse_gif {
            self.save_timelapse_gif_path(std::path::Path::new(&path));
        }
        if actions.export_layers_zip_dialog && self.pending_dialog.is_none() {
            let p = self.studio.readback().export_zip_path().to_string();
            self.open_file_dialog_or_browser(DialogKind::ExportLayersZip, &p);
        }
        if actions.open_model_3d_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenModel3d, "");
        }
        if actions.reset_mannequin_3d {
            self.mesh_3d = builtin_mannequin();
            self.studio.selected_joint_idx = 0;
            self.studio.camera_3d.enabled = true;
            if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
            }
            self.set_status("Reset 3D Artist Mannequin".to_string());
        }
        if actions.reset_pose_3d {
            self.mesh_3d.skeleton.reset_pose();
            if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
            }
        }
        if actions.apply_action_ik_3d {
            if self.mesh_3d.skeleton.joints.len() >= 15 {
                let _ = self.mesh_3d.skeleton.solve_two_bone_ik(
                    6,
                    7,
                    8,
                    Vec3::new(0.42, 1.38, 0.30),
                    Vec3::new(0.0, -0.3, -1.0),
                );
                let _ = self.mesh_3d.skeleton.solve_two_bone_ik(
                    9,
                    10,
                    11,
                    Vec3::new(-0.18, 0.28, 0.35),
                    Vec3::new(0.0, 0.4, 1.0),
                );
                if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                    ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
                }
                self.studio.camera_3d.enabled = true;
            }
        } else if (actions.pose_3d_dirty || actions.mesh_3d_dirty)
            && let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut()
        {
            ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
        }
        if actions.compute_auto_ao {
            let t0 = Instant::now();
            self.mesh_3d
                .compute_ambient_occlusion(self.studio.ao_quality_samples);
            if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
            }
            let ms = t0.elapsed().as_millis();
            self.set_status(format!(
                "Calculated Auto AO ({} verts, {} samples in {} ms)",
                self.mesh_3d.vertex_ao.len(),
                self.studio.ao_quality_samples,
                ms
            ));
        }
        if actions.clear_auto_ao {
            self.mesh_3d.clear_ambient_occlusion();
            if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
            }
            self.set_status("Cleared baked Auto AO".to_string());
        }
        if actions.pick_anim_dir_dialog && self.pending_dialog.is_none() {
            let p = self.studio.anim_export_dir.clone();
            self.open_file_dialog_or_browser(DialogKind::PickAnimDir, &p);
        }
        if actions.autosave_now {
            self.perform_autosave(true);
        }
        if let Some(idx) = actions.select_brush_preset {
            self.studio.view.brush_rename_target = None;
            self.apply_brush_preset(idx, ctx);
        }
        if actions.save_brush_settings {
            self.save_brush_library_to_disk();
        }
        if actions.duplicate_brush_preset {
            self.studio.sync_active_brush_preset();
            if let Some(new_idx) = self.studio.duplicate_active_brush_preset() {
                self.apply_brush_preset(new_idx, ctx);
                self.save_brush_library_to_disk();
            }
        }
        if let Some((idx, new_name)) = actions.rename_brush_preset
            && self.studio.rename_brush_preset(idx, &new_name)
        {
            self.studio.view.brush_rename_target = None;
            self.save_brush_library_to_disk();
            self.set_status(format!("Renamed brush to \"{}\".", new_name.trim()));
        }
        if let Some(idx) = actions.delete_brush_preset {
            self.studio.view.brush_rename_target = None;
            self.delete_brush_preset(idx, ctx);
        }
        if let Some(pack_src) = actions.delete_brush_pack {
            self.delete_brush_pack(&pack_src, ctx);
        }
        if let Some(path) = actions.import_brush {
            let clean = path.trim().trim_matches('"').trim_matches('\'');
            self.import_brush_path(std::path::Path::new(clean), ctx);
        }
        if let Some(path) = actions.load_brush_tip_image {
            let clean = path.trim().trim_matches('"').trim_matches('\'');
            self.load_custom_brush_tip_path(std::path::Path::new(clean), ctx);
        }
        if let Some(path) = actions.load_brush_grain_image {
            let clean = path.trim().trim_matches('"').trim_matches('\'');
            self.load_custom_brush_grain_path(std::path::Path::new(clean), ctx);
        }
        if actions.open_brush_tip_image_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenBrushTipImage, "");
        }
        if actions.open_brush_grain_image_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenBrushGrainImage, "");
        }
        if actions.reset_brush_tip {
            self.reset_brush_tip(ctx);
        }
        if actions.reset_brush_grain {
            self.reset_brush_grain(ctx);
        }

        // Phase C.2: canvas background controls.
        if let Some(mode) = actions.set_canvas_bg_mode {
            self.set_canvas_bg_mode(mode, ctx);
        }
        if let Some(tint) = actions.set_canvas_bg_tint {
            self.set_canvas_bg_tint(tint, ctx);
        }
        if let Some(scale) = actions.set_canvas_bg_tile_scale {
            self.set_canvas_bg_tile_scale(scale, ctx);
        }
        if let Some(tooth) = actions.set_canvas_bg_paper_tooth {
            self.set_canvas_bg_paper_tooth(tooth, ctx);
        }
        if actions.open_canvas_bg_texture_dialog && self.pending_dialog.is_none() {
            self.open_file_dialog_or_browser(DialogKind::OpenCanvasBgTexture, "");
        }
        if let Some(path) = actions.load_canvas_bg_texture {
            let clean = path.trim().trim_matches('"').trim_matches('\'');
            self.load_canvas_bg_texture_path(std::path::Path::new(clean), ctx);
        }

        if actions.toggle_anim_play {
            if self.timeline.playback.playing {
                self.timeline.playback.pause();
            } else {
                self.last_anim_tick = Instant::now();
                self.timeline.playback.play();
            }
        }
        if actions.stop_anim {
            self.timeline.playback.stop();
            self.switch_anim_frame(0, ctx);
            need_recomposite = true;
        }
        if let Some(frame) = actions.jump_anim_frame {
            self.switch_anim_frame(frame, ctx);
            need_recomposite = true;
        }
        if actions.add_anim_keyframe {
            self.add_anim_keyframe_cel(ctx);
            self.collab.send_op(collab_proto::CollabOp::Timeline(
                collab_proto::CollabTimelineOp::AddKeyframe {
                    frame: self.active_anim_frame,
                },
            ));
            need_recomposite = true;
        }
        if actions.extend_anim_timeline {
            self.timeline.total_frames = self.timeline.total_frames.saturating_add(1);
            self.collab.send_op(collab_proto::CollabOp::Timeline(
                collab_proto::CollabTimelineOp::ExtendTimeline,
            ));
        }
        if actions.delete_anim_frame {
            let frame = self.active_anim_frame;
            self.delete_active_anim_frame(ctx);
            self.collab.send_op(collab_proto::CollabOp::Timeline(
                collab_proto::CollabTimelineOp::DeleteFrame { frame },
            ));
            need_recomposite = true;
        }
        if actions.adjust_anim_hold != 0 {
            let delta = actions.adjust_anim_hold;
            self.adjust_active_cel_hold(delta);
            self.collab.send_op(collab_proto::CollabOp::Timeline(
                collab_proto::CollabTimelineOp::AdjustHold {
                    frame: self.active_anim_frame,
                    delta,
                },
            ));
            need_recomposite = true;
        }
        if actions.sync_anim_frame {
            need_recomposite = true;
        }
        if actions.export_png_sequence {
            self.export_anim_png_sequence();
        }
        if actions.export_sprite_sheet {
            self.export_anim_sprite_sheet();
        }
        self.handle_collab_actions(
            actions.collab_host_room,
            actions.collab_join_room,
            actions.collab_leave_room,
            actions.collab_kick_peer,
            actions.collab_set_locked,
            actions.collab_reassign_layer,
        );
        self.studio.collab = self.collab.ui_snapshot();

        self.sync_viewport_size(ctx.viewport);
        self.sync_history_memory_budget();
        ctx.paint_gpu
            .set_desk_color(self.studio.preferences.theme.desk_linear_rgb());

        if actions.reset_view {
            self.fit_camera_to_viewport(ctx.viewport);
        }

        if need_recomposite {
            self.autosave_dirty = true;
            self.recomposite_tiles(None, ctx);
        }

        let ws_digest = encode_workspace_layout(&self.studio);
        if ws_digest != self.last_workspace_digest {
            save_workspace_layout_str(&ws_digest);
            self.last_workspace_digest = ws_digest;
        }
    }

    fn apply_layer_command(&mut self, cmd: LayerCommand, ctx: &mut EditorGpuCtx<'_>) -> bool {
        let frame = self.active_anim_frame;
        if self.collab.is_connected() {
            let target_id = match &cmd {
                LayerCommand::Rename { id, .. }
                | LayerCommand::ToggleClipping { id }
                | LayerCommand::ToggleAlphaLock { id }
                | LayerCommand::ToggleVisible { id }
                | LayerCommand::SetBlendMode { id, .. }
                | LayerCommand::SetOpacity { id, .. }
                | LayerCommand::SetAdjustment { id, .. }
                | LayerCommand::DeleteLayer { id }
                | LayerCommand::MoveUp { id }
                | LayerCommand::MoveDown { id }
                | LayerCommand::MergeDown { id }
                | LayerCommand::MergeGroup { id } => Some(*id),
                LayerCommand::MoveRelative { source, .. }
                | LayerCommand::GroupOnto { source, .. } => Some(*source),
                LayerCommand::AddRasterLayer
                | LayerCommand::AddGroup
                | LayerCommand::AddAdjustmentLayer { .. } => None,
            };
            if let Some(tid) = target_id
                && !self.collab.can_edit_layer(tid)
            {
                self.set_status(
                    "Layer is owned by another artist — select one of your layers".to_string(),
                );
                return false;
            }
            if let LayerCommand::MergeDown { id } = &cmd
                && !self.collab.is_host()
                && let Some((parent_id, idx)) = self.doc.layer_parent_and_index(*id)
                && idx > 0
            {
                let lower_id = match parent_id {
                    None => self.doc.layers.get(idx - 1).map(|l| l.id),
                    Some(pid) => self.doc.find_layer(pid).and_then(|p| match &p.kind {
                        LayerKind::Group { children } => children.get(idx - 1).map(|l| l.id),
                        _ => None,
                    }),
                };
                if let Some(lid) = lower_id
                    && !self.collab.can_edit_layer(lid)
                {
                    self.set_status(
                        "Cannot merge onto a layer owned by another artist".to_string(),
                    );
                    return false;
                }
            }
        }
        match cmd {
            LayerCommand::Rename { id, new_name } => {
                let clean = new_name.trim().to_string();
                if clean.is_empty() {
                    return false;
                }
                let ok = self
                    .update_layer_meta(id, |layer| layer.name = clean.clone())
                    .1;
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::Rename {
                            id: id.0,
                            new_name: clean,
                        },
                    });
                }
                ok
            }
            LayerCommand::ToggleClipping { id } => {
                let ok = self
                    .update_layer_meta(id, |layer| {
                        layer.clipping_mask = !layer.clipping_mask;
                    })
                    .0;
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::ToggleClipping { id: id.0 },
                    });
                }
                ok
            }
            LayerCommand::ToggleAlphaLock { id } => {
                let ok = self
                    .update_layer_meta(id, |layer| {
                        layer.alpha_lock = !layer.alpha_lock;
                    })
                    .1;
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::ToggleAlphaLock { id: id.0 },
                    });
                }
                ok
            }
            LayerCommand::ToggleVisible { id } => {
                let ok = self
                    .update_layer_meta(id, |layer| {
                        layer.visible = !layer.visible;
                    })
                    .0;
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::ToggleVisible { id: id.0 },
                    });
                }
                ok
            }
            LayerCommand::SetBlendMode { id, mode } => {
                let ok = self
                    .update_layer_meta(id, |layer| {
                        layer.blend_mode = mode;
                    })
                    .0;
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::SetBlendMode { id: id.0, mode },
                    });
                }
                ok
            }
            LayerCommand::SetOpacity {
                id,
                before,
                opacity,
                commit,
            } => {
                let clamped = opacity.clamp(0.0, 1.0);
                let Some(layer) = self.doc.find_layer_mut(id) else {
                    return false;
                };
                layer.opacity = clamped;
                if commit && (before - clamped).abs() > 1e-6 {
                    let after = layer.meta_snapshot();
                    let before_meta = layer_psd::LayerMetaSnapshot {
                        opacity: before.clamp(0.0, 1.0),
                        ..after.clone()
                    };
                    self.history.push_layer(LayerHistoryOp::SetMeta {
                        id,
                        before: before_meta,
                        after,
                    });
                    if self.collab.is_connected() {
                        self.collab.send_op(collab_proto::CollabOp::Layer {
                            frame,
                            cmd: collab_proto::CollabLayerCmd::SetOpacity {
                                id: id.0,
                                opacity: clamped,
                            },
                        });
                    }
                }
                self.autosave_dirty = true;
                true
            }
            LayerCommand::SetAdjustment {
                id,
                before,
                correction,
                commit,
            } => {
                let Some(layer) = self.doc.find_layer_mut(id) else {
                    return false;
                };
                let LayerKind::Adjustment(cur) = &mut layer.kind else {
                    return false;
                };
                *cur = correction;
                let adj_changed = commit && before != *cur;
                if adj_changed {
                    let sent = cur.clone();
                    let after = layer.meta_snapshot();
                    let before_meta = layer_psd::LayerMetaSnapshot {
                        adjustment: Some(before),
                        ..after.clone()
                    };
                    self.history.push_layer(LayerHistoryOp::SetMeta {
                        id,
                        before: before_meta,
                        after,
                    });
                    if self.collab.is_connected() {
                        self.collab.send_op(collab_proto::CollabOp::Layer {
                            frame,
                            cmd: collab_proto::CollabLayerCmd::SetAdjustment {
                                id: id.0,
                                correction: sent,
                            },
                        });
                    }
                }
                self.autosave_dirty = true;
                true
            }
            LayerCommand::AddRasterLayer => {
                let prev_active = self.doc.active_layer;
                let n = self.doc.layers.len() + 1;
                let name = format!("Layer {n}");
                let id = if let Some(cid) = self.collab.alloc_layer_id() {
                    self.doc
                        .layers
                        .push(layer_psd::Layer::new_raster(cid, name.clone()));
                    self.doc.active_layer = cid;
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::AddRaster { id: cid.0, name },
                    });
                    cid
                } else {
                    self.doc.add_raster_layer(name)
                };
                self.record_inserted_layer(id, prev_active, id);
                true
            }
            LayerCommand::AddGroup => {
                let prev_active = self.doc.active_layer;
                let n = self.doc.layers.len() + 1;
                let gname = format!("Group {n}");
                let cname = format!("Group Layer {n}");
                let (grp_id, child_id) = if let (Some(gid), Some(cid)) =
                    (self.collab.alloc_layer_id(), self.collab.alloc_layer_id())
                {
                    let child = layer_psd::Layer::new_raster(cid, cname.clone());
                    self.doc.layers.push(layer_psd::Layer::new_group(
                        gid,
                        gname.clone(),
                        vec![child],
                    ));
                    self.doc.active_layer = cid;
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::AddGroup {
                            id: gid.0,
                            child_id: cid.0,
                            name: gname,
                            child_name: cname,
                        },
                    });
                    (gid, cid)
                } else {
                    let cid = self.doc.alloc_id();
                    let child = layer_psd::Layer::new_raster(cid, cname);
                    let gid = self.doc.add_group(gname, vec![child]);
                    self.doc.active_layer = cid;
                    (gid, cid)
                };
                self.record_inserted_layer(grp_id, prev_active, child_id);
                true
            }
            LayerCommand::AddAdjustmentLayer { name, correction } => {
                let prev_active = self.doc.active_layer;
                let id = if let Some(aid) = self.collab.alloc_layer_id() {
                    self.doc.layers.push(layer_psd::Layer::new_adjustment(
                        aid,
                        name.clone(),
                        correction.clone(),
                    ));
                    self.doc.active_layer = aid;
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::AddAdjustment {
                            id: aid.0,
                            name,
                            correction,
                        },
                    });
                    aid
                } else {
                    self.doc.add_adjustment_layer(name, correction)
                };
                self.doc.active_layer = id;
                self.record_inserted_layer(id, prev_active, id);
                true
            }
            LayerCommand::DeleteLayer { id } => {
                if self.text_session.is_some()
                    || self.floating_transform.is_some()
                    || self.active_brush.is_some()
                    || self.active_tool_session.is_some()
                {
                    self.cancel_or_end_active_input(ctx);
                }
                let prev_active = self.doc.active_layer;
                let Some((parent_id, index)) = self.doc.layer_parent_and_index(id) else {
                    return false;
                };
                match self.doc.remove_layer(id) {
                    Ok(removed) => {
                        self.history.push_layer(LayerHistoryOp::RemoveLayer {
                            parent_id,
                            index,
                            layer: removed,
                            prev_active,
                        });
                        if self.collab.is_connected() {
                            self.collab.send_op(collab_proto::CollabOp::Layer {
                                frame,
                                cmd: collab_proto::CollabLayerCmd::Delete { id: id.0 },
                            });
                        }
                        self.autosave_dirty = true;
                        true
                    }
                    Err(e) => {
                        self.set_status(format!("Cannot delete: {e}"));
                        false
                    }
                }
            }
            LayerCommand::MoveRelative {
                source,
                target,
                above,
            } => {
                let ok =
                    self.apply_tree_reorder(|doc| doc.move_layer_relative(source, target, above));
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::MoveRelative {
                            source: source.0,
                            target: target.0,
                            above,
                        },
                    });
                }
                ok
            }
            LayerCommand::GroupOnto { source, target } => {
                let ok = self.apply_tree_reorder(|doc| doc.group_layers(source, target));
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::GroupOnto {
                            source: source.0,
                            target: target.0,
                        },
                    });
                }
                ok
            }
            LayerCommand::MoveUp { id } => {
                let ok = self.apply_tree_reorder(|doc| doc.move_layer_up(id));
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::MoveUp { id: id.0 },
                    });
                }
                ok
            }
            LayerCommand::MoveDown { id } => {
                let ok = self.apply_tree_reorder(|doc| doc.move_layer_down(id));
                if ok && self.collab.is_connected() {
                    self.collab.send_op(collab_proto::CollabOp::Layer {
                        frame,
                        cmd: collab_proto::CollabLayerCmd::MoveDown { id: id.0 },
                    });
                }
                ok
            }
            LayerCommand::MergeDown { id } => {
                if self.text_session.is_some()
                    || self.floating_transform.is_some()
                    || self.active_brush.is_some()
                    || self.active_tool_session.is_some()
                {
                    self.cancel_or_end_active_input(ctx);
                }
                match self.doc.merge_layer_down(id) {
                    Ok(mut outcome) => {
                        if let Some(cid) = self.collab.alloc_layer_id() {
                            if let Some(m) = self.doc.find_layer_mut(outcome.merged_id) {
                                m.id = cid;
                            }
                            if self.doc.active_layer == outcome.merged_id {
                                self.doc.active_layer = cid;
                            }
                            outcome.merged_id = cid;
                            self.collab.send_op(collab_proto::CollabOp::Layer {
                                frame,
                                cmd: collab_proto::CollabLayerCmd::MergeDown {
                                    id: id.0,
                                    merged_id: cid.0,
                                },
                            });
                        }
                        let after = self
                            .doc
                            .find_layer(outcome.merged_id)
                            .cloned()
                            .into_iter()
                            .collect();
                        self.history.push_layer(LayerHistoryOp::ReplaceLayers {
                            parent_id: outcome.parent_id,
                            index: outcome.index,
                            before: outcome.removed,
                            after,
                            before_active: outcome.prev_active,
                            after_active: outcome.merged_id,
                        });
                        self.autosave_dirty = true;
                        self.set_status("Merged layer down.".to_string());
                        true
                    }
                    Err(e) => {
                        self.set_status(format!("Cannot merge: {e}"));
                        false
                    }
                }
            }
            LayerCommand::MergeGroup { id } => {
                if self.text_session.is_some()
                    || self.floating_transform.is_some()
                    || self.active_brush.is_some()
                    || self.active_tool_session.is_some()
                {
                    self.cancel_or_end_active_input(ctx);
                }
                match self.doc.merge_group(id) {
                    Ok(mut outcome) => {
                        self.studio.view.collapsed_groups.remove(&id);
                        if let Some(cid) = self.collab.alloc_layer_id() {
                            if let Some(m) = self.doc.find_layer_mut(outcome.merged_id) {
                                m.id = cid;
                            }
                            if self.doc.active_layer == outcome.merged_id {
                                self.doc.active_layer = cid;
                            }
                            outcome.merged_id = cid;
                            self.collab.send_op(collab_proto::CollabOp::Layer {
                                frame,
                                cmd: collab_proto::CollabLayerCmd::MergeGroup {
                                    id: id.0,
                                    merged_id: cid.0,
                                },
                            });
                        }
                        let after = self
                            .doc
                            .find_layer(outcome.merged_id)
                            .cloned()
                            .into_iter()
                            .collect();
                        self.history.push_layer(LayerHistoryOp::ReplaceLayers {
                            parent_id: outcome.parent_id,
                            index: outcome.index,
                            before: outcome.removed,
                            after,
                            before_active: outcome.prev_active,
                            after_active: outcome.merged_id,
                        });
                        self.autosave_dirty = true;
                        self.set_status("Merged group into raster layer.".to_string());
                        true
                    }
                    Err(e) => {
                        self.set_status(format!("Cannot merge group: {e}"));
                        false
                    }
                }
            }
        }
    }

    fn update_layer_meta(
        &mut self,
        id: LayerId,
        mutate: impl FnOnce(&mut layer_psd::Layer),
    ) -> (bool, bool) {
        let Some(layer) = self.doc.find_layer_mut(id) else {
            return (false, false);
        };
        let before = layer.meta_snapshot();
        mutate(layer);
        let after = layer.meta_snapshot();
        if before == after {
            return (false, false);
        }
        self.history
            .push_layer(LayerHistoryOp::SetMeta { id, before, after });
        self.autosave_dirty = true;
        (true, true)
    }

    fn record_inserted_layer(
        &mut self,
        inserted_id: LayerId,
        prev_active: LayerId,
        next_active: LayerId,
    ) {
        if let Some((parent_id, index)) = self.doc.layer_parent_and_index(inserted_id)
            && let Some(layer) = self.doc.find_layer(inserted_id).cloned()
        {
            self.history.push_layer(LayerHistoryOp::InsertLayer {
                parent_id,
                index,
                layer,
                prev_active,
                next_active,
            });
            self.autosave_dirty = true;
        }
    }

    fn apply_tree_reorder(&mut self, mutate: impl FnOnce(&mut Document) -> bool) -> bool {
        let before = self.doc.outline();
        let before_active = self.doc.active_layer;
        if !mutate(&mut self.doc) {
            return false;
        }
        let after = self.doc.outline();
        let after_active = self.doc.active_layer;
        self.history.push_layer(LayerHistoryOp::ReorderTree {
            before,
            after,
            before_active,
            after_active,
        });
        self.autosave_dirty = true;
        true
    }

    /// Returns the next scheduled autosave deadline when autosave is enabled and unsaved edits exist.
    #[must_use]
    pub fn next_autosave_deadline(&self) -> Option<Instant> {
        if !self.studio.autosave_enabled || !self.autosave_dirty {
            return None;
        }
        let secs = u64::from(self.studio.autosave_interval_secs.max(15));
        Some(self.last_autosave_at + std::time::Duration::from_secs(secs))
    }

    /// Runs an interval autosave if enabled, dirty, due, and no active pointer stroke is mid-flight.
    pub fn maybe_autosave(&mut self) -> bool {
        if !self.studio.autosave_enabled
            || !self.autosave_dirty
            || self.active_brush.is_some()
            || self.active_tool_session.is_some()
            || self.floating_transform.is_some()
        {
            return false;
        }
        let interval_secs = u64::from(self.studio.autosave_interval_secs.max(15));
        if self.last_autosave_at.elapsed().as_secs() < interval_secs {
            return false;
        }
        self.perform_autosave(false)
    }

    /// Immediately writes the overwriting autosave project if autosave is enabled and dirty (e.g. on app suspend).
    pub fn flush_autosave_if_dirty(&mut self) -> bool {
        if !self.studio.autosave_enabled || !self.autosave_dirty {
            return false;
        }
        self.perform_autosave(true)
    }

    /// Persists an active drawing session on background/suspend/low-memory so an older mobile OS
    /// killing the backgrounded activity can restore the drawing cleanly upon reopening.
    pub fn save_background_session(&mut self) {
        if self.studio.view.show_home_screen {
            self.clear_session_restore_flag();
            return;
        }
        if self.autosave_dirty || self.studio.readback().total_strokes() > 0 {
            let saved = self.perform_autosave(false);
            if saved {
                let target = self.resolved_autosave_target();
                let flag = default_session_flag_path(&target);
                let _ = std::fs::write(flag, b"1");
            }
        }
    }

    /// Clears the background session marker (e.g., on explicit clean desktop exit or returning to Home).
    pub fn clear_session_restore_flag(&self) {
        let target = self.resolved_autosave_target();
        let flag = default_session_flag_path(&target);
        let _ = std::fs::remove_file(flag);
    }

    fn try_restore_interrupted_session(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let target = self.resolved_autosave_target();
        let flag = default_session_flag_path(&target);
        if !flag.exists() || !target.exists() {
            return;
        }
        if let Ok(project) = load_slop_project(&target) {
            self.install_loaded_project(project, ctx);
            self.recomposite_tiles(None, ctx);
            self.set_status("Restored drawing session".to_string());
        }
    }

    fn resolved_autosave_target(&self) -> std::path::PathBuf {
        let raw = if self.studio.readback().autosave_path().trim().is_empty() {
            default_autosave_slop_path()
        } else {
            std::path::PathBuf::from(self.studio.readback().autosave_path().trim())
        };
        if raw.extension().is_none() {
            raw.with_extension("slop")
        } else {
            raw
        }
    }

    fn perform_autosave(&mut self, manual_feedback: bool) -> bool {
        let target = self.resolved_autosave_target();
        let project = SlopProject {
            width: self.doc.width,
            height: self.doc.height,
            timeline: self.timeline.clone(),
            frame_docs: self.snapshot_frame_docs(),
            export_excluded: self.studio.export_excluded.clone(),
            // Project font table (text-tool fonts loaded via the font picker).
            fonts: self.project_fonts.clone(),
        };
        match write_slop_project_atomic(&project, &target) {
            Ok(()) => {
                self.autosave_dirty = false;
                self.last_autosave_at = Instant::now();
                self.studio
                    .readback_mut()
                    .set_autosave_path(target.display().to_string());
                self.set_status(if manual_feedback {
                    format!("Autosaved to {}", target.display())
                } else {
                    format!(
                        "Autosaved ({}s interval)",
                        self.studio.autosave_interval_secs.max(15)
                    )
                });
                true
            }
            Err(err) => {
                log::error!("autosave failed ({}): {err}", target.display());
                self.last_autosave_at = Instant::now();
                if manual_feedback {
                    self.set_status(format!("Autosave failed: {err}"));
                }
                false
            }
        }
    }

    /// Returns `true` when animation playback is currently running.
    #[must_use]
    pub fn is_anim_playing(&self) -> bool {
        self.timeline.playback.playing
    }

    /// Returns `true` when Palm Rejection (stylus-only drawing) is enabled.
    #[must_use]
    pub fn palm_rejection_enabled(&self) -> bool {
        self.studio.palm_rejection
    }

    fn open_file_dialog_or_browser(&mut self, kind: DialogKind, default_name: &str) {
        #[cfg(target_os = "ios")]
        {
            self.studio.open_inapp_file_browser(kind, default_name);
        }
        #[cfg(not(target_os = "ios"))]
        {
            self.pending_dialog = Some(PendingDialog::spawn(kind, default_name));
        }
    }

    /// Polls any in-flight native file dialog and applies chosen paths; returns `true` if UI changed.
    pub fn poll_file_dialog(&mut self, ctx: &mut EditorGpuCtx<'_>) -> bool {
        let Some(dlg) = &self.pending_dialog else {
            return false;
        };
        let Some(res) = dlg.try_recv() else {
            return false;
        };
        let kind = dlg.kind;
        self.pending_dialog = None;

        match res {
            Ok(Some(raw_path)) => match kind.validate_picked_path(raw_path) {
                Ok(path) => self.apply_validated_dialog_path(kind, &path, ctx),
                Err(err) => {
                    self.set_status(err.to_string());
                }
            },
            Ok(None) => {}
            Err(err) => {
                self.set_status(err);
                self.studio.open_inapp_file_browser(kind, "");
            }
        }
        true
    }

    fn apply_validated_dialog_path(
        &mut self,
        kind: DialogKind,
        path: &std::path::Path,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        match kind {
            DialogKind::OpenBrush | DialogKind::PickBrushDir => {
                self.import_brush_path(path, ctx);
            }
            DialogKind::SaveBrush => {
                self.export_active_brush_path(path);
            }
            DialogKind::SaveBrushPack => {
                self.export_brush_pack_path(path);
            }
            DialogKind::OpenBrushTipImage => {
                self.load_custom_brush_tip_path(path, ctx);
            }
            DialogKind::OpenBrushGrainImage => {
                self.load_custom_brush_grain_path(path, ctx);
            }
            DialogKind::OpenCanvasBgTexture => {
                self.load_canvas_bg_texture_path(path, ctx);
            }
            DialogKind::OpenFontFile => {
                self.load_font_file(path, ctx);
            }
            DialogKind::OpenPsd => {
                self.load_psd_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            DialogKind::OpenAseprite => {
                self.load_aseprite_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            DialogKind::SavePsd => self.save_psd_path(path),
            DialogKind::SavePng => self.save_png_path(path),
            DialogKind::OpenSlop => {
                self.load_slop_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            DialogKind::SaveSlop => self.save_slop_path(path),
            DialogKind::ExportLayersZip => self.export_layers_zip_path(path),
            DialogKind::OpenModel3d => self.load_model_3d_path(path, ctx),
            DialogKind::New3dSlopModel => self.new_3dslop_from_model_path(path, ctx),
            DialogKind::Open3dSlop => self.load_3dslop_path(path, ctx),
            DialogKind::Save3dSlop => self.save_3dslop_path(path),
            DialogKind::SaveGif => self.save_3d_turntable_gif_path(path),
            DialogKind::SaveTimelapseMp4 => self.save_timelapse_mp4_path(path),
            DialogKind::SaveTimelapseGif => self.save_timelapse_gif_path(path),
            DialogKind::Save3dRenderPng => self.save_3d_render_png_path(path),
            DialogKind::PickAnimDir => {
                self.studio.anim_export_dir = path.display().to_string();
                self.set_status(format!("Export folder: {}", path.display()));
            }
            DialogKind::ImportCanvasImage => self.import_image_to_canvas_path(path, ctx),
            DialogKind::OpenReferenceImage => self.load_reference_image_path(path),
            DialogKind::OpenRefPanel => self.load_ref_panel_path(path),
            DialogKind::SaveRefPanel => self.save_ref_panel_path(path),
        }
    }

    fn new_empty_frame_doc(&self) -> Document {
        let [w, h] = self.studio.readback().document_size();
        let mut doc = Document::new_clamped(w, h);
        // The active document's background is the source of truth for the whole
        // animation; newly created frames inherit it instead of resetting to the
        // default checkerboard.
        doc.background = self.doc.background.clone();
        doc
    }

    /// Copies the active document's background onto every cached frame document
    /// so `.slop` snapshots and frame switches stay consistent (Phase C.2).
    fn propagate_background_to_frames(&mut self) {
        let bg = self.doc.background.clone();
        for frame_doc in self.frame_docs.values_mut() {
            frame_doc.background = bg.clone();
        }
    }

    /// Builds the GPU [`CanvasBgParams`] from the active document's background.
    fn canvas_bg_params(&self) -> CanvasBgParams {
        let bg = &self.doc.background;
        CanvasBgParams {
            mode: bg.mode(),
            tile_scale: bg.tile_scale(),
            paper_tooth: bg.paper_tooth(),
            tint: bg.tint(),
            tex_size: match bg {
                CanvasBackground::TiledTexture { width, height, .. } => {
                    [*width as f32, *height as f32]
                }
                _ => [1.0, 1.0],
            },
        }
    }

    /// Folds the active document's background into the GPU uniform parameters
    /// and uploads (or clears) its tiled texture. Call after the texture or mode
    /// changes; the params are read back by `update_uniforms` each frame.
    fn sync_canvas_background(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let params = self.canvas_bg_params();
        let texture = self.doc.background.texture();
        ctx.paint_gpu
            .set_canvas_background(ctx.device, ctx.queue, params, texture);
    }

    /// Pushes only the background uniform parameters to the GPU (no texture
    /// re-upload). Used for tint / tile-scale / paper-tooth edits where the
    /// texture pixels are unchanged, so slider drags stay cheap.
    fn push_canvas_bg_params(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let params = self.canvas_bg_params();
        ctx.paint_gpu.update_canvas_bg_params(params);
    }

    /// Propagates the active background to every frame document and re-syncs the
    /// GPU background uniforms (texture included). Used by mode/texture changes.
    fn apply_canvas_background(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.propagate_background_to_frames();
        self.sync_canvas_background(ctx);
    }

    /// Propagates the active background to every frame document and pushes only
    /// the GPU uniform parameters. Used by tint/scale/tooth edits.
    fn apply_canvas_bg_params(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        self.propagate_background_to_frames();
        self.push_canvas_bg_params(ctx);
    }

    fn snapshot_frame_docs(&self) -> BTreeMap<u32, Document> {
        let mut docs = self.frame_docs.clone();
        docs.insert(self.active_anim_frame, self.doc.clone());
        docs
    }

    fn clear_transient_edit_sessions(&mut self) {
        self.active_brush = None;
        self.active_tool_session = None;
        self.text_session = None;
        self.studio.readback_mut().clear_text_editing();
        self.floating_transform = None;
        self.transform_drag = None;
        self.transform_preview_dirty = false;
        self.select_drag = None;
        self.pending_tool_points.clear();
        self.brush_flush_pending = false;
        self.selection.clear();
    }

    fn install_document_state(
        &mut self,
        doc: Document,
        timeline: Timeline,
        active_anim_frame: u32,
        frame_docs: BTreeMap<u32, Document>,
        project_fonts: BTreeMap<u64, Vec<u8>>,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        let doc_w = doc.width.max(1);
        let doc_h = doc.height.max(1);
        self.studio.readback_mut().set_document_size([doc_w, doc_h]);
        self.studio.view.show_home_screen = false;
        self.doc = doc;
        self.timeline = timeline;
        self.active_anim_frame = active_anim_frame;
        self.frame_docs = frame_docs;
        self.frame_histories.clear();
        self.history = StudioHistory::default();
        self.sync_history_memory_budget();
        self.project_fonts = project_fonts;
        self.studio.view.collapsed_groups.clear();
        self.clear_transient_edit_sessions();
        ctx.paint_gpu.clear_gpu_tiles();
        self.apply_canvas_background(ctx);
        self.autosave_dirty = false;
        self.last_autosave_at = Instant::now();
        if self.studio.preferences.auto_fit_on_open {
            self.fit_camera_to_viewport(ctx.viewport);
        }
        self.timelapse.clear();
        if self.timelapse.config.enabled {
            self.timelapse.config.max_dim = self.studio.timelapse_max_dim.clamp(128, 1920);
            self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
            let _ = self.timelapse.capture_document(&self.doc);
        }
        self.sync_timelapse_snapshot();
    }

    pub fn switch_anim_frame(&mut self, target_frame: u32, ctx: &mut EditorGpuCtx<'_>) {
        let clamped = target_frame.min(self.timeline.total_frames.saturating_sub(1));
        if self.text_session.is_some() {
            self.cancel_text_session(ctx);
        }
        self.timeline.playback.current_frame = clamped;
        if clamped == self.active_anim_frame {
            return;
        }

        self.clear_transient_edit_sessions();

        let next_doc = self
            .frame_docs
            .remove(&clamped)
            .unwrap_or_else(|| self.new_empty_frame_doc());
        let prev_doc = std::mem::replace(&mut self.doc, next_doc);
        self.frame_docs.insert(self.active_anim_frame, prev_doc);

        let next_hist = self.frame_histories.remove(&clamped).unwrap_or_default();
        let prev_hist = std::mem::replace(&mut self.history, next_hist);
        self.frame_histories
            .insert(self.active_anim_frame, prev_hist);

        self.active_anim_frame = clamped;
        ctx.paint_gpu.clear_gpu_tiles();
    }

    fn delete_active_anim_frame(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        if self.text_session.is_some() {
            self.cancel_text_session(ctx);
        }
        let cur = self.timeline.playback.current_frame;
        if self.timeline.delete_frame(cur).is_err() {
            return;
        }
        let next_frame = self.timeline.playback.current_frame;
        self.clear_transient_edit_sessions();

        let mut old_docs = std::mem::take(&mut self.frame_docs);
        let mut old_hists = std::mem::take(&mut self.frame_histories);
        if self.active_anim_frame != cur {
            let placeholder = self.new_empty_frame_doc();
            old_docs.insert(
                self.active_anim_frame,
                std::mem::replace(&mut self.doc, placeholder),
            );
            old_hists.insert(self.active_anim_frame, std::mem::take(&mut self.history));
        }
        let mut shifted = BTreeMap::new();
        for (f, doc) in old_docs {
            if f < cur {
                shifted.insert(f, doc);
            } else if f > cur {
                shifted.insert(f - 1, doc);
            }
        }
        let mut shifted_hists = BTreeMap::new();
        for (f, hist) in old_hists {
            if f < cur {
                shifted_hists.insert(f, hist);
            } else if f > cur {
                shifted_hists.insert(f - 1, hist);
            }
        }
        self.doc = shifted
            .remove(&next_frame)
            .unwrap_or_else(|| self.new_empty_frame_doc());
        self.history = shifted_hists.remove(&next_frame).unwrap_or_default();
        self.frame_docs = shifted;
        self.frame_histories = shifted_hists;
        self.active_anim_frame = next_frame;
        ctx.paint_gpu.clear_gpu_tiles();
        self.set_status(format!("Deleted frame {}", cur + 1));
    }

    pub fn recomposite_tiles(&mut self, coords: Option<&[TileCoord]>, ctx: &mut EditorGpuCtx<'_>) {
        let mut target = recomposite_target!(self, ctx);
        recomposite_tiles_with_state(&mut target, coords);
    }

    fn add_anim_keyframe_cel(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let frame = self.timeline.playback.current_frame;
        let Some(track) = self.timeline.tracks.first() else {
            return;
        };
        let track_id = track.id;
        let target_frame = if let Some(cur) = track.cel_at(frame) {
            cur.end_frame()
        } else {
            frame
        };
        if target_frame >= self.timeline.total_frames {
            self.timeline.total_frames = target_frame + 1;
        }
        self.switch_anim_frame(target_frame, ctx);
        let layer_id = self.doc.active_layer;
        if self
            .timeline
            .add_cel(track_id, target_frame, 1, Some(layer_id))
            .is_ok()
        {
            self.set_status(format!(
                "Added animation keyframe on frame {}",
                target_frame + 1
            ));
        }
    }

    fn adjust_active_cel_hold(&mut self, delta: i32) {
        let frame = self.timeline.playback.current_frame;
        let Some(track) = self.timeline.tracks.first_mut() else {
            return;
        };
        let Some(cel) = track.cel_at(frame) else {
            return;
        };
        let cel_id = cel.id;
        let next_dur = (cel.duration as i32 + delta).max(1) as u32;
        if let Err(err) = track.set_cel_duration(cel_id, next_dur) {
            self.set_status(format!("Hold adjust blocked: {err}"));
        } else if let Some(updated) = track.cels.iter().find(|c| c.id == cel_id) {
            let end = updated.end_frame();
            if end > self.timeline.total_frames {
                self.timeline.total_frames = end;
            }
        }
    }

    fn export_anim_png_sequence(&mut self) {
        let dir = std::path::PathBuf::from(&self.studio.anim_export_dir);
        let stem = self.studio.anim_export_stem.trim();
        let prefix = if stem.is_empty() { "frame" } else { stem };
        let docs = self.snapshot_frame_docs();
        match render_per_frame_animation_frames(
            &self.timeline,
            &docs,
            &self.doc,
            self.studio.anim_sheet_cfg.frame_range,
        )
        .and_then(|frames| export_png_sequence(&frames, &dir, prefix))
        {
            Ok(paths) => {
                let mut sync_err: Option<String> = None;
                let mut synced = 0usize;
                for p in &paths {
                    match crate::mobile_stubs::sync_android_anim_file(p, "image/png") {
                        Ok(true) => synced += 1,
                        Ok(false) => {}
                        Err(e) => {
                            if sync_err.is_none() {
                                sync_err = Some(e);
                            }
                        }
                    }
                }
                self.set_status(if let Some(err) = sync_err {
                    format!(
                        "PNG export saved locally ({} files), Android sync error: {err}",
                        paths.len()
                    )
                } else if synced > 0 {
                    format!("Exported {synced} PNG frame(s) to selected Android folder")
                } else {
                    format!("Exported {} PNG frame(s) to {}", paths.len(), dir.display())
                });
            }
            Err(err) => {
                self.set_status(format!("PNG sequence export error: {err}"));
            }
        }
    }

    fn export_anim_sprite_sheet(&mut self) {
        let dir = std::path::PathBuf::from(&self.studio.anim_export_dir);
        let stem = self.studio.anim_export_stem.trim();
        let stem = if stem.is_empty() {
            "sprite_sheet"
        } else {
            stem
        };
        let docs = self.snapshot_frame_docs();
        if self.studio.anim_sheet_per_layer {
            let res = build_per_layer_sprite_sheets(
                &self.timeline,
                &docs,
                &self.doc,
                &self.studio.anim_sheet_cfg,
            )
            .and_then(|layers| {
                std::fs::create_dir_all(&dir)?;
                let mut written = Vec::with_capacity(layers.len() * 2);
                let mut dims = (0u32, 0u32);
                let mut frame_cnt = 0usize;
                for l in layers {
                    dims = (l.sheet.width, l.sheet.height);
                    frame_cnt = l.sheet.manifest.frames.len();
                    let png_p = dir.join(format!("{stem}_{}.png", l.file_stem));
                    let json_p = dir.join(format!("{stem}_{}.json", l.file_stem));
                    let png_bytes =
                        encode_rgba8_png(l.sheet.width, l.sheet.height, &l.sheet.rgba8)?;
                    std::fs::write(&png_p, png_bytes)?;
                    std::fs::write(&json_p, l.sheet.manifest.to_json())?;
                    written.push((png_p, json_p));
                }
                Ok((written, dims, frame_cnt))
            });
            match res {
                Ok((written, (sw, sh), fcnt)) => {
                    let mut sync_err: Option<String> = None;
                    let mut synced = 0usize;
                    for (png_p, json_p) in &written {
                        for (p, mime) in [(png_p, "image/png"), (json_p, "application/json")] {
                            match crate::mobile_stubs::sync_android_anim_file(p, mime) {
                                Ok(true) => synced += 1,
                                Ok(false) => {}
                                Err(e) if sync_err.is_none() => sync_err = Some(e),
                                Err(_) => {}
                            }
                        }
                    }
                    self.set_status(if let Some(err) = sync_err {
                        format!(
                            "Exported {} layer sheets ({sw}x{sh}), Android sync error: {err}",
                            written.len()
                        )
                    } else if synced > 0 {
                        format!(
                            "Exported {} uniform {sw}x{sh} layer sheets ({fcnt} frames) to Android folder",
                            written.len()
                        )
                    } else {
                        format!(
                            "Exported {} uniform {sw}x{sh} layer sheets ({fcnt} frames) to {}",
                            written.len(),
                            dir.display()
                        )
                    });
                }
                Err(err) => {
                    self.set_status(format!("Sprite sheet export error: {err}"));
                }
            }
            return;
        }

        let res = render_per_frame_animation_frames(
            &self.timeline,
            &docs,
            &self.doc,
            self.studio.anim_sheet_cfg.frame_range,
        )
        .and_then(|frames| build_sprite_sheet(&self.timeline, &frames, &self.studio.anim_sheet_cfg))
        .and_then(|sheet| {
            std::fs::create_dir_all(&dir)?;
            let png_p = dir.join(format!("{stem}.png"));
            let json_p = dir.join(format!("{stem}.json"));
            let png_bytes = encode_rgba8_png(sheet.width, sheet.height, &sheet.rgba8)?;
            std::fs::write(&png_p, png_bytes)?;
            std::fs::write(&json_p, sheet.manifest.to_json())?;
            Ok((png_p, json_p, sheet.manifest))
        });
        match res {
            Ok((png_p, json_p, manifest)) => {
                let sync_png = crate::mobile_stubs::sync_android_anim_file(&png_p, "image/png");
                let sync_json =
                    crate::mobile_stubs::sync_android_anim_file(&json_p, "application/json");
                self.set_status(match (sync_png, sync_json) {
                    (Ok(true), Ok(true)) => format!(
                        "Exported {}x{} sheet ({} frames) to selected Android folder",
                        manifest.sheet_width,
                        manifest.sheet_height,
                        manifest.frames.len()
                    ),
                    (Err(e), _) | (_, Err(e)) => {
                        format!("Sprite sheet saved locally, Android sync error: {e}")
                    }
                    _ => format!(
                        "Exported {}x{} sheet ({} frames): {}, {}",
                        manifest.sheet_width,
                        manifest.sheet_height,
                        manifest.frames.len(),
                        png_p.display(),
                        json_p.display()
                    ),
                });
            }
            Err(err) => {
                self.set_status(format!("Sprite sheet export error: {err}"));
            }
        }
    }

    /// Selects preset `idx` from [`StudioState::presets`] and uploads its tip and grain bitmaps to GPU.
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
    fn ensure_active_preset_idx(&mut self) -> usize {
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

    fn default_active_brush_export_name(&self) -> String {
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
            Ok(()) => match crate::mobile_stubs::sync_android_saved_file(&target) {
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
            Ok(()) => match crate::mobile_stubs::sync_android_saved_file(&target) {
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

    fn read_tip_bitmap_from_path(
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

    /// Switches the canvas background between checkerboard (`0`), solid color
    /// (`1`), and tiled texture (`2`), preserving the current tint, tile scale,
    /// paper tooth, and texture pixels so toggling modes never loses edits.
    pub fn set_canvas_bg_mode(&mut self, mode: u32, ctx: &mut EditorGpuCtx<'_>) {
        let tint = self.doc.background.tint();
        let tile_scale = self.doc.background.tile_scale();
        let paper_tooth = self.doc.background.paper_tooth();
        let (rgba, width, height) = match self.doc.background.texture() {
            Some((pixels, w, h)) => (pixels.to_vec(), w, h),
            None => (vec![255u8; 4], 1, 1), // 1x1 opaque white seed texture
        };
        self.doc.background = match mode {
            1 => CanvasBackground::SolidColor { tint },
            2 => CanvasBackground::TiledTexture {
                rgba,
                width,
                height,
                tile_scale,
                tint,
                paper_tooth,
            }
            .sanitized(),
            _ => CanvasBackground::TransparentCheckerboard,
        };
        self.apply_canvas_background(ctx);
        let name = match mode {
            1 => "solid color",
            2 => "tiled texture",
            _ => "transparent checkerboard",
        };
        self.set_status(format!("Canvas background: {name}"));
    }

    /// Sets the linear-RGBA tint used by the solid and tiled background modes.
    pub fn set_canvas_bg_tint(&mut self, tint: [f32; 4], ctx: &mut EditorGpuCtx<'_>) {
        match &mut self.doc.background {
            CanvasBackground::SolidColor { tint: t } => *t = tint,
            CanvasBackground::TiledTexture { tint: t, .. } => *t = tint,
            CanvasBackground::TransparentCheckerboard => {}
        }
        self.apply_canvas_bg_params(ctx);
    }

    /// Sets how many canvas pixels one tiled-texture repeat covers (clamped >= 1).
    pub fn set_canvas_bg_tile_scale(&mut self, scale: f32, ctx: &mut EditorGpuCtx<'_>) {
        if let CanvasBackground::TiledTexture { tile_scale, .. } = &mut self.doc.background {
            *tile_scale = scale.max(1.0);
        }
        self.apply_canvas_bg_params(ctx);
    }

    /// Sets the height-map impasto strength `[0.0, MAX_PAPER_TOOTH]` solved from
    /// background texture values for the tiled background mode.
    pub fn set_canvas_bg_paper_tooth(&mut self, tooth: f32, ctx: &mut EditorGpuCtx<'_>) {
        if let CanvasBackground::TiledTexture { paper_tooth, .. } = &mut self.doc.background {
            *paper_tooth = tooth.clamp(0.0, paint_core::MAX_PAPER_TOOTH);
        }
        self.apply_canvas_bg_params(ctx);
    }

    /// Loads an image file (PNG/JPEG/WebP/BMP) as the tiled canvas background
    /// texture, preserving any existing tile scale / tint / tooth settings.
    pub fn load_canvas_bg_texture_path(
        &mut self,
        path: &std::path::Path,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        let cap = self.studio.max_gpu_tex_dim.clamp(256, 4096);
        match decode_image_file_rgba(path, [cap, cap]) {
            Ok(img) => {
                let (tile_scale, tint, paper_tooth) = match &self.doc.background {
                    CanvasBackground::TiledTexture {
                        tile_scale,
                        tint,
                        paper_tooth,
                        ..
                    } => (*tile_scale, *tint, *paper_tooth),
                    _ => (256.0, [1.0, 1.0, 1.0, 1.0], 0.6),
                };
                self.doc.background = CanvasBackground::TiledTexture {
                    rgba: img.srgb,
                    width: img.width,
                    height: img.height,
                    tile_scale,
                    tint,
                    paper_tooth,
                }
                .sanitized();
                self.apply_canvas_background(ctx);
                self.set_status(format!(
                    "Canvas background texture {}x{} loaded from {}",
                    img.width,
                    img.height,
                    path.display()
                ));
            }
            Err(err) => {
                self.set_status(format!("Canvas background texture error: {err}"));
            }
        }
    }

    fn save_brush_library_to_disk(&mut self) {
        self.studio.sync_active_brush_preset();
        let Some(path) = default_brush_library_path() else {
            self.set_status("Brush settings synced to session preset memory".to_string());
            return;
        };
        let items: Vec<_> = self
            .studio
            .presets
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let src = self.studio.preset_sources.get(i).cloned().unwrap_or(None);
                (p.clone(), src)
            })
            .collect();
        match brush_io::save_brush_library(&path, &items) {
            Ok(()) => {
                self.set_status(format!(
                    "Saved {} brush preset(s) to {}",
                    items.len(),
                    path.display()
                ));
            }
            Err(err) => {
                self.set_status(format!("Brush save error: {err}"));
            }
        }
    }

    /// Removes a single brush preset by index, updating selection and GPU tip/grain masks.
    pub fn delete_brush_preset(&mut self, idx: usize, ctx: &mut EditorGpuCtx<'_>) {
        let Some((removed_name, next_idx)) = self.studio.remove_brush_preset(idx) else {
            return;
        };
        if let Some(next) = next_idx {
            self.apply_brush_preset(next, ctx);
        } else {
            ctx.paint_gpu.set_brush_tip(ctx.device, None);
            ctx.paint_gpu.set_brush_grain(ctx.device, None);
        }
        self.set_status(format!("Deleted brush preset \"{removed_name}\""));
    }

    /// Removes all presets imported from `source_path`, updating active selection and GPU masks.
    pub fn delete_brush_pack(&mut self, source_path: &str, ctx: &mut EditorGpuCtx<'_>) {
        let (removed_count, next_idx) = self.studio.remove_brush_pack(source_path);
        if removed_count == 0 {
            return;
        }
        if let Some(next) = next_idx {
            self.apply_brush_preset(next, ctx);
        } else {
            ctx.paint_gpu.set_brush_tip(ctx.device, None);
            ctx.paint_gpu.set_brush_grain(ctx.device, None);
        }
        let label = std::path::Path::new(source_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(source_path);
        self.set_status(format!("Deleted {removed_count} brush(es) from {label}"));
    }

    /// Imports an `.abr`, `.sut`, `.brush`, or `.brushset` file from disk, appends presets, and activates the first.
    pub fn import_brush_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        let trimmed = path.to_string_lossy();
        let clean = std::path::Path::new(trimmed.trim().trim_matches('"').trim_matches('\''));
        match brush_io::import_brush_file(clean) {
            Ok(pack) => {
                let count = pack.brushes.len();
                if count == 0 {
                    self.set_status(format!("No brush presets found in {}", clean.display()));
                    return;
                }
                let src_key = clean.display().to_string();
                let first_idx = self.studio.presets.len();
                self.studio.presets.extend(pack.brushes);
                self.studio.preset_sources.resize_with(first_idx, || None);
                self.studio
                    .preset_sources
                    .extend(std::iter::repeat_n(Some(src_key.clone()), count));
                self.studio.readback_mut().set_brush_path(src_key);
                self.apply_brush_preset(first_idx, ctx);
                self.set_status(format!(
                    "Imported {count} brush(es) from {}",
                    clean.display()
                ));
            }
            Err(err) => {
                self.set_status(format!("Brush import error: {err}"));
            }
        }
    }

    /// Updates active hovered drag-and-drop file path for visual overlay feedback.
    pub fn set_hovered_drop(&mut self, path: Option<std::path::PathBuf>) {
        self.hovered_drop_file = path;
    }

    /// Imports a dropped `.abr`, `.sut`, `.brush`, `.brushset`, or `.psd` file from the OS window manager.
    pub fn import_dropped_file(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("abr" | "sut" | "brush" | "brushset") => self.import_brush_path(path, ctx),
            Some("psd") => {
                self.load_psd_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            Some("aseprite" | "ase" | "aesprite") => {
                self.load_aseprite_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            Some("slop") => {
                self.load_slop_path(path, ctx);
                self.recomposite_tiles(None, ctx);
            }
            Some("3dslop") => {
                self.load_3dslop_path(path, ctx);
            }
            Some("obj" | "fbx") => {
                if self.studio.studio_mode == StudioMode::TexturePaint3D
                    || self.studio.view.show_home_screen
                {
                    self.new_3dslop_from_model_path(path, ctx);
                } else {
                    self.load_model_3d_path(path, ctx);
                }
            }
            Some("png" | "jpg" | "jpeg") => {
                self.import_image_to_canvas_path(path, ctx);
            }
            _ => {
                self.set_status(format!(
                    "Unsupported file drop: {} (expected .slop, .png/.jpg, .obj/.fbx, .abr/.sut/.brush, or .psd)",
                    path.display()
                ));
            }
        }
    }

    fn insert_linear_image_layer(
        &mut self,
        layer_name: &str,
        img_w: u32,
        img_h: u32,
        pixels: &[[f32; 4]],
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        let doc_w = self.doc.width;
        let doc_h = self.doc.height;
        let new_id = self.doc.add_raster_layer(layer_name);
        self.doc.active_layer = new_id;
        let off_x = (doc_w as i32 - img_w as i32) / 2;
        let off_y = (doc_h as i32 - img_h as i32) / 2;
        if let Some(layer) = self.doc.find_layer_mut(new_id)
            && let LayerKind::Raster(grid) = &mut layer.kind
        {
            write_linear_image_centered(
                grid,
                [doc_w, doc_h],
                [img_w, img_h],
                pixels,
                [off_x, off_y],
            );
        }
        self.studio.view.show_home_screen = false;
        self.autosave_dirty = true;
        self.recomposite_tiles(None, ctx);
    }

    fn import_image_to_canvas_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        let cap = [
            self.doc.width.min(self.studio.max_gpu_tex_dim).max(64),
            self.doc.height.min(self.studio.max_gpu_tex_dim).max(64),
        ];
        match decode_image_file_rgba(path, cap) {
            Ok(img) => {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Imported Image");
                self.insert_linear_image_layer(
                    &format!("Img: {name}"),
                    img.width,
                    img.height,
                    &img.linear,
                    ctx,
                );
                self.set_status(format!(
                    "Imported {}x{} image onto layer \"Img: {name}\"",
                    img.width, img.height
                ));
            }
            Err(err) => {
                self.set_status(format!("Image import error: {err}"));
            }
        }
    }

    fn load_reference_image_path(&mut self, path: &std::path::Path) {
        let cap = self.studio.max_gpu_tex_dim.clamp(256, 2048);
        match decode_image_file_rgba(path, [cap, cap]) {
            Ok(img) => {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Reference")
                    .to_string();
                self.studio.reference_board.add_image(
                    name.clone(),
                    img.width,
                    img.height,
                    img.srgb,
                    img.linear,
                    None,
                );
                self.studio.view.show_reference_window = true;
                self.set_status(format!("Added reference image {name}"));
            }
            Err(err) => {
                self.set_status(format!("Reference load error: {err}"));
            }
        }
    }

    fn load_ref_panel_path(&mut self, path: &std::path::Path) {
        match crate::ref_panel::load_sloppanel(path) {
            Ok(board) => {
                let count = board.items.len();
                let name = if board.board_name.is_empty() {
                    path.file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("board.sloppanel")
                        .to_string()
                } else {
                    board.board_name.clone()
                };
                self.studio.reference_board = {
                    let mut board = board;
                    board.downscale_images_to_max_dim(self.studio.max_gpu_tex_dim.clamp(256, 4096));
                    board.version = self.studio.reference_board.version.saturating_add(1);
                    board
                };
                self.studio.view.show_reference_window = true;
                self.set_status(format!("Loaded {name} ({count} item(s))"));
            }
            Err(err) => {
                self.set_status(format!("Reference board load error: {err}"));
            }
        }
    }

    fn save_ref_panel_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("sloppanel")
        } else {
            path.to_path_buf()
        };
        if let Err(err) = crate::ref_panel::save_sloppanel(&target, &self.studio.reference_board) {
            self.set_status(format!("Reference board save error: {err}"));
            return;
        }
        let name = target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("board.sloppanel")
            .to_string();
        self.studio.reference_board.board_name = name.clone();
        match crate::mobile_stubs::sync_android_saved_file(&target) {
            Ok(true) => self.set_status(format!("Saved reference board to Android ({name})")),
            Ok(false) => self.set_status(format!("Saved reference board to {}", target.display())),
            Err(err) => self.set_status(format!("Saved locally, Android write error: {err}")),
        }
    }

    fn reference_to_canvas_layer(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let Some(ref_img) = self.studio.reference_board.selected_or_top_image().cloned() else {
            return;
        };
        self.insert_linear_image_layer(
            &format!("Ref: {}", ref_img.name),
            ref_img.width,
            ref_img.height,
            &ref_img.linear_pixels,
            ctx,
        );
        self.set_status(format!(
            "Placed reference \"{}\" onto new layer",
            ref_img.name
        ));
    }

    fn save_slop_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("slop")
        } else {
            path.to_path_buf()
        };
        let project = SlopProject {
            width: self.doc.width,
            height: self.doc.height,
            timeline: self.timeline.clone(),
            frame_docs: self.snapshot_frame_docs(),
            export_excluded: self.studio.export_excluded.clone(),
            // Project font table (text-tool fonts loaded via the font picker).
            fonts: self.project_fonts.clone(),
        };
        match save_slop_project(&project, &target) {
            Ok(()) => {
                let s = target.display().to_string();
                self.studio.readback_mut().set_slop_path(s.clone());
                self.studio.record_recent_slop(&s);
                save_recent_slop_files(self.studio.readback().recent_slop_files());
                match crate::mobile_stubs::sync_android_saved_file(&target) {
                    Ok(true) => {
                        let name = target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("project.slop");
                        self.set_status(format!("Saved {name} to Android storage"));
                    }
                    Ok(false) => {
                        self.set_status(format!("Saved project {}", target.display()));
                    }
                    Err(err) => {
                        self.set_status(format!("Saved locally, Android write error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("Project save error: {err}"));
            }
        }
    }

    fn reset_new_canvas(&mut self, w: u32, h: u32, ctx: &mut EditorGpuCtx<'_>) {
        let cw = w.max(64);
        let ch = h.max(64);
        let doc = Document::new_clamped(cw, ch);
        let mut timeline = Timeline::new_clamped(4, 12.0);
        let track_id = timeline.tracks[0].id;
        let _ = timeline.add_cel(track_id, 0, 1, Some(doc.active_layer));

        self.studio.studio_mode = StudioMode::Canvas2D;
        self.studio.tex_paint_show_uv_2d = false;
        self.studio.ruler = rulers_3d::PerspectiveRuler::for_canvas(cw as f32, ch as f32);
        self.studio.export_excluded.clear();
        self.clear_session_restore_flag();
        self.install_document_state(doc, timeline, 0, BTreeMap::new(), BTreeMap::new(), ctx);
        self.recomposite_tiles(None, ctx);
        self.set_status(format!("Created {cw}x{ch} canvas"));
    }

    fn install_loaded_project(&mut self, mut project: SlopProject, ctx: &mut EditorGpuCtx<'_>) {
        let target_frame = project
            .timeline
            .playback
            .current_frame
            .min(project.timeline.total_frames.saturating_sub(1));
        let active_doc = project
            .frame_docs
            .remove(&target_frame)
            .unwrap_or_else(|| Document::new_clamped(project.width, project.height));
        project.timeline.playback.current_frame = target_frame;
        self.studio.export_excluded = project.export_excluded;
        self.studio.studio_mode = StudioMode::Canvas2D;
        self.studio.tex_paint_show_uv_2d = false;
        let fonts = std::mem::take(&mut project.fonts);
        self.install_document_state(
            active_doc,
            project.timeline,
            target_frame,
            project.frame_docs,
            fonts,
            ctx,
        );
    }

    fn load_slop_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        match load_slop_project(path) {
            Ok(project) => {
                let s = path.display().to_string();
                self.studio.readback_mut().set_slop_path(s.clone());
                self.studio.record_recent_slop(&s);
                save_recent_slop_files(self.studio.readback().recent_slop_files());
                self.install_loaded_project(project, ctx);
                self.set_status(format!("Loaded project {}", path.display()));
            }
            Err(err) => {
                self.set_status(format!("Project load error: {err}"));
            }
        }
    }

    fn load_aseprite_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        match load_aseprite_file(path) {
            Ok(imported) => {
                let frames = imported.project.timeline.total_frames;
                let layers = imported.layer_count;
                let w = imported.project.width;
                let h = imported.project.height;
                self.install_loaded_project(imported.project, ctx);
                if frames > 1 {
                    self.studio.view.show_timeline_bar = true;
                }
                if !imported.palette.is_empty() {
                    let pal_name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Aseprite")
                        .to_string();
                    let colors: Vec<[u8; 4]> = imported
                        .palette
                        .into_iter()
                        .take(MAX_PALETTE_COLORS)
                        .collect();
                    self.studio.palettes.decks.push(ColorPalette {
                        name: pal_name,
                        colors,
                    });
                    self.studio.palettes.active = self.studio.palettes.decks.len() - 1;
                    save_palettes_to_disk(&self.studio.palettes.decks);
                }
                self.set_status(format!(
                    "Imported Aseprite ({w}x{h}, {layers} layers, {frames} frames)"
                ));
            }
            Err(err) => {
                self.set_status(format!("Aseprite import error: {err}"));
            }
        }
    }

    fn load_model_3d_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        match load_mesh_file(path) {
            Ok(mut loaded) => {
                if self.studio.auto_ao_on_load {
                    loaded.compute_ambient_occlusion(self.studio.ao_quality_samples);
                }
                self.set_status(format!(
                    "Loaded 3D model \"{}\" ({} tris, {} parts, {} blendshapes, {} joints)",
                    loaded.name,
                    loaded.indices.len() / 3,
                    loaded.parts.len(),
                    loaded.blendshapes.len(),
                    loaded.skeleton.joints.len()
                ));
                self.mesh_3d = loaded;
                self.studio.selected_joint_idx = 0;
                self.studio.camera_3d.enabled = true;
                self.studio.camera_3d.target = [0.0, 0.5, 0.0];
                if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                    ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
                }
            }
            Err(err) => {
                self.set_status(format!("3D import error: {err}"));
            }
        }
    }

    fn new_3dslop_from_model_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        match load_mesh_file(path) {
            Ok(loaded) => {
                let src = path.display().to_string();
                self.create_new_3dslop_from_mesh(loaded, &src, ctx);
            }
            Err(err) => {
                self.set_status(format!("3D model load error: {err}"));
            }
        }
    }

    fn create_new_3dslop_from_mesh(
        &mut self,
        mut mesh: Mesh3D,
        source_label: &str,
        ctx: &mut EditorGpuCtx<'_>,
    ) {
        mesh.ensure_valid_uvs();
        if self.studio.auto_ao_on_load && mesh.vertex_ao.is_empty() {
            mesh.compute_ambient_occlusion(self.studio.ao_quality_samples);
        }
        let sz = self
            .studio
            .tex_paint_size_preset
            .clamp(256, self.studio.max_gpu_tex_dim.clamp(256, 4096));
        // Both constructors only fail on zero/invalid dimensions and `sz` is
        // clamped to >= 256, so failure is unreachable in practice; surface it
        // as a typed status message instead of panicking.
        let Ok(doc) = Document::new(sz.max(1), sz.max(1)) else {
            self.set_status("3D texture canvas could not be created".to_string());
            return;
        };
        let Ok(timeline) = Timeline::new(1, 12.0) else {
            self.set_status("3D texture timeline could not be created".to_string());
            return;
        };
        self.install_document_state(doc, timeline, 0, BTreeMap::new(), BTreeMap::new(), ctx);

        self.mesh_3d = mesh;
        self.model_3d_source = source_label.to_string();
        self.studio.studio_mode = StudioMode::TexturePaint3D;
        self.studio.tex_paint_show_uv_2d = false;
        self.studio.view.show_timeline_bar = false;
        self.studio.view.show_rulers_3d_window = false;
        self.studio.camera_3d.enabled = true;
        self.studio.camera_3d.frame_mesh(&self.mesh_3d);

        if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
            ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
            ref_3d.ensure_paint_texture(ctx.device, ctx.queue, sz, sz);
            ref_3d.clear_paint_texture(ctx.queue);
        }
        self.recomposite_tiles(None, ctx);
        self.set_status(format!(
            "3D Texture Paint: \"{}\" ({} tris, {}x{} UV canvas)",
            self.mesh_3d.name,
            self.mesh_3d.indices.len() / 3,
            sz,
            sz
        ));
    }

    fn save_3dslop_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("3dslop")
        } else {
            path.to_path_buf()
        };
        let proj = Slop3dProject {
            tex_width: self.doc.width,
            tex_height: self.doc.height,
            model_source: self.model_3d_source.clone(),
            mesh: self.mesh_3d.clone(),
            camera: self.studio.camera_3d,
            document: self.doc.clone(),
        };
        match save_slop3d_project(&proj, &target) {
            Ok(()) => {
                let s = target.display().to_string();
                self.studio.readback_mut().set_slop3d_path(s.clone());
                self.studio.record_recent_3dslop(&s);
                save_recent_3dslop_files(self.studio.readback().recent_3dslop_files());
                match crate::mobile_stubs::sync_android_saved_file(&target) {
                    Ok(true) => {
                        self.set_status("Saved .3dslop to Android storage".to_string());
                    }
                    Ok(false) => {
                        self.set_status(format!("Saved .3dslop project {}", target.display()));
                    }
                    Err(err) => {
                        self.set_status(format!(
                            ".3dslop saved locally, Android sync error: {err}"
                        ));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("Save .3dslop error: {err}"));
            }
        }
    }

    fn load_3dslop_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        match load_slop3d_project(path) {
            Ok(mut proj) => {
                let s = path.display().to_string();
                self.studio.readback_mut().set_slop3d_path(s.clone());
                self.studio.record_recent_3dslop(&s);
                save_recent_3dslop_files(self.studio.readback().recent_3dslop_files());
                if self.studio.auto_ao_on_load && proj.mesh.vertex_ao.is_empty() {
                    proj.mesh
                        .compute_ambient_occlusion(self.studio.ao_quality_samples);
                }
                self.mesh_3d = proj.mesh;
                self.model_3d_source = proj.model_source;
                let timeline = Timeline::first_frame();
                self.install_document_state(
                    proj.document,
                    timeline,
                    0,
                    BTreeMap::new(),
                    BTreeMap::new(),
                    ctx,
                );

                self.studio
                    .readback_mut()
                    .set_document_size([proj.tex_width, proj.tex_height]);
                self.studio.camera_3d = proj.camera;
                self.studio.studio_mode = StudioMode::TexturePaint3D;
                self.studio.tex_paint_show_uv_2d = false;
                self.studio.view.show_timeline_bar = false;
                self.studio.view.show_rulers_3d_window = false;

                if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                    ref_3d.upload_mesh(ctx.device, &self.mesh_3d);
                }
                if let Some(ref_3d) = ctx.ref_3d_gpu.as_deref_mut() {
                    ref_3d.ensure_paint_texture(
                        ctx.device,
                        ctx.queue,
                        proj.tex_width,
                        proj.tex_height,
                    );
                    ref_3d.clear_paint_texture(ctx.queue);
                }
                self.recomposite_tiles(None, ctx);
                self.set_status(format!(
                    "Opened .3dslop \"{}\" ({}x{})",
                    self.mesh_3d.name, proj.tex_width, proj.tex_height
                ));
            }
            Err(err) => {
                self.set_status(format!("Open .3dslop error: {err}"));
            }
        }
    }

    fn save_3d_render_png_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("png")
        } else {
            path.to_path_buf()
        };
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let tex = self.doc.flatten_srgb_u8();
        let out_sz = self.studio.turntable_size.clamp(128, 2048);
        let frame = render_mesh_to_rgba(
            &self.mesh_3d,
            &self.studio.camera_3d,
            &tex,
            self.doc.width,
            self.doc.height,
            out_sz,
            out_sz,
        );
        match encode_rgba8_png(out_sz, out_sz, &frame)
            .map_err(|e| e.to_string())
            .and_then(|bytes| std::fs::write(&target, bytes).map_err(|e| e.to_string()))
        {
            Ok(()) => {
                self.studio
                    .readback_mut()
                    .set_png_path(target.display().to_string());
                match crate::mobile_stubs::sync_android_saved_file(&target) {
                    Ok(true) => {
                        self.set_status("Exported 3D render PNG to Android storage".to_string());
                    }
                    Ok(false) => {
                        self.set_status(format!("Exported 3D render PNG {}", target.display()));
                    }
                    Err(err) => {
                        self.set_status(format!("3D PNG saved locally, Android sync error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("3D PNG export error: {err}"));
            }
        }
    }

    fn save_3d_turntable_gif_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("gif")
        } else {
            path.to_path_buf()
        };
        let tex = self.doc.flatten_srgb_u8();
        let sz = self.studio.turntable_size.clamp(128, 1024);
        let n_frames = self.studio.turntable_frames.clamp(8, 72);
        let frames = render_turntable_frames(
            &self.mesh_3d,
            &self.studio.camera_3d,
            &tex,
            self.doc.width,
            self.doc.height,
            sz,
            sz,
            n_frames,
        );
        match export_3d_turntable_gif(&frames, sz, sz, self.studio.turntable_fps, &target) {
            Ok(()) => {
                self.studio
                    .readback_mut()
                    .set_gif_path(target.display().to_string());
                match crate::mobile_stubs::sync_android_saved_file(&target) {
                    Ok(true) => {
                        self.set_status(format!(
                            "Exported {n_frames}-frame 3D GIF to Android storage"
                        ));
                    }
                    Ok(false) => {
                        self.set_status(format!(
                            "Exported {n_frames}-frame 3D turntable GIF {}",
                            target.display()
                        ));
                    }
                    Err(err) => {
                        self.set_status(format!("GIF saved locally, Android sync error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("3D GIF export error: {err}"));
            }
        }
    }

    fn export_3d_png_sequence_now(&mut self) {
        let dir = std::path::PathBuf::from(&self.studio.anim_export_dir);
        let stem = self.studio.anim_export_stem.trim();
        let prefix = if stem.is_empty() { "turntable" } else { stem };
        let tex = self.doc.flatten_srgb_u8();
        let sz = self.studio.turntable_size.clamp(128, 2048);
        let n_frames = self.studio.turntable_frames.clamp(8, 72);
        let frames = render_turntable_frames(
            &self.mesh_3d,
            &self.studio.camera_3d,
            &tex,
            self.doc.width,
            self.doc.height,
            sz,
            sz,
            n_frames,
        );
        match export_3d_png_sequence(&frames, sz, sz, &dir, prefix) {
            Ok(paths) => {
                let mut sync_err: Option<String> = None;
                let mut synced = 0usize;
                for p in &paths {
                    match crate::mobile_stubs::sync_android_anim_file(p, "image/png") {
                        Ok(true) => synced += 1,
                        Ok(false) => {}
                        Err(e) => {
                            if sync_err.is_none() {
                                sync_err = Some(e);
                            }
                        }
                    }
                }
                self.set_status(if let Some(err) = sync_err {
                    format!(
                        "3D PNG sequence saved locally ({} files), Android sync error: {err}",
                        paths.len()
                    )
                } else if synced > 0 {
                    format!("Exported {synced} 3D turntable PNG(s) to selected Android folder")
                } else {
                    format!(
                        "Exported {} 3D turntable PNG(s) to {}",
                        paths.len(),
                        dir.display()
                    )
                });
            }
            Err(err) => {
                self.set_status(format!("3D PNG sequence error: {err}"));
            }
        }
    }

    fn save_png_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("png")
        } else {
            path.to_path_buf()
        };
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let rgba8 = self.doc.flatten_srgb_u8();
        match encode_rgba8_png(self.doc.width, self.doc.height, &rgba8)
            .map_err(|e| e.to_string())
            .and_then(|bytes| std::fs::write(&target, bytes).map_err(|e| e.to_string()))
        {
            Ok(()) => {
                let s = target.display().to_string();
                self.studio.readback_mut().set_png_path(s);
                match crate::mobile_stubs::sync_android_saved_file(&target) {
                    Ok(true) => {
                        let name = target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("artwork.png");
                        self.set_status(format!("Exported {name} to Android storage"));
                    }
                    Ok(false) => {
                        self.set_status(format!("Exported PNG {}", target.display()));
                    }
                    Err(err) => {
                        self.set_status(format!("PNG saved locally, Android write error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("PNG export error: {err}"));
            }
        }
    }

    fn export_layers_zip_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("zip")
        } else {
            path.to_path_buf()
        };
        match export_layers_zip(
            &self.doc,
            &self.studio.export_excluded,
            self.studio.export_include_hidden,
            &target,
        ) {
            Ok(entries) => {
                self.studio
                    .readback_mut()
                    .set_export_zip_path(target.display().to_string());
                match crate::mobile_stubs::sync_android_saved_file(&target) {
                    Ok(true) => {
                        let name = target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("layers.zip");
                        self.set_status(format!(
                            "Exported {} layer PNG(s) to Android storage ({name})",
                            entries.len()
                        ));
                    }
                    Ok(false) => {
                        self.set_status(format!(
                            "Exported {} layer PNG(s) to {}",
                            entries.len(),
                            target.display()
                        ));
                    }
                    Err(err) => {
                        self.set_status(format!("Exported locally, Android write error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("ZIP layer export error: {err}"));
            }
        }
    }

    fn save_psd_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("psd")
        } else {
            path.to_path_buf()
        };
        match export_psd(&self.doc)
            .and_then(|bytes| std::fs::write(&target, bytes).map_err(layer_psd::PsdError::Io))
        {
            Ok(()) => {
                self.studio
                    .readback_mut()
                    .set_psd_path(target.display().to_string());
                match crate::mobile_stubs::sync_android_saved_file(&target) {
                    Ok(true) => {
                        let name = target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("artwork.psd");
                        self.set_status(format!("Saved {name} to Android storage"));
                    }
                    Ok(false) => {
                        self.set_status(format!("Saved {}", target.display()));
                    }
                    Err(err) => {
                        self.set_status(format!("Saved locally, Android write error: {err}"));
                    }
                }
            }
            Err(err) => {
                self.set_status(format!("Save error: {err}"));
            }
        }
    }

    fn load_psd_path(&mut self, path: &std::path::Path, ctx: &mut EditorGpuCtx<'_>) {
        match std::fs::read(path)
            .map_err(layer_psd::PsdError::Io)
            .and_then(|bytes| import_psd(&bytes))
        {
            Ok(loaded) => {
                self.studio
                    .readback_mut()
                    .set_psd_path(path.display().to_string());
                let mut timeline = Timeline::new_clamped(4, 12.0);
                let track_id = timeline.tracks[0].id;
                let _ = timeline.add_cel(track_id, 0, 1, Some(loaded.active_layer));
                self.install_document_state(
                    loaded,
                    timeline,
                    0,
                    BTreeMap::new(),
                    BTreeMap::new(),
                    ctx,
                );
                self.set_status(format!("Loaded {}", path.display()));
            }
            Err(err) => {
                self.set_status(format!("Load error: {err}"));
            }
        }
    }
}

fn dab_dynamics_from_brush(d: &brush_io::BrushDynamics) -> DabDynamics {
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

struct RecompositeTarget<'a> {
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
struct EditTransaction {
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
struct CommitSideEffects {
    stroked: bool,
    mutated: bool,
}

#[derive(Default)]
struct ToolSessionCommitOutcome {
    picked_color: Option<paint_pigment::LinearRgba>,
    stroked: bool,
    mutated: bool,
    touched_tiles: Vec<TileCoord>,
}

fn recomposite_touched_on_target(target: &mut RecompositeTarget<'_>, touched: &[TileCoord]) {
    if !touched.is_empty() {
        recomposite_tiles_with_state(target, Some(touched));
    }
}

fn commit_entry_on_target(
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

fn apply_history_dispatch_on_target(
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

fn finish_brush_stroke_after_readback(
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

fn commit_brush_stroke_on_target(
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

fn recomposite_tiles_with_state(target: &mut RecompositeTarget<'_>, coords: Option<&[TileCoord]>) {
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

fn commit_tool_session_and_recomposite(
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

fn tool_kind_to_wire(tool: ToolKind) -> u8 {
    match tool {
        ToolKind::Brush => 0,
        ToolKind::Eraser => 1,
        ToolKind::Smudge => 2,
        ToolKind::Blur => 3,
        ToolKind::Liquify => 4,
        ToolKind::BucketFill => 5,
        ToolKind::LassoFill => 6,
        ToolKind::Eyedropper => 7,
        ToolKind::Select => 8,
        ToolKind::Transform => 9,
        ToolKind::Text => 10,
    }
}

/// Splits tile patches into bounded chunks so multi-tile strokes and fills never exceed
/// `collab_proto::MAX_OP_BYTES`. Always emits at least 1 patch per chunk even if a single
/// wet/impasto tile exceeds `max_payload_bytes`.
fn chunk_tile_patches(
    patches: Vec<collab_proto::TilePatchWire>,
    max_payload_bytes: usize,
    max_patches: usize,
) -> Vec<Vec<collab_proto::TilePatchWire>> {
    let max_patches = max_patches.max(1);
    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut current_bytes = 0usize;

    for patch in patches {
        let patch_bytes = 16usize.saturating_add(patch.deflated_payload.len());
        if !current.is_empty()
            && (current.len() >= max_patches
                || current_bytes.saturating_add(patch_bytes) > max_payload_bytes)
        {
            chunks.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current_bytes = current_bytes.saturating_add(patch_bytes);
        current.push(patch);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn collect_layer_ids(layers: &[layer_psd::Layer], out: &mut Vec<u64>) {
    for layer in layers {
        out.push(layer.id.0);
        if let LayerKind::Group { children } = &layer.kind {
            collect_layer_ids(children, out);
        }
    }
}

impl EditorState {
    fn sync_timelapse_snapshot(&mut self) {
        let (width, height) = self.timelapse.dimensions();
        self.studio.timelapse = crate::studio_state::TimelapseUiSnapshot {
            recording: self.timelapse.config.enabled,
            frame_count: self.timelapse.frame_count(),
            width,
            height,
            memory_bytes: self.timelapse.memory_bytes(),
        };
    }

    fn maybe_capture_timelapse(&mut self) {
        if !self.timelapse.config.enabled {
            return;
        }
        self.timelapse.config.max_dim = self.studio.timelapse_max_dim.clamp(128, 1920);
        self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
        if self.timelapse.capture_document(&self.doc) {
            self.sync_timelapse_snapshot();
        }
    }

    fn save_timelapse_mp4_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("mp4")
        } else {
            path.to_path_buf()
        };
        self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
        let n_frames = self.timelapse.frame_count();
        match self.timelapse.export_mp4(&target) {
            Ok(()) => match crate::mobile_stubs::sync_android_saved_file(&target) {
                Ok(true) => self.set_status(format!(
                    "Exported {n_frames}-frame timelapse MP4 to Android storage"
                )),
                Ok(false) => self.set_status(format!(
                    "Exported {n_frames}-frame timelapse MP4 {}",
                    target.display()
                )),
                Err(err) => {
                    self.set_status(format!("MP4 saved locally, Android sync error: {err}"))
                }
            },
            Err(err) => self.set_status(format!("Timelapse MP4 export error: {err}")),
        }
    }

    fn save_timelapse_gif_path(&mut self, path: &std::path::Path) {
        let target = if path.extension().is_none() {
            path.with_extension("gif")
        } else {
            path.to_path_buf()
        };
        self.timelapse.config.fps = self.studio.timelapse_fps.clamp(1, 60);
        let n_frames = self.timelapse.frame_count();
        match self.timelapse.export_gif(&target) {
            Ok(()) => match crate::mobile_stubs::sync_android_saved_file(&target) {
                Ok(true) => self.set_status(format!(
                    "Exported {n_frames}-frame timelapse GIF to Android storage"
                )),
                Ok(false) => self.set_status(format!(
                    "Exported {n_frames}-frame timelapse GIF {}",
                    target.display()
                )),
                Err(err) => {
                    self.set_status(format!("GIF saved locally, Android sync error: {err}"))
                }
            },
            Err(err) => self.set_status(format!("Timelapse GIF export error: {err}")),
        }
    }

    fn encode_collab_snapshot(&mut self) -> Result<(collab_proto::CollabMode, Vec<u8>), String> {
        match self.studio.studio_mode {
            StudioMode::TexturePaint3D => {
                let proj = anim_timeline::Slop3dProject {
                    tex_width: self.doc.width.clamp(64, 4096),
                    tex_height: self.doc.height.clamp(64, 4096),
                    model_source: self.model_3d_source.clone(),
                    mesh: self.mesh_3d.clone(),
                    camera: self.studio.camera_3d,
                    document: self.doc.clone(),
                };
                anim_timeline::encode_slop3d_project(&proj)
                    .map(|b| (collab_proto::CollabMode::Paint3D, b))
                    .map_err(|e| format!("3D snapshot encode failed: {e}"))
            }
            StudioMode::Canvas2D => {
                let proj = anim_timeline::SlopProject {
                    width: self.doc.width,
                    height: self.doc.height,
                    timeline: self.timeline.clone(),
                    frame_docs: self.snapshot_frame_docs(),
                    export_excluded: self.studio.export_excluded.clone(),
                    fonts: self.project_fonts.clone(),
                };
                anim_timeline::encode_slop_project(&proj)
                    .map(|b| (collab_proto::CollabMode::Canvas2D, b))
                    .map_err(|e| format!("2D snapshot encode failed: {e}"))
            }
        }
    }

    fn handle_collab_actions(
        &mut self,
        host_room: bool,
        join_room: Option<String>,
        leave_room: bool,
        kick_peer: Option<collab_proto::PeerId>,
        set_locked: Option<bool>,
        reassign_layer: Option<(LayerId, collab_proto::PeerId)>,
    ) {
        if leave_room {
            self.collab.disconnect();
            self.set_status("Left collab room".to_string());
        }
        if host_room {
            match self.encode_collab_snapshot() {
                Ok((mode, snapshot_bytes)) => {
                    let mut existing_ids = Vec::new();
                    collect_layer_ids(&self.doc.layers, &mut existing_ids);
                    for fdoc in self.frame_docs.values() {
                        collect_layer_ids(&fdoc.layers, &mut existing_ids);
                    }
                    existing_ids.sort_unstable();
                    existing_ids.dedup();
                    let url = self.studio.preferences.collab_server_url.clone();
                    let lan = self.studio.preferences.collab_lan_fallback;
                    let name = self.studio.preferences.collab_display_name.clone();
                    self.collab.host_room(
                        &url,
                        lan,
                        name,
                        mode,
                        self.active_anim_frame,
                        existing_ids,
                        snapshot_bytes,
                    );
                    self.set_status("Creating collab room...".to_string());
                }
                Err(err) => self.set_status(err),
            }
        }
        if let Some(raw_code) = join_room {
            match collab_proto::RoomCode::parse(&raw_code) {
                Ok(code) => {
                    let url = self.studio.preferences.collab_server_url.clone();
                    let lan = self.studio.preferences.collab_lan_fallback;
                    let name = self.studio.preferences.collab_display_name.clone();
                    self.collab.join_room(&url, lan, code, name);
                    self.set_status(format!("Joining room {code}..."));
                }
                Err(_) => {
                    self.set_status("Enter a valid 6-digit hexadecimal room code".to_string());
                }
            }
        }
        if let Some(pid) = kick_peer {
            self.collab
                .send_host_command(collab_proto::HostCommand::Kick(pid));
        }
        if let Some(locked) = set_locked {
            self.collab
                .send_host_command(collab_proto::HostCommand::SetLocked(locked));
        }
        if let Some((lid, new_owner)) = reassign_layer {
            self.collab
                .send_host_command(collab_proto::HostCommand::ReassignLayer {
                    layer_id: lid.0,
                    new_owner,
                });
        }
    }

    fn broadcast_layer_tiles(&self, layer_id: LayerId, coords: &[TileCoord]) {
        if !self.collab.is_connected() || coords.is_empty() {
            return;
        }
        let Some(layer) = self.doc.find_layer(layer_id) else {
            return;
        };
        let LayerKind::Raster(grid) = &layer.kind else {
            return;
        };
        let mut patches = Vec::with_capacity(coords.len());
        for &coord in coords {
            if let Ok(patch) = collab_proto::encode_tile_patch(coord, grid.get_tile(coord)) {
                patches.push(patch);
            }
        }
        if patches.is_empty() {
            return;
        }
        for chunk in chunk_tile_patches(patches, 384 * 1024, 64) {
            self.collab.send_op(collab_proto::CollabOp::TileDelta {
                frame: self.active_anim_frame,
                layer_id: layer_id.0,
                patches: chunk,
            });
        }
    }

    fn poll_collab_events(&mut self, ctx: &mut EditorGpuCtx<'_>) {
        let events = self.collab.poll_events();
        for ev in events {
            match ev {
                crate::collab::CollabEvent::StatusChanged { status, message } => {
                    self.collab.status = status;
                    self.collab.status_line = message.clone();
                    self.set_status(message);
                }
                crate::collab::CollabEvent::Disconnected { reason } => {
                    self.collab.disconnect();
                    self.collab.status_line = reason.clone();
                    log::warn!("Collab disconnected: {reason}");
                    self.set_status(reason);
                }
                crate::collab::CollabEvent::Server(msg) => {
                    match &msg {
                        collab_proto::ServerMsg::RoomCreated {
                            peer_id, color_rgb, ..
                        } => {
                            let mut ids = Vec::new();
                            collect_layer_ids(&self.doc.layers, &mut ids);
                            for fdoc in self.frame_docs.values() {
                                collect_layer_ids(&fdoc.layers, &mut ids);
                            }
                            for id in ids {
                                self.collab.ownership.assign(id, *peer_id);
                            }
                            self.collab.peers = vec![collab_proto::PeerInfo {
                                id: *peer_id,
                                name: self.studio.preferences.collab_display_name.clone(),
                                role: collab_proto::CollabRole::Host,
                                color_rgb: *color_rgb,
                            }];
                        }
                        collab_proto::ServerMsg::RoomJoined {
                            mode,
                            active_frame,
                            assigned_layer_id,
                            snapshot_bytes,
                            ..
                        } => {
                            match mode {
                                collab_proto::CollabMode::Canvas2D => {
                                    match anim_timeline::decode_slop_project(snapshot_bytes) {
                                        Ok(proj) => {
                                            let mut frame_docs = proj.frame_docs;
                                            let doc = frame_docs
                                                .remove(active_frame)
                                                .unwrap_or_else(|| {
                                                    Document::new_clamped(proj.width, proj.height)
                                                });
                                            self.studio.studio_mode = StudioMode::Canvas2D;
                                            self.install_document_state(
                                                doc,
                                                proj.timeline,
                                                *active_frame,
                                                frame_docs,
                                                proj.fonts,
                                                ctx,
                                            );
                                        }
                                        Err(err) => {
                                            log::warn!(
                                                "Failed decoding collab 2D snapshot ({} bytes): {err}",
                                                snapshot_bytes.len()
                                            );
                                            self.set_status(format!(
                                                "Collab canvas snapshot failed to load: {err}"
                                            ));
                                        }
                                    }
                                }
                                collab_proto::CollabMode::Paint3D => {
                                    match anim_timeline::decode_slop3d_project(snapshot_bytes) {
                                        Ok(proj) => {
                                            self.studio.studio_mode = StudioMode::TexturePaint3D;
                                            self.mesh_3d = proj.mesh;
                                            self.model_3d_source = proj.model_source;
                                            if let Some(r3d) = ctx.ref_3d_gpu.as_deref_mut() {
                                                r3d.upload_mesh(ctx.device, &self.mesh_3d);
                                            }
                                            let tl = Timeline::new_clamped(1, 12.0);
                                            self.install_document_state(
                                                proj.document,
                                                tl,
                                                0,
                                                BTreeMap::new(),
                                                BTreeMap::new(),
                                                ctx,
                                            );
                                            self.tex_3d_paint_dirty = true;
                                        }
                                        Err(err) => {
                                            log::warn!(
                                                "Failed decoding collab 3D snapshot ({} bytes): {err}",
                                                snapshot_bytes.len()
                                            );
                                            self.set_status(format!(
                                                "Collab 3D snapshot failed to load: {err}"
                                            ));
                                        }
                                    }
                                }
                            }
                            if let Some(lid) = assigned_layer_id {
                                let layer_id = LayerId(*lid);
                                if self.doc.find_layer(layer_id).is_none() {
                                    let name = format!(
                                        "{}'s Layer",
                                        self.studio.preferences.collab_display_name
                                    );
                                    self.doc
                                        .layers
                                        .push(layer_psd::Layer::new_raster(layer_id, name));
                                }
                                self.doc.active_layer = layer_id;
                            }
                            self.recomposite_tiles(None, ctx);
                        }
                        collab_proto::ServerMsg::PeerJoined {
                            peer,
                            assigned_layer_id: Some(lid),
                        } => {
                            let layer_id = LayerId(*lid);
                            if self.doc.find_layer(layer_id).is_none() {
                                let name = format!("{}'s Layer", peer.name);
                                self.doc
                                    .layers
                                    .push(layer_psd::Layer::new_raster(layer_id, name));
                                self.recomposite_tiles(None, ctx);
                            }
                        }
                        collab_proto::ServerMsg::RequestSnapshot => {
                            if let Ok((_, bytes)) = self.encode_collab_snapshot() {
                                self.collab
                                    .send_snapshot_update(self.active_anim_frame, bytes);
                            }
                        }
                        collab_proto::ServerMsg::OpBroadcast { op, .. } => {
                            self.apply_remote_collab_op(op, ctx);
                        }
                        _ => {}
                    }
                    if let Some(toast) = self.collab.handle_server_bookkeeping(&msg) {
                        self.set_status(toast);
                    }
                }
            }
        }
    }

    fn apply_remote_collab_op(&mut self, op: &collab_proto::CollabOp, ctx: &mut EditorGpuCtx<'_>) {
        match op {
            collab_proto::CollabOp::TileDelta {
                frame,
                layer_id,
                patches,
            } => {
                let target_doc = if *frame == self.active_anim_frame {
                    &mut self.doc
                } else if let Some(d) = self.frame_docs.get_mut(frame) {
                    d
                } else {
                    return;
                };
                if target_doc.find_layer(LayerId(*layer_id)).is_none() {
                    let inferred_name = self
                        .collab
                        .ownership
                        .owner_of(*layer_id)
                        .and_then(|pid| self.collab.peers.iter().find(|p| p.id == pid))
                        .map(|p| format!("{}'s Layer", p.name))
                        .unwrap_or_else(|| "Peer Layer".to_string());
                    target_doc.layers.push(layer_psd::Layer::new_raster(
                        LayerId(*layer_id),
                        inferred_name,
                    ));
                }
                let Some(layer) = target_doc.find_layer_mut(LayerId(*layer_id)) else {
                    return;
                };
                let LayerKind::Raster(grid) = &mut layer.kind else {
                    return;
                };
                let mut touched = Vec::with_capacity(patches.len());
                for patch in patches {
                    if collab_proto::apply_tile_patch(grid, patch).is_ok() {
                        touched.push(patch.coord);
                    }
                }
                if *frame == self.active_anim_frame && !touched.is_empty() {
                    self.recomposite_tiles(Some(&touched), ctx);
                    self.tex_3d_paint_dirty = true;
                }
            }
            collab_proto::CollabOp::Layer { frame, cmd } => {
                let is_active = *frame == self.active_anim_frame;
                let target_doc = if is_active {
                    &mut self.doc
                } else if let Some(d) = self.frame_docs.get_mut(frame) {
                    d
                } else {
                    return;
                };
                match cmd {
                    collab_proto::CollabLayerCmd::AddRaster { id, name } => {
                        if target_doc.find_layer(LayerId(*id)).is_none() {
                            target_doc
                                .layers
                                .push(layer_psd::Layer::new_raster(LayerId(*id), name.clone()));
                        }
                    }
                    collab_proto::CollabLayerCmd::Rename { id, new_name } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.name = new_name.clone();
                        }
                    }
                    collab_proto::CollabLayerCmd::ToggleVisible { id } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.visible = !l.visible;
                        }
                    }
                    collab_proto::CollabLayerCmd::ToggleClipping { id } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.clipping_mask = !l.clipping_mask;
                        }
                    }
                    collab_proto::CollabLayerCmd::ToggleAlphaLock { id } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.alpha_lock = !l.alpha_lock;
                        }
                    }
                    collab_proto::CollabLayerCmd::SetBlendMode { id, mode } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.blend_mode = *mode;
                        }
                    }
                    collab_proto::CollabLayerCmd::SetOpacity { id, opacity } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id)) {
                            l.opacity = opacity.clamp(0.0, 1.0);
                        }
                    }
                    collab_proto::CollabLayerCmd::SetAdjustment { id, correction } => {
                        if let Some(l) = target_doc.find_layer_mut(LayerId(*id))
                            && let LayerKind::Adjustment(cur) = &mut l.kind
                        {
                            *cur = correction.clone();
                        }
                    }
                    collab_proto::CollabLayerCmd::Delete { id } => {
                        let _ = target_doc.remove_layer(LayerId(*id));
                    }
                    collab_proto::CollabLayerCmd::MoveRelative {
                        source,
                        target,
                        above,
                    } => {
                        target_doc.move_layer_relative(LayerId(*source), LayerId(*target), *above);
                    }
                    collab_proto::CollabLayerCmd::GroupOnto { source, target } => {
                        target_doc.group_layers(LayerId(*source), LayerId(*target));
                    }
                    collab_proto::CollabLayerCmd::MoveUp { id } => {
                        target_doc.move_layer_up(LayerId(*id));
                    }
                    collab_proto::CollabLayerCmd::MoveDown { id } => {
                        target_doc.move_layer_down(LayerId(*id));
                    }
                    collab_proto::CollabLayerCmd::AddGroup {
                        id,
                        child_id,
                        name,
                        child_name,
                    } => {
                        if target_doc.find_layer(LayerId(*id)).is_none() {
                            let child = layer_psd::Layer::new_raster(
                                LayerId(*child_id),
                                child_name.clone(),
                            );
                            target_doc.layers.push(layer_psd::Layer::new_group(
                                LayerId(*id),
                                name.clone(),
                                vec![child],
                            ));
                        }
                    }
                    collab_proto::CollabLayerCmd::AddAdjustment {
                        id,
                        name,
                        correction,
                    } => {
                        if target_doc.find_layer(LayerId(*id)).is_none() {
                            target_doc.layers.push(layer_psd::Layer::new_adjustment(
                                LayerId(*id),
                                name.clone(),
                                correction.clone(),
                            ));
                        }
                    }
                    collab_proto::CollabLayerCmd::MergeDown { id, merged_id } => {
                        if let Ok(outcome) = target_doc.merge_layer_down(LayerId(*id)) {
                            let new_id = LayerId(*merged_id);
                            if let Some(m) = target_doc.find_layer_mut(outcome.merged_id) {
                                m.id = new_id;
                            }
                            if target_doc.active_layer == outcome.merged_id {
                                target_doc.active_layer = new_id;
                            }
                        }
                    }
                    collab_proto::CollabLayerCmd::MergeGroup { id, merged_id } => {
                        if let Ok(outcome) = target_doc.merge_group(LayerId(*id)) {
                            let new_id = LayerId(*merged_id);
                            if let Some(m) = target_doc.find_layer_mut(outcome.merged_id) {
                                m.id = new_id;
                            }
                            if target_doc.active_layer == outcome.merged_id {
                                target_doc.active_layer = new_id;
                            }
                        }
                    }
                }
                if is_active {
                    self.recomposite_tiles(None, ctx);
                    self.tex_3d_paint_dirty = true;
                }
            }
            collab_proto::CollabOp::Timeline(top) => match top {
                collab_proto::CollabTimelineOp::ExtendTimeline => {
                    self.timeline.total_frames = self.timeline.total_frames.saturating_add(1);
                }
                collab_proto::CollabTimelineOp::SetFps { fps } => {
                    self.timeline.fps = fps.clamp(1.0, 60.0);
                }
                collab_proto::CollabTimelineOp::DeleteFrame { frame } => {
                    let _ = self.timeline.delete_frame(*frame);
                }
                collab_proto::CollabTimelineOp::AddKeyframe { frame } => {
                    if let Some(track) = self.timeline.tracks.first() {
                        let _ =
                            self.timeline
                                .add_cel(track.id, *frame, 1, Some(self.doc.active_layer));
                    }
                }
                collab_proto::CollabTimelineOp::AdjustHold { frame, delta } => {
                    if let Some(track) = self.timeline.tracks.first_mut()
                        && let Some(cel) = track
                            .cels
                            .iter_mut()
                            .find(|c| *frame >= c.start_frame && *frame <= c.end_frame())
                    {
                        cel.duration = (cel.duration as i32 + *delta).clamp(1, 120) as u32;
                    }
                }
            },
            collab_proto::CollabOp::Scene3d(sop) => match sop {
                collab_proto::CollabScene3dOp::SetPartVisible { index, visible } => {
                    if let Some(part) = self.mesh_3d.parts.get_mut(*index as usize) {
                        part.visible = *visible;
                    }
                }
                collab_proto::CollabScene3dOp::SetBlendshape { index, weight } => {
                    if let Some(bs) = self.mesh_3d.blendshapes.get_mut(*index as usize) {
                        bs.weight = *weight;
                    }
                }
                collab_proto::CollabScene3dOp::SetAoStrength { ao_strength } => {
                    self.studio.camera_3d.ao_strength = ao_strength.clamp(0.0, 1.0);
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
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
