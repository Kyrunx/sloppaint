//! Partitioned studio UI/editor state with explicit ownership & sync direction:
//! - [`ViewChrome`]: UI-owned toggles, tab indices, modal/menu states, dock placement.
//! - [`PaletteState`]: UI-owned color swatch decks and swatch selection/gradient state.
//! - [`DocumentReadback`]: renderer-owned snapshot (document size, paths, text spec, active
//!   editing status, active tool, recent files, and [`ToastChannel`]) exposed read-only to UI.
//! - [`ImeTracker`]: atomic edge-triggered IME enablement tracker synchronized across
//!   both input handling and render-time UI action commits.

use anim_timeline::SpriteSheetConfig;
use brush_io::{BrushDynamics, BrushSourceFormat, ImportedBrush, TipBitmap};
use layer_psd::{BlendMode, LayerId, ValueCorrection};
use paint_core::wet_paint::BrushPresetParams;
use paint_pigment::{BetweenColorPicker, DefaultColorMixer, LinearRgba};
use rulers_3d::{Camera3D, GuideKind, PerspectiveRuler};
use std::collections::HashSet;
use std::path::PathBuf;
use tools_engine::{SelectionOptions, TextAlign, TextBoxSpec, ToolKind, ToolParams};

use crate::native_dialog::{DialogKind, DialogMode};
use crate::profiling::ProfilerSnapshot;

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

/// Sub-tab inside the Color & Palettes panel.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ColorPanelTab {
    #[default]
    Colors,
    Palettes,
}

impl ColorPanelTab {
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Colors => 0,
            Self::Palettes => 1,
        }
    }

    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Palettes,
            _ => Self::Colors,
        }
    }
}

/// Sub-tab inside the Rulers & 3D Reference window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Rulers3dTab {
    #[default]
    Perspective,
    Model3d,
}

/// Active drawer tab in compact mobile bottom chrome.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum MobileDrawerTab {
    #[default]
    Closed,
    Color,
    Layers,
    Brush,
    Tools,
    More,
    Palettes,
}

/// Top-level tab on the Home launcher modal.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum LauncherTab {
    #[default]
    Canvas2D,
    TexturePaint3D,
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
    /// `(anchor_screen, raw_cursor_screen, string_radius_screen)` while Pulled String smoothing is active.
    pub pulled_string_tether: Option<([f32; 2], [f32; 2], f32)>,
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

/// Dedicated status toast channel owned by the renderer readback snapshot and read by the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToastChannel {
    message: Option<String>,
}

impl ToastChannel {
    /// Returns the active status toast text for display in the chrome/launcher.
    #[must_use]
    pub fn current(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Returns `true` when the active status toast represents an error/warning.
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.message.as_deref().is_some_and(toast_is_error_message)
    }

    pub(crate) fn set(&mut self, msg: impl Into<String>) {
        self.message = Some(msg.into());
    }

    pub(crate) fn clear(&mut self) {
        self.message = None;
    }
}

/// Edge-triggered tracker keeping OS IME allowance synchronized with text editing transitions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImeTracker {
    allowed: bool,
}

impl ImeTracker {
    #[must_use]
    pub const fn new() -> Self {
        Self { allowed: false }
    }

    /// Currently active IME permission state pushed to the platform window.
    #[must_use]
    pub const fn is_allowed(&self) -> bool {
        self.allowed
    }

    /// Computes and records any state transition needed to match `is_editing`, returning
    /// `Some(next)` only when the window IME state should be updated.
    pub fn sync(&mut self, is_editing: bool) -> Option<bool> {
        if is_editing == self.allowed {
            return None;
        }
        self.allowed = is_editing;
        Some(is_editing)
    }
}

/// UI-owned panel visibility, tab indices, panel dock placement, and transient chrome modals.
#[derive(Debug, Clone)]
pub struct ViewChrome {
    pub show_tools_hud: bool,
    pub show_brush_editor: bool,
    pub brush_editor_tab: BrushEditorTab,
    pub show_adjustments_window: bool,
    /// Phase C.2: toggles the "Canvas Background" editor window.
    pub show_canvas_bg_window: bool,
    pub show_shortcuts_help: bool,
    pub show_timeline_bar: bool,
    pub show_onion_settings: bool,
    pub show_export_menu: bool,
    pub export_menu_anim_open: bool,
    pub show_rulers_3d_window: bool,
    pub rulers_3d_tab: Rulers3dTab,
    pub mobile_compact_ui: Option<bool>,
    pub show_profiler_hud: bool,
    pub mobile_drawer_tab: MobileDrawerTab,
    pub show_home_screen: bool,
    pub file_browser: Option<FileBrowserModal>,
    pub show_reference_window: bool,
    pub color_panel_tab: ColorPanelTab,
    pub color_panel_mode: RightPanelMode,
    pub layers_panel_mode: RightPanelMode,
    pub layer_context_menu: Option<(LayerId, [f32; 2], u64)>,
    pub layer_rename_target: Option<(LayerId, String)>,
    pub layer_drag_source: Option<LayerId>,
    pub layer_opacity_drag: Option<(LayerId, f32)>,
    pub layer_adj_drag: Option<(LayerId, ValueCorrection)>,
    pub launcher_tab: LauncherTab,
    pub show_3d_scene_panel: bool,
    /// UI-owned text box draft on Home Launcher for importing a brush by path.
    pub brush_import_draft: String,
}

