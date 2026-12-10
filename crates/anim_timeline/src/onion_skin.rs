//! Customizable onion skinning configuration and linear-RGBA frame compositor.

use layer_psd::{Document, Layer, LayerId, LayerKind, apply_correction, blend_pixel};
use paint_core::{TILE_SIZE, TileGrid};
use paint_pigment::LinearRgba;

use crate::timeline::Timeline;

/// Step selection mode for previous and next onion-skin ghost frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnionStepMode {
    /// Sample every adjacent timeline frame within `prev_frames` / `next_frames`.
    #[default]
    AllFrames,
    /// Sample only keyframe start frames (`AnimCel::start_frame`) within the lookback window.
    KeyframesOnly,
}

/// Customizable artist onion-skin settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OnionSkinConfig {
    /// Master toggle for onion skin overlays.
    pub enabled: bool,
    /// Number of past frames to display (`0..=16`).
    pub prev_frames: u32,
    /// Number of future frames to display (`0..=16`).
    pub next_frames: u32,
    /// Tint applied to past onion frames (default cool blue/cyan).
    pub prev_tint: LinearRgba,
    /// Tint applied to future onion frames (default warm magenta/green).
    pub next_tint: LinearRgba,
    /// Base opacity of the nearest (`±1`) ghost frame (`0.0..=1.0`).
    pub base_opacity: f32,
    /// Distance attenuation exponent (`1.0` = linear step decay, `> 1.0` = faster falloff).
    pub falloff_exponent: f32,
    /// Blend strength toward `prev_tint`/`next_tint` (`0.0` = original colors, `1.0` = full silhouette tint).
    pub tint_strength: f32,
    /// Select consecutive frames vs keyframe starts only.
    pub step_mode: OnionStepMode,
    /// Composite onion skins underneath (`true`) or above (`false`) the current frame.
    pub behind_current: bool,
}

impl Default for OnionSkinConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            prev_frames: 2,
            next_frames: 2,
            prev_tint: LinearRgba {
                r: 0.12,
                g: 0.55,
                b: 1.0,
                a: 1.0,
            },
            next_tint: LinearRgba {
                r: 1.0,
                g: 0.25,
                b: 0.65,
                a: 1.0,
            },
            base_opacity: 0.45,
            falloff_exponent: 1.35,
            tint_strength: 0.85,
            step_mode: OnionStepMode::AllFrames,
            behind_current: true,
        }
    }
}

/// Computed render instruction for a single onion-skin frame relative to the playhead.
#[derive(Debug, Clone, PartialEq)]
pub struct OnionSlice {
    /// Timeline frame index of this onion ghost.
    pub frame: u32,
    /// Signed offset relative to current frame (negative = past, positive = future).
    pub offset: i32,
    /// Distance-attenuated opacity (`0.0..=1.0`).
    pub opacity: f32,
    /// Tint color for this direction.
    pub tint: LinearRgba,
    /// Tint blend ratio (`0.0..=1.0`).
    pub tint_strength: f32,
    /// Active cel [`LayerId`]s belonging to this frame.
    pub layer_ids: Vec<LayerId>,
}

/// Computes ordered onion-skin slices (furthest first, nearest last) around `current_frame`.
#[must_use]
pub fn compute_onion_slices(timeline: &Timeline, current_frame: u32) -> Vec<OnionSlice> {
    let cfg = &timeline.onion_skin;
    if !cfg.enabled || timeline.total_frames == 0 {
        return Vec::new();
    }

    let mut slices = Vec::new();

    // Past frames: furthest -> nearest so nearest ghost composites crispest on top.
    let mut past_frames = Vec::new();
    let mut f = current_frame;
    while past_frames.len() < cfg.prev_frames.min(16) as usize && f > 0 {
        f -= 1;
        if cfg.step_mode == OnionStepMode::AllFrames || timeline.is_keyframe(f) {
            past_frames.push(f);
        }
    }
    let past_count = past_frames.len();
    for (rev_idx, &frame) in past_frames.iter().enumerate().rev() {
        let step_rank = (rev_idx + 1) as f32;
        let denom = (past_count as f32 + 1.0).max(2.0);
        let weight = (1.0 - step_rank / denom).clamp(0.05, 1.0);
        let opacity = (cfg.base_opacity.clamp(0.0, 1.0)
            * weight.powf(cfg.falloff_exponent.max(0.25)))
        .clamp(0.01, 1.0);
        let layer_ids = timeline.active_layer_ids_at(frame);
        if !layer_ids.is_empty() {
            slices.push(OnionSlice {
                frame,
                offset: frame as i32 - current_frame as i32,
                opacity,
                tint: cfg.prev_tint,
                tint_strength: cfg.tint_strength.clamp(0.0, 1.0),
                layer_ids,
            });
        }
    }

    // Future frames: furthest -> nearest.
    let mut future_frames = Vec::new();
    let mut g = current_frame + 1;
    while future_frames.len() < cfg.next_frames.min(16) as usize && g < timeline.total_frames {
        if cfg.step_mode == OnionStepMode::AllFrames || timeline.is_keyframe(g) {
            future_frames.push(g);
        }
        g += 1;
    }
    let future_count = future_frames.len();
    for (rev_idx, &frame) in future_frames.iter().enumerate().rev() {
        let step_rank = (rev_idx + 1) as f32;
        let denom = (future_count as f32 + 1.0).max(2.0);
        let weight = (1.0 - step_rank / denom).clamp(0.05, 1.0);
        let opacity = (cfg.base_opacity.clamp(0.0, 1.0)
            * weight.powf(cfg.falloff_exponent.max(0.25)))
        .clamp(0.01, 1.0);
        let layer_ids = timeline.active_layer_ids_at(frame);
        if !layer_ids.is_empty() {
            slices.push(OnionSlice {
                frame,
                offset: frame as i32 - current_frame as i32,
                opacity,
                tint: cfg.next_tint,
                tint_strength: cfg.tint_strength.clamp(0.0, 1.0),
                layer_ids,
            });
        }
    }

    slices
}

