//! egui studio UI ("sloppaint"): dark glassmorphism theme, top menu/context bar,
//! left vertical floating tool pill, right HSV Color Wheel + Triangle + Segmented
//! Pigment Picker + Layers with live raster thumbnails, floating Tools HUD & Brush
//! Editor (toggleable, open by default), Adjustments, and Animation Timeline.

use anim_timeline::{
    OnionStepMode, PlaybackLoopMode, SpriteSheetConfig, SpriteSheetLayout, Timeline,
};
use brush_io::{BrushDynamics, BrushSourceFormat, ImportedBrush, TipBitmap};
use glam::Vec3;
use layer_psd::{BlendMode, Document, Layer, LayerId, LayerKind, ValueCorrection};
use paint_core::TileGrid;
use paint_core::wet_paint::BrushPresetParams;
use paint_pigment::{BetweenColorPicker, ColorMixer, DefaultColorMixer, LinearRgba, MixMode};
use rulers_3d::{Camera3D, GuideKind, Mesh3D, PerspectiveMode, PerspectiveRuler, SymmetryMode};

use crate::native_dialog::DialogKind;
use crate::profiling::ProfilerSnapshot;
use std::collections::{HashMap, HashSet};
use std::f32::consts::TAU;
use std::path::PathBuf;
use tools_engine::{
    LiquifyMode, SelectShape, SelectionMask, SelectionOp, SelectionOptions, SmudgeMixMode,
    TextAlign, ToolKind, ToolParams,
};

// ── Palette Constants (sloppaint dark glassmorphism) ──────────────────────────────────────────────

const BG_TOP_BAR: egui::Color32 = egui::Color32::from_rgb(20, 24, 40);
const BG_CARD: egui::Color32 = egui::Color32::from_rgba_premultiplied(24, 29, 46, 242);
const BG_CARD_ALT: egui::Color32 = egui::Color32::from_rgb(31, 37, 58);
const BG_WELL: egui::Color32 = egui::Color32::from_rgb(16, 20, 34);
const BORDER_CARD: egui::Color32 = egui::Color32::from_rgba_premultiplied(64, 75, 112, 130);
const ACCENT_VIOLET: egui::Color32 = egui::Color32::from_rgb(138, 108, 255);
const ACCENT_INDIGO: egui::Color32 = egui::Color32::from_rgb(104, 126, 255);
const ACCENT_SOFT: egui::Color32 = egui::Color32::from_rgba_premultiplied(128, 106, 255, 58);
const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(234, 238, 249);
const TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(142, 152, 180);

/// Single hover fill for every widget role (theme, icon buttons, dock tiles).
const HOVER_FILL: egui::Color32 = egui::Color32::from_rgb(46, 54, 84);
/// Warm gold of the lopsided brand star (matches the app icon).
const STAR_GOLD: egui::Color32 = egui::Color32::from_rgb(248, 198, 132);
/// Wordmark lavender shared by the top bar and launcher title.
const BRAND_WORDMARK: egui::Color32 = egui::Color32::from_rgb(198, 180, 255);
/// Dark ink drawn on top of bright accent fills (gradient CTAs, dock tiles).
const INK_ON_ACCENT: egui::Color32 = egui::Color32::from_rgb(20, 22, 36);
/// Error treatment shared by the status toast and launcher status line.
const ERROR_TEXT: egui::Color32 = egui::Color32::from_rgb(255, 196, 200);
const ERROR_STROKE: egui::Color32 = egui::Color32::from_rgb(240, 100, 110);

/// Named font family of the bundled brand display font (Mango Fill, CC0),
/// registered by `sloppaint_egui_context`. Used for the wordmark and headings.
pub const BRAND_FONT_NAME: &str = "MangoFill";

/// The brand display font family (wordmark + headings only; body text keeps
/// the default proportional font for readability at small sizes).
#[must_use]
pub fn brand_font() -> egui::FontFamily {
    egui::FontFamily::Name(BRAND_FONT_NAME.into())
}

/// Brand-font rich text at `size`, for wordmarks and section headings.
#[must_use]
pub fn brand_rich(text: impl Into<String>, size: f32) -> egui::RichText {
    egui::RichText::new(text).family(brand_font()).size(size)
}

/// Sub-tab inside the floating Brush Editor panel.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum BrushEditorTab {
    #[default]
    Basic,
    ShapeTaper,
    ScatterJitter,
    ColorGrain,
    Presets,
}

/// Temporary slider parameters for destructive Value Correction UI.
#[derive(Debug, Clone)]
pub struct AdjustmentDraft {
    pub brightness: f32,
    pub contrast: f32,
    pub levels_black: f32,
    pub levels_gamma: f32,
    pub levels_white: f32,
    pub hue_deg: f32,
    pub saturation: f32,
    pub lightness: f32,
}

impl Default for AdjustmentDraft {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 0.0,
            levels_black: 0.0,
            levels_gamma: 1.0,
            levels_white: 1.0,
            hue_deg: 0.0,
            saturation: 0.0,
            lightness: 0.0,
        }
    }
}

/// Read-only snapshot of live canvas overlays (selection, lasso, transform box) for egui drawing.
#[derive(Debug, Default, Clone)]
pub struct CanvasOverlay {
    pub cursor_screen_pos: Option<[f32; 2]>,
    pub brush_screen_radius: f32,
    pub show_brush_ring: bool,
    pub lasso_screen_pts: Vec<[f32; 2]>,
    pub select_rect_screen: Option<([f32; 2], [f32; 2])>,
    pub select_is_ellipse: bool,
    pub selection_bounds_screen: Option<([f32; 2], [f32; 2])>,
    pub transform_corners_screen: Option<[[f32; 2]; 4]>,
    pub transform_rotate_handle_screen: Option<[f32; 2]>,
    pub transform_active: bool,
    pub transform_translate: [f32; 2],
    pub transform_scale: [f32; 2],
    pub transform_rotation_deg: f32,
    pub undo_count: usize,
    pub redo_count: usize,
    pub has_clipboard: bool,
    pub hovered_drop_label: Option<String>,
    pub guide_segments_screen: Vec<([f32; 2], [f32; 2], GuideKind)>,
    pub vanishing_points_screen: Vec<[f32; 2]>,
    /// Text-tool box outline (top-left, top-right, bottom-right, bottom-left).
    pub text_box_corners_screen: Option<[[f32; 2]; 4]>,
    /// Text-tool caret top and bottom endpoints (canvas-space caret rect).
    pub text_caret_screen: Option<[f32; 2]>,
    pub text_caret_bottom_screen: Option<[f32; 2]>,
    pub profiler: ProfilerSnapshot,
}

/// Built-in cross-platform / Android file browser & save modal state.
#[derive(Debug, Clone)]
pub struct FileBrowserModal {
    pub kind: DialogKind,
    pub dir: PathBuf,
    pub filename: String,
    pub error: Option<String>,
}

/// Loaded floating reference image panel state.
#[derive(Debug, Clone)]
pub struct ReferenceImageData {
    pub name: String,
    pub path: String,
    pub width: u32,
    pub height: u32,
    /// Linear RGBA pixels row-major for eyedropper sampling.
    pub linear_pixels: Vec<[f32; 4]>,
    /// sRGBA pixels row-major for preview texture upload.
    pub srgb_rgba: Vec<u8>,
    pub zoom: f32,
    pub grayscale: bool,
    pub flip_h: bool,
    pub version: u64,
}

/// Persistent studio state manipulated by [`draw_studio_ui`] and the renderer.
#[derive(Debug, Clone)]
pub struct StudioState {
    pub active_tool: ToolKind,
    pub tool_params: ToolParams,
    pub select_options: SelectionOptions,
    pub picker: BetweenColorPicker,
    pub brush: BrushPresetParams,
    pub brush_dynamics: BrushDynamics,
    pub presets: Vec<ImportedBrush>,
    pub preset_sources: Vec<Option<String>>,
    pub active_preset: Option<usize>,
    pub brush_path: String,
    pub impasto_strength: f32,
    pub document_size: [u32; 2],
    pub total_strokes: u64,
    pub psd_path: String,
    pub png_path: String,
    pub slop_path: String,
    pub export_zip_path: String,
    pub export_excluded: HashSet<LayerId>,
    pub export_include_hidden: bool,
    pub status_message: Option<String>,
    pub adj_draft: AdjustmentDraft,
    pub show_tools_hud: bool,
    pub show_brush_editor: bool,
    pub brush_editor_tab: BrushEditorTab,
    pub show_adjustments_window: bool,
    /// Phase C.2: toggles the "Canvas Background" editor window.
    pub show_canvas_bg_window: bool,
    pub show_shortcuts_help: bool,
    pub edit_secondary_swatch: bool,
    pub show_timeline_bar: bool,
    pub show_onion_settings: bool,
    pub show_export_menu: bool,
    pub export_menu_anim_open: bool,
    pub anim_export_dir: String,
    pub anim_export_stem: String,
    pub anim_sheet_cfg: SpriteSheetConfig,
    pub anim_sheet_per_layer: bool,
    pub ruler: PerspectiveRuler,
    pub camera_3d: Camera3D,
    pub show_rulers_3d_window: bool,
    pub rulers_3d_tab: u8,
    pub selected_joint_idx: usize,
    pub mobile_compact_ui: Option<bool>,
    pub show_profiler_hud: bool,
    pub mobile_drawer_tab: u8,
    pub show_home_screen: bool,
    pub recent_slop_files: Vec<String>,
    pub home_preset_w: u32,
    pub home_preset_h: u32,
    pub palm_rejection: bool,
    pub file_browser: Option<FileBrowserModal>,
    pub autosave_enabled: bool,
    pub autosave_interval_secs: u32,
    pub autosave_path: String,
    pub show_reference_window: bool,
    pub reference_image: Option<ReferenceImageData>,
    pub max_gpu_tex_dim: u32,
    pub color_panel_tab: u8,
    pub color_panel_mode: RightPanelMode,
    pub layers_panel_mode: RightPanelMode,
    pub palettes: Vec<ColorPalette>,
    pub active_palette: usize,
    pub palette_grad_anchor: Option<(usize, usize)>,
    pub palette_selected_slot: Option<usize>,
    pub layer_context_menu: Option<(LayerId, [f32; 2], u64)>,
    pub layer_rename_target: Option<(LayerId, String)>,
    pub layer_drag_source: Option<LayerId>,
    pub palette_context_menu: Option<(usize, Option<usize>, [f32; 2], u64)>,
    pub studio_mode: StudioMode,
    pub tex_paint_show_uv_2d: bool,
    pub tex_paint_size_preset: u32,
    pub slop3d_path: String,
    pub gif_path: String,
    pub turntable_frames: u32,
    pub turntable_fps: f32,
    pub turntable_size: u32,
    pub recent_3dslop_files: Vec<String>,
    pub launcher_tab: u8,
    pub auto_ao_on_load: bool,
    pub ao_quality_samples: u32,
    pub show_3d_scene_panel: bool,
    /// Live Text-tool session state (mirrored from the renderer every frame).
    pub text_session_active: bool,
    pub text_font_name: String,
    pub text_size_px: f32,
    pub text_line_height: f32,
    pub text_letter_spacing_px: f32,
    pub text_align: TextAlign,
    pub text_wrap_enabled: bool,
    pub text_wrap_width_px: f32,
}

/// Top-level studio workspace separation: standard 2D canvas/animation vs 3D `.3dslop` texture paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StudioMode {
    #[default]
    Canvas2D,
    TexturePaint3D,
}

/// Placement mode for Color/Palettes and Layers panels in non-compact desktop mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RightPanelMode {
    /// Pinned inside the right-hand column.
    #[default]
    Docked,
    /// Detached into a draggable floating window.
    Floating,
    /// Collapsed into a slim right-edge dock rail.
    Collapsed,
}

fn encode_right_panel_mode(mode: RightPanelMode) -> &'static str {
    match mode {
        RightPanelMode::Docked => "docked",
        RightPanelMode::Floating => "floating",
        RightPanelMode::Collapsed => "collapsed",
    }
}

fn parse_right_panel_mode(raw: &str) -> Option<RightPanelMode> {
    match raw.trim() {
        "docked" => Some(RightPanelMode::Docked),
        "floating" => Some(RightPanelMode::Floating),
        "collapsed" => Some(RightPanelMode::Collapsed),
        _ => None,
    }
}

/// Maximum number of color swatches stored in a single palette.
pub const MAX_PALETTE_COLORS: usize = 40;

/// User-editable color swatch palette storing up to [`MAX_PALETTE_COLORS`] sRGB RGBA entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorPalette {
    pub name: String,
    pub colors: Vec<[u8; 4]>,
}

/// Returns built-in starter palettes for new studios.
#[must_use]
pub fn builtin_default_palettes() -> Vec<ColorPalette> {
    vec![
        ColorPalette {
            name: "Studio Classics".to_string(),
            colors: vec![
                [18, 22, 34, 255],
                [52, 60, 84, 255],
                [146, 158, 188, 255],
                [244, 246, 252, 255],
                [230, 57, 70, 255],
                [244, 132, 68, 255],
                [246, 206, 62, 255],
                [138, 201, 38, 255],
                [42, 157, 143, 255],
                [44, 130, 224, 255],
                [122, 86, 232, 255],
                [214, 72, 162, 255],
                [246, 202, 174, 255],
                [214, 152, 114, 255],
                [146, 90, 62, 255],
                [82, 46, 38, 255],
            ],
        },
        ColorPalette {
            name: "Warm & Cool Sketch".to_string(),
            colors: vec![
                [252, 240, 222, 255],
                [245, 200, 152, 255],
                [226, 128, 92, 255],
                [168, 66, 56, 255],
                [92, 42, 44, 255],
                [38, 28, 36, 255],
                [212, 236, 248, 255],
                [144, 198, 236, 255],
                [76, 134, 204, 255],
                [48, 82, 148, 255],
                [34, 52, 98, 255],
                [22, 30, 56, 255],
            ],
        },
        ColorPalette {
            name: "Grayscale Values".to_string(),
            colors: vec![
                [255, 255, 255, 255],
                [230, 232, 238, 255],
                [198, 202, 212, 255],
                [164, 168, 180, 255],
                [130, 134, 146, 255],
                [98, 102, 114, 255],
                [68, 72, 82, 255],
                [42, 46, 56, 255],
                [24, 28, 38, 255],
                [10, 12, 18, 255],
            ],
        },
    ]
}

/// Serializes palettes into a lightweight UTF-8 `.sloppal` text file.
#[must_use]
pub fn encode_palettes_file(palettes: &[ColorPalette]) -> String {
    let mut out = String::from("SLOPPAL1\n");
    for pal in palettes {
        let clean_name: String = pal
            .name
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect();
        out.push_str("PAL ");
        out.push_str(if clean_name.trim().is_empty() {
            "Untitled Palette"
        } else {
            clean_name.trim()
        });
        out.push('\n');
        for &[r, g, b, a] in pal.colors.iter().take(MAX_PALETTE_COLORS) {
            out.push_str(&format!("#{r:02X}{g:02X}{b:02X}{a:02X} "));
        }
        out.push('\n');
    }
    out
}

/// Parses a `.sloppal` palette library file, ignoring malformed entries cleanly.
#[must_use]
pub fn decode_palettes_file(text: &str) -> Vec<ColorPalette> {
    let mut palettes = Vec::new();
    let mut current: Option<ColorPalette> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line == "SLOPPAL1" {
            continue;
        }
        if let Some(name) = line.strip_prefix("PAL ") {
            if let Some(prev) = current.take() {
                palettes.push(prev);
            }
            let title = if name.trim().is_empty() {
                "Palette".to_string()
            } else {
                name.trim().to_string()
            };
            current = Some(ColorPalette {
                name: title,
                colors: Vec::new(),
            });
            continue;
        }
        if let Some(pal) = current.as_mut() {
            for tok in line.split_whitespace() {
                if pal.colors.len() >= MAX_PALETTE_COLORS {
                    break;
                }
                if let Some(hex) = tok.strip_prefix('#') {
                    if hex.len() == 8
                        && let (Ok(r), Ok(g), Ok(b), Ok(a)) = (
                            u8::from_str_radix(&hex[0..2], 16),
                            u8::from_str_radix(&hex[2..4], 16),
                            u8::from_str_radix(&hex[4..6], 16),
                            u8::from_str_radix(&hex[6..8], 16),
                        )
                    {
                        pal.colors.push([r, g, b, a]);
                    } else if hex.len() == 6
                        && let (Ok(r), Ok(g), Ok(b)) = (
                            u8::from_str_radix(&hex[0..2], 16),
                            u8::from_str_radix(&hex[2..4], 16),
                            u8::from_str_radix(&hex[4..6], 16),
                        )
                    {
                        pal.colors.push([r, g, b, 255]);
                    }
                }
            }
        }
    }
    if let Some(last) = current {
        palettes.push(last);
    }
    palettes
}

/// Encodes workspace panel visibility, layout preference, and autosave/stylus settings for persistence.
#[must_use]
pub fn encode_workspace_layout(state: &StudioState) -> String {
    let compact_mode = match state.mobile_compact_ui {
        None => "auto",
        Some(true) => "compact",
        Some(false) => "desktop",
    };
    format!(
        "SLOPWS1\n\
         show_tools_hud={}\n\
         show_brush_editor={}\n\
         show_timeline_bar={}\n\
         show_rulers_3d_window={}\n\
         show_adjustments_window={}\n\
         show_reference_window={}\n\
         show_profiler_hud={}\n\
         palm_rejection={}\n\
         autosave_enabled={}\n\
         autosave_interval_secs={}\n\
         color_panel_tab={}\n\
         color_panel_mode={}\n\
         layers_panel_mode={}\n\
         active_palette={}\n\
         mobile_compact_ui={}\n",
        state.show_tools_hud,
        state.show_brush_editor,
        state.show_timeline_bar,
        state.show_rulers_3d_window,
        state.show_adjustments_window,
        state.show_reference_window,
        state.show_profiler_hud,
        state.palm_rejection,
        state.autosave_enabled,
        state.autosave_interval_secs.clamp(15, 1800),
        state.color_panel_tab,
        encode_right_panel_mode(state.color_panel_mode),
        encode_right_panel_mode(state.layers_panel_mode),
        state.active_palette,
        compact_mode,
    )
}

/// Applies persisted workspace settings cleanly onto `state`, ignoring malformed keys/values.
pub fn apply_workspace_layout(state: &mut StudioState, text: &str) {
    let parse_bool = |v: &str| match v.trim() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line == "SLOPWS1" {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "show_tools_hud" => {
                if let Some(b) = parse_bool(v) {
                    state.show_tools_hud = b;
                }
            }
            "show_brush_editor" => {
                if let Some(b) = parse_bool(v) {
                    state.show_brush_editor = b;
                }
            }
            "show_timeline_bar" => {
                if let Some(b) = parse_bool(v) {
                    state.show_timeline_bar = b;
                }
            }
            "show_rulers_3d_window" => {
                if let Some(b) = parse_bool(v) {
                    state.show_rulers_3d_window = b;
                }
            }
            "show_adjustments_window" => {
                if let Some(b) = parse_bool(v) {
                    state.show_adjustments_window = b;
                }
            }
            "show_reference_window" => {
                if let Some(b) = parse_bool(v) {
                    state.show_reference_window = b;
                }
            }
            "show_profiler_hud" => {
                if let Some(b) = parse_bool(v) {
                    state.show_profiler_hud = b;
                }
            }
            "palm_rejection" => {
                if let Some(b) = parse_bool(v) {
                    state.palm_rejection = b;
                }
            }
            "autosave_enabled" => {
                if let Some(b) = parse_bool(v) {
                    state.autosave_enabled = b;
                }
            }
            "autosave_interval_secs" => {
                if let Ok(secs) = v.parse::<u32>() {
                    state.autosave_interval_secs = secs.clamp(15, 1800);
                }
            }
            "color_panel_tab" => {
                if let Ok(tab) = v.parse::<u8>() {
                    state.color_panel_tab = tab.min(1);
                }
            }
            "color_panel_mode" => {
                if let Some(mode) = parse_right_panel_mode(v) {
                    state.color_panel_mode = mode;
                }
            }
            "layers_panel_mode" => {
                if let Some(mode) = parse_right_panel_mode(v) {
                    state.layers_panel_mode = mode;
                }
            }
            "active_palette" => {
                if let Ok(idx) = v.parse::<usize>() {
                    state.active_palette = idx;
                }
            }
            "mobile_compact_ui" => {
                state.mobile_compact_ui = match v {
                    "compact" | "true" => Some(true),
                    "desktop" | "false" => Some(false),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    state.ensure_valid_palette_index();
}

/// Returns `true` if a status toast represents an error/warning condition cleanly highlighted to the user.
#[must_use]
pub fn toast_is_error_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("error")
        || lower.contains("failed")
        || lower.contains("cannot")
        || lower.contains("invalid")
        || lower.contains("overflow")
        || lower.contains("unavailable")
        || lower.contains("exceeds")
}

fn builtin_starter_presets() -> Vec<ImportedBrush> {
    let wet_round = BrushPresetParams {
        radius_px: 18.0,
        flow: 0.85,
        opacity: 0.95,
        pickup_rate: 0.35,
        depletion_rate: 0.001,
        ..BrushPresetParams::default()
    };

    let soft_airbrush = BrushPresetParams {
        radius_px: 34.0,
        hardness: 0.25,
        flow: 0.45,
        opacity: 0.80,
        wetness: 0.25,
        pickup_rate: 0.15,
        depletion_rate: 0.0,
        ..BrushPresetParams::default()
    };

    let chisel = BrushPresetParams {
        radius_px: 20.0,
        hardness: 0.96,
        flow: 0.92,
        opacity: 1.0,
        spacing_ratio: 0.08,
        wetness: 0.10,
        pickup_rate: 0.05,
        depletion_rate: 0.0,
        ..BrushPresetParams::default()
    };

    // 7x5 horizontal bristle rake tip for textured oil strokes.
    let rake_tip = TipBitmap::new(
        7,
        5,
        vec![
            0.9, 0.2, 0.9, 0.2, 0.9, 0.2, 0.9, 1.0, 0.3, 1.0, 0.3, 1.0, 0.3, 1.0, 1.0, 0.4, 1.0,
            0.4, 1.0, 0.4, 1.0, 1.0, 0.3, 1.0, 0.3, 1.0, 0.3, 1.0, 0.9, 0.2, 0.9, 0.2, 0.9, 0.2,
            0.9,
        ],
    )
    .ok();

    let dry_bristle = BrushPresetParams {
        radius_px: 22.0,
        hardness: 0.88,
        flow: 0.9,
        opacity: 0.92,
        spacing_ratio: 0.12,
        wetness: 0.5,
        pickup_rate: 0.45,
        depletion_rate: 0.004,
        ..BrushPresetParams::default()
    };

    let mut round_dyn = BrushDynamics::for_format(BrushSourceFormat::Abr);
    round_dyn.stabilization = 0.22;

    let mut airbrush_dyn = BrushDynamics::for_format(BrushSourceFormat::Procreate);
    airbrush_dyn.grain_depth = 0.12;
    airbrush_dyn.stabilization = 0.35;

    let mut chisel_dyn = BrushDynamics::for_format(BrushSourceFormat::Sut);
    chisel_dyn.roundness = 0.38;
    chisel_dyn.angle_deg = -25.0;
    chisel_dyn.follow_direction = true;
    chisel_dyn.taper_end = 0.25;
    chisel_dyn.stabilization = 0.45;

    let mut rake_dyn = BrushDynamics::for_format(BrushSourceFormat::Abr);
    rake_dyn.follow_direction = true;
    rake_dyn.scatter = 0.08;
    rake_dyn.angle_jitter_deg = 12.0;
    rake_dyn.grain_depth = 0.45;

    vec![
        ImportedBrush {
            name: "Wet Pigment".to_string(),
            uuid: None,
            params: wet_round,
            dynamics: round_dyn,
            tip: None,
            texture: None,
        },
        ImportedBrush {
            name: "Soft Airbrush".to_string(),
            uuid: None,
            params: soft_airbrush,
            dynamics: airbrush_dyn,
            tip: None,
            texture: None,
        },
        ImportedBrush {
            name: "Calligraphy".to_string(),
            uuid: None,
            params: chisel,
            dynamics: chisel_dyn,
            tip: None,
            texture: None,
        },
        ImportedBrush {
            name: "Oil Rake".to_string(),
            uuid: None,
            params: dry_bristle,
            dynamics: rake_dyn,
            tip: rake_tip,
            texture: None,
        },
    ]
}

impl Default for StudioState {
    fn default() -> Self {
        let primary = LinearRgba::from_srgb_u8(24, 72, 224, 255);
        let secondary = LinearRgba::from_srgb_u8(244, 212, 28, 255);
        let mut picker = BetweenColorPicker::new(primary, secondary);
        picker.steps = 11;
        picker.set_bridge_t(0.0);
        let presets = builtin_starter_presets();
        let preset_sources = vec![None; presets.len()];
        let brush = presets[0].params;
        let brush_dynamics = presets[0].dynamics.clone();
        Self {
            active_tool: ToolKind::Brush,
            tool_params: ToolParams::default(),
            select_options: SelectionOptions::default(),
            picker,
            brush,
            brush_dynamics,
            presets,
            preset_sources,
            active_preset: Some(0),
            brush_path: String::new(),
            impasto_strength: 0.65,
            document_size: [1920, 1080],
            total_strokes: 0,
            psd_path: "artwork.psd".to_string(),
            png_path: "artwork.png".to_string(),
            slop_path: "project.slop".to_string(),
            export_zip_path: "layers.zip".to_string(),
            export_excluded: HashSet::new(),
            export_include_hidden: false,
            status_message: None,
            adj_draft: AdjustmentDraft::default(),
            show_tools_hud: true,
            show_brush_editor: true,
            brush_editor_tab: BrushEditorTab::Basic,
            show_adjustments_window: false,
            show_canvas_bg_window: false,
            show_shortcuts_help: false,
            edit_secondary_swatch: false,
            show_timeline_bar: false,
            show_onion_settings: false,
            show_export_menu: false,
            export_menu_anim_open: false,
            anim_export_dir: "anim_export".to_string(),
            anim_export_stem: "sprite_sheet".to_string(),
            anim_sheet_cfg: SpriteSheetConfig::default(),
            anim_sheet_per_layer: false,
            ruler: PerspectiveRuler::for_canvas(1920.0, 1080.0),
            camera_3d: Camera3D::default(),
            show_rulers_3d_window: false,
            rulers_3d_tab: 0,
            selected_joint_idx: 0,
            mobile_compact_ui: None,
            show_profiler_hud: false,
            mobile_drawer_tab: 0,
            show_home_screen: true,
            recent_slop_files: Vec::new(),
            home_preset_w: 1920,
            home_preset_h: 1080,
            palm_rejection: false,
            file_browser: None,
            autosave_enabled: true,
            autosave_interval_secs: 120,
            autosave_path: "autosave.slop".to_string(),
            show_reference_window: false,
            reference_image: None,
            max_gpu_tex_dim: 2048,
            color_panel_tab: 0,
            color_panel_mode: RightPanelMode::Docked,
            layers_panel_mode: RightPanelMode::Docked,
            palettes: builtin_default_palettes(),
            active_palette: 0,
            palette_grad_anchor: None,
            palette_selected_slot: None,
            layer_context_menu: None,
            layer_rename_target: None,
            layer_drag_source: None,
            palette_context_menu: None,
            studio_mode: StudioMode::Canvas2D,
            tex_paint_show_uv_2d: false,
            tex_paint_size_preset: 1024,
            slop3d_path: "model.3dslop".to_string(),
            gif_path: "turntable.gif".to_string(),
            turntable_frames: 36,
            turntable_fps: 18.0,
            turntable_size: 512,
            recent_3dslop_files: Vec::new(),
            launcher_tab: 0,
            auto_ao_on_load: true,
            // Must be one of the AO Samples options (12/20/32) so a button
            // renders selected on first open.
            ao_quality_samples: 20,
            show_3d_scene_panel: false,
            text_session_active: false,
            text_font_name: "DejaVu Sans".to_string(),
            text_size_px: 32.0,
            text_line_height: 1.2,
            text_letter_spacing_px: 0.0,
            text_align: TextAlign::Left,
            text_wrap_enabled: false,
            text_wrap_width_px: 240.0,
        }
    }
}

/// Actions triggered by UI buttons during the current frame.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct UiActions {
    pub undo: bool,
    pub redo: bool,
    pub copy_canvas: bool,
    pub cut_canvas: bool,
    pub paste_clipboard: bool,
    pub clear_canvas: bool,
    pub dry_paint: bool,
    pub reset_view: bool,
    pub recomposite_all: bool,
    pub apply_correction: Option<ValueCorrection>,
    pub save_psd: Option<String>,
    pub load_psd: Option<String>,
    pub load_aseprite: Option<String>,
    pub save_png: Option<String>,
    pub save_png_dialog: bool,
    pub save_slop: Option<String>,
    pub load_slop: Option<String>,
    pub export_layers_zip: Option<String>,
    pub load_model_3d: Option<String>,
    pub select_brush_preset: Option<usize>,
    pub delete_brush_preset: Option<usize>,
    pub delete_brush_pack: Option<String>,
    pub import_brush: Option<String>,
    pub save_brush_settings: bool,
    pub duplicate_brush_preset: bool,
    pub open_brush_tip_image_dialog: bool,
    pub open_brush_grain_image_dialog: bool,
    pub load_brush_tip_image: Option<String>,
    pub load_brush_grain_image: Option<String>,
    pub reset_brush_tip: bool,
    pub reset_brush_grain: bool,
    // Phase C.2: canvas background controls.
    pub set_canvas_bg_mode: Option<u32>,
    pub set_canvas_bg_tint: Option<[f32; 4]>,
    pub set_canvas_bg_tile_scale: Option<f32>,
    pub set_canvas_bg_paper_tooth: Option<f32>,
    pub open_canvas_bg_texture_dialog: bool,
    pub load_canvas_bg_texture: Option<String>,
    pub open_brush_dialog: bool,
    pub open_brush_dir_dialog: bool,
    pub open_psd_dialog: bool,
    pub open_aseprite_dialog: bool,
    pub save_psd_dialog: bool,
    pub open_slop_dialog: bool,
    pub save_slop_dialog: bool,
    pub export_layers_zip_dialog: bool,
    pub pick_anim_dir_dialog: bool,
    pub toggle_anim_play: bool,
    pub stop_anim: bool,
    pub jump_anim_frame: Option<u32>,
    pub add_anim_keyframe: bool,
    pub extend_anim_timeline: bool,
    pub delete_anim_frame: bool,
    pub adjust_anim_hold: i32,
    pub sync_anim_frame: bool,
    pub export_png_sequence: bool,
    pub export_sprite_sheet: bool,
    pub select_all: bool,
    pub clear_selection: bool,
    pub invert_selection: bool,
    pub feather_selection: Option<f32>,
    pub expand_selection: Option<i32>,
    pub fill_selection: bool,
    pub delete_selected: bool,
    pub begin_transform: bool,
    pub update_transform: Option<([f32; 2], [f32; 2], f32)>,
    pub flip_transform_h: bool,
    pub flip_transform_v: bool,
    pub rotate_transform_90: bool,
    pub reset_transform: bool,
    pub commit_transform: bool,
    pub cancel_transform: bool,
    pub open_model_3d_dialog: bool,
    pub reset_pose_3d: bool,
    pub reset_mannequin_3d: bool,
    pub pose_3d_dirty: bool,
    pub apply_action_ik_3d: bool,
    pub new_canvas: Option<[u32; 2]>,
    pub recent_slop_changed: bool,
    pub autosave_now: bool,
    pub open_canvas_image_dialog: bool,
    pub import_canvas_image: Option<String>,
    pub open_reference_image_dialog: bool,
    pub load_reference_image: Option<String>,
    pub reference_to_canvas: bool,
    pub palettes_changed: bool,
    pub save_3dslop: Option<String>,
    pub load_3dslop: Option<String>,
    pub open_3dslop_dialog: bool,
    pub save_3dslop_dialog: bool,
    pub new_3dslop_model_dialog: bool,
    pub new_3dslop_demo: bool,
    pub reset_camera_3d_tex: bool,
    pub recent_3dslop_changed: bool,
    pub save_3d_render_png_dialog: bool,
    pub save_3d_render_png: Option<String>,
    pub save_gif_dialog: bool,
    pub save_gif: Option<String>,
    pub export_3d_png_sequence: bool,
    pub mesh_3d_dirty: bool,
    pub compute_auto_ao: bool,
    pub clear_auto_ao: bool,
    pub begin_text_session: bool,
    pub text_set_size_px: Option<f32>,
    pub text_set_line_height: Option<f32>,
    pub text_set_letter_spacing_px: Option<f32>,
    pub text_set_align: Option<TextAlign>,
    pub text_toggle_wrap: bool,
    pub text_set_wrap_width_px: Option<f32>,
    pub text_use_default_font: bool,
    pub text_apply: bool,
    pub text_cancel: bool,
    pub text_open_font_dialog: bool,
    pub load_font_file: Option<String>,
}

impl StudioState {
    /// Writes live `brush` params and `brush_dynamics` back onto the active preset so edits stay
    /// preserved across tool swaps, preset switches, and restarts.
    pub fn sync_active_brush_preset(&mut self) {
        if let Some(idx) = self.active_preset
            && let Some(preset) = self.presets.get_mut(idx)
        {
            preset.params = self.brush;
            preset.dynamics = self.brush_dynamics.clone();
        }
    }

    /// Duplicates the currently active brush preset (or live brush settings) and activates the copy.
    pub fn duplicate_active_brush_preset(&mut self) -> Option<usize> {
        self.sync_active_brush_preset();
        let base = self
            .active_preset
            .and_then(|i| self.presets.get(i))
            .cloned();
        let copy = if let Some(mut b) = base {
            b.name = format!("{} Copy", b.name);
            b.uuid = None;
            b.params = self.brush;
            b.dynamics = self.brush_dynamics.clone();
            b
        } else {
            ImportedBrush {
                name: format!("Custom Brush {}", self.presets.len() + 1),
                uuid: None,
                params: self.brush,
                dynamics: self.brush_dynamics.clone(),
                tip: None,
                texture: None,
            }
        };
        let new_idx = self.presets.len();
        self.presets.push(copy);
        self.preset_sources.resize_with(new_idx, || None);
        self.preset_sources.push(None);
        self.active_preset = Some(new_idx);
        Some(new_idx)
    }

    /// Opens the built-in file explorer/save dialog (used on Android/iOS or when desktop pickers are missing).
    pub fn open_inapp_file_browser(&mut self, kind: DialogKind, default_name: &str) {
        let fallback_dir = crate::mobile_stubs::preferred_app_data_dir()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/sdcard"));
        let p = PathBuf::from(default_name.trim());
        let (dir, filename) = if !default_name.trim().is_empty() && p.is_dir() {
            (p, String::new())
        } else if let Some(parent) = p.parent().filter(|d| d.is_dir()) {
            let fname = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            (parent.to_path_buf(), fname)
        } else {
            let fallback_name = match kind {
                DialogKind::SaveSlop => "project.slop",
                DialogKind::Save3dSlop => "model.3dslop",
                DialogKind::SaveGif => "turntable.gif",
                DialogKind::SavePsd => "artwork.psd",
                DialogKind::SavePng | DialogKind::Save3dRenderPng => "artwork.png",
                DialogKind::ExportLayersZip => "layers.zip",
                _ => p.file_name().and_then(|s| s.to_str()).unwrap_or(""),
            };
            (fallback_dir, fallback_name.to_string())
        };
        let _ = std::fs::create_dir_all(&dir);
        self.file_browser = Some(FileBrowserModal {
            kind,
            dir,
            filename,
            error: None,
        });
    }

    /// Records a `.3dslop` project path at the front of `recent_3dslop_files` (max 10 entries).
    pub fn record_recent_3dslop(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_3dslop_files.retain(|p| p != trimmed);
        self.recent_3dslop_files.insert(0, trimmed.to_string());
        self.recent_3dslop_files.truncate(10);
    }

    /// Records a `.slop` project path at the front of `recent_slop_files` (max 10 entries, deduplicated).
    pub fn record_recent_slop(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_slop_files.retain(|p| p != trimmed);
        self.recent_slop_files.insert(0, trimmed.to_string());
        self.recent_slop_files.truncate(10);
    }

    /// Ensures `active_palette` points to an existing palette cleanly.
    pub fn ensure_valid_palette_index(&mut self) {
        if self.palettes.is_empty() {
            self.palettes = builtin_default_palettes();
        }
        if self.active_palette >= self.palettes.len() {
            self.active_palette = self.palettes.len() - 1;
        }
    }

    /// Grabs the swatch color at `slot` of the active palette into the current picker endpoint.
    pub fn grab_palette_slot(&mut self, slot: usize) -> Option<[u8; 4]> {
        self.grab_palette_slot_as(slot, self.edit_secondary_swatch)
    }

    /// Grabs the swatch color at `slot` explicitly into either Primary (`false`) or Secondary (`true`).
    pub fn grab_palette_slot_as(&mut self, slot: usize, secondary: bool) -> Option<[u8; 4]> {
        self.ensure_valid_palette_index();
        let pal_idx = self.active_palette;
        let rgba = *self.palettes.get(pal_idx)?.colors.get(slot)?;
        let lin = LinearRgba::from_srgb_u8(rgba[0], rgba[1], rgba[2], rgba[3]);
        if secondary {
            self.picker.secondary = lin;
            self.picker.set_bridge_t(1.0);
        } else {
            self.picker.primary = lin;
            self.picker.set_bridge_t(0.0);
        }
        self.palette_selected_slot = Some(slot);
        let role = if secondary { "Secondary" } else { "Primary" };
        self.status_message = Some(format!(
            "Picked #{:02X}{:02X}{:02X} as {role} (slot {})",
            rgba[0],
            rgba[1],
            rgba[2],
            slot + 1
        ));
        Some(rgba)
    }

    /// Inserts the current picked color before `slot` when under [`MAX_PALETTE_COLORS`].
    pub fn insert_palette_slot(&mut self, slot: usize) -> bool {
        self.ensure_valid_palette_index();
        let rgba = self.picker.picked_color().to_srgb_u8();
        let Some(pal) = self.palettes.get_mut(self.active_palette) else {
            return false;
        };
        if pal.colors.len() >= MAX_PALETTE_COLORS {
            self.status_message = Some(format!(
                "Palette is at {MAX_PALETTE_COLORS}/{MAX_PALETTE_COLORS} colors"
            ));
            return false;
        }
        let pos = slot.min(pal.colors.len());
        pal.colors.insert(pos, rgba);
        self.palette_grad_anchor = None;
        self.palette_selected_slot = Some(pos);
        true
    }

    /// Duplicates `slot` directly next to itself when under [`MAX_PALETTE_COLORS`].
    pub fn duplicate_palette_slot(&mut self, slot: usize) -> Option<usize> {
        self.ensure_valid_palette_index();
        let pal = self.palettes.get_mut(self.active_palette)?;
        if pal.colors.len() >= MAX_PALETTE_COLORS || slot >= pal.colors.len() {
            return None;
        }
        let color = pal.colors[slot];
        let dest = slot + 1;
        pal.colors.insert(dest, color);
        self.palette_grad_anchor = None;
        self.palette_selected_slot = Some(dest);
        Some(dest)
    }

    /// Moves swatch at `slot` left (`-1`) or right (`+1`) within the active palette.
    pub fn move_palette_slot(&mut self, slot: usize, delta: isize) -> Option<usize> {
        self.ensure_valid_palette_index();
        let pal = self.palettes.get_mut(self.active_palette)?;
        if slot >= pal.colors.len() {
            return None;
        }
        let next =
            (slot as isize + delta).clamp(0, pal.colors.len().saturating_sub(1) as isize) as usize;
        if next == slot {
            return None;
        }
        pal.colors.swap(slot, next);
        self.palette_grad_anchor = None;
        self.palette_selected_slot = Some(next);
        Some(next)
    }

    /// Sorts the active palette swatches either by Rec.709 luminance or HSV hue.
    pub fn sort_active_palette(&mut self, by_luma: bool) -> bool {
        self.ensure_valid_palette_index();
        let Some(pal) = self.palettes.get_mut(self.active_palette) else {
            return false;
        };
        if pal.colors.len() <= 1 {
            return false;
        }
        pal.colors.sort_by(|&a, &b| {
            let luma = |c: [u8; 4]| {
                0.2126 * f32::from(c[0]) + 0.7152 * f32::from(c[1]) + 0.0722 * f32::from(c[2])
            };
            if by_luma {
                luma(a).total_cmp(&luma(b))
            } else {
                let [ha, sa, va] = linear_to_hsv(LinearRgba::from_srgb_u8(a[0], a[1], a[2], a[3]));
                let [hb, sb, vb] = linear_to_hsv(LinearRgba::from_srgb_u8(b[0], b[1], b[2], b[3]));
                // Keep near-neutral grays grouped cleanly at the end by value.
                let gray_a = sa < 0.08;
                let gray_b = sb < 0.08;
                gray_a
                    .cmp(&gray_b)
                    .then_with(|| {
                        if gray_a {
                            va.total_cmp(&vb)
                        } else {
                            ha.total_cmp(&hb)
                        }
                    })
                    .then_with(|| sa.total_cmp(&sb))
                    .then_with(|| va.total_cmp(&vb))
            }
        });
        self.palette_grad_anchor = None;
        self.palette_selected_slot = None;
        self.status_message = Some(if by_luma {
            "Sorted palette by brightness".to_string()
        } else {
            "Sorted palette by hue".to_string()
        });
        true
    }

    /// Removes duplicate RGBA colors in the active palette while keeping first-seen order.
    pub fn deduplicate_active_palette(&mut self) -> usize {
        self.ensure_valid_palette_index();
        let Some(pal) = self.palettes.get_mut(self.active_palette) else {
            return 0;
        };
        let mut seen = HashSet::new();
        let before = pal.colors.len();
        pal.colors.retain(|c| seen.insert(*c));
        let removed = before.saturating_sub(pal.colors.len());
        if removed > 0 {
            self.palette_grad_anchor = None;
            self.palette_selected_slot = None;
            self.status_message = Some(format!("Removed {removed} duplicate swatch(es)"));
        }
        removed
    }

    /// Replaces `slot` in the active palette with the current picked brush color.
    pub fn replace_palette_slot(&mut self, slot: usize) -> bool {
        self.ensure_valid_palette_index();
        let rgba = self.picker.picked_color().to_srgb_u8();
        let Some(pal) = self.palettes.get_mut(self.active_palette) else {
            return false;
        };
        if let Some(cell) = pal.colors.get_mut(slot) {
            *cell = rgba;
            self.palette_selected_slot = Some(slot);
            self.status_message = Some(format!(
                "Replaced slot {} with #{:02X}{:02X}{:02X}",
                slot + 1,
                rgba[0],
                rgba[1],
                rgba[2]
            ));
            true
        } else {
            false
        }
    }

    /// Appends the current picked color to the active palette up to [`MAX_PALETTE_COLORS`] (40).
    pub fn add_active_color_to_palette(&mut self) -> Option<usize> {
        self.ensure_valid_palette_index();
        let rgba = self.picker.picked_color().to_srgb_u8();
        let pal = self.palettes.get_mut(self.active_palette)?;
        if pal.colors.len() >= MAX_PALETTE_COLORS {
            self.status_message = Some(format!(
                "Palette is at {MAX_PALETTE_COLORS}/{MAX_PALETTE_COLORS} colors"
            ));
            return None;
        }
        let idx = pal.colors.len();
        pal.colors.push(rgba);
        self.palette_selected_slot = Some(idx);
        self.status_message = Some(format!(
            "Added #{:02X}{:02X}{:02X} to \"{}\" ({}/{})",
            rgba[0],
            rgba[1],
            rgba[2],
            pal.name,
            pal.colors.len(),
            MAX_PALETTE_COLORS
        ));
        Some(idx)
    }

    /// Removes `slot` from the active palette cleanly and clears stale anchors.
    pub fn remove_palette_slot(&mut self, slot: usize) -> bool {
        self.ensure_valid_palette_index();
        let pal_idx = self.active_palette;
        let Some(pal) = self.palettes.get_mut(pal_idx) else {
            return false;
        };
        if slot >= pal.colors.len() {
            return false;
        }
        pal.colors.remove(slot);
        self.palette_grad_anchor = None;
        self.palette_selected_slot = if pal.colors.is_empty() {
            None
        } else {
            Some(slot.min(pal.colors.len() - 1))
        };
        true
    }

    /// Handles double-tap gradient workflow: first double-tap sets start tile, second double-tap
    /// interpolates colors across all intermediate tiles between the two double-tapped slots.
    pub fn double_tap_palette_slot(&mut self, slot: usize) -> Option<(usize, usize)> {
        self.ensure_valid_palette_index();
        let pal_idx = self.active_palette;
        let len = self.palettes.get(pal_idx)?.colors.len();
        if slot >= len {
            return None;
        }
        match self.palette_grad_anchor {
            Some((anchor_pal, anchor_slot))
                if anchor_pal == pal_idx && anchor_slot < len && anchor_slot != slot =>
            {
                let lo = anchor_slot.min(slot);
                let hi = anchor_slot.max(slot);
                let span = hi - lo;
                let mix_mode = self.picker.mode;
                let pal = self.palettes.get_mut(pal_idx)?;
                let c0 = pal.colors[lo];
                let c1 = pal.colors[hi];
                let lin0 = LinearRgba::from_srgb_u8(c0[0], c0[1], c0[2], c0[3]);
                let lin1 = LinearRgba::from_srgb_u8(c1[0], c1[1], c1[2], c1[3]);
                if span > 1 {
                    for offset in 1..span {
                        let t = offset as f32 / span as f32;
                        let mixed = DefaultColorMixer.mix(lin0, lin1, t, mix_mode);
                        pal.colors[lo + offset] = mixed.to_srgb_u8();
                    }
                    self.status_message = Some(format!(
                        "Generated gradient across slots {}..={}",
                        lo + 1,
                        hi + 1
                    ));
                } else {
                    self.status_message = Some(format!(
                        "Selected adjacent slots {} & {} (pick separated tiles to blend)",
                        lo + 1,
                        hi + 1
                    ));
                }
                self.palette_grad_anchor = None;
                self.palette_selected_slot = Some(slot);
                Some((lo, hi))
            }
            Some((anchor_pal, anchor_slot)) if anchor_pal == pal_idx && anchor_slot == slot => {
                self.palette_grad_anchor = None;
                self.status_message = Some("Cleared gradient anchor".to_string());
                None
            }
            _ => {
                self.palette_grad_anchor = Some((pal_idx, slot));
                self.palette_selected_slot = Some(slot);
                self.status_message = Some(format!(
                    "Gradient start: slot {} — double-tap a 2nd tile to blend",
                    slot + 1
                ));
                None
            }
        }
    }

    /// Creates a new palette seeded with the primary & secondary picker swatches and activates it.
    pub fn create_new_palette(&mut self) -> usize {
        self.ensure_valid_palette_index();
        let next_num = self.palettes.len() + 1;
        let pri = self.picker.primary.to_srgb_u8();
        let sec = self.picker.secondary.to_srgb_u8();
        let pal = ColorPalette {
            name: format!("Palette {next_num}"),
            colors: vec![pri, sec],
        };
        let idx = self.palettes.len();
        self.palettes.push(pal);
        self.active_palette = idx;
        self.palette_grad_anchor = None;
        self.palette_selected_slot = Some(0);
        idx
    }

    /// Duplicates the active palette cleanly and activates the duplicate.
    pub fn duplicate_active_palette(&mut self) -> Option<usize> {
        self.ensure_valid_palette_index();
        let mut copy = self.palettes.get(self.active_palette)?.clone();
        copy.name = format!("{} Copy", copy.name);
        let idx = self.palettes.len();
        self.palettes.push(copy);
        self.active_palette = idx;
        self.palette_grad_anchor = None;
        Some(idx)
    }

    /// Deletes the active palette if more than one palette exists.
    pub fn delete_active_palette(&mut self) -> bool {
        self.ensure_valid_palette_index();
        if self.palettes.len() <= 1 {
            return false;
        }
        self.palettes.remove(self.active_palette);
        self.active_palette = self.active_palette.min(self.palettes.len() - 1);
        self.palette_grad_anchor = None;
        self.palette_selected_slot = None;
        true
    }

    /// Removes a single brush preset by index, updating `active_preset` and returning `(removed_name, next_active)`.
    pub fn remove_brush_preset(&mut self, idx: usize) -> Option<(String, Option<usize>)> {
        if idx >= self.presets.len() {
            return None;
        }
        let removed = self.presets.remove(idx);
        if idx < self.preset_sources.len() {
            self.preset_sources.remove(idx);
        }
        let next = if self.presets.is_empty() {
            None
        } else {
            Some(match self.active_preset {
                Some(cur) if cur == idx => idx.min(self.presets.len() - 1),
                Some(cur) if cur > idx => cur - 1,
                Some(cur) => cur.min(self.presets.len() - 1),
                None => 0,
            })
        };
        self.active_preset = next;
        Some((removed.name, next))
    }

    /// Removes all brush presets imported from `source_path`, returning `(removed_count, next_active)`.
    pub fn remove_brush_pack(&mut self, source_path: &str) -> (usize, Option<usize>) {
        let len = self.presets.len();
        let mut kept_presets = Vec::with_capacity(len);
        let mut kept_sources = Vec::with_capacity(len);
        let mut removed_count = 0usize;
        for (idx, preset) in self.presets.drain(..).enumerate() {
            let src = self.preset_sources.get(idx).cloned().unwrap_or(None);
            if src.as_deref() == Some(source_path) {
                removed_count += 1;
            } else {
                kept_presets.push(preset);
                kept_sources.push(src);
            }
        }
        self.presets = kept_presets;
        self.preset_sources = kept_sources;
        if removed_count == 0 {
            return (0, self.active_preset);
        }
        let next = (!self.presets.is_empty()).then_some(0);
        self.active_preset = next;
        (removed_count, next)
    }
}

/// Builds the complete `sloppaint` egui overlay and returns one-shot canvas/document actions.
pub fn draw_studio_ui(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    timeline: &mut Timeline,
    mesh_3d: &mut Mesh3D,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
) -> UiActions {
    let ctx = ui.ctx().clone();
    let compact_ui = state
        .mobile_compact_ui
        .unwrap_or_else(|| ctx.content_rect().width() < 900.0);
    apply_sloppaint_theme(&ctx, compact_ui);

    let mut actions = UiActions::default();
    if state.show_home_screen {
        draw_home_launcher(&ctx, state, &mut actions);
        if state.file_browser.is_some() {
            draw_file_browser_modal(&ctx, state, &mut actions);
        }
        state.sync_active_brush_preset();
        return actions;
    }

    draw_canvas_overlay(&ctx, overlay);
    draw_top_bar(
        ui,
        state,
        timeline,
        mesh_3d,
        selection,
        overlay,
        compact_ui,
        &mut actions,
    );
    if state.show_timeline_bar && state.studio_mode == StudioMode::Canvas2D {
        draw_timeline_bar(ui, state, doc, timeline, &mut actions);
    }
    if compact_ui {
        draw_mobile_compact_chrome(ui, &ctx, state, doc, selection, overlay, &mut actions);
    } else {
        draw_left_tool_dock(&ctx, state, overlay, &mut actions);
        draw_right_panels(&ctx, state, doc, &mut actions);
        if state.show_tools_hud {
            draw_tools_hud(&ctx, state, selection, overlay, &mut actions);
        }
        if state.show_brush_editor {
            draw_brush_editor_window(&ctx, state, &mut actions);
        }
    }
    if state.show_adjustments_window {
        draw_adjustments_window(&ctx, state, doc, &mut actions);
    }
    if state.show_canvas_bg_window {
        draw_canvas_background_window(&ctx, state, doc, &mut actions);
    }
    if state.show_rulers_3d_window {
        draw_rulers_3d_window(&ctx, state, mesh_3d, &mut actions);
    }
    if state.show_reference_window {
        draw_reference_image_window(&ctx, state, &mut actions);
    }
    if state.show_profiler_hud {
        draw_profiler_hud(&ctx, state, &overlay.profiler);
    }
    if state.show_shortcuts_help {
        draw_shortcuts_window(&ctx, state);
    }
    if state.layer_context_menu.is_some() {
        draw_layer_context_menu(&ctx, state, doc, &mut actions);
    }
    if state.palette_context_menu.is_some() {
        draw_palette_context_menu(&ctx, state, &mut actions);
    }
    if state.show_export_menu {
        draw_export_menu_popup(&ctx, state, &mut actions);
    }
    if state.show_3d_scene_panel {
        draw_3d_scene_window(&ctx, state, mesh_3d, &mut actions);
    }
    if state.file_browser.is_some() {
        draw_file_browser_modal(&ctx, state, &mut actions);
    }
    draw_status_toast(&ctx, state, compact_ui);
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("sloppaint_central_rect"),
            ui.available_rect_before_wrap(),
        );
    });
    state.sync_active_brush_preset();
    actions
}