impl Default for ViewChrome {
    fn default() -> Self {
        Self {
            show_tools_hud: true,
            show_brush_editor: true,
            brush_editor_tab: BrushEditorTab::Basic,
            show_adjustments_window: false,
            show_canvas_bg_window: false,
            show_shortcuts_help: false,
            show_timeline_bar: false,
            show_onion_settings: false,
            show_export_menu: false,
            export_menu_anim_open: false,
            show_rulers_3d_window: false,
            rulers_3d_tab: Rulers3dTab::Perspective,
            mobile_compact_ui: None,
            show_profiler_hud: false,
            mobile_drawer_tab: MobileDrawerTab::Closed,
            show_home_screen: true,
            file_browser: None,
            show_reference_window: false,
            color_panel_tab: ColorPanelTab::Colors,
            color_panel_mode: RightPanelMode::Docked,
            layers_panel_mode: RightPanelMode::Docked,
            layer_context_menu: None,
            layer_rename_target: None,
            layer_drag_source: None,
            layer_opacity_drag: None,
            layer_adj_drag: None,
            launcher_tab: LauncherTab::Canvas2D,
            show_3d_scene_panel: false,
            brush_import_draft: String::new(),
        }
    }
}

/// UI-owned color swatch decks and swatch selection/gradient workflow state.
#[derive(Debug, Clone)]
pub struct PaletteState {
    pub decks: Vec<ColorPalette>,
    pub active: usize,
    pub grad_anchor: Option<(usize, usize)>,
    pub selected_slot: Option<usize>,
    pub context_menu: Option<(usize, Option<usize>, [f32; 2], u64)>,
    pub edit_secondary_swatch: bool,
}

impl Default for PaletteState {
    fn default() -> Self {
        Self {
            decks: builtin_default_palettes(),
            active: 0,
            grad_anchor: None,
            selected_slot: None,
            context_menu: None,
            edit_secondary_swatch: false,
        }
    }
}

impl PaletteState {
    /// Ensures `active` points to an existing palette cleanly.
    pub fn ensure_valid_index(&mut self) {
        if self.decks.is_empty() {
            self.decks = builtin_default_palettes();
        }
        if self.active >= self.decks.len() {
            self.active = self.decks.len() - 1;
        }
    }

    /// Grabs the swatch color at `slot` explicitly into either Primary (`false`) or Secondary (`true`).
    pub fn grab_slot_as(
        &mut self,
        slot: usize,
        secondary: bool,
        picker: &mut BetweenColorPicker,
    ) -> (Option<[u8; 4]>, Option<String>) {
        self.ensure_valid_index();
        let pal_idx = self.active;
        let Some(rgba) = self
            .decks
            .get(pal_idx)
            .and_then(|p| p.colors.get(slot))
            .copied()
        else {
            return (None, None);
        };
        let lin = LinearRgba::from_srgb_u8(rgba[0], rgba[1], rgba[2], rgba[3]);
        if secondary {
            picker.secondary = lin;
            picker.set_bridge_t(1.0);
        } else {
            picker.primary = lin;
            picker.set_bridge_t(0.0);
        }
        self.selected_slot = Some(slot);
        let role = if secondary { "Secondary" } else { "Primary" };
        let toast = format!(
            "Picked #{:02X}{:02X}{:02X} as {role} (slot {})",
            rgba[0],
            rgba[1],
            rgba[2],
            slot + 1
        );
        (Some(rgba), Some(toast))
    }

    /// Inserts the current picked color before `slot` when under [`MAX_PALETTE_COLORS`].
    pub fn insert_slot(
        &mut self,
        slot: usize,
        picker: &BetweenColorPicker,
    ) -> (bool, Option<String>) {
        self.ensure_valid_index();
        let rgba = picker.picked_color().to_srgb_u8();
        let Some(pal) = self.decks.get_mut(self.active) else {
            return (false, None);
        };
        if pal.colors.len() >= MAX_PALETTE_COLORS {
            return (
                false,
                Some(format!(
                    "Palette is at {MAX_PALETTE_COLORS}/{MAX_PALETTE_COLORS} colors"
                )),
            );
        }
        let pos = slot.min(pal.colors.len());
        pal.colors.insert(pos, rgba);
        self.grad_anchor = None;
        self.selected_slot = Some(pos);
        (true, None)
    }