/// Composites a timeline frame (`frame`) with optional active onion skins into linear RGBA32F pixels.
///
/// Any layer in `doc` referenced by the timeline is shown only when active at `frame`; unreferenced
/// static layers remain visible if marked `layer.visible`.
#[must_use]
pub fn render_frame_with_onion_skin(
    timeline: &Timeline,
    doc: &Document,
    frame: u32,
) -> Vec<[f32; 4]> {
    let w = doc.width;
    let h = doc.height;
    let total = (w as usize).saturating_mul(h as usize);
    let mut out = vec![[0.0f32; 4]; total];

    let all_cel_layers = timeline.referenced_layer_ids();
    let slices = compute_onion_slices(timeline, frame);

    if timeline.onion_skin.enabled && timeline.onion_skin.behind_current {
        for slice in &slices {
            composite_onion_slice(doc, slice, &mut out);
        }
    }

    // Active frame (static unreferenced visible layers + cels active at `frame`).
    let active_cels = timeline.active_layer_ids_at(frame);
    let mut active_buf = vec![[0.0f32; 4]; total];
    composite_filtered_stack(
        &doc.layers,
        w,
        h,
        &|id, default_vis| {
            if all_cel_layers.contains(&id) {
                active_cels.contains(&id)
            } else {
                default_vis
            }
        },
        &mut active_buf,
    );
    alpha_over_slice(&mut out, &active_buf, 1.0);

    if timeline.onion_skin.enabled && !timeline.onion_skin.behind_current {
        for slice in &slices {
            composite_onion_slice(doc, slice, &mut out);
        }
    }

    out
}

/// Renders one clean frame (no onion skinning) for final PNG sequence / sprite sheet export.
#[must_use]
pub fn render_clean_frame_rgba(timeline: &Timeline, doc: &Document, frame: u32) -> Vec<[f32; 4]> {
    let w = doc.width;
    let h = doc.height;
    let mut out = vec![[0.0f32; 4]; (w as usize).saturating_mul(h as usize)];
    let all_cel_layers = timeline.referenced_layer_ids();
    let active_cels = timeline.active_layer_ids_at(frame);
    composite_filtered_stack(
        &doc.layers,
        w,
        h,
        &|id, default_vis| {
            if all_cel_layers.contains(&id) {
                active_cels.contains(&id)
            } else {
                default_vis
            }
        },
        &mut out,
    );
    out
}

fn composite_onion_slice(doc: &Document, slice: &OnionSlice, target: &mut [[f32; 4]]) {
    let mut buf = vec![[0.0f32; 4]; target.len()];
    composite_filtered_stack(
        &doc.layers,
        doc.width,
        doc.height,
        &|id, _default_vis| slice.layer_ids.contains(&id),
        &mut buf,
    );

    let tint = [slice.tint.r, slice.tint.g, slice.tint.b];
    let ts = slice.tint_strength;
    let op = slice.opacity;
    for (dst, &src) in target.iter_mut().zip(buf.iter()) {
        if src[3] <= 1e-5 {
            continue;
        }
        let tinted = [
            src[0] + (tint[0] - src[0]) * ts,
            src[1] + (tint[1] - src[1]) * ts,
            src[2] + (tint[2] - src[2]) * ts,
            src[3] * op,
        ];
        *dst = porter_duff_over(*dst, tinted);
    }
}

fn alpha_over_slice(dst_buf: &mut [[f32; 4]], src_buf: &[[f32; 4]], opacity: f32) {
    for (dst, &src) in dst_buf.iter_mut().zip(src_buf.iter()) {
        if src[3] <= 1e-5 {
            continue;
        }
        *dst = porter_duff_over(*dst, [src[0], src[1], src[2], src[3] * opacity]);
    }
}