// ── Styling Helpers ──────────────────────────────────────────────────────────────────────────────

fn apply_sloppaint_theme(ctx: &egui::Context, compact_ui: bool) {
    let applied_id = egui::Id::unique("sloppaint_theme_mode");
    let prev: Option<bool> = ctx.data(|d| d.get_temp(applied_id));
    if prev == Some(compact_ui) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(applied_id, compact_ui));

    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    if compact_ui {
        style.spacing.item_spacing = egui::vec2(4.0, 4.0);
        style.spacing.button_padding = egui::vec2(5.0, 3.0);
        style.spacing.interact_size = egui::vec2(24.0, 20.0);
        style.spacing.slider_width = 92.0;
        style.spacing.scroll.bar_width = 10.0;
        style.spacing.scroll.bar_outer_margin = 3.0;
    } else {
        style.spacing.item_spacing = egui::vec2(6.0, 6.0);
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
        style.spacing.slider_width = 132.0;
    }

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG_TOP_BAR;
    v.window_fill = BG_CARD;
    v.window_stroke = egui::Stroke::new(1.0, BORDER_CARD);
    // Concentric with the 8px inner widgets + ~8px card padding (outer = inner + padding).
    v.window_corner_radius = egui::CornerRadius::same(16);
    v.window_shadow = egui::epaint::Shadow {
        offset: [0, 8],
        blur: 22,
        spread: 0,
        color: egui::Color32::from_black_alpha(135),
    };
    v.menu_corner_radius = egui::CornerRadius::same(8);
    v.popup_shadow = v.window_shadow;
    v.selection.bg_fill = ACCENT_VIOLET;
    v.selection.stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);

    v.widgets.noninteractive.bg_fill = BG_CARD;
    v.widgets.noninteractive.weak_bg_fill = BG_CARD_ALT;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, BORDER_CARD);
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, TEXT_PRIMARY);
    v.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);

    v.widgets.inactive.bg_fill = BG_CARD_ALT;
    v.widgets.inactive.weak_bg_fill = BG_CARD_ALT;
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, BORDER_CARD);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, TEXT_PRIMARY);
    v.widgets.inactive.corner_radius = egui::CornerRadius::same(8);

    v.widgets.hovered.bg_fill = HOVER_FILL;
    v.widgets.hovered.weak_bg_fill = HOVER_FILL;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, ACCENT_VIOLET);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    v.widgets.hovered.corner_radius = egui::CornerRadius::same(8);

    v.widgets.active.bg_fill = ACCENT_VIOLET;
    v.widgets.active.weak_bg_fill = ACCENT_VIOLET;
    // No white outline: selected toggles/tabs read as calm violet pills instead
    // of a wall of outlined blocks next to the single gradient primary action.
    v.widgets.active.bg_stroke = egui::Stroke::NONE;
    v.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    v.widgets.active.corner_radius = egui::CornerRadius::same(8);

    v.override_text_color = Some(TEXT_PRIMARY);
    style.visuals = v;
    ctx.set_style_of(egui::Theme::Dark, style);
}

fn push_mesh_vtx(mesh: &mut egui::epaint::Mesh, pos: egui::Pos2, col: egui::Color32) -> u32 {
    let idx = mesh.vertices.len() as u32;
    mesh.colored_vertex(pos, col);
    idx
}

fn add_h_gradient_quad(
    p: &egui::Painter,
    rect: egui::Rect,
    left_c: egui::Color32,
    right_c: egui::Color32,
) {
    let mut mesh = egui::epaint::Mesh::default();
    let v0 = push_mesh_vtx(&mut mesh, rect.left_top(), left_c);
    let v1 = push_mesh_vtx(&mut mesh, rect.right_top(), right_c);
    let v2 = push_mesh_vtx(&mut mesh, rect.right_bottom(), right_c);
    let v3 = push_mesh_vtx(&mut mesh, rect.left_bottom(), left_c);
    mesh.add_triangle(v0, v1, v2);
    mesh.add_triangle(v0, v2, v3);
    p.add(egui::Shape::mesh(mesh));
}

fn glass_card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_CARD)
        .stroke(egui::Stroke::new(1.0, BORDER_CARD))
        .corner_radius(egui::CornerRadius::same(16))
        .inner_margin(egui::Margin::same(10))
        .shadow(egui::epaint::Shadow {
            offset: [0, 8],
            blur: 20,
            spread: 0,
            color: egui::Color32::from_black_alpha(125),
        })
}

fn draw_gradient_button(
    ui: &mut egui::Ui,
    label: &str,
    size: egui::Vec2,
    rounding: u8,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        // Hover brightens, press darkens — gives the CTA a pressed state.
        let bright = if resp.is_pointer_button_down_on() {
            -16i16
        } else if resp.hovered() {
            18
        } else {
            0
        };
        let left_c = egui::Color32::from_rgb(
            (i16::from(ACCENT_INDIGO.r()) + bright).clamp(0, 255) as u8,
            (i16::from(ACCENT_INDIGO.g()) + bright).clamp(0, 255) as u8,
            (i16::from(ACCENT_INDIGO.b()) + bright).clamp(0, 255) as u8,
        );
        let right_c = egui::Color32::from_rgb(
            (i16::from(ACCENT_VIOLET.r()) + bright).clamp(0, 255) as u8,
            (i16::from(ACCENT_VIOLET.g()) + bright).clamp(0, 255) as u8,
            (i16::from(ACCENT_VIOLET.b()) + bright).clamp(0, 255) as u8,
        );
        let cr = egui::CornerRadius::same(rounding);
        p.rect_filled(rect, cr, left_c.lerp_to_gamma(right_c, 0.5));
        add_h_gradient_quad(p, rect.shrink(1.0), left_c, right_c);
        p.rect_stroke(
            rect,
            cr,
            egui::Stroke::new(
                1.0,
                egui::Color32::from_rgba_premultiplied(220, 210, 255, 70),
            ),
            egui::StrokeKind::Inside,
        );
        // Dark ink on the bright violet gradient: ~5:1 contrast, matching the
        // dock's active-tile ink. White on this gradient measured ~3.7:1 (fails AA).
        p.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(12.5),
            INK_ON_ACCENT,
        );
    }
    resp
}

fn select_tool_with_transform_commit(
    state: &mut StudioState,
    kind: ToolKind,
    overlay: &CanvasOverlay,
    actions: &mut UiActions,
) {
    let prev = state.active_tool;
    if prev == ToolKind::Transform && kind != ToolKind::Transform && overlay.transform_active {
        actions.commit_transform = true;
    }
    state.active_tool = kind;
    if kind == ToolKind::Transform && !overlay.transform_active {
        actions.begin_transform = true;
    }
    if kind == ToolKind::Text {
        actions.begin_text_session = true;
    }
}

/// Returns `true` when running the non-mobile studio UI in a portrait window/tablet orientation.
#[must_use]
pub fn is_non_mobile_portrait(screen_w: f32, screen_h: f32, compact_ui: bool) -> bool {
    !compact_ui && screen_h > screen_w
}

// ── Top Header Bar ───────────────────────────────────────────────────────────────────────────────

fn draw_brand_star(p: &egui::Painter, c: egui::Pos2, r: f32, col: egui::Color32) {
    let inner = r * 0.48;
    let mut pts = Vec::with_capacity(10);
    for i in 0..10 {
        let ang = -std::f32::consts::FRAC_PI_2 + i as f32 * (TAU / 10.0) - 0.18;
        let rad = if i % 2 == 0 { r } else { inner };
        pts.push(egui::pos2(c.x + ang.cos() * rad, c.y + ang.sin() * rad));
    }
    p.add(egui::Shape::convex_polygon(pts, col, egui::Stroke::NONE));
}

fn draw_undo_redo_glyph(p: &egui::Painter, rect: egui::Rect, fg: egui::Color32, is_redo: bool) {
    let c = rect.center();
    let dir = if is_redo { -1.0 } else { 1.0 };
    let st = egui::Stroke::new(2.0, fg);
    // Curved U-turn stem + arrowhead matching top bar icons.
    let tip = egui::pos2(c.x - 6.0 * dir, c.y - 2.5);
    let neck = egui::pos2(c.x + 2.5 * dir, c.y - 2.5);
    let arc1 = egui::pos2(c.x + 6.2 * dir, c.y - 0.2);
    let arc2 = egui::pos2(c.x + 5.8 * dir, c.y + 3.4);
    let tail = egui::pos2(c.x + 0.5 * dir, c.y + 4.5);
    p.add(egui::Shape::line(vec![tip, neck, arc1, arc2, tail], st));
    let head = vec![
        egui::pos2(tip.x - 1.8 * dir, tip.y),
        egui::pos2(tip.x + 2.6 * dir, tip.y - 3.6),
        egui::pos2(tip.x + 2.6 * dir, tip.y + 3.6),
    ];
    p.add(egui::Shape::convex_polygon(head, fg, egui::Stroke::NONE));
}

fn draw_gear_glyph(p: &egui::Painter, rect: egui::Rect, fg: egui::Color32) {
    let c = rect.center();
    for i in 0..8 {
        let a = i as f32 * (TAU / 8.0);
        let tooth = egui::pos2(c.x + a.cos() * 5.6, c.y + a.sin() * 5.6);
        p.circle_filled(tooth, 1.7, fg);
    }
    p.circle_filled(c, 4.6, fg);
    p.circle_filled(c, 2.0, BG_TOP_BAR);
}

fn icon_action_button(
    ui: &mut egui::Ui,
    enabled: bool,
    size: egui::Vec2,
    draw_fn: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if enabled && resp.hovered() {
            p.rect_filled(rect, 7.0, HOVER_FILL);
        }
        let fg = if !enabled {
            egui::Color32::from_rgb(86, 94, 122)
        } else if resp.hovered() {
            egui::Color32::WHITE
        } else {
            TEXT_PRIMARY
        };
        draw_fn(p, rect, fg);
    }
    resp
}

#[allow(clippy::too_many_arguments)]
fn draw_top_bar(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    timeline: &mut Timeline,
    mesh_3d: &mut Mesh3D,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
    compact_ui: bool,
    actions: &mut UiActions,
) {
    let screen = ui.ctx().content_rect();
    let portrait_non_mobile = is_non_mobile_portrait(screen.width(), screen.height(), compact_ui);
    let tight = compact_ui || portrait_non_mobile;
    let margin = if compact_ui {
        egui::Margin::symmetric(6, 2)
    } else if portrait_non_mobile {
        egui::Margin::symmetric(8, 4)
    } else {
        egui::Margin::symmetric(12, 6)
    };
    let frame = egui::Frame::new()
        .fill(BG_TOP_BAR)
        .stroke(egui::Stroke::new(1.0, BORDER_CARD))
        .inner_margin(margin);

    egui::Panel::top("sloppaint_top_bar")
        .frame(frame)
        .show(ui, |ui| {
            if portrait_non_mobile {
                ui.spacing_mut().item_spacing.x = 3.5;
                ui.spacing_mut().button_padding = egui::vec2(5.5, 3.0);
            }
            let draw_row = |ui: &mut egui::Ui,
                            state: &mut StudioState,
                            timeline: &mut Timeline,
                            mesh_3d: &mut Mesh3D,
                            selection: &SelectionMask,
                            overlay: &CanvasOverlay,
                            actions: &mut UiActions| {
                ui.horizontal(|ui| {
                    if !compact_ui {
                        if portrait_non_mobile {
                            ui.label(brand_rich("slop", 15.0).color(BRAND_WORDMARK));
                            let (star_r, _) =
                                ui.allocate_exact_size(egui::vec2(14.0, 16.0), egui::Sense::hover());
                            draw_brand_star(ui.painter(), star_r.center(), 5.5, STAR_GOLD);
                        } else {
                            ui.label(brand_rich("sloppaint", 16.0).color(BRAND_WORDMARK));
                            let (star_r, _) =
                                ui.allocate_exact_size(egui::vec2(16.0, 18.0), egui::Sense::hover());
                            draw_brand_star(ui.painter(), star_r.center(), 6.0, STAR_GOLD);
                            ui.add_space(6.0);
                        }
                    } else if ui
                        .small_button("Home")
                        .on_hover_text("Home & Recent .slop Projects")
                        .clicked()
                    {
                        state.show_home_screen = true;
                    }

                    ui.menu_button("File", |ui| {
                        if ui.button("Home / Launcher...").clicked() {
                            state.show_home_screen = true;
                            ui.close();
                        }
                        ui.separator();
                        if state.studio_mode == StudioMode::TexturePaint3D {
                            if ui.button("Save 3D Texture Project (.3dslop)...").clicked() {
                                actions.save_3dslop_dialog = true;
                                ui.close();
                            }
                            if ui.button("Open 3D Texture Project (.3dslop)...").clicked() {
                                actions.open_3dslop_dialog = true;
                                ui.close();
                            }
                            if ui.button("New .3dslop from .obj/.fbx...").clicked() {
                                actions.new_3dslop_model_dialog = true;
                                ui.close();
                            }
                        } else {
                            if ui.button("Save Project (.slop)...").clicked() {
                                actions.save_slop_dialog = true;
                                ui.close();
                            }
                            if ui.button("Open Project (.slop)...").clicked() {
                                actions.open_slop_dialog = true;
                                ui.close();
                            }
                        }
                        if ui.button("Export PNG...").clicked() {
                            actions.save_png_dialog = true;
                            ui.close();
                        }
                        if ui.button("Export PSD...").clicked() {
                            actions.save_psd_dialog = true;
                            ui.close();
                        }
                        if ui.button("Export Animation...").clicked() {
                            state.show_export_menu = true;
                            state.export_menu_anim_open = true;
                            ui.close();
                        }
                        if ui.button("Export Layers (.zip)...").clicked() {
                            actions.export_layers_zip_dialog = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Open PSD...").clicked() {
                            actions.open_psd_dialog = true;
                            ui.close();
                        }
                        if ui.button("Open Aseprite (.aseprite/.ase)...").clicked() {
                            actions.open_aseprite_dialog = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Quick Save PSD").clicked() {
                            actions.save_psd = Some(state.psd_path.clone());
                            ui.close();
                        }
                        if ui.button("Quick Load PSD").clicked() {
                            actions.load_psd = Some(state.psd_path.clone());
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Import Brush File (.abr/.sut/.brush)...").clicked() {
                            actions.open_brush_dialog = true;
                            ui.close();
                        }
                        if ui.button("Import Procreate Folder...").clicked() {
                            actions.open_brush_dir_dialog = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Import 3D Model (.obj/.fbx)...").clicked() {
                            actions.open_model_3d_dialog = true;
                            ui.close();
                        }
                        if ui.button("Import Image to Layer...").clicked() {
                            actions.open_canvas_image_dialog = true;
                            ui.close();
                        }
                        if ui.button("Open Reference Image...").clicked() {
                            actions.open_reference_image_dialog = true;
                            ui.close();
                        }
                    });

                    ui.menu_button("Edit", |ui| {
                        if ui
                            .add_enabled(
                                overlay.undo_count > 0,
                                egui::Button::new(format!("Undo ({})  Ctrl+Z", overlay.undo_count)),
                            )
                            .clicked()
                        {
                            actions.undo = true;
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                overlay.redo_count > 0,
                                egui::Button::new(format!("Redo ({})  Ctrl+Y", overlay.redo_count)),
                            )
                            .clicked()
                        {
                            actions.redo = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Copy  Ctrl+C").clicked() {
                            actions.copy_canvas = true;
                            ui.close();
                        }
                        if ui.button("Cut  Ctrl+X").clicked() {
                            actions.cut_canvas = true;
                            ui.close();
                        }
                        if ui
                            .add_enabled(overlay.has_clipboard, egui::Button::new("Paste  Ctrl+V"))
                            .clicked()
                        {
                            actions.paste_clipboard = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Select All  Ctrl+A").clicked() {
                            actions.select_all = true;
                            ui.close();
                        }
                        if ui.button("Invert Selection  Ctrl+Shift+I").clicked() {
                            actions.invert_selection = true;
                            ui.close();
                        }
                        if ui.button("Deselect  Ctrl+D").clicked() {
                            actions.clear_selection = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Clear Active Layer").clicked() {
                            actions.clear_canvas = true;
                            ui.close();
                        }
                    });

                    ui.menu_button("View", |ui| {
                        if ui.button("Fit Canvas to Window").clicked() {
                            actions.reset_view = true;
                            ui.close();
                        }
                        ui.separator();
                        ui.checkbox(&mut state.show_tools_hud, "Show Tools HUD");
                        ui.checkbox(&mut state.show_brush_editor, "Show Brush Editor");
                        if !compact_ui {
                            draw_right_panel_view_submenu(
                                ui,
                                "Color & Palettes Panel",
                                &mut state.color_panel_mode,
                            );
                            draw_right_panel_view_submenu(
                                ui,
                                "Layers Panel",
                                &mut state.layers_panel_mode,
                            );
                        }
                        ui.checkbox(&mut state.show_timeline_bar, "Show Timeline Bar");
                        ui.checkbox(&mut state.show_rulers_3d_window, "Show Rulers & 3D Reference");
                        ui.checkbox(&mut state.show_reference_window, "Show Reference Image");
                        ui.checkbox(&mut state.show_adjustments_window, "Show Adjustments");
                        ui.checkbox(&mut state.show_canvas_bg_window, "Show Canvas Background");
                        ui.separator();
                        let mut m_flag = compact_ui;
                        if ui.checkbox(&mut m_flag, "Mobile Compact UI").changed() {
                            state.mobile_compact_ui = Some(m_flag);
                        }
                        ui.checkbox(&mut state.show_profiler_hud, "Show Profiler HUD");
                    });

                    ui.menu_button("3D", |ui| {
                        draw_3d_submenu_contents(ui, state, mesh_3d, actions);
                    });

                    ui.menu_button(if tight { "Opts" } else { "Options" }, |ui| {
                        ui.checkbox(&mut state.palm_rejection, "Palm Rejection (Stylus Only)")
                            .on_hover_text("When enabled, only stylus touches draw on canvas; finger/palm touches are ignored for drawing.");
                        ui.separator();
                        ui.checkbox(&mut state.autosave_enabled, "Autosave (Overwrites Self)")
                            .on_hover_text("Periodically overwrites the single autosave .slop project file when modified.");
                        ui.add_enabled_ui(state.autosave_enabled, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Interval:");
                                for (label, secs) in [("30s", 30), ("1m", 60), ("2m", 120), ("5m", 300)] {
                                    if ui
                                        .selectable_label(state.autosave_interval_secs == secs, label)
                                        .clicked()
                                    {
                                        state.autosave_interval_secs = secs;
                                    }
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::DragValue::new(&mut state.autosave_interval_secs)
                                        .range(15..=1800)
                                        .suffix("s")
                                        .prefix("Custom: "),
                                );
                                if ui.small_button("Autosave Now").clicked() {
                                    actions.autosave_now = true;
                                    ui.close();
                                }
                            });
                        });
                        ui.separator();
                        if ui.button("Dry Wet Surface Paint").clicked() {
                            actions.dry_paint = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .checkbox(&mut timeline.onion_skin.enabled, "Onion Skin")
                            .changed()
                        {
                            actions.sync_anim_frame = true;
                        }
                        ui.checkbox(&mut state.show_onion_settings, "Onion Settings");
                        if ui.button("Export Animation...").clicked() {
                            state.show_export_menu = true;
                            state.export_menu_anim_open = true;
                            ui.close();
                        }
                    });

                    if !compact_ui {
                        ui.menu_button(if portrait_non_mobile { "?" } else { "Help" }, |ui| {
                            if ui.button("Shortcuts & Controls").clicked() {
                                state.show_shortcuts_help = true;
                                ui.close();
                            }
                        });
                    }

                    if compact_ui {
                        ui.separator();
                        if icon_action_button(ui, overlay.undo_count > 0, egui::vec2(26.0, 22.0), |p, r, fg| {
                            draw_undo_redo_glyph(p, r, fg, false);
                        })
                        .on_hover_text("Undo")
                        .clicked()
                        {
                            actions.undo = true;
                        }
                        if icon_action_button(ui, overlay.redo_count > 0, egui::vec2(26.0, 22.0), |p, r, fg| {
                            draw_undo_redo_glyph(p, r, fg, true);
                        })
                        .on_hover_text("Redo")
                        .clicked()
                        {
                            actions.redo = true;
                        }
                        if ui
                            .selectable_label(state.palm_rejection, "Pen")
                            .on_hover_text("Toggle Palm Rejection (stylus-only drawing)")
                            .clicked()
                        {
                            state.palm_rejection = !state.palm_rejection;
                        }
                        if ui.small_button("Fit").clicked() {
                            actions.reset_view = true;
                        }
                        if draw_gradient_button(ui, "Export", egui::vec2(54.0, 22.0), 6)
                            .on_hover_text("Export PNG, PSD, or Animation")
                            .clicked()
                        {
                            state.show_export_menu = !state.show_export_menu;
                        }
                        if !selection.is_empty() {
                            if ui.small_button("Del").clicked() {
                                actions.delete_selected = true;
                            }
                            if ui.small_button("Fill").clicked() {
                                actions.fill_selection = true;
                            }
                        }
                        if let Some(ref msg) = state.status_message {
                            ui.separator();
                            ui.label(egui::RichText::new(msg).small().color(TEXT_MUTED));
                        }
                    } else if portrait_non_mobile {
                        // Compressed portrait non-mobile strip bounded inside remaining width so right actions never collide with left menus.
                        let rem_w = ui.available_width().max(40.0);
                        ui.allocate_ui(egui::vec2(rem_w, 26.0), |ui| {
                            egui::ScrollArea::horizontal()
                                .id_salt("sloppaint_portrait_right_scroll")
                                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                                .show(ui, |ui| {
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if draw_gradient_button(ui, "Export", egui::vec2(62.0, 24.0), 8)
                                            .on_hover_text("Export PNG, PSD, or Animation")
                                            .clicked()
                                        {
                                            state.show_export_menu = !state.show_export_menu;
                                        }
                                        if ui
                                            .selectable_label(state.palm_rejection, "Pen")
                                            .on_hover_text("Palm Rejection (stylus only)")
                                            .clicked()
                                        {
                                            state.palm_rejection = !state.palm_rejection;
                                        }
                                        if state.studio_mode == StudioMode::TexturePaint3D {
                                            if ui
                                                .selectable_label(state.tex_paint_show_uv_2d, "2D UV")
                                                .on_hover_text("Toggle 3D Model vs 2D UV Sheet")
                                                .clicked()
                                            {
                                                state.tex_paint_show_uv_2d =
                                                    !state.tex_paint_show_uv_2d;
                                            }
                                            if ui
                                                .small_button("Save3D")
                                                .on_hover_text("Save .3dslop project")
                                                .clicked()
                                            {
                                                actions.save_3dslop_dialog = true;
                                            }
                                            if ui
                                                .small_button("Cam")
                                                .on_hover_text("Reset 3D camera")
                                                .clicked()
                                            {
                                                actions.reset_camera_3d_tex = true;
                                            }
                                            ui.menu_button("3D", |ui| {
                                                draw_3d_submenu_contents(
                                                    ui,
                                                    state,
                                                    mesh_3d,
                                                    actions,
                                                );
                                            });
                                        } else {
                                            if ui
                                                .selectable_label(state.show_rulers_3d_window, "3D")
                                                .on_hover_text("3D & Rulers")
                                                .clicked()
                                            {
                                                state.show_rulers_3d_window =
                                                    !state.show_rulers_3d_window;
                                            }
                                            if ui
                                                .selectable_label(state.show_timeline_bar, "Anim")
                                                .on_hover_text("Timeline")
                                                .clicked()
                                            {
                                                state.show_timeline_bar = !state.show_timeline_bar;
                                            }
                                        }
                                        if ui.small_button("Fit").on_hover_text("Fit Canvas").clicked() {
                                            actions.reset_view = true;
                                        }
                                        if icon_action_button(
                                            ui,
                                            overlay.redo_count > 0,
                                            egui::vec2(26.0, 24.0),
                                            |p, r, fg| draw_undo_redo_glyph(p, r, fg, true),
                                        )
                                        .on_hover_text("Redo (Ctrl+Y)")
                                        .clicked()
                                        {
                                            actions.redo = true;
                                        }
                                        if icon_action_button(
                                            ui,
                                            overlay.undo_count > 0,
                                            egui::vec2(26.0, 24.0),
                                            |p, r, fg| draw_undo_redo_glyph(p, r, fg, false),
                                        )
                                        .on_hover_text("Undo (Ctrl+Z)")
                                        .clicked()
                                        {
                                            actions.undo = true;
                                        }
                                        if !selection.is_empty() {
                                            if ui.small_button("Del").clicked() {
                                                actions.delete_selected = true;
                                            }
                                            if ui.small_button("Fill").clicked() {
                                                actions.fill_selection = true;
                                            }
                                        }
                                    });
                                });
                        });
                    } else {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if draw_gradient_button(ui, "Export", egui::vec2(76.0, 26.0), 8)
                                .on_hover_text("Export PNG, PSD, or Animation")
                                .clicked()
                            {
                                state.show_export_menu = !state.show_export_menu;
                            }
                            if ui
                                .selectable_label(state.palm_rejection, "Palm Rej")
                                .on_hover_text("Toggle Palm Rejection (stylus-only drawing)")
                                .clicked()
                            {
                                state.palm_rejection = !state.palm_rejection;
                            }
                            if state.studio_mode == StudioMode::TexturePaint3D {
                                if ui
                                    .small_button("Reset Cam")
                                    .on_hover_text("Frame 3D model camera")
                                    .clicked()
                                {
                                    actions.reset_camera_3d_tex = true;
                                }
                                if ui
                                    .selectable_label(state.tex_paint_show_uv_2d, "2D UV")
                                    .on_hover_text("Switch between 3D mesh paint and flat 2D UV atlas")
                                    .clicked()
                                {
                                    state.tex_paint_show_uv_2d = !state.tex_paint_show_uv_2d;
                                }
                                if ui
                                    .small_button("Save .3dslop")
                                    .on_hover_text("Save 3D texture paint project (.3dslop)")
                                    .clicked()
                                {
                                    actions.save_3dslop_dialog = true;
                                }
                                if ui
                                    .selectable_label(state.show_3d_scene_panel, "3D Panel")
                                    .on_hover_text("Open floating Parts, Blendshapes, Light & AO panel")
                                    .clicked()
                                {
                                    state.show_3d_scene_panel = !state.show_3d_scene_panel;
                                }
                            } else {
                                if ui
                                    .selectable_label(state.show_rulers_3d_window, "3D/Rulers")
                                    .on_hover_text("Toggle Perspective Rulers, Symmetry & 3D Mannequin")
                                    .clicked()
                                {
                                    state.show_rulers_3d_window = !state.show_rulers_3d_window;
                                }
                                if ui
                                    .selectable_label(state.show_timeline_bar, "Timeline")
                                    .on_hover_text("Toggle bottom animation timeline bar")
                                    .clicked()
                                {
                                    state.show_timeline_bar = !state.show_timeline_bar;
                                }
                            }
                            if icon_action_button(
                                ui,
                                overlay.redo_count > 0,
                                egui::vec2(28.0, 24.0),
                                |p, r, fg| draw_undo_redo_glyph(p, r, fg, true),
                            )
                            .on_hover_text("Redo (Ctrl+Y)")
                            .clicked()
                            {
                                actions.redo = true;
                            }
                            if icon_action_button(
                                ui,
                                overlay.undo_count > 0,
                                egui::vec2(28.0, 24.0),
                                |p, r, fg| draw_undo_redo_glyph(p, r, fg, false),
                            )
                            .on_hover_text("Undo (Ctrl+Z)")
                            .clicked()
                            {
                                actions.undo = true;
                            }
                            ui.separator();
                            if ui
                                .small_button("Fit")
                                .on_hover_text("Fit canvas to window")
                                .clicked()
                            {
                                actions.reset_view = true;
                            }
                            if !selection.is_empty() {
                                if ui
                                    .small_button("Del Sel")
                                    .on_hover_text("Delete selected pixels")
                                    .clicked()
                                {
                                    actions.delete_selected = true;
                                }
                                if ui
                                    .small_button("Fill Sel")
                                    .on_hover_text("Fill selection with active pigment")
                                    .clicked()
                                {
                                    actions.fill_selection = true;
                                }
                            }
                            if ui
                                .selectable_label(state.active_tool == ToolKind::Transform, "Transform")
                                .clicked()
                            {
                                select_tool_with_transform_commit(
                                    state,
                                    ToolKind::Transform,
                                    overlay,
                                    actions,
                                );
                            }
                            if ui
                                .selectable_label(state.active_tool == ToolKind::Text, "Text")
                                .clicked()
                            {
                                select_tool_with_transform_commit(
                                    state,
                                    ToolKind::Text,
                                    overlay,
                                    actions,
                                );
                            }
                            if ui
                                .selectable_label(state.active_tool == ToolKind::Select, "Select")
                                .clicked()
                            {
                                select_tool_with_transform_commit(
                                    state,
                                    ToolKind::Select,
                                    overlay,
                                    actions,
                                );
                            }
                            if let Some(ref msg) = state.status_message {
                                ui.separator();
                                ui.label(egui::RichText::new(msg).small().color(TEXT_MUTED));
                            }
                        });
                    }
                });
            };

            if compact_ui {
                egui::ScrollArea::horizontal()
                    .id_salt("sloppaint_top_bar_scroll")
                    .scroll_source(egui::scroll_area::ScrollSource::ALL)
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        draw_row(ui, state, timeline, mesh_3d, selection, overlay, actions);
                    });
            } else {
                draw_row(ui, state, timeline, mesh_3d, selection, overlay, actions);
            }
        });
}