    /// Duplicates `slot` directly next to itself when under [`MAX_PALETTE_COLORS`].
    pub fn duplicate_slot(&mut self, slot: usize) -> Option<usize> {
        self.ensure_valid_index();
        let pal = self.decks.get_mut(self.active)?;
        if pal.colors.len() >= MAX_PALETTE_COLORS || slot >= pal.colors.len() {
            return None;
        }
        let color = pal.colors[slot];
        let dest = slot + 1;
        pal.colors.insert(dest, color);
        self.grad_anchor = None;
        self.selected_slot = Some(dest);
        Some(dest)
    }

    /// Moves swatch at `slot` left (`-1`) or right (`+1`) within the active palette.
    pub fn move_slot(&mut self, slot: usize, delta: isize) -> Option<usize> {
        self.ensure_valid_index();
        let pal = self.decks.get_mut(self.active)?;
        if slot >= pal.colors.len() {
            return None;
        }
        let next =
            (slot as isize + delta).clamp(0, pal.colors.len().saturating_sub(1) as isize) as usize;
        if next == slot {
            return None;
        }
        pal.colors.swap(slot, next);
        self.grad_anchor = None;
        self.selected_slot = Some(next);
        Some(next)
    }

    /// Sorts the active palette swatches either by Rec.709 luminance or HSV hue.
    pub fn sort_active(&mut self, by_luma: bool) -> (bool, Option<String>) {
        self.ensure_valid_index();
        let Some(pal) = self.decks.get_mut(self.active) else {
            return (false, None);
        };
        if pal.colors.len() <= 1 {
            return (false, None);
        }
        pal.colors.sort_by(|&a, &b| {
            let luma = |c: [u8; 4]| {
                0.2126 * f32::from(c[0]) + 0.7152 * f32::from(c[1]) + 0.0722 * f32::from(c[2])
            };
            if by_luma {
                luma(a).total_cmp(&luma(b))
            } else {
                let [ha, sa, va] =
                    crate::ui::linear_to_hsv(LinearRgba::from_srgb_u8(a[0], a[1], a[2], a[3]));
                let [hb, sb, vb] =
                    crate::ui::linear_to_hsv(LinearRgba::from_srgb_u8(b[0], b[1], b[2], b[3]));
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
        self.grad_anchor = None;
        self.selected_slot = None;
        let toast = if by_luma {
            "Sorted palette by brightness".to_string()
        } else {
            "Sorted palette by hue".to_string()
        };
        (true, Some(toast))
    }

    /// Removes duplicate RGBA colors in the active palette while keeping first-seen order.
    pub fn deduplicate_active(&mut self) -> (usize, Option<String>) {
        self.ensure_valid_index();
        let Some(pal) = self.decks.get_mut(self.active) else {
            return (0, None);
        };
        let mut seen = HashSet::new();
        let before = pal.colors.len();
        pal.colors.retain(|c| seen.insert(*c));
        let removed = before.saturating_sub(pal.colors.len());
        if removed > 0 {
            self.grad_anchor = None;
            self.selected_slot = None;
            return (
                removed,
                Some(format!("Removed {removed} duplicate swatch(es)")),
            );
        }
        (0, None)
    }

    /// Replaces `slot` in the active palette with the current picked brush color.
    pub fn replace_slot(
        &mut self,
        slot: usize,
        picker: &BetweenColorPicker,
    ) -> (bool, Option<String>) {
        self.ensure_valid_index();
        let rgba = picker.picked_color().to_srgb_u8();
        let Some(pal) = self.decks.get_mut(self.active) else {
            return (false, None);
        };
        if let Some(cell) = pal.colors.get_mut(slot) {
            *cell = rgba;
            self.selected_slot = Some(slot);
            let toast = format!(
                "Replaced slot {} with #{:02X}{:02X}{:02X}",
                slot + 1,
                rgba[0],
                rgba[1],
                rgba[2]
            );
            (true, Some(toast))
        } else {
            (false, None)
        }
    }

    /// Appends the current picked color to the active palette up to [`MAX_PALETTE_COLORS`] (40).
    pub fn add_color(&mut self, picker: &BetweenColorPicker) -> (Option<usize>, Option<String>) {
        self.ensure_valid_index();
        let rgba = picker.picked_color().to_srgb_u8();
        let Some(pal) = self.decks.get_mut(self.active) else {
            return (None, None);
        };
        if pal.colors.len() >= MAX_PALETTE_COLORS {
            return (
                None,
                Some(format!(
                    "Palette is at {MAX_PALETTE_COLORS}/{MAX_PALETTE_COLORS} colors"
                )),
            );
        }
        let idx = pal.colors.len();
        pal.colors.push(rgba);
        self.selected_slot = Some(idx);
        let toast = format!(
            "Added #{:02X}{:02X}{:02X} to \"{}\" ({}/{})",
            rgba[0],
            rgba[1],
            rgba[2],
            pal.name,
            pal.colors.len(),
            MAX_PALETTE_COLORS
        );
        (Some(idx), Some(toast))
    }

    /// Removes `slot` from the active palette cleanly and clears stale anchors.
    pub fn remove_slot(&mut self, slot: usize) -> bool {
        self.ensure_valid_index();
        let pal_idx = self.active;
        let Some(pal) = self.decks.get_mut(pal_idx) else {
            return false;
        };
        if slot >= pal.colors.len() {
            return false;
        }
        pal.colors.remove(slot);
        self.grad_anchor = None;
        self.selected_slot = if pal.colors.is_empty() {
            None
        } else {
            Some(slot.min(pal.colors.len() - 1))
        };
        true
    }

    /// Handles double-tap gradient workflow across two slots using `picker.mode`.
    pub fn double_tap_slot(
        &mut self,
        slot: usize,
        picker: &BetweenColorPicker,
    ) -> (Option<(usize, usize)>, Option<String>) {
        self.ensure_valid_index();
        let pal_idx = self.active;
        let len = self.decks.get(pal_idx).map_or(0, |p| p.colors.len());
        if slot >= len {
            return (None, None);
        }
        match self.grad_anchor {
            Some((anchor_pal, anchor_slot))
                if anchor_pal == pal_idx && anchor_slot < len && anchor_slot != slot =>
            {
                let lo = anchor_slot.min(slot);
                let hi = anchor_slot.max(slot);
                let span = hi - lo;
                let mix_mode = picker.mode;
                let Some(pal) = self.decks.get_mut(pal_idx) else {
                    return (None, None);
                };
                let c0 = pal.colors[lo];
                let c1 = pal.colors[hi];
                let lin0 = LinearRgba::from_srgb_u8(c0[0], c0[1], c0[2], c0[3]);
                let lin1 = LinearRgba::from_srgb_u8(c1[0], c1[1], c1[2], c1[3]);
                let toast = if span > 1 {
                    for offset in 1..span {
                        let t = offset as f32 / span as f32;
                        let mixed = DefaultColorMixer.mix(lin0, lin1, t, mix_mode);
                        pal.colors[lo + offset] = mixed.to_srgb_u8();
                    }
                    Some(format!(
                        "Generated gradient across slots {}..={}",
                        lo + 1,
                        hi + 1
                    ))
                } else {
                    Some(format!(
                        "Selected adjacent slots {} & {} (pick separated tiles to blend)",
                        lo + 1,
                        hi + 1
                    ))
                };
                self.grad_anchor = None;
                self.selected_slot = Some(slot);
                (Some((lo, hi)), toast)
            }
            Some((anchor_pal, anchor_slot)) if anchor_pal == pal_idx && anchor_slot == slot => {
                self.grad_anchor = None;
                (None, Some("Cleared gradient anchor".to_string()))
            }
            _ => {
                self.grad_anchor = Some((pal_idx, slot));
                self.selected_slot = Some(slot);
                (
                    None,
                    Some(format!(
                        "Gradient start: slot {} — double-tap a 2nd tile to blend",
                        slot + 1
                    )),
                )
            }
        }
    }

    /// Creates a new palette seeded with the primary & secondary picker swatches and activates it.
    pub fn create_new(&mut self, picker: &BetweenColorPicker) -> usize {
        self.ensure_valid_index();
        let next_num = self.decks.len() + 1;
        let pri = picker.primary.to_srgb_u8();
        let sec = picker.secondary.to_srgb_u8();
        let pal = ColorPalette {
            name: format!("Palette {next_num}"),
            colors: vec![pri, sec],
        };
        let idx = self.decks.len();
        self.decks.push(pal);
        self.active = idx;
        self.grad_anchor = None;
        self.selected_slot = Some(0);
        idx
    }

    /// Duplicates the active palette cleanly and activates the duplicate.
    pub fn duplicate_active(&mut self) -> Option<usize> {
        self.ensure_valid_index();
        let mut copy = self.decks.get(self.active)?.clone();
        copy.name = format!("{} Copy", copy.name);
        let idx = self.decks.len();
        self.decks.push(copy);
        self.active = idx;
        self.grad_anchor = None;
        Some(idx)
    }

    /// Deletes the active palette if more than one palette exists.
    pub fn delete_active(&mut self) -> bool {
        self.ensure_valid_index();
        if self.decks.len() <= 1 {
            return false;
        }
        self.decks.remove(self.active);
        self.active = self.active.min(self.decks.len() - 1);
        self.grad_anchor = None;
        self.selected_slot = None;
        true
    }
}

/// Renderer-owned snapshot exposed **read-only** to UI rendering code.
/// Only `EditorState` updates its fields so UI mirrors never diverge or override renderer state.
#[derive(Debug, Clone)]
pub struct DocumentReadback {
    active_tool: ToolKind,
    document_size: [u32; 2],
    total_strokes: u64,
    brush_path: String,
    psd_path: String,
    png_path: String,
    slop_path: String,
    export_zip_path: String,
    autosave_path: String,
    slop3d_path: String,
    gif_path: String,
    recent_slop_files: Vec<String>,
    recent_3dslop_files: Vec<String>,
    is_editing: bool,
    text_font_name: String,
    text_size_px: f32,
    text_line_height: f32,
    text_letter_spacing_px: f32,
    text_align: TextAlign,
    text_wrap_enabled: bool,
    text_wrap_width_px: f32,
    toast: ToastChannel,
}

impl Default for DocumentReadback {
    fn default() -> Self {
        Self {
            active_tool: ToolKind::Brush,
            document_size: [1920, 1080],
            total_strokes: 0,
            brush_path: String::new(),
            psd_path: "artwork.psd".to_string(),
            png_path: "artwork.png".to_string(),
            slop_path: "project.slop".to_string(),
            export_zip_path: "layers.zip".to_string(),
            autosave_path: "autosave.slop".to_string(),
            slop3d_path: "model.3dslop".to_string(),
            gif_path: "turntable.gif".to_string(),
            recent_slop_files: Vec::new(),
            recent_3dslop_files: Vec::new(),
            is_editing: false,
            text_font_name: "DejaVu Sans".to_string(),
            text_size_px: 32.0,
            text_line_height: 1.2,
            text_letter_spacing_px: 0.0,
            text_align: TextAlign::Left,
            text_wrap_enabled: false,
            text_wrap_width_px: 240.0,
            toast: ToastChannel::default(),
        }
    }
}

impl DocumentReadback {
    // ── Read-only UI getters ────────────────────────────────────────────────

    #[must_use]
    pub const fn active_tool(&self) -> ToolKind {
        self.active_tool
    }

    #[must_use]
    pub const fn document_size(&self) -> [u32; 2] {
        self.document_size
    }

    #[must_use]
    pub const fn total_strokes(&self) -> u64 {
        self.total_strokes
    }

    #[must_use]
    pub fn brush_path(&self) -> &str {
        &self.brush_path
    }

    #[must_use]
    pub fn psd_path(&self) -> &str {
        &self.psd_path
    }

    #[must_use]
    pub fn png_path(&self) -> &str {
        &self.png_path
    }

    #[must_use]
    pub fn slop_path(&self) -> &str {
        &self.slop_path
    }

    #[must_use]
    pub fn export_zip_path(&self) -> &str {
        &self.export_zip_path
    }

    #[must_use]
    pub fn autosave_path(&self) -> &str {
        &self.autosave_path
    }

    #[must_use]
    pub fn slop3d_path(&self) -> &str {
        &self.slop3d_path
    }

    #[must_use]
    pub fn gif_path(&self) -> &str {
        &self.gif_path
    }

    #[must_use]
    pub fn recent_slop_files(&self) -> &[String] {
        &self.recent_slop_files
    }

    #[must_use]
    pub fn recent_3dslop_files(&self) -> &[String] {
        &self.recent_3dslop_files
    }

    #[must_use]
    pub const fn is_editing(&self) -> bool {
        self.is_editing
    }

    #[must_use]
    pub fn text_font_name(&self) -> &str {
        &self.text_font_name
    }

    #[must_use]
    pub const fn text_size_px(&self) -> f32 {
        self.text_size_px
    }

    #[must_use]
    pub const fn text_line_height(&self) -> f32 {
        self.text_line_height
    }

    #[must_use]
    pub const fn text_letter_spacing_px(&self) -> f32 {
        self.text_letter_spacing_px
    }

    #[must_use]
    pub const fn text_align(&self) -> TextAlign {
        self.text_align
    }

    #[must_use]
    pub const fn text_wrap_enabled(&self) -> bool {
        self.text_wrap_enabled
    }

    #[must_use]
    pub const fn text_wrap_width_px(&self) -> f32 {
        self.text_wrap_width_px
    }

    #[must_use]
    pub const fn toast(&self) -> &ToastChannel {
        &self.toast
    }

    /// Builds a [`TextBoxSpec`] for a new text session from the renderer's current text settings.
    #[must_use]
    pub(crate) fn text_spec_for_origin(&self, origin_px: [f32; 2], color: [f32; 4]) -> TextBoxSpec {
        TextBoxSpec {
            origin_px,
            font_size_px: self.text_size_px,
            line_height: self.text_line_height,
            letter_spacing_px: self.text_letter_spacing_px,
            align: self.text_align,
            max_width_px: if self.text_wrap_enabled {
                Some(self.text_wrap_width_px)
            } else {
                None
            },
            color,
            ..Default::default()
        }
    }

    // ── Renderer-only mutators (called from EditorState) ────────────────────

    pub(crate) fn set_active_tool(&mut self, tool: ToolKind) {
        self.active_tool = tool;
    }

    pub(crate) fn set_document_size(&mut self, size: [u32; 2]) {
        self.document_size = size;
    }

    pub(crate) fn bump_total_strokes(&mut self) {
        self.total_strokes = self.total_strokes.saturating_add(1);
    }

    pub(crate) fn set_brush_path(&mut self, path: impl Into<String>) {
        self.brush_path = path.into();
    }

    pub(crate) fn set_psd_path(&mut self, path: impl Into<String>) {
        self.psd_path = path.into();
    }

    pub(crate) fn set_png_path(&mut self, path: impl Into<String>) {
        self.png_path = path.into();
    }

    pub(crate) fn set_slop_path(&mut self, path: impl Into<String>) {
        self.slop_path = path.into();
    }

    pub(crate) fn set_export_zip_path(&mut self, path: impl Into<String>) {
        self.export_zip_path = path.into();
    }

    pub(crate) fn set_autosave_path(&mut self, path: impl Into<String>) {
        self.autosave_path = path.into();
    }

    pub(crate) fn set_slop3d_path(&mut self, path: impl Into<String>) {
        self.slop3d_path = path.into();
    }

    pub(crate) fn set_gif_path(&mut self, path: impl Into<String>) {
        self.gif_path = path.into();
    }

    pub(crate) fn set_recent_slop_files(&mut self, files: Vec<String>) {
        self.recent_slop_files = files;
    }

    pub(crate) fn set_recent_3dslop_files(&mut self, files: Vec<String>) {
        self.recent_3dslop_files = files;
    }

    pub(crate) fn record_recent_slop(&mut self, path: &str) {
        record_recent_entry(&mut self.recent_slop_files, path);
    }

    pub(crate) fn record_recent_3dslop(&mut self, path: &str) {
        record_recent_entry(&mut self.recent_3dslop_files, path);
    }

    pub(crate) fn remove_recent_slop_at(&mut self, idx: usize) -> bool {
        if idx < self.recent_slop_files.len() {
            self.recent_slop_files.remove(idx);
            true
        } else {
            false
        }
    }

    pub(crate) fn remove_recent_3dslop_at(&mut self, idx: usize) -> bool {
        if idx < self.recent_3dslop_files.len() {
            self.recent_3dslop_files.remove(idx);
            true
        } else {
            false
        }
    }

    pub(crate) fn toast_mut(&mut self) -> &mut ToastChannel {
        &mut self.toast
    }

    pub(crate) fn sync_text_from_session(&mut self, spec: &TextBoxSpec, font_name: &str) {
        self.is_editing = true;
        self.text_font_name = font_name.to_string();
        self.text_size_px = spec.font_size_px;
        self.text_line_height = spec.line_height;
        self.text_letter_spacing_px = spec.letter_spacing_px;
        self.text_align = spec.align;
        self.text_wrap_enabled = spec.max_width_px.is_some();
        self.text_wrap_width_px = spec.max_width_px.unwrap_or(240.0);
    }

    pub(crate) fn clear_text_editing(&mut self) {
        self.is_editing = false;
    }

    pub(crate) fn set_text_size_px_clamped(&mut self, px: f32) {
        if px.is_finite() {
            self.text_size_px = px.clamp(4.0, 512.0);
        }
    }

    pub(crate) fn set_text_line_height_clamped(&mut self, mult: f32) {
        if mult.is_finite() {
            self.text_line_height = mult.clamp(0.1, 4.0);
        }
    }

    pub(crate) fn set_text_letter_spacing_clamped(&mut self, px: f32) {
        if px.is_finite() {
            self.text_letter_spacing_px = px.clamp(-self.text_size_px, self.text_size_px);
        }
    }

    pub(crate) fn set_text_align(&mut self, align: TextAlign) {
        self.text_align = align;
    }

    pub(crate) fn set_text_wrap(&mut self, enabled: bool, width_px: Option<f32>) {
        self.text_wrap_enabled = enabled;
        if let Some(w) = width_px
            && w.is_finite()
        {
            self.text_wrap_width_px = w.clamp(16.0, 8192.0);
        }
    }
}

fn record_recent_entry(list: &mut Vec<String>, path: &str) {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return;
    }
    list.retain(|p| p != trimmed);
    list.insert(0, trimmed.to_string());
    list.truncate(10);
}

/// Persistent studio state partitioned across UI chrome, palettes, renderer readback, and tool config.
#[derive(Debug, Clone)]
pub struct StudioState {
    /// UI-owned toggles, tabs, dock modes, and transient chrome modals.
    pub view: ViewChrome,
    /// UI-owned color swatch decks and swatch selection/gradient state.
    pub palettes: PaletteState,
    /// Renderer-owned read-only snapshot (document size, paths, text session, active tool, status).
    readback: DocumentReadback,
    // ── Tool / Brush / Document-Independent Session Parameters ───────────────
    pub tool_params: ToolParams,
    pub select_options: SelectionOptions,
    pub picker: BetweenColorPicker,
    pub brush: BrushPresetParams,
    pub brush_dynamics: BrushDynamics,
    pub presets: Vec<ImportedBrush>,
    pub preset_sources: Vec<Option<String>>,
    pub active_preset: Option<usize>,
    pub impasto_strength: f32,
    pub adj_draft: AdjustmentDraft,
    pub export_excluded: HashSet<LayerId>,
    pub export_include_hidden: bool,
    pub anim_export_dir: String,
    pub anim_export_stem: String,
    pub anim_sheet_cfg: SpriteSheetConfig,
    pub anim_sheet_per_layer: bool,
    pub home_preset_w: u32,
    pub home_preset_h: u32,
    pub palm_rejection: bool,
    pub autosave_enabled: bool,
    pub autosave_interval_secs: u32,
    pub reference_image: Option<ReferenceImageData>,
    pub max_gpu_tex_dim: u32,
    // ── 3D / Rulers Session State ────────────────────────────────────────────
    pub ruler: PerspectiveRuler,
    pub camera_3d: Camera3D,
    pub selected_joint_idx: usize,
    pub studio_mode: StudioMode,
    pub tex_paint_show_uv_2d: bool,
    pub tex_paint_size_preset: u32,
    pub turntable_frames: u32,
    pub turntable_fps: f32,
    pub turntable_size: u32,
    pub auto_ao_on_load: bool,
    pub ao_quality_samples: u32,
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
    let v = &state.view;
    let compact_mode = match v.mobile_compact_ui {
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
        v.show_tools_hud,
        v.show_brush_editor,
        v.show_timeline_bar,
        v.show_rulers_3d_window,
        v.show_adjustments_window,
        v.show_reference_window,
        v.show_profiler_hud,
        state.palm_rejection,
        state.autosave_enabled,
        state.autosave_interval_secs.clamp(15, 1800),
        v.color_panel_tab.to_u8(),
        encode_right_panel_mode(v.color_panel_mode),
        encode_right_panel_mode(v.layers_panel_mode),
        state.palettes.active,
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
                    state.view.show_tools_hud = b;
                }
            }
            "show_brush_editor" => {
                if let Some(b) = parse_bool(v) {
                    state.view.show_brush_editor = b;
                }
            }
            "show_timeline_bar" => {
                if let Some(b) = parse_bool(v) {
                    state.view.show_timeline_bar = b;
                }
            }
            "show_rulers_3d_window" => {
                if let Some(b) = parse_bool(v) {
                    state.view.show_rulers_3d_window = b;
                }
            }
            "show_adjustments_window" => {
                if let Some(b) = parse_bool(v) {
                    state.view.show_adjustments_window = b;
                }
            }
            "show_reference_window" => {
                if let Some(b) = parse_bool(v) {
                    state.view.show_reference_window = b;
                }
            }
            "show_profiler_hud" => {
                if let Some(b) = parse_bool(v) {
                    state.view.show_profiler_hud = b;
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
                    state.view.color_panel_tab = ColorPanelTab::from_u8(tab);
                }
            }
            "color_panel_mode" => {
                if let Some(mode) = parse_right_panel_mode(v) {
                    state.view.color_panel_mode = mode;
                }
            }
            "layers_panel_mode" => {
                if let Some(mode) = parse_right_panel_mode(v) {
                    state.view.layers_panel_mode = mode;
                }
            }
            "active_palette" => {
                if let Ok(idx) = v.parse::<usize>() {
                    state.palettes.active = idx;
                }
            }
            "mobile_compact_ui" => {
                state.view.mobile_compact_ui = match v {
                    "compact" | "true" => Some(true),
                    "desktop" | "false" => Some(false),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    state.palettes.ensure_valid_index();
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
            view: ViewChrome::default(),
            palettes: PaletteState::default(),
            readback: DocumentReadback::default(),
            tool_params: ToolParams::default(),
            select_options: SelectionOptions::default(),
            picker,
            brush,
            brush_dynamics,
            presets,
            preset_sources,
            active_preset: Some(0),
            impasto_strength: 0.65,
            adj_draft: AdjustmentDraft::default(),
            export_excluded: HashSet::new(),
            export_include_hidden: false,
            anim_export_dir: "anim_export".to_string(),
            anim_export_stem: "sprite_sheet".to_string(),
            anim_sheet_cfg: SpriteSheetConfig::default(),
            anim_sheet_per_layer: false,
            home_preset_w: 1920,
            home_preset_h: 1080,
            palm_rejection: false,
            autosave_enabled: true,
            autosave_interval_secs: 120,
            reference_image: None,
            max_gpu_tex_dim: 2048,
            ruler: PerspectiveRuler::for_canvas(1920.0, 1080.0),
            camera_3d: Camera3D::default(),
            selected_joint_idx: 0,
            studio_mode: StudioMode::Canvas2D,
            tex_paint_show_uv_2d: false,
            tex_paint_size_preset: 1024,
            turntable_frames: 36,
            turntable_fps: 18.0,
            turntable_size: 512,
            auto_ao_on_load: true,
            // Must be one of the AO Samples options (12/20/32) so a button
            // renders selected on first open.
            ao_quality_samples: 20,
        }
    }
}

/// Undoable structural layer or metadata operation queued by the UI for [`crate::editor_state::EditorState`].
#[derive(Debug, Clone, PartialEq)]
pub enum LayerCommand {
    Rename {
        id: LayerId,
        new_name: String,
    },
    ToggleClipping {
        id: LayerId,
    },
    ToggleAlphaLock {
        id: LayerId,
    },
    ToggleVisible {
        id: LayerId,
    },
    SetBlendMode {
        id: LayerId,
        mode: BlendMode,
    },
    SetOpacity {
        id: LayerId,
        before: f32,
        opacity: f32,
        commit: bool,
    },
    SetAdjustment {
        id: LayerId,
        before: ValueCorrection,
        correction: ValueCorrection,
        commit: bool,
    },
    AddRasterLayer,
    AddGroup,
    AddAdjustmentLayer {
        name: String,
        correction: ValueCorrection,
    },
    DeleteLayer {
        id: LayerId,
    },
    MoveRelative {
        source: LayerId,
        target: LayerId,
        above: bool,
    },
    GroupOnto {
        source: LayerId,
        target: LayerId,
    },
    MoveUp {
        id: LayerId,
    },
    MoveDown {
        id: LayerId,
    },
}

/// Actions triggered by UI buttons during the current frame.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct UiActions {
    /// Queued tool switch intent; `EditorState::set_active_tool` owns commit/session transitions.
    pub set_tool: Option<ToolKind>,
    /// Queued structural or metadata layer edits; executed + recorded into undo history.
    pub layer_commands: Vec<LayerCommand>,
    /// UI-initiated toast update (`Some(Some(msg))` to show, `Some(None)` to dismiss).
    pub status_toast: Option<Option<String>>,
    pub remove_recent_slop: Option<usize>,
    pub remove_recent_3dslop: Option<usize>,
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

impl UiActions {
    /// Queues a status toast update for the renderer to surface on `DocumentReadback`.
    pub fn push_toast(&mut self, msg: impl Into<String>) {
        self.status_toast = Some(Some(msg.into()));
    }