#[inline]
fn porter_duff_over(dst: [f32; 4], src: [f32; 4]) -> [f32; 4] {
    let sa = src[3].clamp(0.0, 1.0);
    let out_a = sa + dst[3] * (1.0 - sa);
    if out_a <= 1e-5 {
        return [0.0; 4];
    }
    let mix = sa / out_a;
    [
        dst[0] + (src[0] - dst[0]) * mix,
        dst[1] + (src[1] - dst[1]) * mix,
        dst[2] + (src[2] - dst[2]) * mix,
        out_a,
    ]
}

fn composite_filtered_stack<F>(
    layers: &[Layer],
    width: u32,
    height: u32,
    is_visible: &F,
    target: &mut [[f32; 4]],
) where
    F: Fn(LayerId, bool) -> bool,
{
    let mut i = 0;
    while i < layers.len() {
        let base = &layers[i];
        let mut clip_end = i + 1;
        while clip_end < layers.len() && layers[clip_end].clipping_mask {
            clip_end += 1;
        }

        if !is_visible(base.id, base.visible) {
            i = clip_end;
            continue;
        }

        match &base.kind {
            LayerKind::Adjustment(correction) => {
                let op = base.opacity.clamp(0.0, 1.0);
                for px in target.iter_mut() {
                    let adj = apply_correction(correction, *px);
                    *px = [
                        px[0] + (adj[0] - px[0]) * op,
                        px[1] + (adj[1] - px[1]) * op,
                        px[2] + (adj[2] - px[2]) * op,
                        px[3],
                    ];
                }
            }
            LayerKind::Raster(_) | LayerKind::Group { .. } => {
                let mut layer_buf = render_layer_buffer(base, width, height, is_visible);
                for clipped in &layers[(i + 1)..clip_end] {
                    if !is_visible(clipped.id, clipped.visible) {
                        continue;
                    }
                    match &clipped.kind {
                        LayerKind::Adjustment(corr) => {
                            let op = clipped.opacity.clamp(0.0, 1.0);
                            for px in &mut layer_buf {
                                let adj = apply_correction(corr, *px);
                                *px = [
                                    px[0] + (adj[0] - px[0]) * op,
                                    px[1] + (adj[1] - px[1]) * op,
                                    px[2] + (adj[2] - px[2]) * op,
                                    px[3],
                                ];
                            }
                        }
                        LayerKind::Raster(_) | LayerKind::Group { .. } => {
                            let clip_buf = render_layer_buffer(clipped, width, height, is_visible);
                            for (dst, &src) in layer_buf.iter_mut().zip(clip_buf.iter()) {
                                let masked = [src[0], src[1], src[2], src[3] * dst[3]];
                                *dst =
                                    blend_pixel(*dst, masked, clipped.blend_mode, clipped.opacity);
                            }
                        }
                    }
                }
                for (dst, &src) in target.iter_mut().zip(layer_buf.iter()) {
                    *dst = blend_pixel(*dst, src, base.blend_mode, base.opacity);
                }
            }
        }
        i = clip_end;
    }
}

fn render_layer_buffer<F>(layer: &Layer, width: u32, height: u32, is_visible: &F) -> Vec<[f32; 4]>
where
    F: Fn(LayerId, bool) -> bool,
{
    let mut out = vec![[0.0f32; 4]; (width as usize).saturating_mul(height as usize)];
    match &layer.kind {
        LayerKind::Raster(grid) => copy_grid_into(grid, width, height, &mut out),
        LayerKind::Group { children } => {
            composite_filtered_stack(children, width, height, is_visible, &mut out);
        }
        LayerKind::Adjustment(_) => {}
    }
    out
}

fn copy_grid_into(grid: &TileGrid, width: u32, height: u32, out: &mut [[f32; 4]]) {
    let ts = TILE_SIZE as i32;
    let w = width as usize;
    for (&coord, tile) in grid.tiles() {
        let ox = coord.x * ts;
        let oy = coord.y * ts;
        if ox >= width as i32 || oy >= height as i32 || ox + ts <= 0 || oy + ts <= 0 {
            continue;
        }
        let x_start = 0.max(-ox) as u32;
        let y_start = 0.max(-oy) as u32;
        let x_end = TILE_SIZE.min((width as i32 - ox) as u32);
        let y_end = TILE_SIZE.min((height as i32 - oy) as u32);
        let pixels = tile.pixels();
        for ly in y_start..y_end {
            let cy = (oy + ly as i32) as usize;
            for lx in x_start..x_end {
                let cx = (ox + lx as i32) as usize;
                out[cy * w + cx] = pixels[(ly * TILE_SIZE + lx) as usize];
            }
        }
    }
}