// ── Left Vertical Floating Pill Dock ─────────────────────────────────────────────────────────────

fn draw_left_tool_dock(
    ctx: &egui::Context,
    state: &mut StudioState,
    overlay: &CanvasOverlay,
    actions: &mut UiActions,
) {
    egui::Area::new(egui::Id::unique("sloppaint_left_dock"))
        .fixed_pos(egui::pos2(14.0, 56.0))
        .show(ctx, |ui| {
            glass_card_frame()
                .corner_radius(egui::CornerRadius::same(14))
                .inner_margin(egui::Margin::symmetric(6, 8))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(4.0, 5.0);
                        let dock_tools = [
                            (ToolKind::Transform, "Transform (Ctrl+T)"),
                            (ToolKind::Brush, "Brush (B)"),
                            (ToolKind::LassoFill, "Lasso Fill (L)"),
                            (ToolKind::Eyedropper, "Eyedropper (I)"),
                            (ToolKind::Eraser, "Eraser (E)"),
                            (ToolKind::Smudge, "Smudge (S)"),
                            (ToolKind::Liquify, "Liquify (Q)"),
                            (ToolKind::BucketFill, "Bucket Fill (G)"),
                            (ToolKind::Blur, "Blur (U)"),
                            (ToolKind::Select, "Select (M)"),
                            (ToolKind::Text, "Text (T)"),
                        ];

                        for (kind, tip) in dock_tools {
                            let active = state.active_tool == kind;
                            if dock_icon_button(ui, active, |p, rect, fg| {
                                draw_tool_glyph(p, rect, kind, fg);
                            })
                            .on_hover_text(tip)
                            .clicked()
                            {
                                select_tool_with_transform_commit(state, kind, overlay, actions);
                            }
                        }

                        ui.add_space(2.0);
                        ui.separator();
                        ui.add_space(2.0);

                        if dock_icon_button(ui, state.show_tools_hud, |p, r, fg| {
                            p.rect_stroke(
                                r.shrink(9.0),
                                2.0,
                                egui::Stroke::new(1.5, fg),
                                egui::StrokeKind::Inside,
                            );
                            p.line_segment(
                                [
                                    egui::pos2(r.center().x - 5.0, r.center().y),
                                    egui::pos2(r.center().x + 5.0, r.center().y),
                                ],
                                egui::Stroke::new(1.5, fg),
                            );
                        })
                        .on_hover_text("Toggle Tools mini-HUD")
                        .clicked()
                        {
                            state.show_tools_hud = !state.show_tools_hud;
                        }

                        if dock_icon_button(ui, state.show_brush_editor, |p, r, fg| {
                            let c = r.center();
                            let wave: Vec<egui::Pos2> = (0..=8)
                                .map(|i| {
                                    let t = i as f32 / 8.0;
                                    egui::pos2(c.x - 8.0 + t * 16.0, c.y - (t * TAU).sin() * 4.5)
                                })
                                .collect();
                            p.add(egui::Shape::line(wave, egui::Stroke::new(2.0, fg)));
                        })
                        .on_hover_text("Toggle Brush Editor")
                        .clicked()
                        {
                            state.show_brush_editor = !state.show_brush_editor;
                        }

                        if dock_icon_button(ui, state.show_adjustments_window, |p, r, fg| {
                            draw_gear_glyph(p, r, fg);
                        })
                        .on_hover_text("Toggle Adjustments & Filters")
                        .clicked()
                        {
                            state.show_adjustments_window = !state.show_adjustments_window;
                        }
                    });
                });
        });
}

fn dock_icon_button(
    ui: &mut egui::Ui,
    active: bool,
    draw_glyph: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let size = egui::vec2(34.0, 34.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if active {
            let glow_bg = egui::Color32::from_rgb(154, 114, 255);
            p.rect_filled(rect, 9.0, glow_bg);
            add_h_gradient_quad(
                p,
                rect.shrink(1.0),
                egui::Color32::from_rgb(164, 128, 255),
                egui::Color32::from_rgb(138, 96, 248),
            );
            p.rect_stroke(
                rect,
                9.0,
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_premultiplied(240, 232, 255, 110),
                ),
                egui::StrokeKind::Inside,
            );
        } else if resp.hovered() {
            p.rect_filled(rect, 9.0, HOVER_FILL);
        }
        // Active tiles use crisp dark ink silhouette over lavender pill; inactive use cozy cream/lavender silhouette.
        let fg = if active {
            egui::Color32::from_rgb(20, 22, 36)
        } else if resp.hovered() {
            egui::Color32::WHITE
        } else {
            egui::Color32::from_rgb(232, 230, 245)
        };
        draw_glyph(p, rect, fg);
    }
    resp
}

fn draw_tool_glyph(p: &egui::Painter, rect: egui::Rect, kind: ToolKind, fg: egui::Color32) {
    let c = rect.center();
    let s = egui::Stroke::new(1.8, fg);
    match kind {
        ToolKind::Transform => {
            // Filled crisp slanted pointer arrow matching mockup aesthetic.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 4.5, c.y - 7.5),
                    egui::pos2(c.x + 5.5, c.y + 1.5),
                    egui::pos2(c.x + 0.5, c.y + 2.2),
                    egui::pos2(c.x - 3.5, c.y + 6.5),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.line_segment(
                [
                    egui::pos2(c.x - 0.2, c.y + 2.2),
                    egui::pos2(c.x + 3.0, c.y + 7.8),
                ],
                egui::Stroke::new(2.2, fg),
            );
        }
        ToolKind::Brush => {
            // Chunky angled filled brush handle + rounded teardrop bristle tip.
            p.line_segment(
                [
                    egui::pos2(c.x - 2.2, c.y + 2.2),
                    egui::pos2(c.x + 6.8, c.y - 6.8),
                ],
                egui::Stroke::new(3.2, fg),
            );
            p.circle_filled(egui::pos2(c.x + 6.8, c.y - 6.8), 1.4, fg);
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 1.5, c.y - 0.5),
                    egui::pos2(c.x + 0.8, c.y + 1.8),
                    egui::pos2(c.x - 4.0, c.y + 6.5),
                    egui::pos2(c.x - 7.5, c.y + 7.2),
                    egui::pos2(c.x - 6.5, c.y + 3.5),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        ToolKind::LassoFill => {
            p.add(egui::Shape::closed_line(
                vec![
                    egui::pos2(c.x - 6.5, c.y - 1.8),
                    egui::pos2(c.x - 1.5, c.y - 6.8),
                    egui::pos2(c.x + 6.5, c.y - 2.5),
                    egui::pos2(c.x + 4.8, c.y + 4.5),
                    egui::pos2(c.x - 2.8, c.y + 5.2),
                ],
                egui::Stroke::new(2.0, fg),
            ));
            p.circle_filled(egui::pos2(c.x - 2.5, c.y + 7.2), 2.1, fg);
        }
        ToolKind::Eyedropper => {
            // Filled pipette dropper silhouette: tapered needle + collar bar + plump bulb.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 7.2, c.y + 7.0),
                    egui::pos2(c.x - 4.8, c.y + 1.5),
                    egui::pos2(c.x + 2.2, c.y - 3.2),
                    egui::pos2(c.x + 3.5, c.y - 1.8),
                    egui::pos2(c.x - 1.8, c.y + 5.0),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.line_segment(
                [
                    egui::pos2(c.x - 0.2, c.y - 4.8),
                    egui::pos2(c.x + 4.8, c.y + 0.2),
                ],
                egui::Stroke::new(2.2, fg),
            );
            p.circle_filled(egui::pos2(c.x + 4.8, c.y - 4.8), 3.1, fg);
        }
        ToolKind::Eraser => {
            // Chunky tilted two-tone filled eraser block matching #2 in mockup.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 7.2, c.y + 2.4),
                    egui::pos2(c.x + 1.2, c.y - 6.0),
                    egui::pos2(c.x + 7.0, c.y - 0.2),
                    egui::pos2(c.x - 1.4, c.y + 7.2),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.line_segment(
                [
                    egui::pos2(c.x - 3.5, c.y + 4.8),
                    egui::pos2(c.x + 4.8, c.y + 4.8),
                ],
                egui::Stroke::new(1.8, fg),
            );
        }
        ToolKind::Smudge => {
            // Smooth S-curve fingertip smudge + two tapered trail dots.
            let curve = vec![
                egui::pos2(c.x - 6.5, c.y + 5.5),
                egui::pos2(c.x - 2.0, c.y - 2.5),
                egui::pos2(c.x + 1.8, c.y + 2.5),
                egui::pos2(c.x + 5.5, c.y - 4.5),
            ];
            p.add(egui::Shape::line(curve, egui::Stroke::new(2.4, fg)));
            p.circle_filled(egui::pos2(c.x + 5.6, c.y - 4.6), 2.3, fg);
        }
        ToolKind::Liquify => {
            // Glossy multi-lobed liquid puddle + splash droplet.
            let pool_pts: Vec<egui::Pos2> = (0..24)
                .map(|i| {
                    let a = (i as f32 / 24.0) * TAU;
                    egui::pos2(c.x - 0.5 + a.cos() * 6.2, c.y + 3.2 + a.sin() * 2.8)
                })
                .collect();
            p.add(egui::Shape::convex_polygon(
                pool_pts,
                fg,
                egui::Stroke::NONE,
            ));
            p.circle_filled(egui::pos2(c.x - 4.5, c.y + 2.8), 2.5, fg);
            p.circle_filled(egui::pos2(c.x + 3.8, c.y + 2.0), 2.4, fg);
            p.circle_filled(egui::pos2(c.x + 0.2, c.y + 1.0), 2.1, fg);
            // Tiny separate droplet above right.
            p.circle_filled(egui::pos2(c.x + 5.6, c.y - 3.6), 1.4, fg);
            // Subtle glossy specular crescent inside the puddle.
            let sheen = vec![
                egui::pos2(c.x - 4.0, c.y + 2.5),
                egui::pos2(c.x - 1.6, c.y + 1.9),
                egui::pos2(c.x + 1.2, c.y + 2.1),
            ];
            p.add(egui::Shape::line(sheen, egui::Stroke::new(1.3, BG_WELL)));
        }
        ToolKind::BucketFill => {
            // Tilted filled paint bucket + cozy droplet matching #4 in mockup.
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 6.8, c.y - 0.2),
                    egui::pos2(c.x - 0.2, c.y - 6.4),
                    egui::pos2(c.x + 5.4, c.y - 0.6),
                    egui::pos2(c.x - 1.2, c.y + 5.6),
                ],
                fg,
                egui::Stroke::NONE,
            ));
            p.circle_stroke(egui::pos2(c.x - 0.4, c.y - 5.2), 2.8, s);
            p.circle_filled(egui::pos2(c.x + 5.6, c.y + 5.2), 2.2, fg);
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x + 5.6, c.y + 1.2),
                    egui::pos2(c.x + 7.5, c.y + 5.2),
                    egui::pos2(c.x + 3.7, c.y + 5.2),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        ToolKind::Blur => {
            // Filled smooth waterdrop matching soft blur silhouette.
            p.circle_filled(egui::pos2(c.x, c.y + 2.4), 4.8, fg);
            p.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x, c.y - 7.0),
                    egui::pos2(c.x + 4.6, c.y + 1.8),
                    egui::pos2(c.x - 4.6, c.y + 1.8),
                ],
                fg,
                egui::Stroke::NONE,
            ));
        }
        ToolKind::Select => {
            // Dashed rounded square matching #3 in mockup.
            let half = 6.2;
            let len = 3.2;
            let ds = egui::Stroke::new(2.0, fg);
            for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let cx = c.x + sx * half;
                let cy = c.y + sy * half;
                p.line_segment([egui::pos2(cx, cy), egui::pos2(cx - sx * len, cy)], ds);
                p.line_segment([egui::pos2(cx, cy), egui::pos2(cx, cy - sy * len)], ds);
            }
        }
        ToolKind::Text => {
            // D.1 stub: simple "T" glyph; the interactive text tool UI lands in D.2.
            p.line_segment(
                [
                    egui::pos2(c.x - 5.0, c.y - 5.5),
                    egui::pos2(c.x + 5.0, c.y - 5.5),
                ],
                s,
            );
            p.line_segment([egui::pos2(c.x, c.y - 5.5), egui::pos2(c.x, c.y + 6.0)], s);
        }
    }
}

// ── Right Column: Color Wheel Card & Layers Card ─────────────────────────────────────────────────

fn draw_right_panel_view_submenu(ui: &mut egui::Ui, label: &str, mode: &mut RightPanelMode) {
    ui.menu_button(label, |ui| {
        if ui
            .selectable_label(*mode == RightPanelMode::Docked, "Docked (Right Column)")
            .clicked()
        {
            *mode = RightPanelMode::Docked;
            ui.close();
        }
        if ui
            .selectable_label(*mode == RightPanelMode::Floating, "Floating Window")
            .clicked()
        {
            *mode = RightPanelMode::Floating;
            ui.close();
        }
        if ui
            .selectable_label(*mode == RightPanelMode::Collapsed, "Collapsed (Edge Dock)")
            .clicked()
        {
            *mode = RightPanelMode::Collapsed;
            ui.close();
        }
    });
}

fn panel_chrome_icon_button(
    ui: &mut egui::Ui,
    tip: &str,
    draw_glyph: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let size = egui::vec2(18.0, 18.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if resp.hovered() {
            p.rect_filled(rect, 4.0, HOVER_FILL);
            p.rect_stroke(
                rect,
                4.0,
                egui::Stroke::new(1.0, BORDER_CARD),
                egui::StrokeKind::Inside,
            );
        }
        let fg = if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        draw_glyph(p, rect, fg);
    }
    resp.on_hover_text(tip)
}

fn draw_panel_dock_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let inner = r.shrink(3.5);
    p.rect_stroke(
        inner,
        1.5,
        egui::Stroke::new(1.2, fg),
        egui::StrokeKind::Inside,
    );
    let bar = egui::Rect::from_min_max(
        egui::pos2(inner.right() - 4.0, inner.top() + 1.0),
        egui::pos2(inner.right() - 1.0, inner.bottom() - 1.0),
    );
    p.rect_filled(bar, 0.5, fg);
}

fn draw_panel_float_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let back = egui::Rect::from_min_size(r.min + egui::vec2(3.5, 5.5), egui::vec2(7.5, 7.5));
    let front = egui::Rect::from_min_size(r.min + egui::vec2(6.5, 3.5), egui::vec2(7.5, 7.5));
    p.rect_stroke(
        back,
        1.0,
        egui::Stroke::new(1.1, fg),
        egui::StrokeKind::Inside,
    );
    p.rect_filled(front, 1.0, BG_WELL);
    p.rect_stroke(
        front,
        1.0,
        egui::Stroke::new(1.2, fg),
        egui::StrokeKind::Inside,
    );
}

fn draw_panel_collapse_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let c = r.center();
    p.line_segment(
        [egui::pos2(c.x - 3.5, c.y - 3.5), egui::pos2(c.x, c.y)],
        egui::Stroke::new(1.4, fg),
    );
    p.line_segment(
        [egui::pos2(c.x, c.y), egui::pos2(c.x - 3.5, c.y + 3.5)],
        egui::Stroke::new(1.4, fg),
    );
    p.line_segment(
        [
            egui::pos2(c.x + 3.0, c.y - 4.0),
            egui::pos2(c.x + 3.0, c.y + 4.0),
        ],
        egui::Stroke::new(1.4, fg),
    );
}

fn draw_color_dock_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let c = r.center();
    p.circle_stroke(c, 7.0, egui::Stroke::new(1.8, fg));
    p.circle_filled(c, 2.4, fg);
}

fn draw_layers_dock_glyph(p: &egui::Painter, r: egui::Rect, fg: egui::Color32) {
    let c = r.center();
    for dy in [-3.5f32, 0.0, 3.5] {
        let pts = vec![
            egui::pos2(c.x, c.y + dy - 2.5),
            egui::pos2(c.x + 7.0, c.y + dy),
            egui::pos2(c.x, c.y + dy + 2.5),
            egui::pos2(c.x - 7.0, c.y + dy),
        ];
        p.add(egui::Shape::closed_line(pts, egui::Stroke::new(1.3, fg)));
    }
}

/// Draws Dock / Float / Collapse header controls in `right_to_left` layout.
fn draw_right_panel_mode_controls(ui: &mut egui::Ui, mode: &mut RightPanelMode, panel_label: &str) {
    if panel_chrome_icon_button(
        ui,
        &format!("Collapse {panel_label} into right-edge dock"),
        draw_panel_collapse_glyph,
    )
    .clicked()
    {
        *mode = RightPanelMode::Collapsed;
        return;
    }
    match *mode {
        RightPanelMode::Docked => {
            if panel_chrome_icon_button(
                ui,
                &format!("Undock {panel_label} into floating window"),
                draw_panel_float_glyph,
            )
            .clicked()
            {
                *mode = RightPanelMode::Floating;
            }
        }
        RightPanelMode::Floating => {
            if panel_chrome_icon_button(
                ui,
                &format!("Dock {panel_label} into right column"),
                draw_panel_dock_glyph,
            )
            .clicked()
            {
                *mode = RightPanelMode::Docked;
            }
        }
        RightPanelMode::Collapsed => {}
    }
}

fn draw_collapsed_rail_entry(
    ui: &mut egui::Ui,
    mode: &mut RightPanelMode,
    label: &str,
    glyph: fn(&egui::Painter, egui::Rect, egui::Color32),
) {
    let resp = dock_icon_button(ui, false, glyph).on_hover_text(format!(
        "Dock {label} into right column (right-click to float)"
    ));
    if resp.clicked() {
        *mode = RightPanelMode::Docked;
    } else if resp.secondary_clicked() {
        *mode = RightPanelMode::Floating;
    }
    if panel_chrome_icon_button(ui, &format!("Float {label} window"), draw_panel_float_glyph)
        .clicked()
    {
        *mode = RightPanelMode::Floating;
    }
}

fn draw_right_dock_rail(ctx: &egui::Context, state: &mut StudioState) {
    egui::Area::new(egui::Id::unique("sloppaint_right_dock_rail"))
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-10.0, 46.0))
        .show(ctx, |ui| {
            glass_card_frame()
                .corner_radius(egui::CornerRadius::same(14))
                .inner_margin(egui::Margin::symmetric(5, 7))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 4.0);
                        if state.color_panel_mode == RightPanelMode::Collapsed {
                            draw_collapsed_rail_entry(
                                ui,
                                &mut state.color_panel_mode,
                                "Color & Palettes",
                                draw_color_dock_glyph,
                            );
                        }
                        if state.color_panel_mode == RightPanelMode::Collapsed
                            && state.layers_panel_mode == RightPanelMode::Collapsed
                        {
                            ui.separator();
                        }
                        if state.layers_panel_mode == RightPanelMode::Collapsed {
                            draw_collapsed_rail_entry(
                                ui,
                                &mut state.layers_panel_mode,
                                "Layers",
                                draw_layers_dock_glyph,
                            );
                        }
                    });
                });
        });
}

fn draw_right_panels(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let bottom_reserved = if state.show_timeline_bar && state.studio_mode == StudioMode::Canvas2D {
        176.0
    } else {
        14.0
    };
    let max_h = (screen.height() - 56.0 - bottom_reserved).max(260.0);
    let compact_right = max_h < 680.0;

    let any_collapsed = state.color_panel_mode == RightPanelMode::Collapsed
        || state.layers_panel_mode == RightPanelMode::Collapsed;
    let any_docked = state.color_panel_mode == RightPanelMode::Docked
        || state.layers_panel_mode == RightPanelMode::Docked;

    if any_collapsed {
        draw_right_dock_rail(ctx, state);
    }

    if any_docked {
        let dock_offset_x = if any_collapsed { -62.0 } else { -10.0 };
        egui::Area::new(egui::Id::unique("sloppaint_right_column"))
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(dock_offset_x, 46.0))
            .show(ctx, |ui| {
                ui.set_max_width(230.0);
                ui.set_max_height(max_h);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing =
                        egui::vec2(0.0, if compact_right { 5.0 } else { 7.0 });
                    if state.color_panel_mode == RightPanelMode::Docked {
                        draw_color_card_ex(ui, state, actions, true);
                    }
                    if state.layers_panel_mode == RightPanelMode::Docked {
                        let layers_scroll_max = if state.color_panel_mode == RightPanelMode::Docked
                        {
                            (max_h - 395.0).clamp(72.0, 148.0)
                        } else {
                            (max_h - 150.0).clamp(110.0, 420.0)
                        };
                        draw_layers_card_sized_ex(ui, state, doc, actions, layers_scroll_max, true);
                    }
                });
            });
    }

    if state.color_panel_mode == RightPanelMode::Floating {
        let default_x = (screen.width() - 486.0).max(76.0);
        let mut open = true;
        egui::Window::new(brand_rich("Color & Palettes", 15.0))
            .open(&mut open)
            .default_pos([default_x, 56.0])
            .default_width(232.0)
            .max_width(240.0)
            .resizable(false)
            .collapsible(false)
            .frame(glass_card_frame())
            .show(ctx, |ui| {
                draw_color_card_contents(ui, state, actions, true);
            });
        if !open {
            state.color_panel_mode = RightPanelMode::Collapsed;
        }
    }

    if state.layers_panel_mode == RightPanelMode::Floating {
        let default_x = (screen.width() - 486.0).max(76.0);
        let default_y = if state.color_panel_mode == RightPanelMode::Floating {
            450.0f32.min((screen.height() - 280.0).max(96.0))
        } else {
            56.0
        };
        let mut open = true;
        egui::Window::new(brand_rich("Layers", 15.0))
            .open(&mut open)
            .default_pos([default_x, default_y])
            .default_width(232.0)
            .max_width(240.0)
            .resizable(false)
            .collapsible(false)
            .frame(glass_card_frame())
            .show(ctx, |ui| {
                draw_layers_card_contents(ui, state, doc, actions, 210.0, true);
            });
        if !open {
            state.layers_panel_mode = RightPanelMode::Collapsed;
        }
    }
}

fn draw_color_card(ui: &mut egui::Ui, state: &mut StudioState, actions: &mut UiActions) {
    draw_color_card_ex(ui, state, actions, false);
}

fn draw_color_card_ex(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    actions: &mut UiActions,
    allow_dock_controls: bool,
) {
    glass_card_frame()
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            draw_color_card_contents(ui, state, actions, allow_dock_controls);
        });
}

fn draw_color_card_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    actions: &mut UiActions,
    allow_dock_controls: bool,
) {
    let card_w = ui.available_width().clamp(186.0, 214.0);
    ui.set_width(card_w);
    ui.spacing_mut().item_spacing.y = 2.5;
    ui.horizontal(|ui| {
        ui.selectable_value(&mut state.color_panel_tab, 0, "Colors");
        ui.selectable_value(&mut state.color_panel_tab, 1, "Palettes");
        if allow_dock_controls {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                draw_right_panel_mode_controls(ui, &mut state.color_panel_mode, "Color & Palettes");
            });
        } else if state.color_panel_tab == 0 {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.selectable_value(&mut state.picker.mode, MixMode::Oklab, "Lab");
                ui.selectable_value(&mut state.picker.mode, MixMode::Pigment, "KM");
            });
        }
    });

    if state.color_panel_tab == 1 {
        draw_palettes_contents(ui, state, false, actions);
        return;
    }

    if allow_dock_controls {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Mix").small().color(TEXT_MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.selectable_value(&mut state.picker.mode, MixMode::Oklab, "Lab");
                ui.selectable_value(&mut state.picker.mode, MixMode::Pigment, "KM");
            });
        });
    }

    // Active edited swatch (Primary or Secondary).
    let target_swatch = if state.edit_secondary_swatch {
        &mut state.picker.secondary
    } else {
        &mut state.picker.primary
    };
    let [mut h, mut s, mut v] = linear_to_hsv(*target_swatch);
    let hsv_id = ui.make_persistent_id("sloppaint_hsv_cache");
    // Keep hue & saturation stable when V==0 or S==0 by caching in egui temp data.
    let (cached_h, cached_s): (f32, f32) = ui.ctx().data(|d| d.get_temp(hsv_id).unwrap_or((h, s)));
    if s < 0.002 {
        h = cached_h;
    }
    if v < 0.002 {
        h = cached_h;
        s = cached_s;
    }

    let wheel_changed = draw_color_wheel_triangle(ui, &mut h, &mut s, &mut v);
    let mut hsb_changed = wheel_changed;

    hsb_changed |= draw_hue_gradient_slider(ui, "Hue", &mut h);
    hsb_changed |= draw_sat_gradient_slider(ui, "Saturation", h, &mut s, v);
    hsb_changed |= draw_val_gradient_slider(ui, "Brightness", h, s, &mut v);

    ui.ctx().data_mut(|d| d.insert_temp(hsv_id, (h, s)));

    if hsb_changed {
        let updated = hsv_to_linear(h, s, v);
        if state.edit_secondary_swatch {
            state.picker.secondary = updated;
        } else {
            state.picker.primary = updated;
        }
    }

    ui.add_space(2.0);
    // Header row: Segmented Pigment Picker + Primary/Secondary swap circles.
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("{} Segment Picker", state.picker.steps))
                .small()
                .color(TEXT_MUTED),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let sec_u8 = state.picker.secondary.to_srgb_u8();
            let pri_u8 = state.picker.primary.to_srgb_u8();
            if swatch_dot_button(
                ui,
                egui::Color32::from_rgb(sec_u8[0], sec_u8[1], sec_u8[2]),
                state.edit_secondary_swatch,
            )
            .on_hover_text("Click to edit Secondary swatch")
            .clicked()
            {
                state.edit_secondary_swatch = true;
            }
            if ui
                .small_button("<>")
                .on_hover_text("Swap Primary/Secondary")
                .clicked()
            {
                state.picker.swap_swatches();
            }
            if swatch_dot_button(
                ui,
                egui::Color32::from_rgb(pri_u8[0], pri_u8[1], pri_u8[2]),
                !state.edit_secondary_swatch,
            )
            .on_hover_text("Click to edit Primary swatch")
            .clicked()
            {
                state.edit_secondary_swatch = false;
            }
        });
    });

    // Rounded segmented Kubelka-Munk strip.
    let strip = state.picker.generate_bridge_strip();
    let count = strip.len().max(1);
    let strip_w = ui.available_width();
    let (strip_rect, strip_resp) =
        ui.allocate_exact_size(egui::vec2(strip_w, 17.0), egui::Sense::click_and_drag());
    if ui.is_rect_visible(strip_rect) {
        let p = ui.painter();
        p.rect_filled(strip_rect, 6.0, BG_WELL);
        let seg_w = strip_w / count as f32;
        for (i, swatch) in strip.iter().enumerate() {
            let t = if count > 1 {
                i as f32 / (count - 1) as f32
            } else {
                0.5
            };
            let [r, g, b, _] = swatch.to_srgb_u8();
            let col = egui::Color32::from_rgb(r, g, b);
            let x0 = strip_rect.left() + seg_w * i as f32;
            let seg_rect = egui::Rect::from_min_max(
                egui::pos2(x0, strip_rect.top()),
                egui::pos2(x0 + seg_w, strip_rect.bottom()),
            );
            let cr = if i == 0 {
                egui::CornerRadius {
                    nw: 6,
                    sw: 6,
                    ne: 0,
                    se: 0,
                }
            } else if i + 1 == count {
                egui::CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: 6,
                    se: 6,
                }
            } else {
                egui::CornerRadius::ZERO
            };
            p.rect_filled(seg_rect, cr, col);
            let selected = (state.picker.bridge_t - t).abs() <= (0.5 / count as f32);
            if selected {
                p.rect_stroke(
                    seg_rect.shrink(1.0),
                    3.0,
                    egui::Stroke::new(2.0, egui::Color32::WHITE),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
    if (strip_resp.clicked() || strip_resp.dragged())
        && let Some(ptr) = strip_resp.interact_pointer_pos()
    {
        let norm = ((ptr.x - strip_rect.left()) / strip_w).clamp(0.0, 1.0);
        let snapped = if count > 1 {
            (norm * (count - 1) as f32).round() / (count - 1) as f32
        } else {
            0.5
        };
        state.picker.set_bridge_t(snapped);
    }

    let [pr, pg, pb, _] = state.picker.picked_color().to_srgb_u8();
    ui.horizontal(|ui| {
        ui.monospace(egui::RichText::new(format!("#{pr:02X}{pg:02X}{pb:02X}")).small());
        let mut t = state.picker.bridge_t;
        if ui
            .add(egui::Slider::new(&mut t, 0.0..=1.0).show_value(false))
            .on_hover_text("Smooth bridge mix")
            .changed()
        {
            state.picker.set_bridge_t(t);
        }
        if ui
            .small_button("50%")
            .on_hover_text("Snap bridge mix to the exact 50/50 midpoint")
            .clicked()
        {
            state.picker.snap_exact_midpoint();
        }
    });
}

fn swatch_dot_button(ui: &mut egui::Ui, color: egui::Color32, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.circle_filled(rect.center(), 7.0, color);
        if selected {
            p.circle_stroke(
                rect.center(),
                7.5,
                egui::Stroke::new(1.8, egui::Color32::WHITE),
            );
        } else {
            p.circle_stroke(rect.center(), 7.0, egui::Stroke::new(1.0, BORDER_CARD));
        }
    }
    resp
}

fn draw_palettes_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    compact_ui: bool,
    actions: &mut UiActions,
) {
    state.ensure_valid_palette_index();
    let pal_count = state.palettes.len();
    let active_idx = state.active_palette;

    // Palette selector + New / Duplicate / Delete controls.
    ui.horizontal(|ui| {
        let cur_label = state
            .palettes
            .get(active_idx)
            .map(|p| format!("{} ({}/{})", p.name, p.colors.len(), MAX_PALETTE_COLORS))
            .unwrap_or_else(|| "Palette".to_string());
        egui::ComboBox::from_id_salt("palette_selector_combo")
            .selected_text(cur_label)
            .width((ui.available_width() - 96.0).max(88.0))
            .show_ui(ui, |ui| {
                for idx in 0..pal_count {
                    let text = format!(
                        "{} ({}/{})",
                        state.palettes[idx].name,
                        state.palettes[idx].colors.len(),
                        MAX_PALETTE_COLORS
                    );
                    if ui
                        .selectable_value(&mut state.active_palette, idx, text)
                        .clicked()
                    {
                        state.palette_grad_anchor = None;
                        state.palette_selected_slot = None;
                    }
                }
            });
        if ui
            .small_button("+New")
            .on_hover_text("Create new palette")
            .clicked()
        {
            state.create_new_palette();
            actions.palettes_changed = true;
        }
        if ui
            .small_button("Dup")
            .on_hover_text("Duplicate active palette")
            .clicked()
        {
            state.duplicate_active_palette();
            actions.palettes_changed = true;
        }
        if pal_count > 1
            && ui
                .small_button("Del")
                .on_hover_text("Delete active palette")
                .clicked()
        {
            state.delete_active_palette();
            actions.palettes_changed = true;
        }
    });

    // Palette name editor + Mix mode & +Add color controls.
    ui.horizontal(|ui| {
        if let Some(pal) = state.palettes.get_mut(state.active_palette) {
            let name_edit = ui.add(
                egui::TextEdit::singleline(&mut pal.name)
                    .desired_width((ui.available_width() - 122.0).max(70.0))
                    .hint_text("Palette name"),
            );
            if name_edit.changed() {
                actions.palettes_changed = true;
            }
        }
        let can_add = state
            .palettes
            .get(state.active_palette)
            .is_some_and(|p| p.colors.len() < MAX_PALETTE_COLORS);
        if ui
            .add_enabled(can_add, egui::Button::new("+Add").small())
            .on_hover_text("Append active color (max 40)")
            .clicked()
            && state.add_active_color_to_palette().is_some()
        {
            actions.palettes_changed = true;
        }
        ui.selectable_value(&mut state.picker.mode, MixMode::Pigment, "KM")
            .on_hover_text("Kubelka-Munk pigment gradient");
        ui.selectable_value(&mut state.picker.mode, MixMode::Oklab, "Lab")
            .on_hover_text("Perceptual Oklab gradient");
    });

    if let Some((anchor_pal, anchor_slot)) = state.palette_grad_anchor
        && anchor_pal == state.active_palette
    {
        ui.horizontal(|ui| {
            ui.small(
                egui::RichText::new(format!(
                    "Gradient from slot {} — double-tap 2nd tile",
                    anchor_slot + 1
                ))
                .color(egui::Color32::from_rgb(250, 210, 100)),
            );
            if ui.small_button("Cancel").clicked() {
                state.palette_grad_anchor = None;
            }
        });
    } else {
        ui.small(
            egui::RichText::new(
                "Click: Grab • Hold: Replace • 2x Click: Blend • Right-Click: Menu",
            )
            .color(TEXT_MUTED),
        );
    }

    ui.add_space(4.0);

    // Track pointer hold for long-press replacement cleanly without conflicting with short press or double tap.
    let hold_id = egui::Id::unique("sloppaint_palette_hold");
    let mut hold_state: Option<(usize, usize, f64, bool)> = ui.ctx().data(|d| d.get_temp(hold_id));
    let now = ui.ctx().input(|i| i.time);
    let pointer_down = ui.ctx().input(|i| i.pointer.primary_down());
    if !pointer_down {
        hold_state = None;
    }

    let cols: usize = 8;
    let gap = if compact_ui { 4.0 } else { 3.0 };
    let avail_w = ui.available_width().max(176.0);
    let tile_size = if compact_ui {
        ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).clamp(20.0, 32.0)
    } else {
        ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).clamp(17.0, 23.0)
    };

    let active_pal_idx = state.active_palette;
    let colors_snapshot: Vec<[u8; 4]> = state
        .palettes
        .get(active_pal_idx)
        .map(|p| p.colors.clone())
        .unwrap_or_default();
    let total_tiles = colors_snapshot.len();
    let show_plus = total_tiles < MAX_PALETTE_COLORS;
    let grid_items = total_tiles + usize::from(show_plus);
    let rows = grid_items.div_ceil(cols);

    let mut grab_slot: Option<usize> = None;
    let mut replace_slot: Option<usize> = None;
    let mut double_tap_slot: Option<usize> = None;
    let mut open_context: Option<(Option<usize>, [f32; 2])> = None;
    let mut append_new = false;

    egui::ScrollArea::vertical()
        .id_salt("sloppaint_palette_grid_scroll")
        .max_height(if compact_ui { 200.0 } else { 118.0 })
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show(ui, |ui| {
    for r in 0..rows {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
            for c in 0..cols {
                let idx = r * cols + c;
                if idx >= grid_items {
                    break;
                }
                if idx < total_tiles {
                    let [cr, cg, cb, ca] = colors_snapshot[idx];
                    let swatch_col = egui::Color32::from_rgba_unmultiplied(cr, cg, cb, ca);
                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(tile_size, tile_size),
                        egui::Sense::click(),
                    );
                    let is_anchor = state.palette_grad_anchor == Some((active_pal_idx, idx));
                    let is_selected = state.palette_selected_slot == Some(idx);

                    if ui.is_rect_visible(rect) {
                        let p = ui.painter();
                        p.rect_filled(rect, 4.0, swatch_col);
                        if is_anchor {
                            p.rect_stroke(
                                rect,
                                4.0,
                                egui::Stroke::new(2.2, egui::Color32::from_rgb(250, 210, 90)),
                                egui::StrokeKind::Inside,
                            );
                        } else if is_selected {
                            p.rect_stroke(
                                rect,
                                4.0,
                                egui::Stroke::new(1.8, egui::Color32::WHITE),
                                egui::StrokeKind::Inside,
                            );
                        } else {
                            p.rect_stroke(
                                rect,
                                4.0,
                                egui::Stroke::new(1.0, BORDER_CARD),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }

                    let resp = resp.on_hover_text(format!(
                        "#{cr:02X}{cg:02X}{cb:02X} • Click: Grab • 2x Click: Gradient • Right-Click: Menu"
                    ));

                    let mut suppress_click = false;
                    if resp.is_pointer_button_down_on() {
                        match hold_state {
                            Some((h_pal, h_idx, t0, fired))
                                if h_pal == active_pal_idx && h_idx == idx =>
                            {
                                if !fired && now - t0 >= 0.45 {
                                    replace_slot = Some(idx);
                                    hold_state = Some((h_pal, h_idx, t0, true));
                                    suppress_click = true;
                                } else {
                                    if fired {
                                        suppress_click = true;
                                    }
                                    ui.ctx().request_repaint_after(
                                        std::time::Duration::from_millis(55),
                                    );
                                }
                            }
                            _ => {
                                hold_state = Some((active_pal_idx, idx, now, false));
                                ui.ctx().request_repaint_after(
                                    std::time::Duration::from_millis(55),
                                );
                            }
                        }
                    } else if let Some((h_pal, h_idx, _t0, fired)) = hold_state
                        && h_pal == active_pal_idx
                        && h_idx == idx
                        && fired
                    {
                        suppress_click = true;
                        hold_state = None;
                    }

                    if resp.double_clicked() {
                        double_tap_slot = Some(idx);
                    } else if resp.clicked() && !suppress_click {
                        grab_slot = Some(idx);
                    } else if resp.secondary_clicked() {
                        let pos = resp
                            .interact_pointer_pos()
                            .unwrap_or_else(|| rect.right_bottom());
                        open_context = Some((Some(idx), [pos.x, pos.y]));
                    }
                } else {
                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(tile_size, tile_size),
                        egui::Sense::click(),
                    );
                    if ui.is_rect_visible(rect) {
                        let p = ui.painter();
                        p.rect_filled(rect, 4.0, BG_WELL);
                        p.rect_stroke(
                            rect,
                            4.0,
                            egui::Stroke::new(1.0, BORDER_CARD),
                            egui::StrokeKind::Inside,
                        );
                        p.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "+",
                            egui::FontId::proportional(14.0),
                            TEXT_MUTED,
                        );
                    }
                    let resp = resp.on_hover_text("Add active color to palette • Right-Click: Menu");
                    if resp.clicked() {
                        append_new = true;
                    } else if resp.secondary_clicked() {
                        let pos = resp
                            .interact_pointer_pos()
                            .unwrap_or_else(|| rect.right_bottom());
                        open_context = Some((None, [pos.x, pos.y]));
                    }
                }
            }
        });
    }
        });

    ui.ctx().data_mut(|d| d.insert_temp(hold_id, hold_state));

    if let Some((slot_opt, pos)) = open_context {
        state.palette_context_menu = Some((
            active_pal_idx,
            slot_opt,
            pos,
            ui.ctx().cumulative_frame_nr(),
        ));
        if let Some(slot) = slot_opt {
            state.palette_selected_slot = Some(slot);
        }
    } else if let Some(slot) = double_tap_slot {
        if state.double_tap_palette_slot(slot).is_some() {
            actions.palettes_changed = true;
        }
    } else if let Some(slot) = replace_slot {
        if state.replace_palette_slot(slot) {
            actions.palettes_changed = true;
        }
    } else if let Some(slot) = grab_slot {
        let _ = state.grab_palette_slot(slot);
    } else if append_new && state.add_active_color_to_palette().is_some() {
        actions.palettes_changed = true;
    }

    // Selected slot quick editor strip (show hex, replace with active color, remove slot).
    if let Some(sel) = state.palette_selected_slot
        && let Some(&[r, g, b, _]) = state
            .palettes
            .get(state.active_palette)
            .and_then(|p| p.colors.get(sel))
    {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let (sw_r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(sw_r, 3.0, egui::Color32::from_rgb(r, g, b));
            ui.monospace(egui::RichText::new(format!("#{r:02X}{g:02X}{b:02X}")).small());
            if ui.small_button("Set Active").clicked() && state.replace_palette_slot(sel) {
                actions.palettes_changed = true;
            }
            if ui.small_button("Remove").clicked() && state.remove_palette_slot(sel) {
                actions.palettes_changed = true;
            }
        });
    }
}