    /// Queues clearing the active status toast.
    pub fn dismiss_toast(&mut self) {
        self.status_toast = Some(None);
    }
}

impl StudioState {
    /// Read-only view of renderer-owned document state, paths, active tool, text state, and status toast.
    #[must_use]
    pub const fn readback(&self) -> &DocumentReadback {
        &self.readback
    }

    /// Renderer-only mutable handle to `DocumentReadback`; never invoked from UI code.
    pub(crate) fn readback_mut(&mut self) -> &mut DocumentReadback {
        &mut self.readback
    }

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
            let spec = kind.spec();
            let fallback_name = match spec.mode {
                DialogMode::SaveFile => spec.default_name,
                DialogMode::OpenFile | DialogMode::Directory => {
                    p.file_name().and_then(|s| s.to_str()).unwrap_or("")
                }
            };
            (fallback_dir, fallback_name.to_string())
        };
        let _ = std::fs::create_dir_all(&dir);
        self.view.file_browser = Some(FileBrowserModal {
            kind,
            dir,
            filename,
            error: None,
        });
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

    /// Records a `.slop` project path on the renderer readback snapshot (convenience wrapper).
    pub(crate) fn record_recent_slop(&mut self, path: &str) {
        self.readback.record_recent_slop(path);
    }

    /// Records a `.3dslop` project path on the renderer readback snapshot (convenience wrapper).
    pub(crate) fn record_recent_3dslop(&mut self, path: &str) {
        self.readback.record_recent_3dslop(path);
    }