fn draw_color_wheel_triangle(ui: &mut egui::Ui, h: &mut f32, s: &mut f32, v: &mut f32) -> bool {
    let side = if ui.ctx().content_rect().width() < 900.0 {
        142.0
    } else {
        118.0
    };
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), side),
        egui::Sense::click_and_drag(),
    );
    let center = rect.center();
    let outer_r = side * 0.48;
    let inner_r = outer_r * 0.74;
    let tri_r = inner_r * 0.94;

    let hue_rad = *h * TAU;
    let p_hue = center + egui::vec2(hue_rad.cos(), hue_rad.sin()) * tri_r;
    let p_white =
        center + egui::vec2((hue_rad + TAU / 3.0).cos(), (hue_rad + TAU / 3.0).sin()) * tri_r;
    let p_black = center
        + egui::vec2(
            (hue_rad + 2.0 * TAU / 3.0).cos(),
            (hue_rad + 2.0 * TAU / 3.0).sin(),
        ) * tri_r;

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        // Smooth hue ring mesh (72 segments).
        let segs = 72usize;
        let mut ring_mesh = egui::epaint::Mesh::default();
        for i in 0..segs {
            let a0 = (i as f32 / segs as f32) * TAU;
            let a1 = ((i + 1) as f32 / segs as f32) * TAU;
            let c0 = hsv_to_color32(i as f32 / segs as f32, 1.0, 1.0);
            let c1 = hsv_to_color32((i + 1) as f32 / segs as f32, 1.0, 1.0);
            let v0 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a0.cos(), a0.sin()) * inner_r,
                c0,
            );
            let v1 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a0.cos(), a0.sin()) * outer_r,
                c0,
            );
            let v2 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a1.cos(), a1.sin()) * outer_r,
                c1,
            );
            let v3 = push_mesh_vtx(
                &mut ring_mesh,
                center + egui::vec2(a1.cos(), a1.sin()) * inner_r,
                c1,
            );
            ring_mesh.add_triangle(v0, v1, v2);
            ring_mesh.add_triangle(v0, v2, v3);
        }
        p.add(egui::Shape::mesh(ring_mesh));
        p.circle_stroke(center, outer_r, egui::Stroke::new(1.0, BORDER_CARD));
        p.circle_stroke(center, inner_r, egui::Stroke::new(1.0, BORDER_CARD));

        // Inner rotatable S/V triangle mesh.
        let mut tri_mesh = egui::epaint::Mesh::default();
        let pure_col = hsv_to_color32(*h, 1.0, 1.0);
        let i0 = push_mesh_vtx(&mut tri_mesh, p_hue, pure_col);
        let i1 = push_mesh_vtx(&mut tri_mesh, p_white, egui::Color32::WHITE);
        let i2 = push_mesh_vtx(&mut tri_mesh, p_black, egui::Color32::BLACK);
        tri_mesh.add_triangle(i0, i1, i2);
        p.add(egui::Shape::mesh(tri_mesh));

        // Hue indicator on ring.
        let ring_mid = (inner_r + outer_r) * 0.5;
        let ring_dot = center + egui::vec2(hue_rad.cos(), hue_rad.sin()) * ring_mid;
        p.circle_stroke(ring_dot, 5.0, egui::Stroke::new(2.0, egui::Color32::WHITE));
        p.circle_stroke(ring_dot, 3.0, egui::Stroke::new(1.0, egui::Color32::BLACK));

        // SV indicator inside triangle: P = V*S*p_hue + V*(1-S)*p_white + (1-V)*p_black.
        let sv_pos = p_hue.to_vec2() * (*v * *s)
            + p_white.to_vec2() * (*v * (1.0 - *s))
            + p_black.to_vec2() * (1.0 - *v);
        let sv_pt = egui::pos2(sv_pos.x, sv_pos.y);
        p.circle_stroke(sv_pt, 5.0, egui::Stroke::new(2.0, egui::Color32::WHITE));
        p.circle_stroke(sv_pt, 3.5, egui::Stroke::new(1.0, egui::Color32::BLACK));
    }

    let mode_id = ui.make_persistent_id("wheel_drag_mode");
    let mut changed = false;
    let started_or_clicked = resp.drag_started() || resp.clicked();
    if started_or_clicked && let Some(ptr) = resp.interact_pointer_pos() {
        let dist = ptr.distance(center);
        let mode = if dist >= inner_r * 0.96 { 1u8 } else { 2u8 };
        ui.ctx().data_mut(|d| d.insert_temp(mode_id, mode));
    }
    if (resp.clicked() || resp.dragged())
        && let Some(ptr) = resp.interact_pointer_pos()
    {
        let mode: u8 = ui.ctx().data(|d| d.get_temp(mode_id).unwrap_or(2u8));
        if mode == 1 {
            let d = ptr - center;
            *h = d.y.atan2(d.x).rem_euclid(TAU) / TAU;
            changed = true;
        } else {
            // Solve barycentric weights of `ptr` relative to (p_hue, p_white, p_black) and clamp to triangle.
            let (mut w_hue, mut w_white, mut w_black) = barycentric(ptr, p_hue, p_white, p_black);
            w_hue = w_hue.max(0.0);
            w_white = w_white.max(0.0);
            w_black = w_black.max(0.0);
            let sum = (w_hue + w_white + w_black).max(1e-5);
            w_hue /= sum;
            w_black /= sum;
            let new_v = (1.0 - w_black).clamp(0.0, 1.0);
            let new_s = if new_v > 1e-4 {
                (w_hue / new_v).clamp(0.0, 1.0)
            } else {
                *s
            };
            *v = new_v;
            *s = new_s;
            changed = true;
        }
    }
    changed
}

fn barycentric(p: egui::Pos2, a: egui::Pos2, b: egui::Pos2, c: egui::Pos2) -> (f32, f32, f32) {
    let v0 = b - a;
    let v1 = c - a;
    let v2 = p - a;
    let d00 = v0.dot(v0);
    let d01 = v0.dot(v1);
    let d11 = v1.dot(v1);
    let d20 = v2.dot(v0);
    let d21 = v2.dot(v1);
    let denom = d00 * d11 - d01 * d01;
    if denom.abs() <= 1e-6 {
        return (1.0, 0.0, 0.0);
    }
    let w_b = (d11 * d20 - d01 * d21) / denom;
    let w_c = (d00 * d21 - d01 * d20) / denom;
    let w_a = 1.0 - w_b - w_c;
    (w_a, w_b, w_c)
}

fn draw_hue_gradient_slider(ui: &mut egui::Ui, label: &str, h: &mut f32) -> bool {
    draw_custom_gradient_bar(ui, label, h, |p, rect| {
        let stops = 6usize;
        for i in 0..stops {
            let t0 = i as f32 / stops as f32;
            let t1 = (i + 1) as f32 / stops as f32;
            let x0 = egui::lerp(rect.left()..=rect.right(), t0);
            let x1 = egui::lerp(rect.left()..=rect.right(), t1);
            let r =
                egui::Rect::from_min_max(egui::pos2(x0, rect.top()), egui::pos2(x1, rect.bottom()));
            add_h_gradient_quad(
                p,
                r,
                hsv_to_color32(t0, 1.0, 1.0),
                hsv_to_color32(t1, 1.0, 1.0),
            );
        }
    })
}

fn draw_sat_gradient_slider(ui: &mut egui::Ui, label: &str, h: f32, s: &mut f32, v: f32) -> bool {
    draw_custom_gradient_bar(ui, label, s, |p, rect| {
        let left = hsv_to_color32(h, 0.0, v.max(0.2));
        let right = hsv_to_color32(h, 1.0, v.max(0.2));
        add_h_gradient_quad(p, rect, left, right);
    })
}

fn draw_val_gradient_slider(ui: &mut egui::Ui, label: &str, h: f32, s: f32, v: &mut f32) -> bool {
    draw_custom_gradient_bar(ui, label, v, |p, rect| {
        let left = egui::Color32::BLACK;
        let right = hsv_to_color32(h, s, 1.0);
        add_h_gradient_quad(p, rect, left, right);
    })
}

fn draw_custom_gradient_bar(
    ui: &mut egui::Ui,
    label: &str,
    val: &mut f32,
    paint_track: impl FnOnce(&egui::Painter, egui::Rect),
) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 12.0), egui::Sense::click_and_drag());
    let resp = resp.on_hover_text(label);
    if ui.is_rect_visible(rect) {
        let track = rect.shrink2(egui::vec2(2.0, 3.0));
        let p = ui.painter();
        p.rect_filled(track, 3.0, BG_WELL);
        paint_track(p, track);
        p.rect_stroke(
            track,
            3.0,
            egui::Stroke::new(0.8, BORDER_CARD),
            egui::StrokeKind::Outside,
        );
        let handle_x = egui::lerp(track.left()..=track.right(), val.clamp(0.0, 1.0));
        let handle = egui::pos2(handle_x, rect.center().y);
        p.circle_filled(handle, 5.0, egui::Color32::WHITE);
        p.circle_stroke(handle, 5.0, egui::Stroke::new(1.0, ACCENT_VIOLET));
    }
    if (resp.clicked() || resp.dragged())
        && let Some(ptr) = resp.interact_pointer_pos()
    {
        *val = ((ptr.x - rect.left()) / w.max(1.0)).clamp(0.0, 1.0);
        return true;
    }
    false
}

// ── Layers Card (with live raster thumbnails + eye toggles + bottom toolbar) ─────────────────────

fn draw_layers_card(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    draw_layers_card_sized_ex(ui, state, doc, actions, 140.0, false);
}

fn draw_layers_card_sized_ex(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
    scroll_max_h: f32,
    allow_dock_controls: bool,
) {
    glass_card_frame()
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            draw_layers_card_contents(ui, state, doc, actions, scroll_max_h, allow_dock_controls);
        });
}

fn draw_layers_card_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
    scroll_max_h: f32,
    allow_dock_controls: bool,
) {
    let card_w = ui.available_width().clamp(186.0, 214.0);
    ui.set_width(card_w);
    ui.spacing_mut().item_spacing.y = 3.0;
    ui.horizontal(|ui| {
        ui.label(brand_rich("Layers", 14.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if allow_dock_controls {
                draw_right_panel_mode_controls(ui, &mut state.layers_panel_mode, "Layers");
            }
            if ui
                .selectable_label(doc.value_check_overlay, "Gray")
                .on_hover_text("Toggle grayscale value check")
                .clicked()
            {
                doc.value_check_overlay = !doc.value_check_overlay;
                actions.recomposite_all = true;
            }
            if ui
                .small_button("ZIP")
                .on_hover_text("Export included layers as separate PNGs in a .zip archive")
                .clicked()
            {
                actions.export_layers_zip_dialog = true;
            }
        });
    });

    // Active Blend Mode + Opacity row matching mockup header above layer rows.
    if let Some(layer) = doc.find_layer_mut(doc.active_layer) {
        let before = layer.blend_mode;
        egui::ComboBox::from_id_salt("sloppaint_layer_blend")
            .width(ui.available_width())
            .selected_text(format!("{:?}", layer.blend_mode))
            .show_ui(ui, |ui| {
                for mode in all_blend_modes() {
                    ui.selectable_value(&mut layer.blend_mode, mode, format!("{mode:?}"));
                }
            });
        if layer.blend_mode != before {
            actions.recomposite_all = true;
        }

        let mut op = layer.opacity;
        if ui
            .add(
                egui::Slider::new(&mut op, 0.0..=1.0)
                    .text("Opacity")
                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
            )
            .changed()
        {
            layer.opacity = op;
            actions.recomposite_all = true;
        }
    }

    ui.add_space(2.0);
    let mut active = doc.active_layer;
    let mut changed = false;
    let ctx = ui.ctx().clone();
    let doc_size = state.document_size;
    let ptr_pos = ctx.input(|i| i.pointer.interact_pos());
    let ptr_down = ctx.input(|i| i.pointer.any_down());
    let sec_clicked = ctx.input(|i| i.pointer.secondary_clicked());
    let compact_ui = state
        .mobile_compact_ui
        .unwrap_or_else(|| ctx.content_rect().width() < 900.0);
    let mut drag_ui = LayerDragUiState {
        drag_source: state.layer_drag_source,
        pending_drop: None,
        open_context: None,
        compact_ui,
        ptr_pos,
        sec_clicked,
    };
    let export_excluded = &mut state.export_excluded;
    egui::ScrollArea::vertical()
        .max_height(scroll_max_h)
        .id_salt("sloppaint_layers_scroll")
        .scroll_source(egui::scroll_area::ScrollSource::ALL)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show(ui, |ui| {
            draw_layer_rows(
                &ctx,
                doc_size,
                ui,
                &mut doc.layers,
                0,
                &mut active,
                export_excluded,
                false,
                &mut changed,
                &mut drag_ui,
            );
        });
    doc.active_layer = active;
    state.layer_drag_source = drag_ui.drag_source;
    if let Some((ctx_id, ctx_pos)) = drag_ui.open_context {
        let frame_nr = ctx.cumulative_frame_nr();
        state.layer_context_menu = Some((ctx_id, ctx_pos, frame_nr));
        state.layer_rename_target = None;
        doc.active_layer = ctx_id;
    }
    if let Some(src_id) = state.layer_drag_source {
        if let Some(pos) = ptr_pos
            && ptr_down
        {
            let src_name = doc
                .find_layer(src_id)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "Layer".to_string());
            let badge = match drag_ui.pending_drop {
                Some(LayerDropZone::GroupOnto(tid)) => {
                    let tname = doc
                        .find_layer(tid)
                        .map(|l| l.name.as_str())
                        .unwrap_or("Layer");
                    format!("+ Group '{src_name}' onto '{tname}'")
                }
                Some(LayerDropZone::Above(_)) | Some(LayerDropZone::Below(_)) => {
                    format!("Reorder '{src_name}'")
                }
                None => format!("Dragging '{src_name}'"),
            };
            egui::Area::new(egui::Id::unique("sloppaint_layer_drag_pill"))
                .fixed_pos(egui::pos2(pos.x + 14.0, pos.y + 10.0))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .show(&ctx, |ui| {
                    egui::Frame::popup(ui.style())
                        .fill(BG_CARD)
                        .stroke(egui::Stroke::new(1.2, ACCENT_VIOLET))
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(badge).size(11.5).color(TEXT_PRIMARY));
                        });
                });
        } else {
            if let Some(zone) = drag_ui.pending_drop {
                let applied = match zone {
                    LayerDropZone::Above(target_id) => {
                        doc.move_layer_relative(src_id, target_id, true)
                    }
                    LayerDropZone::Below(target_id) => {
                        doc.move_layer_relative(src_id, target_id, false)
                    }
                    LayerDropZone::GroupOnto(target_id) => doc.group_layers(src_id, target_id),
                };
                if applied {
                    changed = true;
                }
            }
            state.layer_drag_source = None;
        }
    }
    if changed {
        actions.recomposite_all = true;
    }

    ui.separator();
    ui.horizontal(|ui| {
        if ui
            .small_button("+L")
            .on_hover_text("Add raster layer")
            .clicked()
        {
            let n = doc.layers.len() + 1;
            doc.add_raster_layer(format!("Layer {n}"));
            actions.recomposite_all = true;
        }
        if ui
            .small_button("+Grp")
            .on_hover_text("Add layer group")
            .clicked()
        {
            let n = doc.layers.len() + 1;
            let child_id = doc.alloc_id();
            let child = Layer::new_raster(child_id, format!("Group Layer {n}"));
            doc.add_group(format!("Group {n}"), vec![child]);
            doc.active_layer = child_id;
            actions.recomposite_all = true;
        }
        if ui
            .small_button("+Adj")
            .on_hover_text("Add Brightness/Contrast layer")
            .clicked()
        {
            doc.add_adjustment_layer(
                "B/C Adj",
                ValueCorrection::BrightnessContrast {
                    brightness: 0.0,
                    contrast: 0.15,
                },
            );
            actions.recomposite_all = true;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("v")
                .on_hover_text("Move layer down")
                .clicked()
                && doc.move_layer_down(doc.active_layer)
            {
                actions.recomposite_all = true;
            }
            if ui
                .small_button("^")
                .on_hover_text("Move layer up")
                .clicked()
                && doc.move_layer_up(doc.active_layer)
            {
                actions.recomposite_all = true;
            }
        });
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayerDropZone {
    Above(LayerId),
    GroupOnto(LayerId),
    Below(LayerId),
}

struct LayerDragUiState {
    drag_source: Option<LayerId>,
    pending_drop: Option<LayerDropZone>,
    open_context: Option<(LayerId, [f32; 2])>,
    compact_ui: bool,
    ptr_pos: Option<egui::Pos2>,
    sec_clicked: bool,
}

fn classify_layer_drop_zone(row_rect: egui::Rect, ptr_y: f32, target_id: LayerId) -> LayerDropZone {
    let h = row_rect.height().max(1.0);
    let rel_y = ((ptr_y - row_rect.top()) / h).clamp(0.0, 1.0);
    if rel_y < 0.28 {
        LayerDropZone::Above(target_id)
    } else if rel_y > 0.72 {
        LayerDropZone::Below(target_id)
    } else {
        LayerDropZone::GroupOnto(target_id)
    }
}

fn draw_layer_grip_handle(ui: &mut egui::Ui, id: LayerId) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(12.0, 20.0), egui::Sense::click_and_drag());
    if ui.is_rect_visible(rect) {
        let col = if resp.hovered() || resp.dragged() {
            ACCENT_VIOLET
        } else {
            TEXT_MUTED
        };
        let p = ui.painter();
        let c = rect.center();
        for row in [-4.5f32, 0.0, 4.5] {
            for col_dx in [-2.2f32, 2.2] {
                p.circle_filled(egui::pos2(c.x + col_dx, c.y + row), 1.15, col);
            }
        }
    }
    let _ = id;
    resp
}

#[allow(clippy::too_many_arguments)]
fn draw_layer_rows(
    ctx: &egui::Context,
    doc_size: [u32; 2],
    ui: &mut egui::Ui,
    layers: &mut [Layer],
    indent: usize,
    active: &mut LayerId,
    export_excluded: &mut HashSet<LayerId>,
    parent_export_excluded: bool,
    changed: &mut bool,
    drag_ui: &mut LayerDragUiState,
) {
    for layer in layers.iter_mut().rev() {
        let is_selected = layer.id == *active;
        let is_dragging_self = drag_ui.drag_source == Some(layer.id);
        let self_excluded = export_excluded.contains(&layer.id);
        let effectively_excluded = parent_export_excluded || self_excluded;
        let row_fill = if is_dragging_self {
            BG_WELL
        } else if is_selected {
            ACCENT_SOFT
        } else {
            BG_CARD_ALT
        };
        let row_stroke = if is_selected {
            egui::Stroke::new(1.0, ACCENT_VIOLET)
        } else {
            egui::Stroke::new(0.8, BORDER_CARD)
        };
        let frame_resp = egui::Frame::new()
            .fill(row_fill)
            .stroke(row_stroke)
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(6, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if indent > 0 {
                        ui.add_space((indent * 10) as f32);
                    }
                    let grip_resp = draw_layer_grip_handle(ui, layer.id)
                        .on_hover_text("Drag to reorder or drop onto another layer to group");
                    if grip_resp.drag_started() {
                        drag_ui.drag_source = Some(layer.id);
                    }

                    // Thumbnail (checkerboard + sampled TileGrid preview).
                    let thumb_rect = paint_layer_thumbnail(ctx, doc_size, ui, layer);
                    let thumb_resp = ui.interact(
                        thumb_rect,
                        ui.make_persistent_id(("lthumb", layer.id.0)),
                        egui::Sense::click_and_drag(),
                    );
                    if thumb_resp.clicked() {
                        *active = layer.id;
                    }
                    if thumb_resp.drag_started() {
                        drag_ui.drag_source = Some(layer.id);
                    }

                    let prefix = match &layer.kind {
                        LayerKind::Raster(_) if layer.clipping_mask => "↳ ",
                        LayerKind::Raster(_) => "",
                        LayerKind::Group { .. } => "[G] ",
                        LayerKind::Adjustment(_) => "[Adj] ",
                    };
                    let lock_tag = if layer.alpha_lock { " [L]" } else { "" };
                    let label = format!("{prefix}{}{lock_tag}", layer.name);
                    let label_sense = if drag_ui.compact_ui {
                        egui::Sense::click()
                    } else {
                        egui::Sense::click_and_drag()
                    };
                    let label_resp = ui.add(egui::Label::new(label).truncate().sense(label_sense));
                    if label_resp.clicked() {
                        *active = layer.id;
                    }
                    if label_resp.drag_started() {
                        drag_ui.drag_source = Some(layer.id);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if eye_toggle_button(ui, layer.visible)
                            .on_hover_text("Toggle layer visibility")
                            .clicked()
                        {
                            layer.visible = !layer.visible;
                            *changed = true;
                        }
                        let exp_included = !effectively_excluded;
                        let exp_resp = ui
                            .add(
                                egui::Button::new(egui::RichText::new("E").size(10.5).color(
                                    if exp_included {
                                        TEXT_PRIMARY
                                    } else {
                                        TEXT_MUTED
                                    },
                                ))
                                .fill(if exp_included {
                                    ACCENT_SOFT
                                } else {
                                    egui::Color32::TRANSPARENT
                                })
                                .min_size(egui::vec2(22.0, 22.0)),
                            )
                            .on_hover_text(if parent_export_excluded {
                                "Excluded from ZIP export by parent group"
                            } else if self_excluded {
                                "Excluded from ZIP export (click to include)"
                            } else {
                                "Included in ZIP export (click to exclude)"
                            });
                        if exp_resp.clicked() && !parent_export_excluded {
                            if self_excluded {
                                export_excluded.remove(&layer.id);
                            } else {
                                export_excluded.insert(layer.id);
                            }
                        }
                    });

                    let any_click =
                        grip_resp.clicked() || thumb_resp.clicked() || label_resp.clicked();
                    let any_dbl = grip_resp.double_clicked()
                        || thumb_resp.double_clicked()
                        || label_resp.double_clicked();
                    let any_sec = grip_resp.secondary_clicked()
                        || thumb_resp.secondary_clicked()
                        || label_resp.secondary_clicked();
                    (any_click, any_dbl, any_sec)
                })
                .inner
            });

        let row_rect = frame_resp.response.rect;
        let (any_click, any_dbl, any_sec) = frame_resp.inner;
        let row_sec =
            drag_ui.sec_clicked && drag_ui.ptr_pos.is_some_and(|pos| row_rect.contains(pos));

        let mut touch_dbl = false;
        if any_click {
            let now = ctx.input(|i| i.time);
            let tap_pos = drag_ui.ptr_pos.unwrap_or(row_rect.center());
            let tap_id = egui::Id::unique("sloppaint_layer_tap");
            let prev: Option<(u64, f64, [f32; 2])> = ctx.data(|d| d.get_temp(tap_id));
            if let Some((pid, pt, pxy)) = prev
                && pid == layer.id.0
                && (now - pt) <= 0.45
                && tap_pos.distance(egui::pos2(pxy[0], pxy[1])) <= 32.0
            {
                touch_dbl = true;
                ctx.data_mut(|d| d.remove_temp::<(u64, f64, [f32; 2])>(tap_id));
            } else {
                ctx.data_mut(|d| d.insert_temp(tap_id, (layer.id.0, now, [tap_pos.x, tap_pos.y])));
            }
        }

        if any_sec || row_sec || any_dbl || touch_dbl {
            let pos = drag_ui.ptr_pos.unwrap_or(row_rect.center());
            drag_ui.open_context = Some((layer.id, [pos.x, pos.y]));
            drag_ui.drag_source = None;
        }

        if let Some(src_id) = drag_ui.drag_source
            && src_id != layer.id
            && let Some(pos) = drag_ui.ptr_pos
            && row_rect.contains(pos)
        {
            let zone = classify_layer_drop_zone(row_rect, pos.y, layer.id);
            drag_ui.pending_drop = Some(zone);
            let p = ui.painter();
            match zone {
                LayerDropZone::Above(_) => {
                    let y = row_rect.top();
                    p.line_segment(
                        [
                            egui::pos2(row_rect.left() + 4.0, y),
                            egui::pos2(row_rect.right() - 4.0, y),
                        ],
                        egui::Stroke::new(2.5, ACCENT_VIOLET),
                    );
                    p.circle_filled(egui::pos2(row_rect.left() + 4.0, y), 3.5, ACCENT_VIOLET);
                }
                LayerDropZone::Below(_) => {
                    let y = row_rect.bottom();
                    p.line_segment(
                        [
                            egui::pos2(row_rect.left() + 4.0, y),
                            egui::pos2(row_rect.right() - 4.0, y),
                        ],
                        egui::Stroke::new(2.5, ACCENT_VIOLET),
                    );
                    p.circle_filled(egui::pos2(row_rect.left() + 4.0, y), 3.5, ACCENT_VIOLET);
                }
                LayerDropZone::GroupOnto(_) => {
                    p.rect_filled(
                        row_rect,
                        egui::CornerRadius::same(8),
                        egui::Color32::from_rgba_unmultiplied(110, 95, 240, 48),
                    );
                    p.rect_stroke(
                        row_rect,
                        egui::CornerRadius::same(8),
                        egui::Stroke::new(2.0, ACCENT_INDIGO),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }

        if let LayerKind::Group { children } = &mut layer.kind {
            draw_layer_rows(
                ctx,
                doc_size,
                ui,
                children,
                indent + 1,
                active,
                export_excluded,
                effectively_excluded,
                changed,
                drag_ui,
            );
        }
    }
}

fn draw_layer_context_menu(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let Some((target_id, anchor_xy, opened_frame)) = state.layer_context_menu else {
        return;
    };
    let Some((layer_name, is_locked, is_clipped)) = doc
        .find_layer(target_id)
        .map(|l| (l.name.clone(), l.alpha_lock, l.clipping_mask))
    else {
        state.layer_context_menu = None;
        state.layer_rename_target = None;
        return;
    };

    let screen = ctx.content_rect();
    let menu_w = 186.0f32;
    let menu_h = 205.0f32;
    let x = anchor_xy[0].clamp(
        screen.left() + 8.0,
        (screen.right() - menu_w - 8.0).max(8.0),
    );
    let y = anchor_xy[1].clamp(
        screen.top() + 8.0,
        (screen.bottom() - menu_h - 8.0).max(8.0),
    );

    let mut close_menu = false;
    let resp = egui::Area::new(egui::Id::unique("sloppaint_layer_context_menu"))
        .fixed_pos(egui::pos2(x, y))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            glass_card_frame().show(ui, |ui| {
                ui.set_width(menu_w - 16.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(egui::RichText::new(&layer_name).strong().size(12.5))
                            .truncate(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("x").clicked() {
                            close_menu = true;
                        }
                    });
                });
                ui.separator();

                let is_renaming = state
                    .layer_rename_target
                    .as_ref()
                    .is_some_and(|(id, _)| *id == target_id);
                if is_renaming {
                    let mut commit_name: Option<String> = None;
                    let mut cancel_rename = false;
                    if let Some((_, buf)) = &mut state.layer_rename_target {
                        let edit_resp = ui.add(
                            egui::TextEdit::singleline(buf)
                                .desired_width(ui.available_width() - 12.0)
                                .hint_text("Layer name"),
                        );
                        edit_resp.request_focus();
                        let mut commit =
                            edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        ui.horizontal(|ui| {
                            if ui.small_button("OK").clicked() {
                                commit = true;
                            }
                            if ui.small_button("Cancel").clicked() {
                                cancel_rename = true;
                            }
                        });
                        if commit {
                            commit_name = Some(buf.trim().to_string());
                        }
                    }
                    if let Some(clean) = commit_name {
                        if !clean.is_empty()
                            && let Some(l) = doc.find_layer_mut(target_id)
                        {
                            l.name = clean;
                        }
                        state.layer_rename_target = None;
                        close_menu = true;
                    } else if cancel_rename {
                        state.layer_rename_target = None;
                    }
                } else {
                    if ui
                        .add_sized([ui.available_width(), 24.0], egui::Button::new("Rename"))
                        .clicked()
                    {
                        state.layer_rename_target = Some((target_id, layer_name.clone()));
                    }
                    let clip_label = if is_clipped {
                        "Release Clipping Mask"
                    } else {
                        "Clip to Below"
                    };
                    if ui
                        .add_sized([ui.available_width(), 24.0], egui::Button::new(clip_label))
                        .clicked()
                    {
                        if let Some(l) = doc.find_layer_mut(target_id) {
                            l.clipping_mask = !l.clipping_mask;
                        }
                        actions.recomposite_all = true;
                        close_menu = true;
                    }
                    let lock_label = if is_locked {
                        "Unlock Alpha"
                    } else {
                        "Lock Alpha"
                    };
                    if ui
                        .add_sized([ui.available_width(), 24.0], egui::Button::new(lock_label))
                        .clicked()
                    {
                        if let Some(l) = doc.find_layer_mut(target_id) {
                            l.alpha_lock = !l.alpha_lock;
                        }
                        close_menu = true;
                    }
                    if ui
                        .add_sized(
                            [ui.available_width(), 24.0],
                            egui::Button::new("Adjustments"),
                        )
                        .clicked()
                    {
                        doc.active_layer = target_id;
                        state.show_adjustments_window = true;
                        close_menu = true;
                    }
                    if ui
                        .add_sized(
                            [ui.available_width(), 24.0],
                            egui::Button::new("Delete Layer"),
                        )
                        .clicked()
                    {
                        match doc.remove_layer(target_id) {
                            Ok(_) => actions.recomposite_all = true,
                            Err(e) => state.status_message = Some(format!("Cannot delete: {e}")),
                        }
                        close_menu = true;
                    }
                }
            });
        });

    if ctx.cumulative_frame_nr() > opened_frame {
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !resp.response.rect.contains(p))
        });
        if clicked_outside {
            close_menu = true;
        }
    }
    if close_menu {
        state.layer_context_menu = None;
        state.layer_rename_target = None;
    }
}

fn draw_palette_context_menu(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    let Some((pal_idx, slot_opt, anchor_xy, opened_frame)) = state.palette_context_menu else {
        return;
    };
    state.ensure_valid_palette_index();
    let Some(pal_snap) = state.palettes.get(pal_idx).cloned() else {
        state.palette_context_menu = None;
        return;
    };
    let valid_slot = slot_opt.filter(|&s| s < pal_snap.colors.len());
    let has_slot = valid_slot.is_some();
    let can_add = pal_snap.colors.len() < MAX_PALETTE_COLORS;

    let screen = ctx.content_rect();
    let menu_w = 212.0f32;
    let menu_h = if has_slot { 360.0f32 } else { 205.0f32 };
    let x = anchor_xy[0].clamp(
        screen.left() + 8.0,
        (screen.right() - menu_w - 8.0).max(8.0),
    );
    let y = anchor_xy[1].clamp(
        screen.top() + 8.0,
        (screen.bottom() - menu_h - 8.0).max(8.0),
    );

    let mut close_menu = false;
    let resp = egui::Area::new(egui::Id::unique("sloppaint_palette_context_menu"))
        .fixed_pos(egui::pos2(x, y))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            glass_card_frame().show(ui, |ui| {
                ui.set_width(menu_w - 16.0);
                ui.horizontal(|ui| {
                    if let Some(slot) = valid_slot {
                        let [r, g, b, _] = pal_snap.colors[slot];
                        let (sr, _) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        ui.painter()
                            .rect_filled(sr, 3.0, egui::Color32::from_rgb(r, g, b));
                        ui.strong(format!("#{r:02X}{g:02X}{b:02X} • Slot {}", slot + 1));
                    } else {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&pal_snap.name).strong().size(12.5),
                            )
                            .truncate(),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("x").clicked() {
                            close_menu = true;
                        }
                    });
                });
                ui.separator();

                let btn_w = ui.available_width();
                if let Some(slot) = valid_slot {
                    let [r, g, b, _] = pal_snap.colors[slot];
                    let hex = format!("#{r:02X}{g:02X}{b:02X}");

                    if ui
                        .add_sized([btn_w, 22.0], egui::Button::new("Set as Primary"))
                        .clicked()
                    {
                        state.active_palette = pal_idx;
                        let _ = state.grab_palette_slot_as(slot, false);
                        close_menu = true;
                    }
                    if ui
                        .add_sized([btn_w, 22.0], egui::Button::new("Set as Secondary"))
                        .clicked()
                    {
                        state.active_palette = pal_idx;
                        let _ = state.grab_palette_slot_as(slot, true);
                        close_menu = true;
                    }
                    if ui
                        .add_sized(
                            [btn_w, 22.0],
                            egui::Button::new(format!("Copy Hex ({hex})")),
                        )
                        .clicked()
                    {
                        ctx.copy_text(hex.clone());
                        state.status_message = Some(format!("Copied {hex} to clipboard"));
                        close_menu = true;
                    }
                    ui.separator();

                    if ui
                        .add_sized([btn_w, 22.0], egui::Button::new("Replace with Active"))
                        .clicked()
                    {
                        state.active_palette = pal_idx;
                        if state.replace_palette_slot(slot) {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                    if ui
                        .add_enabled(
                            can_add,
                            egui::Button::new("Insert Active Color Here")
                                .min_size(egui::vec2(btn_w, 22.0)),
                        )
                        .clicked()
                    {
                        state.active_palette = pal_idx;
                        if state.insert_palette_slot(slot) {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                    if ui
                        .add_enabled(
                            can_add,
                            egui::Button::new("Duplicate Swatch").min_size(egui::vec2(btn_w, 22.0)),
                        )
                        .clicked()
                    {
                        state.active_palette = pal_idx;
                        if state.duplicate_palette_slot(slot).is_some() {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                    ui.horizontal(|ui| {
                        let half = (btn_w - 4.0) * 0.5;
                        if ui
                            .add_enabled(
                                slot > 0,
                                egui::Button::new("<- Move").min_size(egui::vec2(half, 22.0)),
                            )
                            .clicked()
                        {
                            state.active_palette = pal_idx;
                            if state.move_palette_slot(slot, -1).is_some() {
                                actions.palettes_changed = true;
                            }
                            close_menu = true;
                        }
                        if ui
                            .add_enabled(
                                slot + 1 < pal_snap.colors.len(),
                                egui::Button::new("Move ->").min_size(egui::vec2(half, 22.0)),
                            )
                            .clicked()
                        {
                            state.active_palette = pal_idx;
                            if state.move_palette_slot(slot, 1).is_some() {
                                actions.palettes_changed = true;
                            }
                            close_menu = true;
                        }
                    });
                    let grad_label = match state.palette_grad_anchor {
                        Some((a_pal, a_slot)) if a_pal == pal_idx && a_slot == slot => {
                            "Clear Gradient Start".to_string()
                        }
                        Some((a_pal, a_slot)) if a_pal == pal_idx => {
                            format!("Blend Gradient from #{}", a_slot + 1)
                        }
                        _ => "Set Gradient Start".to_string(),
                    };
                    if ui
                        .add_sized([btn_w, 22.0], egui::Button::new(grad_label))
                        .clicked()
                    {
                        state.active_palette = pal_idx;
                        if state.double_tap_palette_slot(slot).is_some() {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                    if ui
                        .add_sized([btn_w, 22.0], egui::Button::new("Delete Swatch"))
                        .clicked()
                    {
                        state.active_palette = pal_idx;
                        if state.remove_palette_slot(slot) {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                    ui.separator();
                } else if ui
                    .add_enabled(
                        can_add,
                        egui::Button::new("Add Active Color").min_size(egui::vec2(btn_w, 22.0)),
                    )
                    .clicked()
                {
                    state.active_palette = pal_idx;
                    if state.add_active_color_to_palette().is_some() {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }

                ui.horizontal(|ui| {
                    let half = (btn_w - 4.0) * 0.5;
                    if ui
                        .add_enabled(
                            pal_snap.colors.len() > 1,
                            egui::Button::new("Sort Hue").min_size(egui::vec2(half, 22.0)),
                        )
                        .clicked()
                    {
                        state.active_palette = pal_idx;
                        if state.sort_active_palette(false) {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                    if ui
                        .add_enabled(
                            pal_snap.colors.len() > 1,
                            egui::Button::new("Sort Luma").min_size(egui::vec2(half, 22.0)),
                        )
                        .clicked()
                    {
                        state.active_palette = pal_idx;
                        if state.sort_active_palette(true) {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                });
                if ui
                    .add_enabled(
                        pal_snap.colors.len() > 1,
                        egui::Button::new("Remove Duplicates").min_size(egui::vec2(btn_w, 22.0)),
                    )
                    .clicked()
                {
                    state.active_palette = pal_idx;
                    if state.deduplicate_active_palette() > 0 {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
                ui.horizontal(|ui| {
                    let half = (btn_w - 4.0) * 0.5;
                    if ui
                        .add_sized([half, 22.0], egui::Button::new("New Palette"))
                        .clicked()
                    {
                        state.create_new_palette();
                        actions.palettes_changed = true;
                        close_menu = true;
                    }
                    if ui
                        .add_sized([half, 22.0], egui::Button::new("Dup Palette"))
                        .clicked()
                    {
                        state.active_palette = pal_idx;
                        if state.duplicate_active_palette().is_some() {
                            actions.palettes_changed = true;
                        }
                        close_menu = true;
                    }
                });
                if state.palettes.len() > 1
                    && ui
                        .add_sized([btn_w, 22.0], egui::Button::new("Delete Palette"))
                        .clicked()
                {
                    state.active_palette = pal_idx;
                    if state.delete_active_palette() {
                        actions.palettes_changed = true;
                    }
                    close_menu = true;
                }
            });
        });

    if ctx.cumulative_frame_nr() > opened_frame {
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !resp.response.rect.contains(p))
        });
        if clicked_outside {
            close_menu = true;
        }
    }
    if close_menu {
        state.palette_context_menu = None;
    }
}

fn draw_export_menu_popup(ctx: &egui::Context, state: &mut StudioState, actions: &mut UiActions) {
    let screen = ctx.content_rect();
    let popup_w = (screen.width() - 16.0).clamp(220.0, 292.0);
    let x = (screen.right() - popup_w - 10.0).max(screen.left() + 8.0);
    let y = (screen.top() + 42.0).min((screen.bottom() - 260.0).max(screen.top() + 8.0));

    let mut close_menu = false;
    let resp = egui::Area::new(egui::Id::unique("sloppaint_export_menu_popup"))
        .fixed_pos(egui::pos2(x, y))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            glass_card_frame().show(ui, |ui| {
                ui.set_width(popup_w - 16.0);
                ui.horizontal(|ui| {
                    ui.label(brand_rich("Export", 13.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("x").clicked() {
                            close_menu = true;
                        }
                    });
                });
                ui.separator();

                if state.studio_mode == StudioMode::TexturePaint3D {
                    if ui
                        .add_sized([ui.available_width(), 26.0], egui::Button::new("PNG (3D Render)..."))
                        .on_hover_text("Export shaded 3D textured model view as .png")
                        .clicked()
                    {
                        actions.save_3d_render_png_dialog = true;
                        close_menu = true;
                    }
                    if ui
                        .add_sized([ui.available_width(), 26.0], egui::Button::new("PNG (UV Texture)..."))
                        .on_hover_text("Export flattened UV texture map as .png")
                        .clicked()
                    {
                        actions.save_png_dialog = true;
                        close_menu = true;
                    }
                    ui.separator();
                    ui.label(egui::RichText::new("3D Turntable Export").small().color(TEXT_MUTED));
                    ui.horizontal(|ui| {
                        ui.label("Folder:");
                        ui.add(
                            egui::TextEdit::singleline(&mut state.anim_export_dir)
                                .desired_width((ui.available_width() - 36.0).max(80.0)),
                        );
                        if ui.small_button("...").clicked() {
                            actions.pick_anim_dir_dialog = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        ui.add(
                            egui::TextEdit::singleline(&mut state.anim_export_stem)
                                .desired_width((ui.available_width() - 10.0).max(80.0)),
                        );
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.small("Size:");
                        for sz in [256u32, 512, 768, 1024] {
                            if ui.selectable_label(state.turntable_size == sz, format!("{sz}")).clicked() {
                                state.turntable_size = sz;
                            }
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Frames");
                        ui.add(egui::DragValue::new(&mut state.turntable_frames).range(8..=72));
                        ui.label("FPS");
                        ui.add(egui::DragValue::new(&mut state.turntable_fps).range(4.0..=30.0).speed(0.5));
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if draw_gradient_button(
                            ui,
                            "Export GIF...",
                            egui::vec2((ui.available_width() * 0.48).max(100.0), 26.0),
                            6,
                        )
                        .clicked()
                        {
                            actions.save_gif_dialog = true;
                            close_menu = true;
                        }
                        if ui
                            .add_sized([ui.available_width(), 26.0], egui::Button::new("PNG Sequence"))
                            .clicked()
                        {
                            actions.export_3d_png_sequence = true;
                            close_menu = true;
                        }
                    });
                    return;
                }

                if ui
                    .add_sized([ui.available_width(), 26.0], egui::Button::new("PNG (Flattened)..."))
                    .on_hover_text("Export flattened canvas as a .png image")
                    .clicked()
                {
                    actions.save_png_dialog = true;
                    close_menu = true;
                }
                if ui
                    .add_sized([ui.available_width(), 26.0], egui::Button::new("PSD (Layered)..."))
                    .on_hover_text("Export layered Adobe Photoshop .psd file")
                    .clicked()
                {
                    actions.save_psd_dialog = true;
                    close_menu = true;
                }

                let anim_label = if state.export_menu_anim_open {
                    "Animation v"
                } else {
                    "Animation >"
                };
                if ui
                    .add_sized(
                        [ui.available_width(), 26.0],
                        egui::Button::selectable(state.export_menu_anim_open, anim_label),
                    )
                    .clicked()
                {
                    state.export_menu_anim_open = !state.export_menu_anim_open;
                }

                if state.export_menu_anim_open {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label("Folder:");
                        ui.add(
                            egui::TextEdit::singleline(&mut state.anim_export_dir)
                                .desired_width((ui.available_width() - 36.0).max(80.0)),
                        );
                        if ui.small_button("...").clicked() {
                            actions.pick_anim_dir_dialog = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        ui.add(
                            egui::TextEdit::singleline(&mut state.anim_export_stem)
                                .desired_width((ui.available_width() - 10.0).max(80.0)),
                        );
                    });

                    ui.horizontal_wrapped(|ui| {
                        let is_grid = matches!(state.anim_sheet_cfg.layout, SpriteSheetLayout::Grid { .. });
                        if ui.selectable_label(is_grid, "Grid").clicked() && !is_grid {
                            state.anim_sheet_cfg.layout = SpriteSheetLayout::Grid {
                                columns: None,
                                rows: None,
                            };
                        }
                        for (layout, label) in [
                            (SpriteSheetLayout::HorizontalStrip, "H-Strip"),
                            (SpriteSheetLayout::VerticalStrip, "V-Strip"),
                            (SpriteSheetLayout::PackedShelf, "Packed"),
                        ] {
                            if ui
                                .selectable_label(state.anim_sheet_cfg.layout == layout, label)
                                .clicked()
                            {
                                state.anim_sheet_cfg.layout = layout;
                            }
                        }
                    });

                    if let SpriteSheetLayout::Grid { columns, rows } = &mut state.anim_sheet_cfg.layout {
                        let mut grid_w = columns.unwrap_or(0);
                        let mut grid_h = rows.unwrap_or(0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Grid W")
                                .on_hover_text("Sprites per row (0 = Auto)");
                            if ui
                                .add(egui::DragValue::new(&mut grid_w).range(0..=64).speed(0.2))
                                .on_hover_text("Horizontal sprite count (0 = Auto)")
                                .changed()
                            {
                                *columns = (grid_w > 0).then_some(grid_w);
                            }
                            ui.label("Grid H")
                                .on_hover_text("Minimum sprite rows (0 = Auto)");
                            if ui
                                .add(egui::DragValue::new(&mut grid_h).range(0..=64).speed(0.2))
                                .on_hover_text("Vertical sprite count (0 = Auto)")
                                .changed()
                            {
                                *rows = (grid_h > 0).then_some(grid_h);
                            }
                        });
                    }

                    ui.horizontal_wrapped(|ui| {
                        ui.label("Pad");
                        ui.add(egui::DragValue::new(&mut state.anim_sheet_cfg.padding_px).range(0..=32));
                        ui.checkbox(&mut state.anim_sheet_cfg.power_of_two, "POT");
                        ui.checkbox(&mut state.anim_sheet_cfg.trim_transparent, "Trim");
                    });

                    ui.label(egui::RichText::new("Sprite Sheet Layers").small().color(TEXT_MUTED));
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .selectable_label(!state.anim_sheet_per_layer, "Compressed (Single Sheet)")
                            .on_hover_text("Flatten all visible layers per frame into one sprite sheet")
                            .clicked()
                        {
                            state.anim_sheet_per_layer = false;
                        }
                        if ui
                            .selectable_label(state.anim_sheet_per_layer, "Per Layer (Same Size)")
                            .on_hover_text("Export every layer as its own sprite sheet with matching dimensions")
                            .clicked()
                        {
                            state.anim_sheet_per_layer = true;
                        }
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if draw_gradient_button(
                            ui,
                            "Export Sprite Sheet",
                            egui::vec2((ui.available_width() * 0.56).max(115.0), 26.0),
                            6,
                        )
                        .clicked()
                        {
                            actions.export_sprite_sheet = true;
                            close_menu = true;
                        }
                        if ui
                            .add_sized([ui.available_width(), 26.0], egui::Button::new("PNG Sequence"))
                            .clicked()
                        {
                            actions.export_png_sequence = true;
                            close_menu = true;
                        }
                    });
                }
            });
        });

    let clicked_outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer
                .interact_pos()
                .is_some_and(|p| !resp.response.rect.contains(p) && p.y > screen.top() + 34.0)
    });
    if clicked_outside {
        close_menu = true;
    }
    if close_menu {
        state.show_export_menu = false;
    }
}

fn eye_toggle_button(ui: &mut egui::Ui, visible: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let c = rect.center();
        let col = if visible { TEXT_PRIMARY } else { TEXT_MUTED };
        let st = egui::Stroke::new(1.3, col);
        let top_arc = vec![
            egui::pos2(c.x - 7.0, c.y),
            egui::pos2(c.x - 3.0, c.y - 4.0),
            egui::pos2(c.x + 3.0, c.y - 4.0),
            egui::pos2(c.x + 7.0, c.y),
        ];
        let bot_arc = vec![
            egui::pos2(c.x - 7.0, c.y),
            egui::pos2(c.x - 3.0, c.y + 4.0),
            egui::pos2(c.x + 3.0, c.y + 4.0),
            egui::pos2(c.x + 7.0, c.y),
        ];
        p.add(egui::Shape::line(top_arc, st));
        p.add(egui::Shape::line(bot_arc, st));
        if visible {
            p.circle_filled(c, 2.3, col);
        } else {
            p.line_segment(
                [
                    egui::pos2(c.x - 6.0, c.y + 5.0),
                    egui::pos2(c.x + 6.0, c.y - 5.0),
                ],
                st,
            );
        }
    }
    resp
}

#[derive(Clone)]
struct CachedThumb {
    hash: u64,
    tex: egui::TextureHandle,
}

fn paint_layer_thumbnail(
    ctx: &egui::Context,
    doc_size: [u32; 2],
    ui: &mut egui::Ui,
    layer: &Layer,
) -> egui::Rect {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return rect;
    }
    let p = ui.painter();
    p.rect_filled(rect, 4.0, BG_WELL);

    match &layer.kind {
        LayerKind::Raster(grid) => {
            let hash = grid_version_hash(grid);
            let cache_id = egui::Id::unique("sloppaint_layer_thumbs");
            let cached: Option<CachedThumb> = ctx.data(|d| {
                d.get_temp::<HashMap<u64, CachedThumb>>(cache_id)
                    .and_then(|m| m.get(&layer.id.0).cloned())
            });
            let tex = if let Some(entry) = cached
                && entry.hash == hash
            {
                entry.tex
            } else {
                let img = build_grid_thumbnail(grid, doc_size, 24);
                let handle = ctx.load_texture(
                    format!("layer_thumb_{}", layer.id.0),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                ctx.data_mut(|d| {
                    let mut map = d
                        .get_temp::<HashMap<u64, CachedThumb>>(cache_id)
                        .unwrap_or_default();
                    map.insert(
                        layer.id.0,
                        CachedThumb {
                            hash,
                            tex: handle.clone(),
                        },
                    );
                    d.insert_temp(cache_id, map);
                });
                handle
            };
            p.image(
                tex.id(),
                rect.shrink(1.0),
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        LayerKind::Adjustment(_) => {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Adj",
                egui::FontId::proportional(9.5),
                ACCENT_VIOLET,
            );
        }
        LayerKind::Group { .. } => {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Dir",
                egui::FontId::proportional(9.5),
                TEXT_MUTED,
            );
        }
    }
    p.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(0.8, BORDER_CARD),
        egui::StrokeKind::Inside,
    );
    rect
}

fn grid_version_hash(grid: &TileGrid) -> u64 {
    let mut h = 0x517cc1b727220a95u64 ^ (grid.tiles().len() as u64);
    for tile in grid.tiles().values() {
        h ^= tile.version().wrapping_mul(0x9e3779b97f4a7c15);
    }
    h
}

fn build_grid_thumbnail(grid: &TileGrid, doc_size: [u32; 2], thumb_sz: usize) -> egui::ColorImage {
    let dw = doc_size[0].max(1) as f32;
    let dh = doc_size[1].max(1) as f32;
    let mut rgba = vec![0u8; thumb_sz * thumb_sz * 4];

    for ty in 0..thumb_sz {
        for tx in 0..thumb_sz {
            let chk = if ((tx / 4) + (ty / 4)) % 2 == 0 {
                [56.0f32, 62.0, 82.0]
            } else {
                [38.0f32, 42.0, 58.0]
            };
            let cx = ((tx as f32 + 0.5) / thumb_sz as f32 * dw) as i32;
            let cy = ((ty as f32 + 0.5) / thumb_sz as f32 * dh) as i32;
            let (coord, lx, ly) = TileGrid::canvas_to_tile(cx, cy);
            let src = grid
                .get_tile(coord)
                .and_then(|t| t.get_pixel(lx, ly).ok())
                .unwrap_or([0.0, 0.0, 0.0, 0.0]);
            let a = src[3].clamp(0.0, 1.0);
            let sr = linear_to_srgb_f32(src[0]) * 255.0;
            let sg = linear_to_srgb_f32(src[1]) * 255.0;
            let sb = linear_to_srgb_f32(src[2]) * 255.0;
            let idx = (ty * thumb_sz + tx) * 4;
            rgba[idx] = (sr * a + chk[0] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = (sg * a + chk[1] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = (sb * a + chk[2] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = 255;
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([thumb_sz, thumb_sz], &rgba)
}

// ── Floating Draggable Quick `Tools` Mini-HUD (open by default, toggleable) ──────────────────────

fn short_tool_name(tool: ToolKind) -> &'static str {
    match tool {
        ToolKind::Brush => "Brush",
        ToolKind::Eraser => "Erase",
        ToolKind::Smudge => "Smudge",
        ToolKind::Blur => "Blur",
        ToolKind::Liquify => "Liquify",
        ToolKind::LassoFill => "Lasso",
        ToolKind::Eyedropper => "Pick",
        ToolKind::BucketFill => "Bucket",
        ToolKind::Select => "Select",
        ToolKind::Transform => "Xform",
        ToolKind::Text => "Text",
    }
}

fn draw_tools_hud_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
    show_all_tools_grid: bool,
    actions: &mut UiActions,
) {
    if show_all_tools_grid {
        ui.horizontal_wrapped(|ui| {
            for kind in [
                ToolKind::Brush,
                ToolKind::Eraser,
                ToolKind::Smudge,
                ToolKind::Blur,
                ToolKind::Liquify,
                ToolKind::LassoFill,
                ToolKind::Eyedropper,
                ToolKind::BucketFill,
                ToolKind::Select,
                ToolKind::Transform,
                ToolKind::Text,
            ] {
                let active = state.active_tool == kind;
                if ui.selectable_label(active, short_tool_name(kind)).clicked() {
                    select_tool_with_transform_commit(state, kind, overlay, actions);
                }
            }
        });
        ui.separator();
    } else {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    for kind in [ToolKind::Brush, ToolKind::LassoFill] {
                        let active = state.active_tool == kind;
                        if dock_icon_button(ui, active, |p, r, fg| {
                            draw_tool_glyph(p, r, kind, fg);
                        })
                        .clicked()
                        {
                            select_tool_with_transform_commit(state, kind, overlay, actions);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    for kind in [ToolKind::Eyedropper, ToolKind::Eraser] {
                        let active = state.active_tool == kind;
                        if dock_icon_button(ui, active, |p, r, fg| {
                            draw_tool_glyph(p, r, kind, fg);
                        })
                        .clicked()
                        {
                            select_tool_with_transform_commit(state, kind, overlay, actions);
                        }
                    }
                });
            });
            ui.add_space(4.0);
        });
    }

    match state.active_tool {
        ToolKind::Brush | ToolKind::LassoFill | ToolKind::Eyedropper => {
            ui.add(egui::Slider::new(&mut state.brush.radius_px, 1.0..=128.0).text("Brush Size"));
            ui.add(egui::Slider::new(&mut state.brush.opacity, 0.02..=1.0).text("Opacity"));
        }
        ToolKind::Eraser | ToolKind::Blur => {
            ui.add(egui::Slider::new(&mut state.tool_params.radius_px, 2.0..=120.0).text("Size"));
            ui.add(egui::Slider::new(&mut state.tool_params.strength, 0.05..=1.0).text("Strength"));
            ui.add(egui::Slider::new(&mut state.tool_params.hardness, 0.0..=1.0).text("Hardness"));
        }
        ToolKind::Smudge => {
            ui.add(egui::Slider::new(&mut state.tool_params.radius_px, 2.0..=120.0).text("Size"));
            ui.add(egui::Slider::new(&mut state.tool_params.strength, 0.05..=1.0).text("Pull"));
            ui.add(
                egui::Slider::new(&mut state.tool_params.smudge_color_mix, 0.0..=1.0).text("Mix"),
            );
            ui.separator();
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut state.tool_params.smudge_mix_mode,
                    SmudgeMixMode::Pigment,
                    "KM",
                );
                ui.selectable_value(
                    &mut state.tool_params.smudge_mix_mode,
                    SmudgeMixMode::Oklab,
                    "Oklab",
                );
                ui.selectable_value(
                    &mut state.tool_params.smudge_mix_mode,
                    SmudgeMixMode::Direct,
                    "RGB",
                );
            });
        }
        ToolKind::Liquify => {
            ui.add(egui::Slider::new(&mut state.tool_params.radius_px, 4.0..=160.0).text("Size"));
            ui.add(egui::Slider::new(&mut state.tool_params.strength, 0.05..=1.0).text("Force"));
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                for (mode, name) in [
                    (LiquifyMode::Push, "Push"),
                    (LiquifyMode::TwirlCw, "Twirl+"),
                    (LiquifyMode::TwirlCcw, "Twirl-"),
                    (LiquifyMode::Pinch, "Pinch"),
                    (LiquifyMode::Bloat, "Bloat"),
                ] {
                    ui.selectable_value(&mut state.tool_params.liquify_mode, mode, name);
                }
            });
        }
        ToolKind::BucketFill => {
            ui.add(
                egui::Slider::new(&mut state.tool_params.fill_tolerance, 0.0..=0.5)
                    .text("Tolerance"),
            );
        }
        ToolKind::Text => {
            let size_resp =
                ui.add(egui::Slider::new(&mut state.text_size_px, 8.0..=256.0).text("Size"));
            if size_resp.changed() {
                actions.text_set_size_px = Some(state.text_size_px);
            }
            let line_resp = ui
                .add(egui::Slider::new(&mut state.text_line_height, 0.5..=2.5).text("Line Height"));
            if line_resp.changed() {
                actions.text_set_line_height = Some(state.text_line_height);
            }
            let spacing_resp = ui.add(
                egui::Slider::new(&mut state.text_letter_spacing_px, -10.0..=40.0)
                    .text("Letter Spacing"),
            );
            if spacing_resp.changed() {
                actions.text_set_letter_spacing_px = Some(state.text_letter_spacing_px);
            }
            ui.horizontal(|ui| {
                ui.label("Align");
                let left = ui.selectable_value(&mut state.text_align, TextAlign::Left, "Left");
                let center =
                    ui.selectable_value(&mut state.text_align, TextAlign::Center, "Center");
                let right = ui.selectable_value(&mut state.text_align, TextAlign::Right, "Right");
                if left.changed() || center.changed() || right.changed() {
                    actions.text_set_align = Some(state.text_align);
                }
            });
            let wrap_resp = ui.checkbox(&mut state.text_wrap_enabled, "Wrap");
            if wrap_resp.changed() {
                actions.text_toggle_wrap = true;
            }
            if state.text_wrap_enabled {
                let width_resp = ui.add(
                    egui::Slider::new(&mut state.text_wrap_width_px, 32.0..=2048.0).text("Width"),
                );
                if width_resp.changed() {
                    actions.text_set_wrap_width_px = Some(state.text_wrap_width_px);
                }
            }
            ui.horizontal(|ui| {
                ui.small(
                    egui::RichText::new(format!("Font: {}", state.text_font_name))
                        .color(TEXT_MUTED),
                );
                if ui
                    .small_button("Font…")
                    .on_hover_text("Load a .ttf/.otf/.ttc font file")
                    .clicked()
                {
                    actions.text_open_font_dialog = true;
                }
                if ui
                    .small_button("Default")
                    .on_hover_text("Use the bundled fallback font")
                    .clicked()
                {
                    actions.text_use_default_font = true;
                }
            });
            ui.separator();
            if state.text_session_active {
                ui.horizontal(|ui| {
                    if ui
                        .button(egui::RichText::new("Apply").strong().color(ACCENT_VIOLET))
                        .on_hover_text("Commit text (Enter)")
                        .clicked()
                    {
                        actions.text_apply = true;
                    }
                    if ui
                        .button("Cancel")
                        .on_hover_text("Discard text (Esc)")
                        .clicked()
                    {
                        actions.text_cancel = true;
                    }
                });
                ui.small(
                    egui::RichText::new("Enter applies · Shift+Enter newline · Esc cancels")
                        .color(TEXT_MUTED),
                );
            } else {
                ui.small(
                    egui::RichText::new("Click the canvas to place text (T).").color(TEXT_MUTED),
                );
            }
        }
        ToolKind::Select => {
            ui.add(
                egui::Slider::new(&mut state.select_options.feather_px, 0.0..=32.0).text("Feather"),
            );
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut state.select_options.shape, SelectShape::Rect, "Rect");
                ui.selectable_value(
                    &mut state.select_options.shape,
                    SelectShape::Ellipse,
                    "Ellipse",
                );
                ui.selectable_value(&mut state.select_options.shape, SelectShape::Lasso, "Lasso");
                ui.selectable_value(
                    &mut state.select_options.shape,
                    SelectShape::MagicWand,
                    "Wand",
                );
            });
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(
                    &mut state.select_options.op,
                    SelectionOp::Replace,
                    "Replace",
                );
                ui.selectable_value(&mut state.select_options.op, SelectionOp::Add, "Add");
                ui.selectable_value(&mut state.select_options.op, SelectionOp::Subtract, "Sub");
                ui.selectable_value(&mut state.select_options.op, SelectionOp::Intersect, "Int");
            });
            if state.select_options.shape == SelectShape::MagicWand {
                ui.add(
                    egui::Slider::new(&mut state.select_options.wand_tolerance, 0.0..=0.5)
                        .text("Tol"),
                );
            }
            ui.horizontal_wrapped(|ui| {
                if ui.small_button("All").clicked() {
                    actions.select_all = true;
                }
                if ui.small_button("Clear").clicked() {
                    actions.clear_selection = true;
                }
                if ui.small_button("Invert").clicked() {
                    actions.invert_selection = true;
                }
                if !selection.is_empty() {
                    if ui.small_button("Fill").clicked() {
                        actions.fill_selection = true;
                    }
                    if ui.small_button("Del").clicked() {
                        actions.delete_selected = true;
                    }
                }
            });
        }
        ToolKind::Transform => {
            ui.small(if overlay.transform_active {
                "Drag canvas or edit below"
            } else {
                "Transform ready"
            });
            ui.separator();
            if !overlay.transform_active {
                if ui.button("Begin Transform").clicked() {
                    actions.begin_transform = true;
                }
            } else {
                let mut tx = overlay.transform_translate[0];
                let mut ty = overlay.transform_translate[1];
                let mut sx = overlay.transform_scale[0];
                let mut sy = overlay.transform_scale[1];
                let mut deg = overlay.transform_rotation_deg;
                let mut edited = false;
                edited |= ui
                    .add(egui::Slider::new(&mut tx, -1500.0..=1500.0).text("X"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut ty, -1500.0..=1500.0).text("Y"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut sx, -3.0..=3.0).text("ScaleX"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut sy, -3.0..=3.0).text("ScaleY"))
                    .changed();
                edited |= ui
                    .add(egui::Slider::new(&mut deg, -180.0..=180.0).text("Rot°"))
                    .changed();
                if edited {
                    actions.update_transform = Some(([tx, ty], [sx, sy], deg));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("Flip H").clicked() {
                        actions.flip_transform_h = true;
                    }
                    if ui.small_button("Flip V").clicked() {
                        actions.flip_transform_v = true;
                    }
                    if ui.small_button("90°").clicked() {
                        actions.rotate_transform_90 = true;
                    }
                    if ui.small_button("Apply").clicked() {
                        actions.commit_transform = true;
                    }
                    if ui.small_button("Cancel").clicked() {
                        actions.cancel_transform = true;
                    }
                });
            }
        }
    }
}

fn draw_status_toast(ctx: &egui::Context, state: &mut StudioState, compact_ui: bool) {
    let Some(msg) = state.status_message.clone() else {
        return;
    };
    let toast_id = egui::Id::unique("sloppaint_toast_timer");
    let now = ctx.input(|i| i.time);
    let started_at: f64 = match ctx.data(|d| d.get_temp::<(String, f64)>(toast_id)) {
        Some((prev, t0)) if prev == msg => t0,
        _ => {
            ctx.data_mut(|d| d.insert_temp(toast_id, (msg.clone(), now)));
            now
        }
    };
    let elapsed = now - started_at;
    let is_err = toast_is_error_message(&msg);
    let ttl = if is_err { 6.5 } else { 4.0 };
    if elapsed >= ttl {
        state.status_message = None;
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(250));

    let y_off = if compact_ui || state.show_timeline_bar {
        -56.0
    } else {
        -16.0
    };
    let max_w = (ctx.content_rect().width() - 32.0).clamp(180.0, 480.0);
    let stroke_col = if is_err { ERROR_STROKE } else { BORDER_CARD };
    let text_col = if is_err { ERROR_TEXT } else { TEXT_PRIMARY };

    let mut dismiss = false;
    egui::Area::new(egui::Id::unique("sloppaint_status_toast_area"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, y_off))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(egui::Color32::from_rgba_premultiplied(20, 24, 38, 240))
                .stroke(egui::Stroke::new(1.2, stroke_col))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    ui.set_max_width(max_w);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(&msg).small().color(text_col));
                        if ui.small_button("x").clicked() {
                            dismiss = true;
                        }
                    });
                });
        });
    if dismiss {
        state.status_message = None;
    }
}

fn draw_tools_hud(
    ctx: &egui::Context,
    state: &mut StudioState,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let default_y = (screen.height() - 185.0).max(160.0);
    let default_x = 70.0;
    let mut open = state.show_tools_hud;
    egui::Window::new(brand_rich("Tools", 15.0))
        .open(&mut open)
        .default_pos([default_x, default_y])
        .default_width(248.0)
        .resizable(false)
        .collapsible(false)
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            draw_tools_hud_contents(ui, state, selection, overlay, false, actions);
        });
    state.show_tools_hud = open;
}

// ── Floating Draggable `Brush Editor` Window (open by default, toggleable) ───────────────────────

fn draw_brush_editor_window(ctx: &egui::Context, state: &mut StudioState, actions: &mut UiActions) {
    let screen = ctx.content_rect();
    let narrow_desktop = screen.width() < 920.0;
    let default_x = if narrow_desktop {
        70.0
    } else {
        (screen.width() - 566.0).max(326.0)
    };
    let default_y = if narrow_desktop {
        (screen.height() - 525.0).max(58.0)
    } else {
        (screen.height() - 360.0).max(160.0)
    };

    let mut open = state.show_brush_editor;
    const PANEL_INNER_W: f32 = 250.0;
    egui::Window::new(brand_rich("Brush Editor", 15.0))
        .open(&mut open)
        .default_pos([default_x, default_y])
        .default_width(268.0)
        .max_width(276.0)
        .resizable(false)
        .collapsible(false)
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            draw_brush_editor_contents(ctx, ui, state, PANEL_INNER_W, actions);
        });
    state.show_brush_editor = open;
}

fn draw_brush_editor_contents(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &mut StudioState,
    panel_w: f32,
    actions: &mut UiActions,
) {
    ui.set_width(panel_w);
    ui.set_max_width(panel_w);
    // Top preview card row matching mockup: Tip Bitmap well + Live S-Curve stroke well.
    ui.horizontal(|ui| {
        draw_brush_tip_preview(ctx, ui, state);
        draw_brush_stroke_preview(ctx, ui, state, (panel_w - 60.0).max(120.0));
    });
    ui.add_space(4.0);

    // Preset dropdown + quick Import/Delete pill.
    let active_name = state
        .active_preset
        .and_then(|i| state.presets.get(i))
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "Custom Brush".to_string());
    ui.horizontal(|ui| {
        let mut selected_opt = None;
        egui::ComboBox::from_id_salt("brush_editor_preset_combo")
            .width((panel_w - 142.0).max(74.0))
            .selected_text(active_name)
            .show_ui(ui, |ui| {
                for (idx, preset) in state.presets.iter().enumerate() {
                    if ui
                        .selectable_label(state.active_preset == Some(idx), &preset.name)
                        .clicked()
                    {
                        selected_opt = Some(idx);
                    }
                }
            });
        if let Some(idx) = selected_opt {
            actions.select_brush_preset = Some(idx);
        }
        if ui
            .small_button("Save")
            .on_hover_text("Save current brush settings to active preset & disk")
            .clicked()
        {
            actions.save_brush_settings = true;
        }
        if ui
            .small_button("+")
            .on_hover_text("Save current settings as a new brush preset copy")
            .clicked()
        {
            actions.duplicate_brush_preset = true;
        }
        if ui
            .small_button("Imp")
            .on_hover_text("Import .abr/.sut/.brush")
            .clicked()
        {
            actions.open_brush_dialog = true;
        }
        if let Some(idx) = state.active_preset
            && ui
                .small_button("x")
                .on_hover_text("Delete active brush preset")
                .clicked()
        {
            actions.delete_brush_preset = Some(idx);
        }
    });

    // Clean sub-tabs keeping Brush Editor compact while preserving every PS/CSP/Procreate control.
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut state.brush_editor_tab, BrushEditorTab::Basic, "Basic");
        ui.selectable_value(
            &mut state.brush_editor_tab,
            BrushEditorTab::ShapeTaper,
            "Shape",
        );
        ui.selectable_value(
            &mut state.brush_editor_tab,
            BrushEditorTab::ScatterJitter,
            "Scatter",
        );
        ui.selectable_value(
            &mut state.brush_editor_tab,
            BrushEditorTab::ColorGrain,
            "Wet/Grain",
        );
        ui.selectable_value(
            &mut state.brush_editor_tab,
            BrushEditorTab::Presets,
            "Packs",
        );
    });
    ui.separator();

    match state.brush_editor_tab {
        BrushEditorTab::Basic => {
            ui.add(egui::Slider::new(&mut state.brush.radius_px, 1.0..=128.0).text("Size"));
            ui.add(egui::Slider::new(&mut state.brush.opacity, 0.02..=1.0).text("Opacity"));
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.stabilization, 0.0..=1.0)
                    .text("Smoothing"),
            );
            ui.add(egui::Slider::new(&mut state.brush.flow, 0.02..=1.0).text("Flow"));
            ui.add(egui::Slider::new(&mut state.brush.hardness, 0.0..=1.0).text("Hardness"));
            ui.add(egui::Slider::new(&mut state.brush.spacing_ratio, 0.02..=2.0).text("Spacing"));
        }
        BrushEditorTab::ShapeTaper => {
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.angle_deg, -180.0..=180.0)
                    .text("Angle °"),
            );
            ui.checkbox(&mut state.brush_dynamics.follow_direction, "Azimuth Follow");
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.roundness, 0.05..=1.0)
                    .text("Roundness"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.min_roundness, 0.02..=1.0)
                    .text("Min Roundness"),
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut state.brush_dynamics.flip_x, "Flip X");
                ui.checkbox(&mut state.brush_dynamics.flip_y, "Flip Y");
                ui.checkbox(&mut state.brush_dynamics.anti_alias, "AA");
            });
            ui.separator();
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.taper_start, 0.0..=1.0)
                    .text("Taper Start"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.taper_end, 0.0..=1.0).text("Taper End"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.taper_size, 0.0..=1.0)
                    .text("Taper Size"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.taper_opacity, 0.0..=1.0)
                    .text("Taper Opac"),
            );
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .small_button("Load Tip Image…")
                    .on_hover_text("Use a PNG/JPEG/WebP/BMP image as the active brush tip mask")
                    .clicked()
                {
                    actions.open_brush_tip_image_dialog = true;
                }
                if ui
                    .small_button("Reset Tip")
                    .on_hover_text("Clear the custom tip back to the procedural dab falloff")
                    .clicked()
                {
                    actions.reset_brush_tip = true;
                }
            });
        }
        BrushEditorTab::ScatterJitter => {
            ui.add(egui::Slider::new(&mut state.brush_dynamics.scatter, 0.0..=2.0).text("Scatter"));
            ui.checkbox(
                &mut state.brush_dynamics.scatter_both_axes,
                "Scatter Both Axes",
            );
            ui.add(egui::Slider::new(&mut state.brush_dynamics.count, 1..=8).text("Count"));
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.count_jitter, 0.0..=1.0)
                    .text("Count Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.size_jitter, 0.0..=1.0)
                    .text("Size Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.opacity_jitter, 0.0..=1.0)
                    .text("Opacity Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.flow_jitter, 0.0..=1.0)
                    .text("Flow Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.angle_jitter_deg, 0.0..=360.0)
                    .text("Angle Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.roundness_jitter, 0.0..=1.0)
                    .text("Roundness Jitter"),
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut state.brush_dynamics.flip_x_jitter, "Flip X Jit");
                ui.checkbox(&mut state.brush_dynamics.flip_y_jitter, "Flip Y Jit");
            });
        }
        BrushEditorTab::ColorGrain => {
            ui.add(egui::Slider::new(&mut state.brush.wetness, 0.0..=1.0).text("Wetness"));
            ui.add(
                egui::Slider::new(&mut state.brush.pickup_rate, 0.0..=1.0)
                    .text("Pickup")
                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
            );
            ui.add(
                egui::Slider::new(&mut state.brush.depletion_rate, 0.0..=0.05)
                    .fixed_decimals(4)
                    .text("Deplete"),
            );
            ui.add(egui::Slider::new(&mut state.impasto_strength, 0.0..=2.0).text("Impasto"));
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.wet_edges, 0.0..=1.0).text("Wet Edges"),
            );
            ui.separator();
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.hue_jitter, 0.0..=1.0)
                    .text("Hue Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.saturation_jitter, 0.0..=1.0)
                    .text("Sat Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.brightness_jitter, 0.0..=1.0)
                    .text("Val Jitter"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.secondary_color_mix, 0.0..=1.0)
                    .text("2nd Mix"),
            );
            ui.separator();
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.grain_depth, 0.0..=1.0)
                    .text("Grain Depth"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.grain_scale, 0.2..=4.0)
                    .text("Grain Scale"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush_dynamics.grain_contrast, 0.2..=3.0)
                    .text("Contrast"),
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut state.brush_dynamics.grain_moving, "Moving");
                ui.checkbox(&mut state.brush_dynamics.grain_invert, "Invert");
            });
            ui.separator();
            ui.add(
                egui::Slider::new(&mut state.brush.pressure_size_curve, 0.1..=2.5)
                    .text("Size Curve"),
            );
            ui.add(
                egui::Slider::new(&mut state.brush.pressure_flow_curve, 0.1..=2.5)
                    .text("Flow Curve"),
            );
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .small_button("Load Grain Image…")
                    .on_hover_text(
                        "Use a PNG/JPEG/WebP/BMP image as the active brush paper/grain texture",
                    )
                    .clicked()
                {
                    actions.open_brush_grain_image_dialog = true;
                }
                if ui
                    .small_button("Reset Grain")
                    .on_hover_text("Clear the custom grain back to the procedural paper texture")
                    .clicked()
                {
                    actions.reset_brush_grain = true;
                }
            });
        }
        BrushEditorTab::Presets => {
            egui::ScrollArea::vertical()
                .max_height(124.0)
                .id_salt("sloppaint_brush_packs_scroll")
                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                .show(ui, |ui| {
                    for (idx, preset) in state.presets.iter().enumerate() {
                        let selected = state.active_preset == Some(idx);
                        let src_tag = state
                            .preset_sources
                            .get(idx)
                            .and_then(|s| s.as_deref())
                            .map(|p| {
                                let name = std::path::Path::new(p)
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or(p);
                                format!(" [{name}]")
                            })
                            .unwrap_or_default();
                        ui.horizontal(|ui| {
                            ui.allocate_ui(egui::vec2((panel_w - 36.0).max(140.0), 20.0), |ui| {
                                if ui
                                    .add(
                                        egui::Button::selectable(
                                            selected,
                                            format!("{}{src_tag}", preset.name),
                                        )
                                        .truncate(),
                                    )
                                    .clicked()
                                {
                                    actions.select_brush_preset = Some(idx);
                                }
                            });
                            if ui
                                .small_button("x")
                                .on_hover_text("Delete preset")
                                .clicked()
                            {
                                actions.delete_brush_preset = Some(idx);
                            }
                        });
                    }
                });

            if let Some(active_src) = state
                .active_preset
                .and_then(|i| state.preset_sources.get(i))
                .and_then(|s| s.clone())
            {
                ui.horizontal(|ui| {
                    let label = std::path::Path::new(&active_src)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&active_src);
                    ui.small(format!("File: {label}"));
                    if ui.small_button("Delete Brush File").clicked() {
                        actions.delete_brush_pack = Some(active_src);
                    }
                });
            }
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.brush_path)
                        .desired_width(130.0)
                        .hint_text(".abr, .sut, .brush..."),
                );
                if ui.small_button("Load").clicked() {
                    actions.import_brush = Some(state.brush_path.clone());
                }
            });
            ui.horizontal(|ui| {
                if ui.small_button("Browse File...").clicked() {
                    actions.open_brush_dialog = true;
                }
                if ui.small_button("Folder...").clicked() {
                    actions.open_brush_dir_dialog = true;
                }
            });
        }
    }
}