    pub(crate) fn ensure_valid_palette_index(&mut self) {
        self.palettes.ensure_valid_index();
    }

    /// Grabs `slot` from the active palette into Primary or Secondary swatch, returning color + toast.
    #[cfg(test)]
    pub(crate) fn grab_palette_slot_as(&mut self, slot: usize, secondary: bool) -> Option<[u8; 4]> {
        let (color, _) = self
            .palettes
            .grab_slot_as(slot, secondary, &mut self.picker);
        color
    }

    #[cfg(test)]
    pub(crate) fn insert_palette_slot(&mut self, slot: usize) -> bool {
        self.palettes.insert_slot(slot, &self.picker).0
    }

    #[cfg(test)]
    pub(crate) fn duplicate_palette_slot(&mut self, slot: usize) -> Option<usize> {
        self.palettes.duplicate_slot(slot)
    }

    #[cfg(test)]
    pub(crate) fn move_palette_slot(&mut self, slot: usize, delta: isize) -> Option<usize> {
        self.palettes.move_slot(slot, delta)
    }

    #[cfg(test)]
    pub(crate) fn sort_active_palette(&mut self, by_luma: bool) -> bool {
        self.palettes.sort_active(by_luma).0
    }

    #[cfg(test)]
    pub(crate) fn deduplicate_active_palette(&mut self) -> usize {
        self.palettes.deduplicate_active().0
    }

    #[cfg(test)]
    pub(crate) fn replace_palette_slot(&mut self, slot: usize) -> bool {
        self.palettes.replace_slot(slot, &self.picker).0
    }

    #[cfg(test)]
    pub(crate) fn add_active_color_to_palette(&mut self) -> Option<usize> {
        self.palettes.add_color(&self.picker).0
    }

    #[cfg(test)]
    pub(crate) fn double_tap_palette_slot(&mut self, slot: usize) -> Option<(usize, usize)> {
        self.palettes.double_tap_slot(slot, &self.picker).0
    }
}