fn brush_preview_hash(state: &StudioState, w: usize, h: usize) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    w.hash(&mut hasher);
    h.hash(&mut hasher);
    state.active_preset.hash(&mut hasher);
    if let Some(idx) = state.active_preset
        && let Some(preset) = state.presets.get(idx)
    {
        preset.name.hash(&mut hasher);
        if let Some(ref tip) = preset.tip {
            (tip.width, tip.height, tip.alpha.len()).hash(&mut hasher);
            if let Some(&first) = tip.alpha.first() {
                first.to_bits().hash(&mut hasher);
            }
            if let Some(&mid) = tip.alpha.get(tip.alpha.len() / 2) {
                mid.to_bits().hash(&mut hasher);
            }
        }
        if let Some(ref grain) = preset.texture {
            (grain.width, grain.height, grain.alpha.len()).hash(&mut hasher);
        }
    }
    let b = &state.brush;
    for f in [
        b.radius_px,
        b.opacity,
        b.flow,
        b.hardness,
        b.spacing_ratio,
        b.wetness,
        b.pickup_rate,
        b.depletion_rate,
        b.pressure_size_curve,
        b.pressure_flow_curve,
        state.impasto_strength,
    ] {
        f.to_bits().hash(&mut hasher);
    }
    let d = &state.brush_dynamics;
    for f in [
        d.angle_deg,
        d.roundness,
        d.min_roundness,
        d.taper_start,
        d.taper_end,
        d.taper_size,
        d.taper_opacity,
        d.scatter,
        d.count_jitter,
        d.size_jitter,
        d.opacity_jitter,
        d.flow_jitter,
        d.angle_jitter_deg,
        d.roundness_jitter,
        d.wet_edges,
        d.hue_jitter,
        d.saturation_jitter,
        d.brightness_jitter,
        d.secondary_color_mix,
        d.grain_depth,
        d.grain_scale,
        d.grain_contrast,
        d.stabilization,
    ] {
        f.to_bits().hash(&mut hasher);
    }
    for flag in [
        d.follow_direction,
        d.flip_x,
        d.flip_y,
        d.anti_alias,
        d.scatter_both_axes,
        d.flip_x_jitter,
        d.flip_y_jitter,
        d.grain_moving,
        d.grain_invert,
    ] {
        flag.hash(&mut hasher);
    }
    d.count.hash(&mut hasher);
    let col = state.picker.picked_color();
    let bg_a = state.picker.primary;
    let bg_b = state.picker.secondary;
    for f in [
        col.r, col.g, col.b, col.a, bg_a.r, bg_a.g, bg_a.b, bg_b.r, bg_b.g, bg_b.b,
    ] {
        f.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

fn preview_hash_u01(mut seed: u32) -> f32 {
    seed ^= seed << 13;
    seed ^= seed >> 17;
    seed ^= seed << 5;
    (seed as f32) * (1.0 / 4_294_967_295.0)
}

#[allow(clippy::too_many_arguments)]
fn sample_brush_dab_mask(
    dx: f32,
    dy: f32,
    r: f32,
    angle_rad: f32,
    roundness: f32,
    flip_x: bool,
    flip_y: bool,
    hardness: f32,
    wet_edges: f32,
    tip: Option<&brush_io::TipBitmap>,
) -> f32 {
    let (sa, ca) = angle_rad.sin_cos();
    let mut lx = (dx * ca + dy * sa) / r.max(0.5);
    let mut ly = (-dx * sa + dy * ca) / (r.max(0.5) * roundness.clamp(0.05, 1.0));
    if flip_x {
        lx = -lx;
    }
    if flip_y {
        ly = -ly;
    }
    let dist = (lx * lx + ly * ly).sqrt();
    if dist > 1.05 {
        return 0.0;
    }
    let mut mask = if let Some(t) = tip
        && t.width > 0
        && t.height > 0
    {
        if lx.abs() > 1.0 || ly.abs() > 1.0 {
            0.0
        } else {
            let u = (lx * 0.5 + 0.5).clamp(0.0, 1.0) * (t.width.saturating_sub(1)) as f32;
            let v = (ly * 0.5 + 0.5).clamp(0.0, 1.0) * (t.height.saturating_sub(1)) as f32;
            let x0 = (u.floor() as u32).min(t.width - 1);
            let y0 = (v.floor() as u32).min(t.height - 1);
            let x1 = (x0 + 1).min(t.width - 1);
            let y1 = (y0 + 1).min(t.height - 1);
            let fx = u - x0 as f32;
            let fy = v - y0 as f32;
            let s00 = *t.alpha.get((y0 * t.width + x0) as usize).unwrap_or(&0.0);
            let s10 = *t.alpha.get((y0 * t.width + x1) as usize).unwrap_or(&0.0);
            let s01 = *t.alpha.get((y1 * t.width + x0) as usize).unwrap_or(&0.0);
            let s11 = *t.alpha.get((y1 * t.width + x1) as usize).unwrap_or(&0.0);
            let top = s00 + (s10 - s00) * fx;
            let bot = s01 + (s11 - s01) * fx;
            (top + (bot - top) * fy).clamp(0.0, 1.0)
        }
    } else if dist >= 1.0 {
        0.0
    } else {
        let hard = hardness.clamp(0.0, 0.999);
        if dist <= hard {
            1.0
        } else {
            let t = ((1.0 - dist) / (1.0 - hard)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        }
    };

    if wet_edges > 0.01 && mask > 0.001 {
        let rim = ((dist - 0.55) / 0.45).clamp(0.0, 1.0);
        mask = (mask * (1.0 - wet_edges * 0.35 + wet_edges * 0.55 * rim)).clamp(0.0, 1.0);
    }
    mask
}

fn render_brush_tip_preview_rgba(state: &StudioState, w: usize, h: usize) -> Vec<u8> {
    let tip = state
        .active_preset
        .and_then(|i| state.presets.get(i))
        .and_then(|p| p.tip.as_ref());
    let mut out = vec![0u8; w * h * 4];
    let r = (w.min(h) as f32) * 0.38;
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let ang = state.brush_dynamics.angle_deg.to_radians();
    let op = state.brush.opacity.clamp(0.15, 1.0);
    for y in 0..h {
        for x in 0..w {
            let mask = sample_brush_dab_mask(
                x as f32 + 0.5 - cx,
                y as f32 + 0.5 - cy,
                r,
                ang,
                state.brush_dynamics.roundness,
                state.brush_dynamics.flip_x,
                state.brush_dynamics.flip_y,
                state.brush.hardness,
                state.brush_dynamics.wet_edges,
                tip,
            );
            let idx = (y * w + x) * 4;
            let a = (mask * op * 255.0).round().clamp(0.0, 255.0) as u8;
            out[idx] = 240;
            out[idx + 1] = 244;
            out[idx + 2] = 255;
            out[idx + 3] = a;
        }
    }
    out
}

fn render_brush_stroke_preview_rgba(state: &StudioState, w: usize, h: usize) -> Vec<u8> {
    let bg = [26.0f32 / 255.0, 24.0 / 255.0, 38.0 / 255.0];
    let mut stroke_rgb = vec![[0.0f32; 3]; w * h];
    let mut stroke_alpha = vec![0.0f32; w * h];

    let dyn_c = &state.brush_dynamics;
    let tip = state
        .active_preset
        .and_then(|i| state.presets.get(i))
        .and_then(|p| p.tip.as_ref());
    let grain = state
        .active_preset
        .and_then(|i| state.presets.get(i))
        .and_then(|p| p.texture.as_ref());

    let picked = state.picker.picked_color();
    let base_lin = [
        picked.r.clamp(0.0, 1.0),
        picked.g.clamp(0.0, 1.0),
        picked.b.clamp(0.0, 1.0),
    ];
    let sec_lin = [
        state.picker.secondary.r.clamp(0.0, 1.0),
        state.picker.secondary.g.clamp(0.0, 1.0),
        state.picker.secondary.b.clamp(0.0, 1.0),
    ];

    let pad = 12.0;
    let x0 = pad;
    let x1 = (w as f32 - pad).max(x0 + 16.0);
    let cy = h as f32 * 0.5;
    let amp = h as f32 * 0.25;
    let size_norm = ((state.brush.radius_px.clamp(1.0, 128.0) - 1.0) / 127.0).sqrt();
    let base_r = 1.8 + 12.5 * size_norm;
    let step_len = (base_r * state.brush.spacing_ratio.max(0.04)).max(1.25);

    // Sample dense S-curve spine points and emit spaced dabs by arc length.
    let eval_curve = |t: f32| -> (f32, f32, f32) {
        let x = x0 + (x1 - x0) * t;
        let phase = t * TAU;
        let y = cy - phase.sin() * amp;
        let dx = x1 - x0;
        let dy = -phase.cos() * TAU * amp;
        (x, y, dy.atan2(dx))
    };

    let mut stations: Vec<(f32, f32, f32, f32)> = Vec::new();
    let mut prev = eval_curve(0.0);
    stations.push((prev.0, prev.1, 0.0, prev.2));
    let mut accum_dist = 0.0f32;
    let sample_steps = 140usize;
    for i in 1..=sample_steps {
        let t = i as f32 / sample_steps as f32;
        let curr = eval_curve(t);
        let seg = ((curr.0 - prev.0).powi(2) + (curr.1 - prev.1).powi(2)).sqrt();
        accum_dist += seg;
        if accum_dist >= step_len {
            accum_dist %= step_len;
            stations.push((curr.0, curr.1, t, curr.2));
        }
        prev = curr;
        if stations.len() >= 180 {
            break;
        }
    }

    let mut dab_idx = 0u32;
    for &(sx, sy, t, tangent) in &stations {
        let start_f = if dyn_c.taper_start > 0.01 {
            (t / dyn_c.taper_start).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let end_f = if dyn_c.taper_end > 0.01 {
            ((1.0 - t) / dyn_c.taper_end).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let env = start_f.min(end_f);

        let count_var = (dyn_c.count.max(1) as f32
            * (1.0 - dyn_c.count_jitter * preview_hash_u01(dab_idx.wrapping_mul(73) ^ 0x9E37_79B9)))
        .round()
        .max(1.0) as usize;

        for c_sub in 0..count_var.min(8) {
            dab_idx = dab_idx.wrapping_add(1);
            let h1 = preview_hash_u01(dab_idx.wrapping_mul(1664525) ^ 0xA3C5_9AC3);
            let h2 = preview_hash_u01(dab_idx.wrapping_mul(22695477) ^ 0x3C6E_F372);
            let h3 = preview_hash_u01(dab_idx.wrapping_mul(1103515245) ^ 0x1B87_3593);
            let h4 = preview_hash_u01(dab_idx.wrapping_mul(69069) ^ 0x7FEB_352D);
            let _ = c_sub;

            let mut px = sx;
            let mut py = sy;
            if dyn_c.scatter > 0.001 {
                let perp_angle = tangent + std::f32::consts::FRAC_PI_2;
                let off_perp = (h1 * 2.0 - 1.0) * dyn_c.scatter * base_r;
                px += perp_angle.cos() * off_perp;
                py += perp_angle.sin() * off_perp;
                if dyn_c.scatter_both_axes {
                    let off_along = (h2 * 2.0 - 1.0) * dyn_c.scatter * base_r;
                    px += tangent.cos() * off_along;
                    py += tangent.sin() * off_along;
                }
            }

            let size_scale = (1.0 - dyn_c.size_jitter * h3).max(0.12);
            let dab_r = (base_r * (dyn_c.taper_size + (1.0 - dyn_c.taper_size) * env) * size_scale)
                .clamp(1.0, 20.0);
            let roundness =
                (dyn_c.roundness * (1.0 - dyn_c.roundness_jitter * h4)).clamp(0.05, 1.0);
            let angle = dyn_c.angle_deg.to_radians()
                + if dyn_c.follow_direction { tangent } else { 0.0 }
                + (h2 - 0.5) * dyn_c.angle_jitter_deg.to_radians();
            let fx = dyn_c.flip_x ^ (dyn_c.flip_x_jitter && h1 > 0.5);
            let fy = dyn_c.flip_y ^ (dyn_c.flip_y_jitter && h2 > 0.5);

            let dab_flow = (state.brush.flow * (1.0 - dyn_c.flow_jitter * h3)).clamp(0.02, 1.0);
            let dab_op = (1.0 - dyn_c.opacity_jitter * h1)
                * (dyn_c.taper_opacity + (1.0 - dyn_c.taper_opacity) * env);

            // Derive dab color in linear space with optional secondary color mix + HSB jitter.
            let mut lin = [
                base_lin[0] + (sec_lin[0] - base_lin[0]) * (dyn_c.secondary_color_mix * h4),
                base_lin[1] + (sec_lin[1] - base_lin[1]) * (dyn_c.secondary_color_mix * h4),
                base_lin[2] + (sec_lin[2] - base_lin[2]) * (dyn_c.secondary_color_mix * h4),
            ];
            if dyn_c.hue_jitter > 0.001
                || dyn_c.saturation_jitter > 0.001
                || dyn_c.brightness_jitter > 0.001
            {
                let [hh, ss, vv] = linear_to_hsv(LinearRgba {
                    r: lin[0],
                    g: lin[1],
                    b: lin[2],
                    a: 1.0,
                });
                let nh = (hh + (h1 - 0.5) * dyn_c.hue_jitter).rem_euclid(1.0);
                let ns = (ss + (h2 - 0.5) * dyn_c.saturation_jitter).clamp(0.0, 1.0);
                let nv = (vv + (h3 - 0.5) * dyn_c.brightness_jitter).clamp(0.0, 1.0);
                let c = hsv_to_linear(nh, ns, nv);
                lin = [c.r, c.g, c.b];
            }

            let min_x = ((px - dab_r - 1.0).floor() as isize).max(0) as usize;
            let max_x = ((px + dab_r + 1.0).ceil() as isize).min(w as isize - 1) as usize;
            let min_y = ((py - dab_r - 1.0).floor() as isize).max(0) as usize;
            let max_y = ((py + dab_r + 1.0).ceil() as isize).min(h as isize - 1) as usize;
            let g_scale = (24.0 / dyn_c.grain_scale.max(0.2)).max(2.0);

            for y in min_y..=max_y {
                for x in min_x..=max_x {
                    let mut m = sample_brush_dab_mask(
                        x as f32 + 0.5 - px,
                        y as f32 + 0.5 - py,
                        dab_r,
                        angle,
                        roundness,
                        fx,
                        fy,
                        state.brush.hardness,
                        dyn_c.wet_edges,
                        tip,
                    );
                    if m <= 0.001 {
                        continue;
                    }
                    if dyn_c.grain_depth > 0.01 {
                        let gx = if dyn_c.grain_moving {
                            (x as f32 + sx * 0.25).floor() as i32
                        } else {
                            x as i32
                        };
                        let gy = y as i32;
                        let mut g = if let Some(gr) = grain
                            && gr.width > 0
                            && gr.height > 0
                        {
                            let ux = (gx.rem_euclid(gr.width as i32)) as usize;
                            let uy = (gy.rem_euclid(gr.height as i32)) as usize;
                            *gr.alpha.get(uy * gr.width as usize + ux).unwrap_or(&0.5)
                        } else {
                            ((gx as f32 / g_scale).sin() * (gy as f32 / g_scale).cos() * 0.5 + 0.5)
                                .clamp(0.0, 1.0)
                        };
                        if dyn_c.grain_invert {
                            g = 1.0 - g;
                        }
                        g = ((g - 0.5) * dyn_c.grain_contrast + 0.5).clamp(0.0, 1.0);
                        m *= 1.0 - dyn_c.grain_depth * (1.0 - g);
                    }

                    let idx = y * w + x;
                    let src_a = (m * dab_flow * dab_op).clamp(0.0, 1.0);
                    let cur_a = stroke_alpha[idx];
                    let cap_a = (state.brush.opacity * dab_op).clamp(0.05, 1.0);
                    let next_a = (cur_a + src_a * (1.0 - cur_a)).min(cap_a);
                    let added = (next_a - cur_a).max(0.0);
                    if added > 0.0001 {
                        let total = next_a.max(1e-5);
                        stroke_rgb[idx][0] = (stroke_rgb[idx][0] * cur_a + lin[0] * added) / total;
                        stroke_rgb[idx][1] = (stroke_rgb[idx][1] * cur_a + lin[1] * added) / total;
                        stroke_rgb[idx][2] = (stroke_rgb[idx][2] * cur_a + lin[2] * added) / total;
                        stroke_alpha[idx] = next_a;
                    }
                }
            }
        }
    }

    let mut out = vec![0u8; w * h * 4];
    for i in 0..(w * h) {
        let a = stroke_alpha[i].clamp(0.0, 1.0);
        let lr = bg[0] * (1.0 - a) + stroke_rgb[i][0] * a;
        let lg = bg[1] * (1.0 - a) + stroke_rgb[i][1] * a;
        let lb = bg[2] * (1.0 - a) + stroke_rgb[i][2] * a;
        let o = i * 4;
        out[o] = (lr.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
        out[o + 1] = (lg.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
        out[o + 2] = (lb.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
        out[o + 3] = 255;
    }
    out
}

fn draw_brush_tip_preview(ctx: &egui::Context, ui: &mut egui::Ui, state: &StudioState) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(54.0, 54.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(rect, 8.0, BG_WELL);
    p.rect_stroke(
        rect,
        8.0,
        egui::Stroke::new(1.0, BORDER_CARD),
        egui::StrokeKind::Inside,
    );

    let key = brush_preview_hash(state, 54, 54);
    let cache_id = egui::Id::unique("sloppaint_tip_preview");
    let cached: Option<(u64, egui::TextureHandle)> = ctx.data(|d| d.get_temp(cache_id));
    let tex = if let Some((c_key, t)) = cached
        && c_key == key
    {
        t
    } else {
        let rgba = render_brush_tip_preview_rgba(state, 54, 54);
        let img = egui::ColorImage::from_rgba_unmultiplied([54, 54], &rgba);
        let handle = ctx.load_texture("tip_preview_live", img, egui::TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(cache_id, (key, handle.clone())));
        handle
    };
    p.image(
        tex.id(),
        rect.shrink(4.0),
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}

fn draw_brush_stroke_preview(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &StudioState,
    preview_w: f32,
) {
    let avail_w = preview_w.max(80.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(avail_w, 54.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(rect, 8.0, BG_WELL);

    let tex_w = (avail_w.round() as usize).clamp(80, 320);
    let tex_h = 54usize;
    let key = brush_preview_hash(state, tex_w, tex_h);
    let cache_id = egui::Id::unique("sloppaint_stroke_preview");
    let cached: Option<(u64, egui::TextureHandle)> = ctx.data(|d| d.get_temp(cache_id));
    let tex = if let Some((c_key, t)) = cached
        && c_key == key
    {
        t
    } else {
        let rgba = render_brush_stroke_preview_rgba(state, tex_w, tex_h);
        let img = egui::ColorImage::from_rgba_unmultiplied([tex_w, tex_h], &rgba);
        let handle = ctx.load_texture("stroke_preview_live", img, egui::TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(cache_id, (key, handle.clone())));
        handle
    };
    p.image(
        tex.id(),
        rect.shrink(1.0),
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
    p.rect_stroke(
        rect,
        8.0,
        egui::Stroke::new(1.0, BORDER_CARD),
        egui::StrokeKind::Inside,
    );
}

// ── Toggleable Adjustments & Shortcuts Windows ───────────────────────────────────────────────────

fn draw_adjustments_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let portrait_mobile = screen.width() < 600.0;
    let panel_w = (screen.width() - 16.0).clamp(220.0, 276.0);
    let max_h = (screen.height() * 0.56).clamp(180.0, 380.0);
    let mut open = state.show_adjustments_window;
    let mut win = egui::Window::new(brand_rich("Adjustments & Filters", 15.0))
        .open(&mut open)
        .default_width(panel_w)
        .max_width(panel_w)
        .resizable(!portrait_mobile)
        .movable(true)
        .frame(glass_card_frame());
    win = if portrait_mobile {
        win.default_pos([((screen.width() - panel_w) * 0.5).max(8.0), 40.0])
    } else {
        win.default_pos([(screen.width() - panel_w - 20.0).clamp(12.0, 340.0), 64.0])
    };
    win.show(ctx, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("sloppaint_adjustments_scroll")
            .max_height(max_h)
            .scroll_source(egui::scroll_area::ScrollSource::ALL)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .show(ui, |ui| {
                if let Some(layer) = doc.find_layer_mut(doc.active_layer)
                    && let LayerKind::Adjustment(corr) = &mut layer.kind
                {
                    ui.label(egui::RichText::new("Live Adjustment Layer").strong());
                    match corr {
                        ValueCorrection::BrightnessContrast {
                            brightness,
                            contrast,
                        } => {
                            if ui
                                .add(egui::Slider::new(brightness, -0.5..=0.5).text("Brightness"))
                                .changed()
                                || ui
                                    .add(egui::Slider::new(contrast, -0.8..=0.8).text("Contrast"))
                                    .changed()
                            {
                                actions.recomposite_all = true;
                            }
                        }
                        ValueCorrection::Levels {
                            in_black,
                            gamma,
                            in_white,
                            ..
                        } => {
                            if ui
                                .add(egui::Slider::new(in_black, 0.0..=0.8).text("Black"))
                                .changed()
                                || ui
                                    .add(egui::Slider::new(gamma, 0.2..=3.0).text("Gamma"))
                                    .changed()
                                || ui
                                    .add(egui::Slider::new(in_white, 0.2..=1.0).text("White"))
                                    .changed()
                            {
                                actions.recomposite_all = true;
                            }
                        }
                        _ => {}
                    }
                    ui.separator();
                }

                ui.label(egui::RichText::new("Apply to Active Layer").strong());
                ui.add(
                    egui::Slider::new(&mut state.adj_draft.brightness, -0.5..=0.5)
                        .text("Brightness"),
                );
                ui.add(
                    egui::Slider::new(&mut state.adj_draft.contrast, -0.8..=0.8).text("Contrast"),
                );
                if ui.button("Apply B/C").clicked() {
                    actions.apply_correction = Some(ValueCorrection::BrightnessContrast {
                        brightness: state.adj_draft.brightness,
                        contrast: state.adj_draft.contrast,
                    });
                }

                ui.separator();
                ui.add(
                    egui::Slider::new(&mut state.adj_draft.levels_black, 0.0..=0.8)
                        .text("In Black"),
                );
                ui.add(
                    egui::Slider::new(&mut state.adj_draft.levels_gamma, 0.2..=3.0).text("Gamma"),
                );
                ui.add(
                    egui::Slider::new(&mut state.adj_draft.levels_white, 0.2..=1.0)
                        .text("In White"),
                );
                if ui.button("Apply Levels").clicked() {
                    actions.apply_correction = Some(ValueCorrection::Levels {
                        in_black: state.adj_draft.levels_black,
                        gamma: state.adj_draft.levels_gamma,
                        in_white: state.adj_draft.levels_white,
                        out_black: 0.0,
                        out_white: 1.0,
                    });
                }

                ui.separator();
                ui.add(egui::Slider::new(&mut state.adj_draft.hue_deg, -180.0..=180.0).text("Hue"));
                ui.add(egui::Slider::new(&mut state.adj_draft.saturation, -1.0..=1.0).text("Sat"));
                ui.add(egui::Slider::new(&mut state.adj_draft.lightness, -1.0..=1.0).text("Light"));
                ui.horizontal(|ui| {
                    if ui.button("Apply HSL").clicked() {
                        actions.apply_correction = Some(ValueCorrection::HueSaturation {
                            hue_deg: state.adj_draft.hue_deg,
                            saturation: state.adj_draft.saturation,
                            lightness: state.adj_draft.lightness,
                        });
                    }
                    if ui.button("Desaturate").clicked() {
                        actions.apply_correction = Some(ValueCorrection::GrayscaleValueMap);
                    }
                });

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Dry Paint").clicked() {
                        actions.dry_paint = true;
                    }
                    if ui.button("Clear Layer").clicked() {
                        actions.clear_canvas = true;
                    }
                });
            });
    });
    state.show_adjustments_window = open;
}

/// Phase C.2: editor for the canvas background rendered beneath Layer 0.
/// Reads live state from `doc.background` and emits [`UiActions`] that the
/// renderer applies (and pushes to the GPU) within the same frame.
fn draw_canvas_background_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let portrait_mobile = screen.width() < 600.0;
    let panel_w = (screen.width() - 16.0).clamp(232.0, 300.0);
    let max_h = (screen.height() * 0.52).clamp(170.0, 360.0);
    let mut open = state.show_canvas_bg_window;
    let mut win = egui::Window::new(brand_rich("Canvas Background", 15.0))
        .open(&mut open)
        .default_width(panel_w)
        .max_width(panel_w)
        .resizable(!portrait_mobile)
        .movable(true)
        .frame(glass_card_frame());
    win = if portrait_mobile {
        win.default_pos([((screen.width() - panel_w) * 0.5).max(8.0), 40.0])
    } else {
        win.default_pos([(screen.width() - panel_w - 20.0).clamp(12.0, 340.0), 64.0])
    };
    win.show(ctx, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("sloppaint_canvas_bg_scroll")
            .max_height(max_h)
            .scroll_source(egui::scroll_area::ScrollSource::ALL)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new("Workspace surface rendered beneath Layer 0")
                        .small()
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);

                let mode = doc.background.mode();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(mode == 0, "Checkerboard")
                        .on_hover_text("Neutral parity checkerboard paper")
                        .clicked()
                        && mode != 0
                    {
                        actions.set_canvas_bg_mode = Some(0);
                    }
                    if ui
                        .selectable_label(mode == 1, "Solid")
                        .on_hover_text("Flat solid color fill")
                        .clicked()
                        && mode != 1
                    {
                        actions.set_canvas_bg_mode = Some(1);
                    }
                    if ui
                        .selectable_label(mode == 2, "Tiled")
                        .on_hover_text("Seamless texture tiled across the canvas")
                        .clicked()
                        && mode != 2
                    {
                        actions.set_canvas_bg_mode = Some(2);
                    }
                });

                // Solid and tiled modes share a linear-RGBA tint.
                if mode == 1 || mode == 2 {
                    ui.add_space(6.0);
                    let tint = doc.background.tint();
                    let [r, g, b, a] = LinearRgba {
                        r: tint[0],
                        g: tint[1],
                        b: tint[2],
                        a: tint[3],
                    }
                    .to_srgb_u8();
                    let mut srgba = [r, g, b, a];
                    ui.horizontal(|ui| {
                        ui.label("Tint");
                        if ui
                            .color_edit_button_srgba_unmultiplied(&mut srgba)
                            .changed()
                        {
                            let lin =
                                LinearRgba::from_srgb_u8(srgba[0], srgba[1], srgba[2], srgba[3]);
                            actions.set_canvas_bg_tint = Some([lin.r, lin.g, lin.b, lin.a]);
                        }
                    });
                }

                if mode == 2 {
                    ui.add_space(6.0);
                    if ui
                        .button("Load Texture Image…")
                        .on_hover_text(
                            "Import a seamless PNG/JPEG/WebP/BMP as the tiled background",
                        )
                        .clicked()
                    {
                        actions.open_canvas_bg_texture_dialog = true;
                    }
                    let mut tile_scale = doc.background.tile_scale();
                    if ui
                        .add(
                            egui::Slider::new(&mut tile_scale, 8.0..=2048.0)
                                .text("Tile Scale")
                                .custom_formatter(|v, _| format!("{v:.0}px")),
                        )
                        .changed()
                    {
                        actions.set_canvas_bg_tile_scale = Some(tile_scale);
                    }
                    let mut tooth = doc.background.paper_tooth();
                    if ui
                        .add(egui::Slider::new(&mut tooth, 0.0..=1.0).text("Paper Tooth"))
                        .changed()
                    {
                        actions.set_canvas_bg_paper_tooth = Some(tooth);
                    }
                    if let Some((_, w, h)) = doc.background.texture() {
                        ui.small(format!("Texture: {w}×{h} px"));
                    }
                }

                if mode == 0 {
                    ui.add_space(6.0);
                    ui.small("Checkerboard ignores tint, tile scale, and paper tooth.");
                }
            });
    });
    state.show_canvas_bg_window = open;
}

fn draw_shortcuts_window(ctx: &egui::Context, state: &mut StudioState) {
    let mut open = state.show_shortcuts_help;
    egui::Window::new(brand_rich("sloppaint Shortcuts", 15.0))
        .open(&mut open)
        .default_pos([340.0, 120.0])
        .resizable(false)
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            ui.monospace("Ctrl+Z / Ctrl+Y       Undo / Redo");
            ui.monospace("Ctrl+S / Ctrl+Shift+S Save / Save As (.slop)");
            ui.monospace("Ctrl+O                Open (.slop)");
            ui.monospace("Ctrl+C / Ctrl+X       Copy / Cut");
            ui.monospace("Ctrl+V / Ctrl+Shift+V Paste / Paste in Place");
            ui.monospace("Ctrl+A / Ctrl+D       Select All / Deselect");
            ui.monospace("Space + Drag          Pan Canvas");
            ui.monospace("Mouse Wheel / Pinch   Zoom Canvas");
            ui.monospace("[ / ]                 Decrease / Increase Size");
            ui.monospace("T                    Text Tool (click canvas to place)");
            ui.monospace("Enter / Shift+Enter  Apply Text / New Line (text editing)");
            ui.monospace("Ctrl+T               Transform Tool");
            ui.monospace("Drag & Drop           .abr .sut .brush .psd");
        });
    state.show_shortcuts_help = open;
}

// ── Animation Timeline Bottom Bar ────────────────────────────────────────────────────────────────

fn draw_timeline_bar(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    _doc: &mut Document,
    timeline: &mut Timeline,
    actions: &mut UiActions,
) {
    let screen = ui.ctx().content_rect();
    let narrow = screen.width() < 760.0;
    let frame = egui::Frame::new()
        .fill(BG_CARD)
        .stroke(egui::Stroke::new(1.0, BORDER_CARD))
        .inner_margin(if narrow {
            egui::Margin::symmetric(6, 4)
        } else {
            egui::Margin::symmetric(12, 8)
        });

    egui::Panel::bottom("sloppaint_timeline_bar")
        .frame(frame)
        .show(ui, |ui| {
            let max_h = if narrow {
                (screen.height() * 0.28).clamp(88.0, 170.0)
            } else {
                260.0
            };
            egui::ScrollArea::vertical()
                .id_salt("sloppaint_timeline_vertical_scroll")
                .max_height(max_h)
                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(brand_rich("Timeline", 14.0));
                        if ui.button("|<").on_hover_text("First Frame").clicked() {
                            actions.jump_anim_frame = Some(0);
                        }
                        if ui.button("<").on_hover_text("Previous Frame").clicked() {
                            actions.jump_anim_frame =
                                Some(timeline.playback.current_frame.saturating_sub(1));
                        }
                        let play_label = if timeline.playback.playing {
                            "Pause"
                        } else {
                            "Play"
                        };
                        if ui.button(play_label).clicked() {
                            actions.toggle_anim_play = true;
                        }
                        if ui.button("Stop").clicked() {
                            actions.stop_anim = true;
                        }
                        if ui.button(">").on_hover_text("Next Frame").clicked() {
                            let next = (timeline.playback.current_frame + 1)
                                .min(timeline.total_frames.saturating_sub(1));
                            actions.jump_anim_frame = Some(next);
                        }
                        ui.monospace(format!(
                            "F {}/{}",
                            timeline.playback.current_frame + 1,
                            timeline.total_frames
                        ));

                        ui.separator();
                        ui.label("FPS");
                        ui.add(
                            egui::DragValue::new(&mut timeline.fps)
                                .range(1.0..=60.0)
                                .speed(0.5),
                        );
                        for (mode, label) in [
                            (PlaybackLoopMode::Loop, "Loop"),
                            (PlaybackLoopMode::PingPong, "PingPong"),
                            (PlaybackLoopMode::Once, "Once"),
                        ] {
                            if ui
                                .selectable_label(timeline.playback.loop_mode == mode, label)
                                .clicked()
                            {
                                timeline.playback.loop_mode = mode;
                            }
                        }

                        ui.separator();
                        if ui
                            .toggle_value(&mut timeline.onion_skin.enabled, "Onion Skin")
                            .changed()
                        {
                            actions.sync_anim_frame = true;
                        }
                        ui.toggle_value(&mut state.show_onion_settings, "Onion Settings");
                    });

                    if state.show_onion_settings {
                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Past");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut timeline.onion_skin.prev_frames)
                                        .range(0..=8),
                                )
                                .changed()
                            {
                                actions.sync_anim_frame = true;
                            }
                            color_edit_linear(ui, &mut timeline.onion_skin.prev_tint);
                            ui.label("Future");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut timeline.onion_skin.next_frames)
                                        .range(0..=8),
                                )
                                .changed()
                            {
                                actions.sync_anim_frame = true;
                            }
                            color_edit_linear(ui, &mut timeline.onion_skin.next_tint);
                            if ui
                                .add(
                                    egui::Slider::new(
                                        &mut timeline.onion_skin.base_opacity,
                                        0.05..=1.0,
                                    )
                                    .text("Opacity"),
                                )
                                .changed()
                            {
                                actions.sync_anim_frame = true;
                            }
                            if ui
                                .add(
                                    egui::Slider::new(
                                        &mut timeline.onion_skin.tint_strength,
                                        0.0..=1.0,
                                    )
                                    .text("Tint"),
                                )
                                .changed()
                            {
                                actions.sync_anim_frame = true;
                            }
                            let mut kf_only =
                                timeline.onion_skin.step_mode == OnionStepMode::KeyframesOnly;
                            if ui.checkbox(&mut kf_only, "Keyframes Only").changed() {
                                timeline.onion_skin.step_mode = if kf_only {
                                    OnionStepMode::KeyframesOnly
                                } else {
                                    OnionStepMode::AllFrames
                                };
                                actions.sync_anim_frame = true;
                            }
                            if ui
                                .checkbox(&mut timeline.onion_skin.behind_current, "Behind")
                                .changed()
                            {
                                actions.sync_anim_frame = true;
                            }
                        });
                    }

                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("+ Keyframe").clicked() {
                            actions.add_anim_keyframe = true;
                        }
                        if ui.button("+ Hold").clicked() {
                            actions.adjust_anim_hold = 1;
                        }
                        if ui.button("- Hold").clicked() {
                            actions.adjust_anim_hold = -1;
                        }
                        if ui.button("+ Frame").clicked() {
                            actions.extend_anim_timeline = true;
                        }
                        if ui
                            .add_enabled(timeline.total_frames > 1, egui::Button::new("- Frame"))
                            .on_hover_text("Delete current frame")
                            .clicked()
                        {
                            actions.delete_anim_frame = true;
                        }
                        ui.separator();
                        egui::ScrollArea::horizontal()
                            .id_salt("sloppaint_timeline_frames")
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let cur = timeline.playback.current_frame;
                                    for f in 0..timeline.total_frames {
                                        let is_cur = f == cur;
                                        let is_kf = timeline.is_keyframe(f);
                                        let has_cel = !timeline.active_layer_ids_at(f).is_empty();
                                        let marker = if is_kf {
                                            "●"
                                        } else if has_cel {
                                            "─"
                                        } else {
                                            "·"
                                        };
                                        if ui
                                            .selectable_label(is_cur, format!("{}{marker}", f + 1))
                                            .clicked()
                                        {
                                            actions.jump_anim_frame = Some(f);
                                        }
                                    }
                                });
                            });
                    });
                });
        });
}

// ── Canvas Overlays ──────────────────────────────────────────────────────────────────────────────

fn draw_canvas_overlay(ctx: &egui::Context, overlay: &CanvasOverlay) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::unique("canvas_gizmo_overlay"),
    ));
    let ppp = ctx.pixels_per_point().max(0.5);
    let to_pt = |p: [f32; 2]| egui::pos2(p[0] / ppp, p[1] / ppp);

    if let Some(ref drop_label) = overlay.hovered_drop_label {
        let screen = ctx.content_rect();
        painter.rect_stroke(
            screen.shrink(8.0),
            12.0,
            egui::Stroke::new(3.0, ACCENT_VIOLET),
            egui::StrokeKind::Inside,
        );
        let banner = egui::Rect::from_center_size(screen.center(), egui::vec2(380.0, 58.0));
        painter.rect_filled(banner, 12.0, BG_CARD);
        painter.text(
            banner.center(),
            egui::Align2::CENTER_CENTER,
            format!("Drop to Import: {drop_label}"),
            egui::FontId::proportional(16.0),
            egui::Color32::WHITE,
        );
    }

    if let Some((min_s, max_s)) = overlay.selection_bounds_screen {
        let rect = egui::Rect::from_two_pos(to_pt(min_s), to_pt(max_s));
        painter.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.5, ACCENT_INDIGO),
            egui::StrokeKind::Outside,
        );
    }

    if let Some((a, b)) = overlay.select_rect_screen {
        let rect = egui::Rect::from_two_pos(to_pt(a), to_pt(b));
        if overlay.select_is_ellipse {
            let center = rect.center();
            let rx = (rect.width() * 0.5).max(1.0);
            let ry = (rect.height() * 0.5).max(1.0);
            let pts: Vec<egui::Pos2> = (0..=48)
                .map(|i| {
                    let ang = (i as f32 / 48.0) * TAU;
                    egui::pos2(center.x + rx * ang.cos(), center.y + ry * ang.sin())
                })
                .collect();
            painter.add(egui::Shape::line(
                pts,
                egui::Stroke::new(1.5, ACCENT_VIOLET),
            ));
        } else {
            painter.rect_stroke(
                rect,
                0.0,
                egui::Stroke::new(1.5, ACCENT_VIOLET),
                egui::StrokeKind::Outside,
            );
        }
    }

    if overlay.lasso_screen_pts.len() >= 2 {
        let pts: Vec<egui::Pos2> = overlay.lasso_screen_pts.iter().map(|&p| to_pt(p)).collect();
        painter.add(egui::Shape::line(
            pts,
            egui::Stroke::new(2.0, ACCENT_VIOLET),
        ));
    }

    if let Some(corners) = overlay.transform_corners_screen {
        let pts = vec![
            to_pt(corners[0]),
            to_pt(corners[1]),
            to_pt(corners[2]),
            to_pt(corners[3]),
        ];
        painter.add(egui::Shape::closed_line(
            pts,
            egui::Stroke::new(2.0, ACCENT_VIOLET),
        ));

        let top_mid = [
            (corners[0][0] + corners[1][0]) * 0.5,
            (corners[0][1] + corners[1][1]) * 0.5,
        ];
        if let Some(rot_h) = overlay.transform_rotate_handle_screen {
            let tm_pt = to_pt(top_mid);
            let rh_pt = to_pt(rot_h);
            painter.line_segment([tm_pt, rh_pt], egui::Stroke::new(1.8, ACCENT_VIOLET));
            painter.circle_filled(rh_pt, 6.0, egui::Color32::WHITE);
            painter.circle_stroke(rh_pt, 6.0, egui::Stroke::new(1.8, ACCENT_INDIGO));
        }

        let edge_mids = [
            top_mid,
            [
                (corners[1][0] + corners[2][0]) * 0.5,
                (corners[1][1] + corners[2][1]) * 0.5,
            ],
            [
                (corners[2][0] + corners[3][0]) * 0.5,
                (corners[2][1] + corners[3][1]) * 0.5,
            ],
            [
                (corners[3][0] + corners[0][0]) * 0.5,
                (corners[3][1] + corners[0][1]) * 0.5,
            ],
        ];
        for em in edge_mids {
            let p = to_pt(em);
            let handle = egui::Rect::from_center_size(p, egui::vec2(8.0, 8.0));
            painter.rect_filled(handle, 2.0, egui::Color32::WHITE);
            painter.rect_stroke(
                handle,
                2.0,
                egui::Stroke::new(1.5, ACCENT_VIOLET),
                egui::StrokeKind::Outside,
            );
        }

        for c in corners {
            let p = to_pt(c);
            let handle = egui::Rect::from_center_size(p, egui::vec2(10.5, 10.5));
            painter.rect_filled(handle, 2.5, egui::Color32::WHITE);
            painter.rect_stroke(
                handle,
                2.5,
                egui::Stroke::new(1.8, ACCENT_INDIGO),
                egui::StrokeKind::Outside,
            );
        }
    }

    if let Some(corners) = overlay.text_box_corners_screen {
        let pts: Vec<egui::Pos2> = corners.iter().map(|&c| to_pt(c)).collect();
        painter.add(egui::Shape::closed_line(
            pts,
            egui::Stroke::new(
                1.2,
                egui::Color32::from_rgba_unmultiplied(138, 108, 255, 140),
            ),
        ));
    }
    if let (Some(top), Some(bottom)) = (overlay.text_caret_screen, overlay.text_caret_bottom_screen)
    {
        // Blink at ~1.4 Hz so the caret reads as an insertion point.
        let blink_on = (ctx.input(|i| i.time) * 1.4).fract() < 0.55;
        if blink_on {
            painter.line_segment(
                [to_pt(top), to_pt(bottom)],
                egui::Stroke::new(2.0, ACCENT_VIOLET),
            );
        }
    }

    if overlay.show_brush_ring
        && let Some(pos) = overlay.cursor_screen_pos
    {
        let r = (overlay.brush_screen_radius / ppp).max(2.0);
        painter.circle_stroke(
            to_pt(pos),
            r,
            egui::Stroke::new(
                1.1,
                egui::Color32::from_rgba_unmultiplied(235, 240, 255, 165),
            ),
        );
    }

    for &(a, b, kind) in &overlay.guide_segments_screen {
        let color = match kind {
            GuideKind::Horizon => egui::Color32::from_rgba_unmultiplied(255, 200, 96, 175),
            GuideKind::VanishingRay(0) => egui::Color32::from_rgba_unmultiplied(120, 210, 255, 110),
            GuideKind::VanishingRay(1) => egui::Color32::from_rgba_unmultiplied(186, 134, 255, 110),
            GuideKind::VanishingRay(_) => egui::Color32::from_rgba_unmultiplied(255, 148, 210, 110),
            GuideKind::CurvilinearArc => egui::Color32::from_rgba_unmultiplied(130, 165, 255, 120),
            GuideKind::SymmetryAxis => egui::Color32::from_rgba_unmultiplied(90, 245, 180, 175),
        };
        painter.line_segment([to_pt(a), to_pt(b)], egui::Stroke::new(1.1, color));
    }

    for (idx, &vp) in overlay.vanishing_points_screen.iter().enumerate() {
        let p = to_pt(vp);
        painter.circle_stroke(p, 7.0, egui::Stroke::new(1.6, ACCENT_VIOLET));
        painter.text(
            egui::pos2(p.x + 10.0, p.y - 10.0),
            egui::Align2::LEFT_BOTTOM,
            format!("VP{}", idx + 1),
            egui::FontId::proportional(11.0),
            TEXT_PRIMARY,
        );
    }
}

fn draw_rulers_3d_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    mesh_3d: &mut Mesh3D,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let portrait_mobile = screen.width() < 600.0;
    let panel_w = (screen.width() - 16.0).clamp(220.0, 292.0);
    let max_h = (screen.height() * 0.54).clamp(180.0, 390.0);
    let mut open = state.show_rulers_3d_window;
    let mut win = egui::Window::new(brand_rich("Rulers & 3D Reference", 15.0))
        .open(&mut open)
        .default_width(panel_w)
        .max_width(panel_w)
        .resizable(false)
        .movable(true)
        .frame(glass_card_frame());
    win = if portrait_mobile {
        win.default_pos([((screen.width() - panel_w) * 0.5).max(8.0), 40.0])
    } else {
        win.default_pos([(screen.width() - panel_w - 20.0).clamp(12.0, 340.0), 90.0])
    };
    win.show(ctx, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("sloppaint_rulers_3d_scroll")
            .max_height(max_h)
            .scroll_source(egui::scroll_area::ScrollSource::ALL)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut state.rulers_3d_tab, 0, "Perspective & Sym");
                    ui.selectable_value(&mut state.rulers_3d_tab, 1, "3D Pose & Ref");
                });
                ui.separator();

                let [cw, ch] = state.document_size;
                let cw_f = cw as f32;
                let ch_f = ch as f32;

                if state.rulers_3d_tab == 0 {
                    ui.checkbox(&mut state.ruler.enabled, "Enable Perspective Ruler");
                    ui.horizontal_wrapped(|ui| {
                        for (mode, label) in [
                            (PerspectiveMode::None, "Off"),
                            (PerspectiveMode::OnePoint, "1-Pt"),
                            (PerspectiveMode::TwoPoint, "2-Pt"),
                            (PerspectiveMode::ThreePoint, "3-Pt"),
                            (PerspectiveMode::Curvilinear, "Curve"),
                        ] {
                            if ui
                                .selectable_label(state.ruler.mode == mode, label)
                                .clicked()
                            {
                                state.ruler.mode = mode;
                                if mode != PerspectiveMode::None {
                                    state.ruler.enabled = true;
                                }
                                state.ruler.ensure_vp_count(cw_f, ch_f);
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut state.ruler.snap_enabled, "Snap");
                        ui.add(
                            egui::Slider::new(&mut state.ruler.snap_strength, 0.0..=1.0)
                                .text("Strength"),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Horizon Y");
                        let prev_h = state.ruler.horizon_y;
                        if ui
                            .add(egui::DragValue::new(&mut state.ruler.horizon_y).speed(2.0))
                            .changed()
                        {
                            let dy = state.ruler.horizon_y - prev_h;
                            for (i, vp) in state.ruler.vanishing_points.iter_mut().enumerate() {
                                if i < 2 {
                                    vp[1] += dy;
                                }
                            }
                        }
                        ui.label("Tilt");
                        ui.add(
                            egui::DragValue::new(&mut state.ruler.horizon_tilt_deg)
                                .range(-45.0..=45.0)
                                .speed(0.5)
                                .suffix("°"),
                        );
                    });
                    let vp_count = match state.ruler.mode {
                        PerspectiveMode::None => 0,
                        PerspectiveMode::OnePoint => 1,
                        PerspectiveMode::TwoPoint => 2,
                        PerspectiveMode::ThreePoint | PerspectiveMode::Curvilinear => 3,
                    };
                    for idx in 0..vp_count.min(state.ruler.vanishing_points.len()) {
                        ui.horizontal(|ui| {
                            ui.label(format!("VP{}", idx + 1));
                            ui.add(
                                egui::DragValue::new(&mut state.ruler.vanishing_points[idx][0])
                                    .speed(4.0)
                                    .prefix("X:"),
                            );
                            ui.add(
                                egui::DragValue::new(&mut state.ruler.vanishing_points[idx][1])
                                    .speed(4.0)
                                    .prefix("Y:"),
                            );
                        });
                    }
                    ui.separator();
                    ui.label(egui::RichText::new("Symmetry Ruler").strong());
                    ui.horizontal_wrapped(|ui| {
                        for (sym, label) in [
                            (SymmetryMode::None, "Off"),
                            (SymmetryMode::MirrorHorizontal, "Mir X"),
                            (SymmetryMode::MirrorVertical, "Mir Y"),
                            (SymmetryMode::Quadrant, "Quad"),
                        ] {
                            if ui
                                .selectable_label(state.ruler.symmetry == sym, label)
                                .clicked()
                            {
                                state.ruler.symmetry = sym;
                            }
                        }
                        let radial_active =
                            matches!(state.ruler.symmetry, SymmetryMode::Radial { .. });
                        if ui.selectable_label(radial_active, "Radial").clicked() {
                            state.ruler.symmetry = SymmetryMode::Radial { spokes: 6 };
                        }
                    });
                    if let SymmetryMode::Radial { ref mut spokes } = state.ruler.symmetry {
                        ui.add(egui::Slider::new(spokes, 2..=16).text("Spokes"));
                    }
                    if ui.small_button("Center VPs & Symmetry on Canvas").clicked() {
                        state.ruler.horizon_y = ch_f * 0.5;
                        state.ruler.symmetry_center = [cw_f * 0.5, ch_f * 0.5];
                        state.ruler.reset_mode_defaults(cw_f, ch_f);
                    }
                } else {
                    ui.checkbox(&mut state.camera_3d.enabled, "Show 3D Reference Overlay");
                    ui.horizontal(|ui| {
                        if ui.small_button("Import .obj/.fbx").clicked() {
                            actions.open_model_3d_dialog = true;
                        }
                        if ui.small_button("Mannequin").clicked() {
                            actions.reset_mannequin_3d = true;
                        }
                        if ui.small_button("Reset Pose").clicked() {
                            actions.reset_pose_3d = true;
                        }
                        if ui.small_button("Action IK").clicked() {
                            actions.apply_action_ik_3d = true;
                        }
                    });
                    ui.label(
                        egui::RichText::new(format!("Model: {}", mesh_3d.name)).color(TEXT_MUTED),
                    );
                    ui.add(
                        egui::Slider::new(&mut state.camera_3d.opacity, 0.1..=1.0).text("Opacity"),
                    );
                    ui.add(
                        egui::Slider::new(&mut state.camera_3d.yaw_deg, -180.0..=180.0)
                            .text("Orbit Yaw"),
                    );
                    ui.add(
                        egui::Slider::new(&mut state.camera_3d.pitch_deg, -180.0..=180.0)
                            .text("Orbit Pitch"),
                    );
                    ui.add(
                        egui::Slider::new(&mut state.camera_3d.roll_deg, -180.0..=180.0)
                            .text("Orbit Roll"),
                    );
                    ui.add(
                        egui::Slider::new(&mut state.camera_3d.distance, 0.005..=5000.0)
                            .logarithmic(true)
                            .text("Distance"),
                    );
                    ui.add(
                        egui::Slider::new(&mut state.camera_3d.fov_y_deg, 3.0..=110.0)
                            .text("FOV °"),
                    );
                    ui.horizontal(|ui| {
                        ui.label("Pan");
                        ui.add(
                            egui::DragValue::new(&mut state.camera_3d.target[0])
                                .speed(0.05)
                                .prefix("X:"),
                        );
                        ui.add(
                            egui::DragValue::new(&mut state.camera_3d.target[1])
                                .speed(0.05)
                                .prefix("Y:"),
                        );
                        ui.add(
                            egui::DragValue::new(&mut state.camera_3d.target[2])
                                .speed(0.05)
                                .prefix("Z:"),
                        );
                    });

                    if !mesh_3d.skeleton.joints.is_empty() {
                        ui.separator();
                        let j_len = mesh_3d.skeleton.joints.len();
                        let j_idx = state.selected_joint_idx.min(j_len - 1);
                        state.selected_joint_idx = j_idx;
                        let j_name = mesh_3d.skeleton.joints[j_idx].name.clone();
                        egui::ComboBox::from_id_salt("sloppaint_joint_combo")
                            .width(210.0)
                            .selected_text(j_name)
                            .show_ui(ui, |ui| {
                                for (i, j) in mesh_3d.skeleton.joints.iter().enumerate() {
                                    ui.selectable_value(&mut state.selected_joint_idx, i, &j.name);
                                }
                            });
                        let joint = &mut mesh_3d.skeleton.joints[j_idx];
                        let mut dirty = false;
                        dirty |= ui
                            .add(
                                egui::Slider::new(&mut joint.pose_euler_deg.x, -160.0..=160.0)
                                    .text("Pitch X"),
                            )
                            .changed();
                        dirty |= ui
                            .add(
                                egui::Slider::new(&mut joint.pose_euler_deg.y, -160.0..=160.0)
                                    .text("Yaw Y"),
                            )
                            .changed();
                        dirty |= ui
                            .add(
                                egui::Slider::new(&mut joint.pose_euler_deg.z, -160.0..=160.0)
                                    .text("Roll Z"),
                            )
                            .changed();
                        if dirty {
                            actions.pose_3d_dirty = true;
                        }
                    }
                }
            });
    });
    state.show_rulers_3d_window = open;
}

fn draw_3d_submenu_contents(
    ui: &mut egui::Ui,
    state: &mut StudioState,
    mesh_3d: &mut Mesh3D,
    actions: &mut UiActions,
) {
    ui.set_min_width(250.0);
    egui::ScrollArea::vertical()
        .id_salt("sloppaint_3d_submenu_scroll")
        .max_height(460.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("3D Scene & Shading").strong().color(ACCENT_VIOLET));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .selectable_label(state.show_3d_scene_panel, "Pin Panel")
                        .on_hover_text("Toggle floating 3D Scene panel")
                        .clicked()
                    {
                        state.show_3d_scene_panel = !state.show_3d_scene_panel;
                    }
                });
            });
            ui.separator();

            // ── Light Direction ───────────────────────────────────────────────────────────────────
            ui.label(egui::RichText::new("Light Direction").strong());
            let mut l = Vec3::from_array(state.camera_3d.light_dir).normalize_or(Vec3::Y);
            let mut az_deg = l.x.atan2(l.z).to_degrees();
            let mut el_deg = l.y.clamp(-1.0, 1.0).asin().to_degrees();
            let mut light_changed = false;
            light_changed |= ui
                .add(egui::Slider::new(&mut az_deg, -180.0..=180.0).text("Azimuth °"))
                .changed();
            light_changed |= ui
                .add(egui::Slider::new(&mut el_deg, -89.0..=89.0).text("Elevation °"))
                .changed();
            if light_changed {
                let az = az_deg.to_radians();
                let el = el_deg.to_radians();
                let cos_e = el.cos();
                l = Vec3::new(cos_e * az.sin(), el.sin(), cos_e * az.cos()).normalize_or(Vec3::Y);
                state.camera_3d.light_dir = l.to_array();
            }
            ui.horizontal_wrapped(|ui| {
                for (label, dir) in [
                    ("Key", [0.45f32, 0.78, 0.42]),
                    ("Front", [0.0, 0.25, 0.97]),
                    ("Side", [0.95, 0.30, 0.10]),
                    ("Rim", [-0.35, 0.40, -0.85]),
                    ("Top", [0.0, 1.0, 0.05]),
                    ("Under", [0.15, -0.85, 0.50]),
                ] {
                    if ui.small_button(label).clicked() {
                        state.camera_3d.light_dir =
                            Vec3::from_array(dir).normalize_or(Vec3::Y).to_array();
                    }
                }
            });
            ui.separator();

            // ── Automatic Ambient Occlusion (AO) ──────────────────────────────────────────────────
            ui.label(egui::RichText::new("Ambient Occlusion (Auto AO)").strong());
            ui.checkbox(&mut state.auto_ao_on_load, "Auto-Calculate AO on Model Load")
                .on_hover_text("Automatically bake cavity/contact ambient occlusion whenever importing .obj/.fbx models");
            ui.add(
                egui::Slider::new(&mut state.camera_3d.ao_strength, 0.0..=1.0)
                    .text("AO Strength"),
            );
            ui.horizontal(|ui| {
                ui.label("Samples:");
                for (label, s) in [("Fast (12)", 12u32), ("Med (20)", 20u32), ("High (32)", 32u32)] {
                    ui.selectable_value(&mut state.ao_quality_samples, s, label);
                }
            });
            ui.horizontal(|ui| {
                if draw_gradient_button(ui, "Calculate AO", egui::vec2(106.0, 24.0), 6)
                    .on_hover_text("Run raycast hemisphere Auto AO across visible parts & current blendshapes")
                    .clicked()
                {
                    actions.compute_auto_ao = true;
                }
                let has_ao = !mesh_3d.vertex_ao.is_empty();
                if ui
                    .add_enabled(has_ao, egui::Button::new("Clear AO"))
                    .clicked()
                {
                    actions.clear_auto_ao = true;
                }
            });
            ui.separator();

            // ── Mesh Parts Visibility ─────────────────────────────────────────────────────────────
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("Parts ({})", mesh_3d.parts.len())).strong());
                if !mesh_3d.parts.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("None").clicked() {
                            for pt in &mut mesh_3d.parts {
                                pt.visible = false;
                            }
                            actions.mesh_3d_dirty = true;
                        }
                        if ui.small_button("All").clicked() {
                            for pt in &mut mesh_3d.parts {
                                pt.visible = true;
                            }
                            actions.mesh_3d_dirty = true;
                        }
                    });
                }
            });
            if mesh_3d.parts.is_empty() {
                ui.label(egui::RichText::new("No named parts in current mesh").small().color(TEXT_MUTED));
            } else {
                for pt in &mut mesh_3d.parts {
                    if ui.checkbox(&mut pt.visible, &pt.name).changed() {
                        actions.mesh_3d_dirty = true;
                    }
                }
            }
            ui.separator();

            // ── Blendshapes / Morph Targets ───────────────────────────────────────────────────────
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Blendshapes ({})", mesh_3d.blendshapes.len()))
                        .strong(),
                );
                if !mesh_3d.blendshapes.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Reset").clicked() {
                            for bs in &mut mesh_3d.blendshapes {
                                bs.weight = 0.0;
                            }
                            actions.mesh_3d_dirty = true;
                        }
                    });
                }
            });
            if mesh_3d.blendshapes.is_empty() {
                ui.label(
                    egui::RichText::new("No morph targets / blendshapes in mesh")
                        .small()
                        .color(TEXT_MUTED),
                );
            } else {
                for bs in &mut mesh_3d.blendshapes {
                    if ui
                        .add(egui::Slider::new(&mut bs.weight, 0.0..=1.0).text(&bs.name))
                        .changed()
                    {
                        actions.mesh_3d_dirty = true;
                    }
                }
            }
        });
}

fn draw_3d_scene_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    mesh_3d: &mut Mesh3D,
    actions: &mut UiActions,
) {
    let mut open = state.show_3d_scene_panel;
    egui::Window::new(brand_rich("3D Parts, Blendshapes & AO", 15.0))
        .open(&mut open)
        .default_width(276.0)
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            draw_3d_submenu_contents(ui, state, mesh_3d, actions);
        });
    state.show_3d_scene_panel = open;
}

fn draw_mobile_compact_chrome(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    state: &mut StudioState,
    doc: &mut Document,
    selection: &SelectionMask,
    overlay: &CanvasOverlay,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let is_portrait = screen.width() < 600.0;
    let bottom_frame = egui::Frame::new()
        .fill(BG_TOP_BAR)
        .stroke(egui::Stroke::new(1.0, BORDER_CARD))
        .inner_margin(egui::Margin::symmetric(6, 3));
    egui::Panel::bottom("sloppaint_mobile_bottom_bar")
        .frame(bottom_frame)
        .show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .id_salt("sloppaint_mobile_bottom_scroll")
                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let tool_btn_label = format!("{} v", short_tool_name(state.active_tool));
                        if ui
                            .selectable_label(state.mobile_drawer_tab == 4, tool_btn_label)
                            .on_hover_text("Open Tools & Tool Settings menu")
                            .clicked()
                        {
                            state.mobile_drawer_tab =
                                if state.mobile_drawer_tab == 4 { 0 } else { 4 };
                        }
                        if ui
                            .selectable_label(state.mobile_drawer_tab == 3, "Brush v")
                            .on_hover_text("Open Brushes & Grain settings menu")
                            .clicked()
                        {
                            state.mobile_drawer_tab =
                                if state.mobile_drawer_tab == 3 { 0 } else { 3 };
                        }
                        ui.separator();
                        match state.active_tool {
                            ToolKind::Brush | ToolKind::LassoFill | ToolKind::Eyedropper => {
                                ui.add(
                                    egui::DragValue::new(&mut state.brush.radius_px)
                                        .range(1.0..=128.0)
                                        .speed(0.5)
                                        .prefix("Sz:"),
                                );
                                ui.add(
                                    egui::DragValue::new(&mut state.brush.opacity)
                                        .range(0.02..=1.0)
                                        .speed(0.02)
                                        .prefix("Op:"),
                                );
                            }
                            _ => {
                                ui.add(
                                    egui::DragValue::new(&mut state.tool_params.radius_px)
                                        .range(2.0..=160.0)
                                        .speed(0.5)
                                        .prefix("Sz:"),
                                );
                                ui.add(
                                    egui::DragValue::new(&mut state.tool_params.strength)
                                        .range(0.05..=1.0)
                                        .speed(0.02)
                                        .prefix("St:"),
                                );
                            }
                        }
                        ui.separator();
                        for (tab, label) in [
                            (1u8, "Color"),
                            (6u8, "Palettes"),
                            (2u8, "Layers"),
                            (5u8, "More v"),
                        ] {
                            let active = state.mobile_drawer_tab == tab;
                            if ui.selectable_label(active, label).clicked() {
                                state.mobile_drawer_tab = if active { 0 } else { tab };
                            }
                        }
                    });
                });
        });

    let drawer_h = (screen.height() * 0.52).clamp(180.0, 340.0);
    let drawer_w = (screen.width() - 16.0).clamp(224.0, 316.0);
    let default_x = if is_portrait {
        ((screen.width() - drawer_w) * 0.5).max(8.0)
    } else {
        (screen.width() - drawer_w - 8.0).max(8.0)
    };
    let default_y = (screen.height() - drawer_h - 82.0).max(40.0);
    let default_pos = [default_x, default_y];

    match state.mobile_drawer_tab {
        1 => {
            let mut open = true;
            egui::Window::new(brand_rich("Color", 15.0))
                .open(&mut open)
                .default_pos(default_pos)
                .collapsible(false)
                .resizable(false)
                .movable(true)
                .default_width(drawer_w)
                .max_width(drawer_w)
                .max_height(drawer_h + 36.0)
                .frame(glass_card_frame())
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("mobile_color_drawer")
                        .max_height(drawer_h)
                        .scroll_source(egui::scroll_area::ScrollSource::ALL)
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            draw_color_card(ui, state, actions);
                        });
                });
            if !open {
                state.mobile_drawer_tab = 0;
            }
        }
        6 => {
            let mut open = true;
            egui::Window::new(brand_rich("Palettes", 15.0))
                .open(&mut open)
                .default_pos(default_pos)
                .collapsible(false)
                .resizable(false)
                .movable(true)
                .default_width(drawer_w)
                .max_width(drawer_w)
                .max_height(drawer_h + 36.0)
                .frame(glass_card_frame())
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("mobile_palettes_drawer")
                        .max_height(drawer_h)
                        .scroll_source(egui::scroll_area::ScrollSource::ALL)
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            draw_palettes_contents(ui, state, true, actions);
                        });
                });
            if !open {
                state.mobile_drawer_tab = 0;
            }
        }
        2 => {
            let mut open = true;
            egui::Window::new(brand_rich("Layers", 15.0))
                .open(&mut open)
                .default_pos(default_pos)
                .collapsible(false)
                .resizable(false)
                .movable(true)
                .default_width(drawer_w)
                .max_width(drawer_w)
                .max_height(drawer_h + 36.0)
                .frame(glass_card_frame())
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("mobile_layers_drawer")
                        .max_height(drawer_h)
                        .scroll_source(egui::scroll_area::ScrollSource::ALL)
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            draw_layers_card(ui, state, doc, actions);
                        });
                });
            if !open {
                state.mobile_drawer_tab = 0;
            }
        }
        3 => {
            let mut open = true;
            egui::Window::new(brand_rich("Brush Menu", 15.0))
                .open(&mut open)
                .default_pos(default_pos)
                .collapsible(false)
                .resizable(false)
                .movable(true)
                .default_width(drawer_w)
                .max_width(drawer_w)
                .max_height(drawer_h + 36.0)
                .frame(glass_card_frame())
                .show(ctx, |ui| {
                    let inner_w = (drawer_w - 22.0).max(198.0);
                    egui::ScrollArea::vertical()
                        .id_salt("mobile_brush_drawer")
                        .max_height(drawer_h)
                        .scroll_source(egui::scroll_area::ScrollSource::ALL)
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            draw_brush_editor_contents(ctx, ui, state, inner_w, actions);
                        });
                });
            if !open {
                state.mobile_drawer_tab = 0;
            }
        }
        4 => {
            let mut open = true;
            egui::Window::new(brand_rich("Tools Menu", 15.0))
                .open(&mut open)
                .default_pos(default_pos)
                .collapsible(false)
                .resizable(false)
                .movable(true)
                .default_width(drawer_w)
                .max_width(drawer_w)
                .max_height(drawer_h + 36.0)
                .frame(glass_card_frame())
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("mobile_tools_drawer")
                        .max_height(drawer_h)
                        .scroll_source(egui::scroll_area::ScrollSource::ALL)
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            draw_tools_hud_contents(ui, state, selection, overlay, true, actions);
                        });
                });
            if !open {
                state.mobile_drawer_tab = 0;
            }
        }
        5 => {
            let mut open = true;
            egui::Window::new(brand_rich("Studio Panels", 15.0))
                .open(&mut open)
                .default_pos(default_pos)
                .collapsible(false)
                .resizable(false)
                .movable(true)
                .default_width(drawer_w)
                .max_width(drawer_w)
                .max_height(drawer_h + 36.0)
                .frame(glass_card_frame())
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("mobile_more_drawer")
                        .max_height(drawer_h)
                        .scroll_source(egui::scroll_area::ScrollSource::ALL)
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .selectable_label(state.show_rulers_3d_window, "3D & Rulers")
                                    .clicked()
                                {
                                    state.show_rulers_3d_window = !state.show_rulers_3d_window;
                                    state.mobile_drawer_tab = 0;
                                }
                                if ui
                                    .selectable_label(state.show_reference_window, "Ref Image")
                                    .clicked()
                                {
                                    state.show_reference_window = !state.show_reference_window;
                                    state.mobile_drawer_tab = 0;
                                }
                                if ui
                                    .selectable_label(state.show_timeline_bar, "Timeline / Anim")
                                    .clicked()
                                {
                                    state.show_timeline_bar = !state.show_timeline_bar;
                                    state.mobile_drawer_tab = 0;
                                }
                                if ui
                                    .selectable_label(state.show_adjustments_window, "Adjustments")
                                    .clicked()
                                {
                                    state.show_adjustments_window = !state.show_adjustments_window;
                                    state.mobile_drawer_tab = 0;
                                }
                                if ui
                                    .selectable_label(state.show_profiler_hud, "Profiler")
                                    .clicked()
                                {
                                    state.show_profiler_hud = !state.show_profiler_hud;
                                    state.mobile_drawer_tab = 0;
                                }
                            });
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Import Image").clicked() {
                                    actions.open_canvas_image_dialog = true;
                                    state.mobile_drawer_tab = 0;
                                }
                                if ui.button("Load Ref").clicked() {
                                    actions.open_reference_image_dialog = true;
                                    state.mobile_drawer_tab = 0;
                                }
                            });
                            ui.separator();
                            ui.checkbox(&mut state.palm_rejection, "Palm Rejection (Stylus Only)");
                            ui.checkbox(&mut state.autosave_enabled, "Autosave");
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Fit Canvas").clicked() {
                                    actions.reset_view = true;
                                    state.mobile_drawer_tab = 0;
                                }
                                if ui.button("Dry Paint").clicked() {
                                    actions.dry_paint = true;
                                }
                                if ui.button("Shortcuts").clicked() {
                                    state.show_shortcuts_help = true;
                                    state.mobile_drawer_tab = 0;
                                }
                            });
                        });
                });
            if !open {
                state.mobile_drawer_tab = 0;
            }
        }
        _ => {}
    }
}

fn draw_reference_image_window(
    ctx: &egui::Context,
    state: &mut StudioState,
    actions: &mut UiActions,
) {
    let screen = ctx.content_rect();
    let win_w = (screen.width() - 24.0).clamp(220.0, 320.0);
    let max_h = (screen.height() * 0.52).clamp(180.0, 420.0);
    let compact_layout = state
        .mobile_compact_ui
        .unwrap_or_else(|| screen.width() < 900.0);
    let def_x = if compact_layout {
        ((screen.width() - win_w) * 0.5).max(8.0)
    } else {
        72.0
    };
    let mut open = state.show_reference_window;
    let mut clear_ref = false;

    egui::Window::new(brand_rich("Reference Image", 15.0))
        .open(&mut open)
        .default_pos([def_x, 58.0])
        .default_width(win_w)
        .max_width(screen.width().max(260.0))
        .resizable(true)
        .movable(true)
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.small_button("Load...").clicked() {
                    actions.open_reference_image_dialog = true;
                }
                if state.reference_image.is_some() {
                    if ui
                        .small_button("To Canvas")
                        .on_hover_text("Copy reference image onto a new raster layer")
                        .clicked()
                    {
                        actions.reference_to_canvas = true;
                    }
                    if ui.small_button("Clear").clicked() {
                        clear_ref = true;
                    }
                }
            });

            if let Some(ref_img) = &mut state.reference_image {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::Slider::new(&mut ref_img.zoom, 0.2..=4.0)
                            .logarithmic(true)
                            .text("Zoom"),
                    );
                    ui.checkbox(&mut ref_img.grayscale, "Gray");
                    ui.checkbox(&mut ref_img.flip_h, "Flip H");
                });
                ui.small(
                    egui::RichText::new(format!(
                        "{} ({}x{}) • tap image to eyedrop",
                        ref_img.name, ref_img.width, ref_img.height
                    ))
                    .color(TEXT_MUTED),
                );
                ui.separator();

                let cache_id = egui::Id::unique("sloppaint_ref_tex_cache");
                let max_dim = state.max_gpu_tex_dim.max(256) as usize;
                let cached: Option<(u64, bool, egui::TextureHandle)> =
                    ctx.data(|d| d.get_temp(cache_id));
                let handle = if ref_img.width as usize > max_dim
                    || ref_img.height as usize > max_dim
                {
                    None
                } else if let Some((ver, gray, h)) = cached
                    && ver == ref_img.version
                    && gray == ref_img.grayscale
                {
                    Some(h)
                } else {
                    let rgba_bytes: Vec<u8> = if ref_img.grayscale {
                        ref_img
                            .srgb_rgba
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .flat_map(|rgba| {
                                let y = ((0.299 * f32::from(rgba[0])
                                    + 0.587 * f32::from(rgba[1])
                                    + 0.114 * f32::from(rgba[2]))
                                    .round()
                                    .clamp(0.0, 255.0)) as u8;
                                [y, y, y, rgba[3]]
                            })
                            .collect()
                    } else {
                        ref_img.srgb_rgba.clone()
                    };
                    let color_img = egui::ColorImage::from_rgba_unmultiplied(
                        [ref_img.width as usize, ref_img.height as usize],
                        &rgba_bytes,
                    );
                    let new_h = ctx.load_texture(
                        format!("ref_panel_tex_{}_{}", ref_img.version, ref_img.grayscale),
                        color_img,
                        egui::TextureOptions::LINEAR,
                    );
                    ctx.data_mut(|d| {
                        d.insert_temp(cache_id, (ref_img.version, ref_img.grayscale, new_h.clone()))
                    });
                    Some(new_h)
                };

                let base_w = ui.available_width().clamp(160.0, win_w);
                let aspect = ref_img.height as f32 / (ref_img.width.max(1) as f32);
                let disp_size =
                    egui::vec2(base_w * ref_img.zoom, base_w * aspect * ref_img.zoom);
                egui::ScrollArea::both()
                    .id_salt("ref_image_scroll")
                    .max_height((max_h - 90.0).clamp(110.0, 340.0))
                    .scroll_source(egui::scroll_area::ScrollSource::ALL)
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .show(ui, |ui| {
                        let (rect, resp) = ui.allocate_exact_size(disp_size, egui::Sense::click());
                        if let Some(handle) = &handle
                            && ui.is_rect_visible(rect)
                        {
                            let uv = if ref_img.flip_h {
                                egui::Rect::from_min_max(
                                    egui::pos2(1.0, 0.0),
                                    egui::pos2(0.0, 1.0),
                                )
                            } else {
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                )
                            };
                            ui.painter().image(handle.id(), rect, uv, egui::Color32::WHITE);
                        } else if handle.is_none() {
                            ui.label("Image exceeds GPU texture size limit.");
                        }
                        if resp.clicked()
                            && let Some(pos) = resp.interact_pointer_pos()
                            && ref_img.width > 0
                            && ref_img.height > 0
                        {
                            let mut u = ((pos.x - rect.min.x) / rect.width().max(1.0)).clamp(0.0, 0.9999);
                            if ref_img.flip_h {
                                u = 1.0 - u;
                            }
                            let v = ((pos.y - rect.min.y) / rect.height().max(1.0)).clamp(0.0, 0.9999);
                            let px = (u * ref_img.width as f32) as usize;
                            let py = (v * ref_img.height as f32) as usize;
                            let idx = py.min(ref_img.height as usize - 1) * ref_img.width as usize
                                + px.min(ref_img.width as usize - 1);
                            if let Some(&lin) = ref_img.linear_pixels.get(idx) {
                                state.picker.primary = paint_pigment::LinearRgba {
                                    r: lin[0],
                                    g: lin[1],
                                    b: lin[2],
                                    a: 1.0,
                                };
                                state.picker.set_bridge_t(0.0);
                                state.status_message =
                                    Some("Picked color from Reference".to_string());
                            }
                        }
                    });
            } else {
                ui.add_space(6.0);
                ui.small(
                    egui::RichText::new(
                        "Load any PNG, JPEG, or WebP reference image to float alongside your canvas and eyedrop colors from it.",
                    )
                    .color(TEXT_MUTED),
                );
            }
        });

    if clear_ref {
        state.reference_image = None;
    }
    state.show_reference_window = open;
}

fn draw_file_browser_modal(ctx: &egui::Context, state: &mut StudioState, actions: &mut UiActions) {
    let Some(mut modal) = state.file_browser.take() else {
        return;
    };
    let screen = ctx.content_rect();
    let w = (screen.width() - 28.0).clamp(260.0, 520.0);
    let h = (screen.height() - 36.0).clamp(240.0, 440.0);

    let title = match modal.kind {
        DialogKind::OpenBrush => "Import Brush (.abr/.sut/.brush)",
        DialogKind::OpenBrushTipImage => "Custom Brush Tip Image (.png/.jpg/.webp/.bmp)",
        DialogKind::OpenBrushGrainImage => "Custom Brush Grain Image (.png/.jpg/.webp/.bmp)",
        DialogKind::PickBrushDir => "Select Procreate Brush Folder",
        DialogKind::OpenPsd => "Open PSD",
        DialogKind::SavePsd => "Save PSD",
        DialogKind::OpenAseprite => "Import Aseprite (.aseprite/.ase)",
        DialogKind::SavePng => "Export PNG",
        DialogKind::OpenSlop => "Open .slop Project",
        DialogKind::SaveSlop => "Save .slop Project",
        DialogKind::ExportLayersZip => "Export Layers (.zip)",
        DialogKind::OpenModel3d => "Import 3D Model (.obj/.fbx)",
        DialogKind::Open3dSlop => "Open .3dslop Texture Project",
        DialogKind::Save3dSlop => "Save .3dslop Texture Project",
        DialogKind::New3dSlopModel => "Pick .obj/.fbx Model for .3dslop",
        DialogKind::SaveGif => "Export 3D Turntable GIF",
        DialogKind::Save3dRenderPng => "Export 3D Render PNG",
        DialogKind::PickAnimDir => "Select Animation Folder",
        DialogKind::ImportCanvasImage => "Import Image Layer (.png/.jpg)",
        DialogKind::OpenReferenceImage => "Open Reference Image (.png/.jpg)",
        DialogKind::OpenCanvasBgTexture => "Canvas Background Texture (.png/.jpg/.webp/.bmp)",
        DialogKind::OpenFontFile => "Open Font (.ttf/.otf/.ttc/.otc)",
    };
    let is_save = matches!(
        modal.kind,
        DialogKind::SavePsd
            | DialogKind::SavePng
            | DialogKind::SaveSlop
            | DialogKind::Save3dSlop
            | DialogKind::SaveGif
            | DialogKind::Save3dRenderPng
            | DialogKind::ExportLayersZip
    );
    let is_dir_pick = matches!(
        modal.kind,
        DialogKind::PickBrushDir | DialogKind::PickAnimDir
    );

    let mut close_modal = false;
    let mut picked_path: Option<PathBuf> = None;

    egui::Window::new(brand_rich(title, 15.0))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size(egui::vec2(w, h))
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if let Some(app_dir) = crate::mobile_stubs::preferred_app_data_dir()
                    && ui.small_button("App Files").clicked()
                {
                    modal.dir = app_dir;
                }
                for (label, candidate) in [
                    ("Download", "/sdcard/Download"),
                    ("Docs", "/sdcard/Documents"),
                    ("Pics", "/sdcard/Pictures"),
                ] {
                    let p = PathBuf::from(candidate);
                    if p.is_dir() && ui.small_button(label).clicked() {
                        modal.dir = p;
                    }
                }
                if let Some(home) = std::env::var_os("HOME")
                    && ui.small_button("Home").clicked()
                {
                    modal.dir = PathBuf::from(home);
                }
                if let Some(parent) = modal.dir.parent().map(PathBuf::from)
                    && ui.small_button(".. Up").clicked()
                {
                    modal.dir = parent;
                }
            });
            ui.small(egui::RichText::new(modal.dir.display().to_string()).color(TEXT_MUTED));
            if let Some(err) = &modal.error {
                ui.small(egui::RichText::new(err).color(egui::Color32::from_rgb(245, 115, 115)));
            }
            ui.separator();

            let mut dirs = Vec::new();
            let mut files = Vec::new();
            match std::fs::read_dir(&modal.dir) {
                Ok(rd) => {
                    modal.error = None;
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if p.is_dir() {
                            dirs.push(p);
                        } else if !is_dir_pick && file_matches_dialog_kind(modal.kind, &p) {
                            files.push(p);
                        }
                    }
                    dirs.sort();
                    files.sort();
                }
                Err(err) => {
                    modal.error = Some(format!("Cannot read folder: {err}"));
                }
            }

            egui::ScrollArea::vertical()
                .id_salt("inapp_file_browser_scroll")
                .max_height((h - 140.0).max(110.0))
                .show(ui, |ui| {
                    for d in dirs {
                        let name = d.file_name().and_then(|s| s.to_str()).unwrap_or("folder");
                        if ui
                            .selectable_label(false, format!("[Dir] {name}"))
                            .clicked()
                        {
                            modal.dir = d;
                        }
                    }
                    for f in files {
                        let name = f.file_name().and_then(|s| s.to_str()).unwrap_or("file");
                        if ui.selectable_label(false, name).clicked() {
                            if is_save {
                                modal.filename = name.to_string();
                            } else {
                                picked_path = Some(f);
                            }
                        }
                    }
                });

            ui.separator();
            if is_save {
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(
                        egui::TextEdit::singleline(&mut modal.filename)
                            .desired_width((w - 150.0).max(100.0)),
                    );
                    if draw_gradient_button(ui, "Save", egui::vec2(64.0, 24.0), 6).clicked() {
                        let clean = modal.filename.trim();
                        if !clean.is_empty() {
                            picked_path = Some(modal.dir.join(clean));
                        }
                    }
                });
            }
            ui.horizontal(|ui| {
                if is_dir_pick
                    && draw_gradient_button(ui, "Select This Folder", egui::vec2(130.0, 24.0), 6)
                        .clicked()
                {
                    picked_path = Some(modal.dir.clone());
                }
                if ui.button("Cancel").clicked() {
                    close_modal = true;
                }
            });
        });

    if let Some(path) = picked_path {
        let p_str = path.display().to_string();
        match modal.kind {
            DialogKind::OpenBrush | DialogKind::PickBrushDir => {
                actions.import_brush = Some(p_str);
            }
            DialogKind::OpenBrushTipImage => actions.load_brush_tip_image = Some(p_str),
            DialogKind::OpenBrushGrainImage => actions.load_brush_grain_image = Some(p_str),
            DialogKind::OpenPsd => actions.load_psd = Some(p_str),
            DialogKind::SavePsd => actions.save_psd = Some(p_str),
            DialogKind::OpenAseprite => actions.load_aseprite = Some(p_str),
            DialogKind::SavePng => actions.save_png = Some(p_str),
            DialogKind::OpenSlop => actions.load_slop = Some(p_str),
            DialogKind::SaveSlop => actions.save_slop = Some(p_str),
            DialogKind::ExportLayersZip => actions.export_layers_zip = Some(p_str),
            DialogKind::OpenModel3d => {
                actions.load_model_3d = Some(p_str);
            }
            DialogKind::Open3dSlop => actions.load_3dslop = Some(p_str),
            DialogKind::Save3dSlop => actions.save_3dslop = Some(p_str),
            DialogKind::SaveGif => actions.save_gif = Some(p_str),
            DialogKind::Save3dRenderPng => actions.save_3d_render_png = Some(p_str),
            DialogKind::New3dSlopModel => {
                actions.load_3dslop = None;
                actions.save_3dslop = None;
                actions.load_model_3d = Some(p_str);
                state.studio_mode = StudioMode::TexturePaint3D;
            }
            DialogKind::PickAnimDir => state.anim_export_dir = p_str,
            DialogKind::ImportCanvasImage => actions.import_canvas_image = Some(p_str),
            DialogKind::OpenReferenceImage => actions.load_reference_image = Some(p_str),
            DialogKind::OpenCanvasBgTexture => actions.load_canvas_bg_texture = Some(p_str),
            DialogKind::OpenFontFile => actions.load_font_file = Some(p_str),
        }
        return;
    }

    if !close_modal {
        state.file_browser = Some(modal);
    }
}

fn file_matches_dialog_kind(kind: DialogKind, path: &std::path::Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    match kind {
        DialogKind::OpenBrush => {
            matches!(ext.as_deref(), Some("abr" | "sut" | "brush" | "brushset"))
        }
        DialogKind::OpenBrushTipImage | DialogKind::OpenBrushGrainImage => {
            matches!(
                ext.as_deref(),
                Some("png" | "jpg" | "jpeg" | "webp" | "bmp")
            )
        }
        DialogKind::OpenPsd | DialogKind::SavePsd => matches!(ext.as_deref(), Some("psd")),
        DialogKind::OpenAseprite => matches!(ext.as_deref(), Some("aseprite" | "ase" | "aesprite")),
        DialogKind::SavePng | DialogKind::Save3dRenderPng => matches!(ext.as_deref(), Some("png")),
        DialogKind::SaveGif => matches!(ext.as_deref(), Some("gif")),
        DialogKind::OpenSlop | DialogKind::SaveSlop => matches!(ext.as_deref(), Some("slop")),
        DialogKind::ExportLayersZip => matches!(ext.as_deref(), Some("zip")),
        DialogKind::OpenModel3d | DialogKind::New3dSlopModel => {
            matches!(ext.as_deref(), Some("obj" | "fbx"))
        }
        DialogKind::Open3dSlop | DialogKind::Save3dSlop => matches!(ext.as_deref(), Some("3dslop")),
        DialogKind::ImportCanvasImage | DialogKind::OpenReferenceImage => {
            matches!(ext.as_deref(), Some("png" | "jpg" | "jpeg"))
        }
        DialogKind::OpenCanvasBgTexture => {
            matches!(
                ext.as_deref(),
                Some("png" | "jpg" | "jpeg" | "webp" | "bmp")
            )
        }
        DialogKind::OpenFontFile => matches!(ext.as_deref(), Some("ttf" | "otf" | "ttc" | "otc")),
        DialogKind::PickBrushDir | DialogKind::PickAnimDir => false,
    }
}

fn draw_profiler_hud(ctx: &egui::Context, state: &mut StudioState, prof: &ProfilerSnapshot) {
    let screen = ctx.content_rect();
    let w = (screen.width() - 16.0).clamp(180.0, 224.0);
    let mut open = state.show_profiler_hud;
    egui::Window::new(brand_rich("Profiler", 15.0))
        .open(&mut open)
        .default_pos([12.0, 44.0])
        .default_width(w)
        .max_width(w)
        .resizable(false)
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            let fps_col = if prof.p95_frame_ms > 16.67 {
                egui::Color32::from_rgb(245, 110, 110)
            } else if prof.p95_frame_ms <= 8.33 && prof.p95_frame_ms > 0.0 {
                egui::Color32::from_rgb(100, 220, 155)
            } else {
                ACCENT_VIOLET
            };
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("{:.0} FPS", prof.fps))
                        .strong()
                        .size(15.0)
                        .color(fps_col),
                );
                ui.small(format!(
                    "avg {:.2} | p95 {:.2} | pk {:.2} ms",
                    prof.avg_frame_ms, prof.p95_frame_ms, prof.peak_frame_ms
                ));
            });
            ui.small(format!(
                "Frame {:.2} | UI {:.2} | Compose {:.2} | Dab {:.2} ms",
                prof.frame_ms, prof.ui_ms, prof.compose_ms, prof.dab_ms
            ));
            ui.small(format!(
                "GPU Tiles: {} (evict {}) ~{:.1} MB VRAM",
                prof.gpu_tile_count, prof.gpu_evicted_tiles, prof.approx_vram_mb
            ));
            ui.small(format!(
                "Undo: {} steps (~{:.1} MB RAM)",
                prof.undo_steps, prof.undo_bytes_mb
            ));

            let (rect, _) = ui.allocate_exact_size(egui::vec2(194.0, 34.0), egui::Sense::hover());
            if ui.is_rect_visible(rect) && !prof.history_ms.is_empty() {
                let p = ui.painter();
                p.rect_filled(rect, 4.0, BG_WELL);
                let max_ms = prof.peak_frame_ms.max(16.67);
                let bw = rect.width() / prof.history_ms.len().max(1) as f32;
                for (i, &ms) in prof.history_ms.iter().enumerate() {
                    let frac = (ms / max_ms).clamp(0.05, 1.0);
                    let h = frac * (rect.height() - 4.0);
                    let x0 = rect.min.x + (i as f32) * bw;
                    let col = if ms > 16.67 {
                        egui::Color32::from_rgb(245, 110, 110)
                    } else {
                        ACCENT_INDIGO
                    };
                    p.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(x0, rect.max.y - 2.0 - h),
                            egui::pos2((x0 + bw - 0.5).max(x0 + 1.0), rect.max.y - 2.0),
                        ),
                        1.0,
                        col,
                    );
                }
            }
        });
    state.show_profiler_hud = open;
}

// ── Startup Home Screen (Recent `.slop` Files + Brush Import Menu) ───────────────────────────────

/// Recent-project row: filename over a truncated path with a remove button.
/// The full path stays reachable via the hover tooltip on the path line.
/// Returns `(open_clicked, remove_clicked)`.
fn draw_recent_project_row(ui: &mut egui::Ui, row_w: f32, fname: &str, path: &str) -> (bool, bool) {
    let remove_w = 26.0;
    let (row_rect, row_resp) =
        ui.allocate_exact_size(egui::vec2(row_w, 44.0), egui::Sense::hover());
    if !ui.is_rect_visible(row_rect) {
        return (false, false);
    }
    {
        let p = ui.painter();
        p.rect_filled(
            row_rect,
            8.0,
            if row_resp.hovered() {
                HOVER_FILL
            } else {
                BG_CARD_ALT
            },
        );
        p.rect_stroke(
            row_rect,
            8.0,
            egui::Stroke::new(1.0, BORDER_CARD),
            egui::StrokeKind::Inside,
        );
    }

    let text_rect = egui::Rect::from_min_max(
        row_rect.left_top() + egui::vec2(10.0, 5.0),
        row_rect.right_bottom() - egui::vec2(remove_w + 6.0, 5.0),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(text_rect), |ui| {
        ui.vertical(|ui| {
            ui.set_width(text_rect.width());
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.label(
                egui::RichText::new(fname)
                    .strong()
                    .size(12.5)
                    .color(TEXT_PRIMARY),
            );
            ui.add(
                egui::Label::new(egui::RichText::new(path).size(10.5).color(TEXT_MUTED)).truncate(),
            )
            .on_hover_text(path);
        });
    });
    let open_resp = ui.interact(
        text_rect,
        ui.make_persistent_id(("sloppaint_recent_row", path)),
        egui::Sense::click(),
    );

    let rm_rect = egui::Rect::from_two_pos(
        egui::pos2(
            row_rect.right() - remove_w - 3.0,
            row_rect.center().y - 12.0,
        ),
        egui::pos2(row_rect.right() - 3.0, row_rect.center().y + 12.0),
    );
    let rm_resp = ui.interact(
        rm_rect,
        ui.make_persistent_id(("sloppaint_recent_remove", path)),
        egui::Sense::click(),
    );
    {
        let p = ui.painter();
        if rm_resp.hovered() {
            p.rect_filled(rm_rect, 6.0, HOVER_FILL);
        }
        let c = rm_rect.center();
        let glyph = if rm_resp.hovered() {
            egui::Color32::WHITE
        } else {
            TEXT_MUTED
        };
        let st = egui::Stroke::new(1.6, glyph);
        p.line_segment([c + egui::vec2(-4.0, -4.0), c + egui::vec2(4.0, 4.0)], st);
        p.line_segment([c + egui::vec2(4.0, -4.0), c + egui::vec2(-4.0, 4.0)], st);
    }

    (open_resp.clicked(), rm_resp.clicked())
}

fn draw_home_launcher(ctx: &egui::Context, state: &mut StudioState, actions: &mut UiActions) {
    let screen = ctx.content_rect();
    let is_narrow = screen.height() > screen.width() || screen.width() < 640.0;
    let max_w = if is_narrow {
        (screen.width() - 28.0).clamp(260.0, 500.0)
    } else {
        (screen.width() - 32.0).clamp(320.0, 780.0)
    };
    let max_h = (screen.height() - 36.0).clamp(280.0, 580.0);

    egui::Area::new(egui::Id::unique("sloppaint_home_backdrop"))
        .fixed_pos(screen.min)
        .order(egui::Order::Background)
        .show(ctx, |ui| {
            ui.painter().rect_filled(
                screen,
                0.0,
                egui::Color32::from_rgba_unmultiplied(12, 15, 28, 224),
            );
        });

    egui::Window::new("sloppaint — Home")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .default_width(max_w)
        .max_width(max_w)
        .max_height(max_h)
        .frame(glass_card_frame())
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(brand_rich("sloppaint", 24.0).color(BRAND_WORDMARK));
                let (star_r, _) =
                    ui.allocate_exact_size(egui::vec2(18.0, 22.0), egui::Sense::hover());
                draw_brand_star(ui.painter(), star_r.center(), 7.0, STAR_GOLD);
                if !is_narrow {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("Project Launcher & Brush Studio")
                            .size(13.0)
                            .color(TEXT_MUTED),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if draw_gradient_button(ui, "Enter Canvas", egui::vec2(108.0, 30.0), 8).clicked()
                    {
                        state.show_home_screen = false;
                    }
                });
            });
            ui.separator();

            let col_w = if is_narrow {
                (max_w - 28.0).max(240.0)
            } else {
                ((max_w - 42.0) * 0.5).max(260.0)
            };

            let draw_projects_col = |ui: &mut egui::Ui, state: &mut StudioState, actions: &mut UiActions| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut state.launcher_tab, 0, "2D Canvas (.slop)");
                    ui.selectable_value(&mut state.launcher_tab, 1, "3D Texture Paint (.3dslop)");
                });
                ui.separator();

                if state.launcher_tab == 1 {
                    ui.label(brand_rich("3D Texture Painting (.3dslop)", 14.0));
                    ui.small(
                        egui::RichText::new(
                            "Paint with all brushes, layers & Kubelka-Munk pigments directly onto an .obj/.fbx model.",
                        )
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.small("Texture:");
                        for sz in [512u32, 1024, 2048, 4096] {
                            let label = format!("{sz}px");
                            if ui.selectable_label(state.tex_paint_size_preset == sz, label).clicked() {
                                state.tex_paint_size_preset = sz;
                            }
                        }
                    });
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        if draw_gradient_button(ui, "New .3dslop (.obj/.fbx)...", egui::vec2(174.0, 28.0), 8)
                            .on_hover_text("Load an .obj or .fbx file into a new 3D texture paint workspace")
                            .clicked()
                        {
                            actions.new_3dslop_model_dialog = true;
                        }
                        if ui
                            .button("Load .3dslop...")
                            .on_hover_text("Open an existing .3dslop 3D texture paint file")
                            .clicked()
                        {
                            actions.open_3dslop_dialog = true;
                        }
                        if ui
                            .button("Demo Mannequin")
                            .on_hover_text("Start texture painting on the built-in 3D artist mannequin")
                            .clicked()
                        {
                            actions.new_3dslop_demo = true;
                        }
                    });
                    ui.separator();
                    ui.label(
                        brand_rich("Recent .3dslop Files", 13.0).color(TEXT_MUTED),
                    );
                    let mut remove_3d_idx: Option<usize> = None;
                    let mut open_3d_recent: Option<String> = None;
                    egui::ScrollArea::vertical()
                        .id_salt("home_recent_3dslop_scroll")
                        .max_height(240.0)
                        .show(ui, |ui| {
                            if state.recent_3dslop_files.is_empty() {
                                ui.small(
                                    egui::RichText::new(
                                        "No recent .3dslop projects yet.\nPick New .3dslop or Load .3dslop above to enter 3D texture paint mode.",
                                    )
                                    .color(TEXT_MUTED),
                                );
                            } else {
                                for (i, path_str) in state.recent_3dslop_files.iter().enumerate() {
                                    let fname = std::path::Path::new(path_str)
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or(path_str);
                                    let (opened, removed) = draw_recent_project_row(
                                        ui,
                                        (col_w - 34.0).max(140.0),
                                        fname,
                                        path_str,
                                    );
                                    if opened {
                                        open_3d_recent = Some(path_str.clone());
                                    }
                                    if removed {
                                        remove_3d_idx = Some(i);
                                    }
                                }
                            }
                        });
                    if let Some(p) = open_3d_recent {
                        actions.load_3dslop = Some(p);
                    }
                    if let Some(i) = remove_3d_idx
                        && i < state.recent_3dslop_files.len()
                    {
                        state.recent_3dslop_files.remove(i);
                        actions.recent_3dslop_changed = true;
                    }
                    return;
                }

                ui.label(brand_rich("New & Recent .slop Projects", 14.0));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (w, h, lbl) in [
                        (1920u32, 1080u32, "1080p"),
                        (2560, 1440, "1440p"),
                        (3000, 3000, "3K Sq"),
                        (4096, 4096, "4K Sq"),
                    ] {
                        let sel = state.home_preset_w == w && state.home_preset_h == h;
                        if ui.selectable_label(sel, lbl).clicked() {
                            state.home_preset_w = w;
                            state.home_preset_h = h;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut state.home_preset_w)
                            .range(64..=8192)
                            .prefix("W:"),
                    );
                    ui.add(
                        egui::DragValue::new(&mut state.home_preset_h)
                            .range(64..=8192)
                            .prefix("H:"),
                    );
                    if draw_gradient_button(ui, "New Canvas", egui::vec2(104.0, 28.0), 8).clicked() {
                        actions.new_canvas =
                            Some([state.home_preset_w.max(64), state.home_preset_h.max(64)]);
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Open .slop File...").clicked() {
                        actions.open_slop_dialog = true;
                    }
                    if ui.button("Open .psd File...").clicked() {
                        actions.open_psd_dialog = true;
                    }
                    if ui.button("Import .aseprite...").clicked() {
                        actions.open_aseprite_dialog = true;
                    }
                    if ui.button("Import Image...").clicked() {
                        actions.open_canvas_image_dialog = true;
                    }
                    if !state.autosave_path.is_empty()
                        && std::path::Path::new(&state.autosave_path).exists()
                        && ui
                            .button("Recover Autosave")
                            .on_hover_text(&state.autosave_path)
                            .clicked()
                    {
                        actions.load_slop = Some(state.autosave_path.clone());
                    }
                });

                ui.separator();
                ui.label(brand_rich("Recent .slop Files", 13.0).color(TEXT_MUTED));
                let mut remove_idx: Option<usize> = None;
                let mut open_recent: Option<String> = None;
                egui::ScrollArea::vertical()
                    .id_salt("home_recent_slop_scroll")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        if state.recent_slop_files.is_empty() {
                            ui.small(
                                egui::RichText::new(
                                    "No recent .slop projects yet.\nSave or open a .slop file and it will appear here.",
                                )
                                .color(TEXT_MUTED),
                            );
                        } else {
                            for (i, path_str) in state.recent_slop_files.iter().enumerate() {
                                let fname = std::path::Path::new(path_str)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or(path_str);
                                let (opened, removed) = draw_recent_project_row(
                                    ui,
                                    (col_w - 34.0).max(140.0),
                                    fname,
                                    path_str,
                                );
                                if opened {
                                    open_recent = Some(path_str.clone());
                                }
                                if removed {
                                    remove_idx = Some(i);
                                }
                            }
                        }
                    });
                if let Some(p) = open_recent {
                    actions.load_slop = Some(p);
                }
                if let Some(i) = remove_idx
                    && i < state.recent_slop_files.len()
                {
                    state.recent_slop_files.remove(i);
                    actions.recent_slop_changed = true;
                }
            };

            let draw_brushes_col = |ui: &mut egui::Ui, state: &mut StudioState, actions: &mut UiActions| {
                ui.label(brand_rich("Brush Import Menu", 14.0));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if draw_gradient_button(ui, "Import Brush File...", egui::vec2(142.0, 28.0), 8)
                        .on_hover_text("Import .abr, .sut, .brush, or .brushset")
                        .clicked()
                    {
                        actions.open_brush_dialog = true;
                    }
                    if ui
                        .button("Import Procreate Folder...")
                        .on_hover_text("Import extracted Procreate brush directory")
                        .clicked()
                    {
                        actions.open_brush_dir_dialog = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.brush_path)
                            .hint_text("Path to .abr / .sut / .brush...")
                            .desired_width((col_w - 78.0).max(110.0)),
                    );
                    if ui.button("Import").clicked() && !state.brush_path.trim().is_empty() {
                        actions.import_brush = Some(state.brush_path.clone());
                    }
                });
                ui.horizontal(|ui| {
                    if ui.small_button("Save Brush Library").clicked() {
                        actions.save_brush_settings = true;
                    }
                    if let Some(src) = state
                        .active_preset
                        .and_then(|i| state.preset_sources.get(i))
                        .and_then(|s| s.clone())
                        && ui.small_button("Delete Selected Pack").clicked()
                    {
                        actions.delete_brush_pack = Some(src);
                    }
                });

                ui.separator();
                ui.label(
                    brand_rich(format!("Loaded Brushes ({})", state.presets.len()), 13.0)
                        .color(TEXT_MUTED),
                );
                egui::ScrollArea::vertical()
                    .id_salt("home_brush_import_scroll")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for (idx, preset) in state.presets.iter().enumerate() {
                            let sel = state.active_preset == Some(idx);
                            let tag = match preset.dynamics.source_format {
                                BrushSourceFormat::Abr => "ABR",
                                BrushSourceFormat::Sut => "SUT",
                                BrushSourceFormat::Procreate => "PRO",
                            };
                            ui.horizontal(|ui| {
                                if ui
                                    .add_sized(
                                        [col_w - 42.0, 24.0],
                                        egui::Button::selectable(
                                            sel,
                                            format!("[{tag}] {}", preset.name),
                                        )
                                        .truncate(),
                                    )
                                    .clicked()
                                {
                                    actions.select_brush_preset = Some(idx);
                                }
                                if ui.small_button("x").on_hover_text("Delete brush").clicked() {
                                    actions.delete_brush_preset = Some(idx);
                                }
                            });
                        }
                    });
            };

            if is_narrow {
                egui::ScrollArea::vertical()
                    .id_salt("home_mobile_scroll")
                    .max_height((max_h - 68.0).max(160.0))
                    .scroll_source(egui::scroll_area::ScrollSource::ALL)
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .show(ui, |ui| {
                        draw_projects_col(ui, state, actions);
                        ui.separator();
                        draw_brushes_col(ui, state, actions);
                    });
            } else {
                ui.columns(2, |cols| {
                    draw_projects_col(&mut cols[0], state, actions);
                    draw_brushes_col(&mut cols[1], state, actions);
                });
            }

            if let Some(msg) = &state.status_message {
                ui.separator();
                // Errors keep the error treatment instead of the info accent.
                let col = if toast_is_error_message(msg) {
                    ERROR_TEXT
                } else {
                    ACCENT_INDIGO
                };
                ui.small(egui::RichText::new(msg).color(col));
            }
        });
}

// ── Color Conversion Utilities ───────────────────────────────────────────────────────────────────

fn all_blend_modes() -> [BlendMode; 19] {
    [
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
    ]
}

fn color_edit_linear(ui: &mut egui::Ui, color: &mut LinearRgba) {
    let [r, g, b, a] = color.to_srgb_u8();
    let mut srgba = [r, g, b, a];
    if ui
        .color_edit_button_srgba_unmultiplied(&mut srgba)
        .changed()
    {
        *color = LinearRgba::from_srgb_u8(srgba[0], srgba[1], srgba[2], srgba[3]);
    }
}

fn linear_to_srgb_f32(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_to_linear_f32(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.040_45 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_hsv(c: LinearRgba) -> [f32; 3] {
    let r = linear_to_srgb_f32(c.r);
    let g = linear_to_srgb_f32(c.g);
    let b = linear_to_srgb_f32(c.b);
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let delta = max_c - min_c;
    let h = if delta <= 1e-6 {
        0.0
    } else if (max_c - r).abs() <= 1e-6 {
        ((g - b) / delta).rem_euclid(6.0) / 6.0
    } else if (max_c - g).abs() <= 1e-6 {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };
    let s = if max_c <= 1e-6 { 0.0 } else { delta / max_c };
    [h, s, max_c]
}

fn hsv_to_srgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h.rem_euclid(1.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let i = (h * 6.0).floor() as i32;
    let f = h * 6.0 - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match i.rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

fn hsv_to_linear(h: f32, s: f32, v: f32) -> LinearRgba {
    let [sr, sg, sb] = hsv_to_srgb(h, s, v);
    LinearRgba {
        r: srgb_to_linear_f32(sr),
        g: srgb_to_linear_f32(sg),
        b: srgb_to_linear_f32(sb),
        a: 1.0,
    }
}

fn hsv_to_color32(h: f32, s: f32, v: f32) -> egui::Color32 {
    let [sr, sg, sb] = hsv_to_srgb(h, s, v);
    egui::Color32::from_rgb(
        (sr * 255.0).round().clamp(0.0, 255.0) as u8,
        (sg * 255.0).round().clamp(0.0, 255.0) as u8,
        (sb * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_font_is_registered_in_shared_context() {
        let ctx = crate::sloppaint_egui_context();
        let ok = ctx.fonts(|f| {
            let defs = f.definitions();
            defs.font_data.contains_key(BRAND_FONT_NAME)
                && defs
                    .families
                    .contains_key(&egui::FontFamily::Name(BRAND_FONT_NAME.into()))
        });
        assert!(
            ok,
            "the bundled MangoFill brand font must be registered as a named family"
        );
    }

    #[test]
    fn delete_brush_preset_and_pack_updates_selection_cleanly() {
        let mut state = StudioState::default();
        assert!(state.show_tools_hud && state.show_brush_editor);
        let starter_count = state.presets.len();
        let mut imported = state.presets[0].clone();
        imported.name = "Pack Brush A".to_string();
        state.presets.push(imported.clone());
        state
            .preset_sources
            .push(Some("/tmp/test_pack.abr".to_string()));
        imported.name = "Pack Brush B".to_string();
        state.presets.push(imported);
        state
            .preset_sources
            .push(Some("/tmp/test_pack.abr".to_string()));
        state.active_preset = Some(starter_count + 1);

        let (name, next) = state.remove_brush_preset(starter_count).unwrap();
        assert_eq!(name, "Pack Brush A");
        assert_eq!(next, Some(starter_count));

        let (removed, next_after_pack) = state.remove_brush_pack("/tmp/test_pack.abr");
        assert_eq!(removed, 1);
        assert_eq!(next_after_pack, Some(0));
        assert_eq!(state.presets.len(), starter_count);
    }

    #[test]
    fn hsv_linear_round_trip_preserves_primary_colors() {
        let blue = LinearRgba::from_srgb_u8(24, 72, 224, 255);
        let [h, s, v] = linear_to_hsv(blue);
        let back = hsv_to_linear(h, s, v);
        assert!((back.r - blue.r).abs() < 1e-4);
        assert!((back.g - blue.g).abs() < 1e-4);
        assert!((back.b - blue.b).abs() < 1e-4);
    }

    #[test]
    fn sync_and_duplicate_brush_preset_retains_settings_across_tools() {
        let mut state = StudioState::default();
        state.brush.radius_px = 48.0;
        state.brush_dynamics.stabilization = 0.85;
        state.sync_active_brush_preset();

        // Simulate switching tools cleanly and restoring preset #0.
        state.active_tool = ToolKind::Eraser;
        state.active_tool = ToolKind::Brush;
        assert!((state.presets[0].params.radius_px - 48.0).abs() < 1e-5);
        assert!((state.presets[0].dynamics.stabilization - 0.85).abs() < 1e-5);

        let copy_idx = state.duplicate_active_brush_preset().unwrap();
        assert_eq!(state.active_preset, Some(copy_idx));
        assert!((state.presets[copy_idx].params.radius_px - 48.0).abs() < 1e-5);
        assert!(state.presets[copy_idx].name.ends_with("Copy"));
    }

    #[test]
    fn home_screen_starts_open_and_deduplicates_recent_slop_files() {
        let mut state = StudioState::default();
        assert!(state.show_home_screen);
        state.record_recent_slop("/art/one.slop");
        state.record_recent_slop("/art/two.slop");
        state.record_recent_slop("/art/one.slop");
        assert_eq!(
            state.recent_slop_files,
            vec!["/art/one.slop".to_string(), "/art/two.slop".to_string()]
        );
        assert!(state.autosave_enabled);
        assert_eq!(state.autosave_interval_secs, 120);
    }

    #[test]
    fn short_tool_names_cover_all_tools() {
        for tool in [
            ToolKind::Brush,
            ToolKind::Eraser,
            ToolKind::Smudge,
            ToolKind::Blur,
            ToolKind::Liquify,
            ToolKind::LassoFill,
            ToolKind::Eyedropper,
            ToolKind::BucketFill,
            ToolKind::Select,
            ToolKind::Transform,
            ToolKind::Text,
        ] {
            assert!(!short_tool_name(tool).is_empty());
        }
    }

    #[test]
    fn palette_grab_replace_cap_and_double_tap_gradient_work() {
        let mut state = StudioState::default();
        let new_idx = state.create_new_palette();
        assert_eq!(state.active_palette, new_idx);
        assert_eq!(state.palettes[new_idx].colors.len(), 2);

        // Set primary to red, secondary to blue, and test short-press grab + cap at 40.
        state.edit_secondary_swatch = false;
        state.picker.primary = LinearRgba::from_srgb_u8(255, 0, 0, 255);
        state.picker.set_bridge_t(0.0);
        assert!(state.replace_palette_slot(0));
        state.picker.primary = LinearRgba::from_srgb_u8(0, 0, 255, 255);
        state.picker.set_bridge_t(0.0);
        for _ in 0..50 {
            let _ = state.add_active_color_to_palette();
        }
        assert_eq!(state.palettes[new_idx].colors.len(), MAX_PALETTE_COLORS);
        assert!(state.add_active_color_to_palette().is_none());

        // Double tap slot 0 then slot 4 -> blends slots 1..=3 smoothly from red to blue.
        assert_eq!(state.double_tap_palette_slot(0), None);
        assert_eq!(state.double_tap_palette_slot(4), Some((0, 4)));
        let mid = state.palettes[new_idx].colors[2];
        assert_ne!(mid, [0, 0, 255, 255]);
        assert!(mid[0] > 20 && mid[2] > 20);

        // Grab slot 2 back into picker.
        let grabbed = state.grab_palette_slot(2).unwrap();
        assert_eq!(grabbed, mid);
        assert_eq!(state.picker.picked_color().to_srgb_u8(), mid);

        // Persistence round-trip preserves names and up to 40 colors safely.
        let encoded = encode_palettes_file(&state.palettes);
        let decoded = decode_palettes_file(&encoded);
        assert_eq!(decoded.len(), state.palettes.len());
        assert_eq!(decoded[new_idx].colors.len(), MAX_PALETTE_COLORS);
        assert_eq!(decoded[new_idx].colors[0], [255, 0, 0, 255]);
        assert_eq!(decoded[new_idx].colors[2], mid);
    }

    #[test]
    fn non_mobile_portrait_detection_respects_orientation_and_compact_flag() {
        assert!(is_non_mobile_portrait(720.0, 1280.0, false));
        assert!(!is_non_mobile_portrait(1280.0, 720.0, false));
        assert!(!is_non_mobile_portrait(720.0, 1280.0, true));
    }

    #[test]
    fn workspace_layout_round_trip_and_toast_error_detection_work() {
        let src = StudioState {
            show_tools_hud: false,
            show_timeline_bar: false,
            show_reference_window: true,
            palm_rejection: true,
            autosave_enabled: false,
            autosave_interval_secs: 240,
            color_panel_tab: 1,
            color_panel_mode: RightPanelMode::Floating,
            layers_panel_mode: RightPanelMode::Collapsed,
            mobile_compact_ui: Some(false),
            ..Default::default()
        };

        let encoded = encode_workspace_layout(&src);
        let mut dst = StudioState::default();
        apply_workspace_layout(&mut dst, &encoded);

        assert!(!dst.show_tools_hud);
        assert!(!dst.show_timeline_bar);
        assert!(dst.show_reference_window);
        assert!(dst.palm_rejection);
        assert!(!dst.autosave_enabled);
        assert_eq!(dst.autosave_interval_secs, 240);
        assert_eq!(dst.color_panel_tab, 1);
        assert_eq!(dst.color_panel_mode, RightPanelMode::Floating);
        assert_eq!(dst.layers_panel_mode, RightPanelMode::Collapsed);
        assert_eq!(dst.mobile_compact_ui, Some(false));

        // Corrupt values fall back cleanly without panicking.
        apply_workspace_layout(
            &mut dst,
            "autosave_interval_secs=abc\ncolor_panel_mode=bogus\nlayers_panel_mode=nope\nunknown_key=123\n",
        );
        assert_eq!(dst.autosave_interval_secs, 240);
        assert_eq!(dst.color_panel_mode, RightPanelMode::Floating);
        assert_eq!(dst.layers_panel_mode, RightPanelMode::Collapsed);

        assert!(toast_is_error_message(
            "PSD import error: malformed signature"
        ));
        assert!(toast_is_error_message(
            "Cannot read folder: permission denied"
        ));
        assert!(!toast_is_error_message(
            "Saved project.slop to Android storage"
        ));
    }

    #[test]
    fn brush_preview_renders_differently_when_settings_change() {
        let base_state = StudioState::default();
        let base_img = render_brush_stroke_preview_rgba(&base_state, 160, 54);
        let base_hash = brush_preview_hash(&base_state, 160, 54);

        let mut spaced_state = StudioState::default();
        spaced_state.brush.spacing_ratio = 1.4;
        assert_ne!(brush_preview_hash(&spaced_state, 160, 54), base_hash);
        assert_ne!(
            render_brush_stroke_preview_rgba(&spaced_state, 160, 54),
            base_img
        );

        let mut scattered_state = StudioState::default();
        scattered_state.brush_dynamics.scatter = 1.2;
        scattered_state.brush_dynamics.size_jitter = 0.7;
        assert_ne!(brush_preview_hash(&scattered_state, 160, 54), base_hash);
        assert_ne!(
            render_brush_stroke_preview_rgba(&scattered_state, 160, 54),
            base_img
        );

        let mut shaped_state = StudioState::default();
        shaped_state.brush_dynamics.roundness = 0.25;
        shaped_state.brush_dynamics.angle_deg = 45.0;
        assert_ne!(
            render_brush_tip_preview_rgba(&shaped_state, 54, 54),
            render_brush_tip_preview_rgba(&base_state, 54, 54)
        );
    }

    #[test]
    fn layer_drop_zone_classification_splits_above_group_and_below() {
        let r = egui::Rect::from_min_size(egui::pos2(0.0, 100.0), egui::vec2(200.0, 40.0));
        let tid = LayerId(7);
        assert_eq!(
            classify_layer_drop_zone(r, 104.0, tid),
            LayerDropZone::Above(tid)
        );
        assert_eq!(
            classify_layer_drop_zone(r, 120.0, tid),
            LayerDropZone::GroupOnto(tid)
        );
        assert_eq!(
            classify_layer_drop_zone(r, 136.0, tid),
            LayerDropZone::Below(tid)
        );
    }

    #[test]
    fn palette_context_menu_actions_insert_move_sort_and_dedup_work() {
        let mut s = StudioState {
            palettes: vec![ColorPalette {
                name: "Deck".to_string(),
                colors: vec![
                    [255, 255, 255, 255],
                    [255, 0, 0, 255],
                    [255, 0, 0, 255],
                    [10, 10, 10, 255],
                ],
            }],
            active_palette: 0,
            ..Default::default()
        };

        // Deduplicate preserves first-seen order and drops exact repeats.
        assert_eq!(s.deduplicate_active_palette(), 1);
        assert_eq!(s.palettes[0].colors.len(), 3);

        // Sort by luma puts darkest first and white last.
        assert!(s.sort_active_palette(true));
        assert_eq!(s.palettes[0].colors[0], [10, 10, 10, 255]);
        assert_eq!(s.palettes[0].colors[2], [255, 255, 255, 255]);

        // Duplicate & move swatch cleanly.
        assert_eq!(s.duplicate_palette_slot(0), Some(1));
        assert_eq!(s.palettes[0].colors[1], [10, 10, 10, 255]);
        assert_eq!(s.move_palette_slot(2, 1), Some(3));
        assert_eq!(s.palettes[0].colors[3], [255, 0, 0, 255]);

        // Insert active picker color explicitly into Secondary grab test.
        s.picker.primary = LinearRgba::from_srgb_u8(0, 180, 90, 255);
        s.picker.set_bridge_t(0.0);
        assert!(s.insert_palette_slot(0));
        assert_eq!(s.palettes[0].colors[0], [0, 180, 90, 255]);
        assert_eq!(s.grab_palette_slot_as(0, true), Some([0, 180, 90, 255]));
        assert_eq!(s.picker.secondary.to_srgb_u8(), [0, 180, 90, 255]);
    }

    #[test]
    fn text_tool_selection_requests_session_start() {
        let mut state = StudioState::default();
        let overlay = CanvasOverlay::default();
        let mut actions = UiActions::default();
        select_tool_with_transform_commit(&mut state, ToolKind::Text, &overlay, &mut actions);
        assert_eq!(state.active_tool, ToolKind::Text);
        assert!(actions.begin_text_session);
        assert!(!actions.begin_transform);
        assert!(!actions.commit_transform);
    }

    #[test]
    fn font_dialog_matches_font_extensions() {
        use std::path::Path;
        assert!(file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.ttf")
        ));
        assert!(file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.otf")
        ));
        assert!(file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("FONT.TTC")
        ));
        assert!(!file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.png")
        ));
        assert!(!file_matches_dialog_kind(
            DialogKind::OpenFontFile,
            Path::new("font.woff")
        ));
    }

    #[test]
    fn non_compact_right_panels_render_across_all_dock_modes() {
        let ctx = crate::sloppaint_egui_context();
        let modes = [
            RightPanelMode::Docked,
            RightPanelMode::Floating,
            RightPanelMode::Collapsed,
        ];
        for color_mode in modes {
            for layers_mode in modes {
                for color_tab in [0u8, 1u8] {
                    let mut state = StudioState {
                        show_home_screen: false,
                        mobile_compact_ui: Some(false),
                        color_panel_tab: color_tab,
                        color_panel_mode: color_mode,
                        layers_panel_mode: layers_mode,
                        ..Default::default()
                    };
                    let mut doc = Document::new(64, 64).unwrap();
                    let mut timeline = Timeline::new(2, 12.0).unwrap();
                    let mut mesh_3d = rulers_3d::builtin_mannequin();
                    let selection = SelectionMask::default();
                    let overlay = CanvasOverlay::default();
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1280.0, 800.0),
                        )),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(raw, |ui| {
                        let _ = draw_studio_ui(
                            ui,
                            &mut state,
                            &mut doc,
                            &mut timeline,
                            &mut mesh_3d,
                            &selection,
                            &overlay,
                        );
                    });
                    assert!(
                        !out.shapes.is_empty(),
                        "expected rendered shapes for ({color_mode:?}, {layers_mode:?}, tab={color_tab})"
                    );
                    out.textures_delta.clear();
                }
            }
        }
    }
}
