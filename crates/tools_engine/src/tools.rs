//! Core & extended artist tools operating on [`TileGrid`]:
//! Eraser, Smudge, Blur, Liquify, Lasso Fill, Eyedropper, and Bucket Fill.

use std::collections::{HashSet, VecDeque};

use glam::Vec2;
use paint_core::{TILE_SIZE, TileCoord, TileGrid};
use paint_pigment::{ColorMixer, DefaultColorMixer, LinearRgba, MixMode};

/// Available interactive canvas tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolKind {
    #[default]
    Brush,
    Eraser,
    Smudge,
    Blur,
    Liquify,
    LassoFill,
    Select,
    Transform,
    Eyedropper,
    BucketFill,
    /// Editable text placement; rasterization lives in [`crate::text`].
    Text,
}

/// Deformation mode used by [`ToolKind::Liquify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LiquifyMode {
    #[default]
    Push,
    TwirlCw,
    TwirlCcw,
    Pinch,
    Bloat,
}

/// Color-mixing algorithm used by [`ToolKind::Smudge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SmudgeMixMode {
    /// Physically inspired 8-band Kubelka-Munk pigment mixing (blue+yellow -> green).
    #[default]
    Pigment,
    /// Perceptually uniform Oklab interpolation.
    Oklab,
    /// Fast direct linear-RGB smear (no hue shift).
    Direct,
}

/// Shared configuration parameters for tool dabs and fills.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolParams {
    /// Dab radius in canvas pixels.
    pub radius_px: f32,
    /// Effect intensity in `[0.0, 1.0]`.
    pub strength: f32,
    /// Edge hardness in `[0.0, 1.0]`.
    pub hardness: f32,
    /// Spacing ratio relative to `radius_px` for dab interpolation.
    pub spacing_ratio: f32,
    /// Active liquify deformation mode.
    pub liquify_mode: LiquifyMode,
    /// Color mixing space for [`ToolKind::Smudge`].
    pub smudge_mix_mode: SmudgeMixMode,
    /// How strongly Smudge blends picked-up color vs dragging pure pixels (`[0.0, 1.0]`).
    pub smudge_color_mix: f32,
    /// Flood-fill color distance tolerance in `[0.0, 1.0]`.
    pub fill_tolerance: f32,
    /// Alpha lock (prevents modifying transparent regions or pixel alpha).
    pub alpha_lock: bool,
}

impl Default for ToolParams {
    fn default() -> Self {
        Self {
            radius_px: 18.0,
            strength: 0.75,
            hardness: 0.7,
            spacing_ratio: 0.25,
            liquify_mode: LiquifyMode::Push,
            smudge_mix_mode: SmudgeMixMode::Pigment,
            smudge_color_mix: 1.0,
            fill_tolerance: 0.12,
            alpha_lock: false,
        }
    }
}

/// Computes all [`TileCoord`]s touched by a circle centered at `center` with `radius`.
#[must_use]
pub fn tiles_in_radius(center: Vec2, radius: f32) -> Vec<TileCoord> {
    if radius <= 0.0 {
        return Vec::new();
    }
    let ts = TILE_SIZE as i32;
    let min_x = (center.x - radius).floor() as i32;
    let max_x = (center.x + radius).ceil() as i32;
    let min_y = (center.y - radius).floor() as i32;
    let max_y = (center.y + radius).ceil() as i32;

    let mut out = Vec::new();
    for ty in min_y.div_euclid(ts)..=max_y.div_euclid(ts) {
        for tx in min_x.div_euclid(ts)..=max_x.div_euclid(ts) {
            out.push(TileCoord { x: tx, y: ty });
        }
    }
    out
}

/// Computes all [`TileCoord`]s intersecting the half-open canvas rect `[x0, x1) x [y0, y1)`.
#[must_use]
pub fn tiles_in_rect(x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<TileCoord> {
    if x1 <= x0 || y1 <= y0 {
        return Vec::new();
    }
    let ts = TILE_SIZE as i32;
    let mut out = Vec::new();
    for ty in y0.div_euclid(ts)..=(y1 - 1).div_euclid(ts) {
        for tx in x0.div_euclid(ts)..=(x1 - 1).div_euclid(ts) {
            out.push(TileCoord { x: tx, y: ty });
        }
    }
    out
}

fn dab_mask(dist: f32, radius: f32, hardness: f32) -> f32 {
    if radius <= 0.0 || dist >= radius {
        return 0.0;
    }
    let norm = dist / radius;
    let core = hardness.clamp(0.0, 0.999);
    if norm <= core {
        return 1.0;
    }
    let t = ((norm - core) / (1.0 - core).max(1e-4)).clamp(0.0, 1.0);
    let s = 1.0 - (t * t * (3.0 - 2.0 * t));
    s * s
}

fn read_pixel_or_zero(grid: &TileGrid, px: i32, py: i32) -> [f32; 4] {
    let (coord, lx, ly) = TileGrid::canvas_to_tile(px, py);
    grid.get_tile(coord)
        .and_then(|t| t.get_pixel(lx, ly).ok())
        .unwrap_or([0.0; 4])
}

/// Compact local rectangular pixel snapshot covering `[x0, y0, x1, y1)` so CPU
/// tools never clone full 256x256 (2MB) tiles per dab.
struct RectSnap {
    x0: i32,
    y0: i32,
    w: i32,
    h: i32,
    pixels: Vec<[f32; 4]>,
}

impl RectSnap {
    fn capture(grid: &TileGrid, x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        let w = (x1 - x0).max(0);
        let h = (y1 - y0).max(0);
        let mut pixels = vec![[0.0f32; 4]; (w * h) as usize];
        let ts = TILE_SIZE as i32;

        // Walk by tile chunks inside `[x0, x1) x [y0, y1)` to avoid per-pixel HashMap lookups.
        if w > 0 && h > 0 {
            let tx0 = x0.div_euclid(ts);
            let tx1 = (x1 - 1).div_euclid(ts);
            let ty0 = y0.div_euclid(ts);
            let ty1 = (y1 - 1).div_euclid(ts);
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    let Some(tile) = grid.get_tile(TileCoord { x: tx, y: ty }) else {
                        continue;
                    };
                    let tile_px = tile.pixels();
                    let ox = tx * ts;
                    let oy = ty * ts;
                    let cx0 = x0.max(ox);
                    let cx1 = x1.min(ox + ts);
                    let cy0 = y0.max(oy);
                    let cy1 = y1.min(oy + ts);
                    for py in cy0..cy1 {
                        let ly = (py - oy) as usize;
                        let src_row = ly * (TILE_SIZE as usize);
                        let dst_row = ((py - y0) * w) as usize;
                        for px in cx0..cx1 {
                            let lx = (px - ox) as usize;
                            pixels[dst_row + (px - x0) as usize] = tile_px[src_row + lx];
                        }
                    }
                }
            }
        }
        Self {
            x0,
            y0,
            w,
            h,
            pixels,
        }
    }

    #[inline]
    fn get(&self, px: i32, py: i32) -> [f32; 4] {
        let lx = px - self.x0;
        let ly = py - self.y0;
        if lx < 0 || ly < 0 || lx >= self.w || ly >= self.h {
            return [0.0; 4];
        }
        self.pixels[(ly * self.w + lx) as usize]
    }

    fn sample_bilinear(&self, pos: Vec2) -> [f32; 4] {
        let fx = pos.x - 0.5;
        let fy = pos.y - 0.5;
        let ix0 = fx.floor() as i32;
        let iy0 = fy.floor() as i32;
        let tx = (fx - ix0 as f32).clamp(0.0, 1.0);
        let ty = (fy - iy0 as f32).clamp(0.0, 1.0);

        let pm = |c: [f32; 4]| [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
        let p00 = pm(self.get(ix0, iy0));
        let p10 = pm(self.get(ix0 + 1, iy0));
        let p01 = pm(self.get(ix0, iy0 + 1));
        let p11 = pm(self.get(ix0 + 1, iy0 + 1));

        let lerp4 = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] {
            core::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
        };
        let res = lerp4(lerp4(p00, p10, tx), lerp4(p01, p11, tx), ty);
        if res[3] > 1e-5 {
            [
                (res[0] / res[3]).clamp(0.0, 1.0),
                (res[1] / res[3]).clamp(0.0, 1.0),
                (res[2] / res[3]).clamp(0.0, 1.0),
                res[3].clamp(0.0, 1.0),
            ]
        } else {
            [0.0; 4]
        }
    }
}

/// Writes an array of `[x0..x1) x [y0..y1)` updates into `grid` per-tile chunk (avoids per-pixel HashMap lookup).
fn write_rect_pixels<F>(
    grid: &mut TileGrid,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    mut pixel_fn: F,
) -> Vec<TileCoord>
where
    F: FnMut(i32, i32) -> Option<[f32; 4]>,
{
    if x1 <= x0 || y1 <= y0 {
        return Vec::new();
    }
    let ts = TILE_SIZE as i32;
    let tx0 = x0.div_euclid(ts);
    let tx1 = (x1 - 1).div_euclid(ts);
    let ty0 = y0.div_euclid(ts);
    let ty1 = (y1 - 1).div_euclid(ts);

    let mut touched = Vec::new();
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            let coord = TileCoord { x: tx, y: ty };
            let ox = tx * ts;
            let oy = ty * ts;
            let cx0 = x0.max(ox);
            let cx1 = x1.min(ox + ts);
            let cy0 = y0.max(oy);
            let cy1 = y1.min(oy + ts);

            // Only allocate tile if at least one pixel writes non-zero or tile already exists.
            let mut wrote_any = false;
            let mut local_updates: Vec<(usize, [f32; 4])> = Vec::new();
            let exists = grid.get_tile(coord).is_some();

            for py in cy0..cy1 {
                let ly = (py - oy) as usize;
                for px in cx0..cx1 {
                    if let Some(rgba) = pixel_fn(px, py)
                        && (exists || rgba[3] > 0.0)
                    {
                        local_updates.push((ly * TILE_SIZE as usize + (px - ox) as usize, rgba));
                        wrote_any = true;
                    }
                }
            }
            if wrote_any {
                let tile = grid.get_or_create_tile(coord);
                let slice = tile.pixels_mut();
                for (idx, rgba) in local_updates {
                    slice[idx] = rgba;
                }
                touched.push(coord);
            }
        }
    }
    touched
}

/// Applies one circular eraser dab onto `grid`, reducing alpha and surface wetness/impasto.
pub fn apply_eraser_dab(grid: &mut TileGrid, center: Vec2, params: &ToolParams) -> Vec<TileCoord> {
    if params.alpha_lock || params.radius_px <= 0.0 || params.strength <= 0.0 {
        return Vec::new();
    }
    let min_x = (center.x - params.radius_px).floor() as i32;
    let max_x = (center.x + params.radius_px).ceil() as i32 + 1;
    let min_y = (center.y - params.radius_px).floor() as i32;
    let max_y = (center.y + params.radius_px).ceil() as i32 + 1;
    let ts = TILE_SIZE as i32;

    let mut touched = Vec::new();
    for ty in min_y.div_euclid(ts)..=(max_y - 1).div_euclid(ts) {
        for tx in min_x.div_euclid(ts)..=(max_x - 1).div_euclid(ts) {
            let coord = TileCoord { x: tx, y: ty };
            let Some(tile) = grid.tiles_mut().get_mut(&coord) else {
                continue;
            };
            let ox = tx * ts;
            let oy = ty * ts;
            let cx0 = min_x.max(ox);
            let cx1 = max_x.min(ox + ts);
            let cy0 = min_y.max(oy);
            let cy1 = max_y.min(oy + ts);

            let mut any_changed = false;
            {
                let px_slice = tile.pixels_mut();
                for py in cy0..cy1 {
                    let ly = (py - oy) as usize;
                    for px in cx0..cx1 {
                        let idx = ly * TILE_SIZE as usize + (px - ox) as usize;
                        if px_slice[idx][3] <= 0.0 {
                            continue;
                        }
                        let p = Vec2::new(px as f32 + 0.5, py as f32 + 0.5);
                        let mask = dab_mask(p.distance(center), params.radius_px, params.hardness);
                        let erase = (params.strength * mask).clamp(0.0, 1.0);
                        if erase <= 0.0 {
                            continue;
                        }
                        let mut v = px_slice[idx];
                        v[3] = (v[3] * (1.0 - erase)).clamp(0.0, 1.0);
                        if v[3] <= 1e-5 {
                            v = [0.0; 4];
                        }
                        px_slice[idx] = v;
                        any_changed = true;
                    }
                }
            }
            if any_changed {
                let med_slice = tile.medium_mut();
                for py in cy0..cy1 {
                    let ly = (py - oy) as usize;
                    for px in cx0..cx1 {
                        let p = Vec2::new(px as f32 + 0.5, py as f32 + 0.5);
                        let mask = dab_mask(p.distance(center), params.radius_px, params.hardness);
                        let erase = (params.strength * mask).clamp(0.0, 1.0);
                        if erase > 0.0 {
                            let idx = ly * TILE_SIZE as usize + (px - ox) as usize;
                            med_slice[idx].wetness *= 1.0 - erase;
                            med_slice[idx].impasto *= 1.0 - erase;
                            med_slice[idx].pigment_load *= 1.0 - erase;
                        }
                    }
                }
                touched.push(coord);
            }
        }
    }
    touched
}

/// Applies a directional smudge dab dragging pigment from `prev_center` toward `center`.
pub fn apply_smudge_dab(
    grid: &mut TileGrid,
    prev_center: Vec2,
    center: Vec2,
    params: &ToolParams,
) -> Vec<TileCoord> {
    if params.radius_px <= 0.0
        || params.strength <= 0.0
        || !prev_center.is_finite()
        || !center.is_finite()
    {
        return Vec::new();
    }
    let raw_delta = center - prev_center;
    if raw_delta.length_squared() < 1e-6 {
        return Vec::new();
    }
    let max_pull_span = (params.radius_px * 2.0 + 32.0).min(256.0);
    let delta = raw_delta.clamp_length_max(max_pull_span);

    let r_ceil = (params.radius_px.ceil() as i32 + 1).clamp(1, 512);
    let dx_pad = (delta.x.abs().ceil() as i32 + 3).min(260);
    let dy_pad = (delta.y.abs().ceil() as i32 + 3).min(260);

    let min_x = center.x.floor() as i32 - r_ceil;
    let max_x = center.x.ceil() as i32 + r_ceil + 1;
    let min_y = center.y.floor() as i32 - r_ceil;
    let max_y = center.y.ceil() as i32 + r_ceil + 1;

    let snap = RectSnap::capture(
        grid,
        min_x - dx_pad,
        min_y - dy_pad,
        max_x + dx_pad,
        max_y + dy_pad,
    );

    let pull = (params.strength * 0.85).clamp(0.0, 0.98);
    let mix_amt = params.smudge_color_mix.clamp(0.0, 1.0);
    let mixer = DefaultColorMixer;

    write_rect_pixels(grid, min_x, min_y, max_x, max_y, |px, py| {
        let p = Vec2::new(px as f32 + 0.5, py as f32 + 0.5);
        let mask = dab_mask(p.distance(center), params.radius_px, params.hardness);
        let w = (pull * mask).clamp(0.0, 1.0);
        if w <= 0.0 {
            return None;
        }
        let dst = snap.get(px, py);
        if params.alpha_lock && dst[3] <= 0.0001 {
            return None;
        }
        let src = snap.sample_bilinear(p - delta);
        if src[3] <= 0.0001 && dst[3] <= 0.0001 {
            return None;
        }

        let out_a = if params.alpha_lock {
            dst[3]
        } else {
            dst[3] + (src[3] - dst[3]) * w
        };
        let color_t = (w * mix_amt).clamp(0.0, 1.0);
        let out_rgb = if src[3] > 0.001 && dst[3] > 0.001 {
            let diff =
                ((src[0] - dst[0]).powi(2) + (src[1] - dst[1]).powi(2) + (src[2] - dst[2]).powi(2))
                    .sqrt();
            if diff <= 1e-3 || matches!(params.smudge_mix_mode, SmudgeMixMode::Direct) {
                [
                    dst[0] + (src[0] - dst[0]) * color_t,
                    dst[1] + (src[1] - dst[1]) * color_t,
                    dst[2] + (src[2] - dst[2]) * color_t,
                ]
            } else {
                let mode = match params.smudge_mix_mode {
                    SmudgeMixMode::Pigment => MixMode::Pigment,
                    SmudgeMixMode::Oklab => MixMode::Oklab,
                    SmudgeMixMode::Direct => MixMode::Oklab,
                };
                let m = mixer.mix(
                    LinearRgba {
                        r: dst[0],
                        g: dst[1],
                        b: dst[2],
                        a: dst[3],
                    },
                    LinearRgba {
                        r: src[0],
                        g: src[1],
                        b: src[2],
                        a: src[3],
                    },
                    color_t,
                    mode,
                );
                [m.r, m.g, m.b]
            }
        } else if src[3] > dst[3] {
            [src[0], src[1], src[2]]
        } else {
            [dst[0], dst[1], dst[2]]
        };
        Some([out_rgb[0], out_rgb[1], out_rgb[2], out_a])
    })
}

/// Applies a fast separable Gaussian blur dab around `center`.
pub fn apply_blur_dab(grid: &mut TileGrid, center: Vec2, params: &ToolParams) -> Vec<TileCoord> {
    if params.radius_px <= 0.0 || params.strength <= 0.0 {
        return Vec::new();
    }
    let kernel_r = ((params.radius_px * 0.2).round() as i32).clamp(1, 3);
    let r_ceil = params.radius_px.ceil() as i32 + 1;
    let min_x = center.x.floor() as i32 - r_ceil;
    let max_x = center.x.ceil() as i32 + r_ceil + 1;
    let min_y = center.y.floor() as i32 - r_ceil;
    let max_y = center.y.ceil() as i32 + r_ceil + 1;

    let snap = RectSnap::capture(
        grid,
        min_x - kernel_r,
        min_y - kernel_r,
        max_x + kernel_r,
        max_y + kernel_r,
    );
    if snap.pixels.iter().all(|p| p[3] <= 0.0) {
        return Vec::new();
    }

    // Separable 1D kernel weights.
    let sigma = (kernel_r as f32 * 0.7).max(0.75);
    let two_s2 = 2.0 * sigma * sigma;
    let mut weights = Vec::with_capacity((kernel_r * 2 + 1) as usize);
    let mut w_sum = 0.0f32;
    for k in -kernel_r..=kernel_r {
        let w = (-((k * k) as f32) / two_s2).exp();
        weights.push(w);
        w_sum += w;
    }
    for w in &mut weights {
        *w /= w_sum;
    }

    // Horizontal pass over `[min_x..max_x) x [min_y - kernel_r .. max_y + kernel_r)` (premultiplied).
    let hw = (max_x - min_x) as usize;
    let hy0 = min_y - kernel_r;
    let hh = (max_y + kernel_r - hy0) as usize;
    let mut horiz = vec![[0.0f32; 4]; hw * hh];
    for row in 0..hh {
        let py = hy0 + row as i32;
        for col in 0..hw {
            let px = min_x + col as i32;
            let mut acc = [0.0f32; 4];
            for (ki, &w) in weights.iter().enumerate() {
                let s = snap.get(px + ki as i32 - kernel_r, py);
                acc[0] += s[0] * s[3] * w;
                acc[1] += s[1] * s[3] * w;
                acc[2] += s[2] * s[3] * w;
                acc[3] += s[3] * w;
            }
            horiz[row * hw + col] = acc;
        }
    }

    // Vertical pass + mask blend directly into `grid`.
    write_rect_pixels(grid, min_x, min_y, max_x, max_y, |px, py| {
        let p = Vec2::new(px as f32 + 0.5, py as f32 + 0.5);
        let mask = dab_mask(p.distance(center), params.radius_px, params.hardness);
        let blend = (params.strength * mask).clamp(0.0, 1.0);
        if blend <= 0.0 {
            return None;
        }
        let orig = snap.get(px, py);
        if params.alpha_lock && orig[3] <= 0.0001 {
            return None;
        }

        let col = (px - min_x) as usize;
        let base_row = (py - hy0) as usize;
        let mut acc = [0.0f32; 4];
        for (ki, &w) in weights.iter().enumerate() {
            let row = base_row + ki - kernel_r as usize;
            let h_px = horiz[row * hw + col];
            acc[0] += h_px[0] * w;
            acc[1] += h_px[1] * w;
            acc[2] += h_px[2] * w;
            acc[3] += h_px[3] * w;
        }

        let avg_a = acc[3].clamp(0.0, 1.0);
        if avg_a <= 1e-5 && orig[3] <= 1e-5 {
            return None;
        }
        let blurred = if avg_a > 1e-5 {
            [
                (acc[0] / acc[3]).clamp(0.0, 1.0),
                (acc[1] / acc[3]).clamp(0.0, 1.0),
                (acc[2] / acc[3]).clamp(0.0, 1.0),
                avg_a,
            ]
        } else {
            [0.0; 4]
        };

        let out_a = if params.alpha_lock {
            orig[3]
        } else {
            orig[3] + (blurred[3] - orig[3]) * blend
        };
        let out_rgb = if orig[3] > 1e-5 && blurred[3] > 1e-5 {
            [
                orig[0] + (blurred[0] - orig[0]) * blend,
                orig[1] + (blurred[1] - orig[1]) * blend,
                orig[2] + (blurred[2] - orig[2]) * blend,
            ]
        } else if blurred[3] > orig[3] {
            [blurred[0], blurred[1], blurred[2]]
        } else {
            [orig[0], orig[1], orig[2]]
        };
        Some([out_rgb[0], out_rgb[1], out_rgb[2], out_a])
    })
}

/// Applies one liquify deformation dab (`Push`, `TwirlCw`, `TwirlCcw`, `Pinch`, `Bloat`)
/// using a compact local [`RectSnap`] snapshot.
pub fn apply_liquify_dab(
    grid: &mut TileGrid,
    prev_center: Vec2,
    center: Vec2,
    params: &ToolParams,
) -> Vec<TileCoord> {
    if params.radius_px <= 0.0
        || params.strength <= 0.0
        || !prev_center.is_finite()
        || !center.is_finite()
    {
        return Vec::new();
    }
    let raw_delta = center - prev_center;
    if matches!(params.liquify_mode, LiquifyMode::Push) && raw_delta.length_squared() < 1e-6 {
        return Vec::new();
    }
    let delta = raw_delta.clamp_length_max((params.radius_px * 1.5 + 24.0).min(256.0));

    let r_ceil = (params.radius_px.ceil() as i32 + 1).clamp(1, 512);
    let margin =
        ((delta.length().ceil() as i32) + (params.radius_px * 0.4).ceil() as i32 + 4).min(280);
    let min_x = center.x.floor() as i32 - r_ceil;
    let max_x = center.x.ceil() as i32 + r_ceil + 1;
    let min_y = center.y.floor() as i32 - r_ceil;
    let max_y = center.y.ceil() as i32 + r_ceil + 1;

    let snap = RectSnap::capture(
        grid,
        min_x - margin,
        min_y - margin,
        max_x + margin,
        max_y + margin,
    );
    if snap.pixels.iter().all(|p| p[3] <= 0.0) {
        return Vec::new();
    }

    let r_sq = params.radius_px * params.radius_px;
    write_rect_pixels(grid, min_x, min_y, max_x, max_y, |px, py| {
        let p = Vec2::new(px as f32 + 0.5, py as f32 + 0.5);
        let offset = p - center;
        let dist_sq = offset.length_squared();
        if dist_sq >= r_sq {
            return None;
        }
        let dist = dist_sq.sqrt();
        let norm = (1.0 - dist / params.radius_px).clamp(0.0, 1.0);
        let falloff = norm * norm * params.strength;

        let src_pos = match params.liquify_mode {
            LiquifyMode::Push => p - delta * falloff,
            LiquifyMode::TwirlCw => rotate_offset(center, offset, -falloff * 0.45),
            LiquifyMode::TwirlCcw => rotate_offset(center, offset, falloff * 0.45),
            LiquifyMode::Pinch => center + offset * (1.0 + falloff * 0.35),
            LiquifyMode::Bloat => center + offset * (1.0 - falloff * 0.35).max(0.05),
        };

        let sampled = snap.sample_bilinear(src_pos);
        let orig = snap.get(px, py);
        if params.alpha_lock && orig[3] <= 0.0001 {
            return None;
        }
        if sampled[3] <= 0.0001 && orig[3] <= 0.0001 {
            return None;
        }
        Some(if params.alpha_lock {
            [sampled[0], sampled[1], sampled[2], orig[3]]
        } else {
            sampled
        })
    })
}

fn rotate_offset(center: Vec2, offset: Vec2, angle_rad: f32) -> Vec2 {
    let (s, c) = angle_rad.sin_cos();
    center + Vec2::new(offset.x * c - offset.y * s, offset.x * s + offset.y * c)
}

/// Rasterizes a closed freehand lasso polygon with 2x2 subpixel anti-aliasing
/// and fills all covered pixels with `fill_color`.
pub fn apply_lasso_fill(
    grid: &mut TileGrid,
    polygon: &[Vec2],
    fill_color: [f32; 4],
    alpha_lock: bool,
) -> Vec<TileCoord> {
    if polygon.len() < 3 || fill_color[3] <= 0.0 {
        return Vec::new();
    }

    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for pt in polygon {
        if !pt.is_finite() {
            continue;
        }
        min_x = min_x.min(pt.x);
        max_x = max_x.max(pt.x);
        min_y = min_y.min(pt.y);
        max_y = max_y.max(pt.y);
    }
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
        return Vec::new();
    }

    let x0 = min_x.floor() as i32;
    let x1 = (max_x.ceil() as i32 + 1).min(x0.saturating_add(8192));
    let y0 = min_y.floor() as i32;
    let y1 = (max_y.ceil() as i32 + 1).min(y0.saturating_add(8192));

    let sub_offsets = [
        Vec2::new(0.25, 0.25),
        Vec2::new(0.75, 0.25),
        Vec2::new(0.25, 0.75),
        Vec2::new(0.75, 0.75),
    ];

    let snap = RectSnap::capture(grid, x0, y0, x1, y1);
    write_rect_pixels(grid, x0, y0, x1, y1, |px, py| {
        let mut hits = 0u32;
        for off in sub_offsets {
            if point_in_polygon(Vec2::new(px as f32 + off.x, py as f32 + off.y), polygon) {
                hits += 1;
            }
        }
        if hits == 0 {
            return None;
        }
        let cov = (hits as f32 / 4.0) * fill_color[3].clamp(0.0, 1.0);
        let dst = snap.get(px, py);
        if alpha_lock && dst[3] <= 0.0001 {
            return None;
        }
        let out_a = if alpha_lock {
            dst[3]
        } else {
            cov + dst[3] * (1.0 - cov)
        };
        if out_a <= 1e-5 {
            return None;
        }
        let mix_t = if alpha_lock { cov } else { cov / out_a };
        Some([
            dst[0] + (fill_color[0] - dst[0]) * mix_t,
            dst[1] + (fill_color[1] - dst[1]) * mix_t,
            dst[2] + (fill_color[2] - dst[2]) * mix_t,
            out_a,
        ])
    })
}

fn point_in_polygon(p: Vec2, poly: &[Vec2]) -> bool {
    let mut inside = false;
    let n = poly.len();
    let mut j = n - 1;
    for i in 0..n {
        let a = poly[i];
        let b = poly[j];
        let crosses = (a.y > p.y) != (b.y > p.y);
        if crosses {
            let x_intersect = (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x;
            if p.x < x_intersect {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Picks the pixel color at `(px, py)` (returns `None` when completely transparent).
#[must_use]
pub fn pick_color(grid: &TileGrid, px: i32, py: i32) -> Option<LinearRgba> {
    let rgba = read_pixel_or_zero(grid, px, py);
    if rgba[3] <= 0.0001 {
        return None;
    }
    Some(LinearRgba {
        r: rgba[0],
        g: rgba[1],
        b: rgba[2],
        a: rgba[3],
    })
}

/// Dry-run result of [`plan_bucket_fill`]: the exact pixel set a bucket fill would
/// paint plus the tiles they fall into, computed without mutating the grid.
#[derive(Debug, Clone)]
pub struct BucketFillPlan {
    doc_width: usize,
    visited: Vec<bool>,
    tiles: Vec<TileCoord>,
}

impl BucketFillPlan {
    /// Unique [`TileCoord`]s the planned fill will modify.
    #[must_use]
    pub fn tiles(&self) -> &[TileCoord] {
        &self.tiles
    }

    /// Whether the plan is empty (the fill would paint nothing).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }
}

/// Contiguous scanline flood fill dry run bounded by `[0, width) x [0, height)`.
///
/// Computes the [`BucketFillPlan`] a bucket fill from `seed` would produce without
/// touching `grid`, so callers can snapshot every affected tile — including ones
/// that do not exist yet — before any pixel write.
#[must_use]
pub fn plan_bucket_fill(
    grid: &TileGrid,
    seed: (i32, i32),
    doc_width: u32,
    doc_height: u32,
    fill_color: [f32; 4],
    tolerance: f32,
) -> BucketFillPlan {
    let mut plan = BucketFillPlan {
        doc_width: doc_width as usize,
        visited: Vec::new(),
        tiles: Vec::new(),
    };
    if seed.0 < 0
        || seed.1 < 0
        || seed.0 >= doc_width as i32
        || seed.1 >= doc_height as i32
        || doc_width == 0
        || doc_height == 0
    {
        return plan;
    }

    let target = read_pixel_or_zero(grid, seed.0, seed.1);
    let tol = tolerance.clamp(0.0, 1.0);
    if color_dist(target, fill_color) <= 1e-4 {
        return plan;
    }

    let w = doc_width as usize;
    let h = doc_height as usize;
    let Some(pixel_count) = w.checked_mul(h) else {
        return plan;
    };
    if pixel_count > 67_108_864 {
        return plan;
    }
    plan.visited = vec![false; pixel_count];
    let mut queue = VecDeque::new();
    queue.push_back(seed);
    plan.visited[(seed.1 as usize) * w + (seed.0 as usize)] = true;

    let mut touched = HashSet::new();
    while let Some((cx, cy)) = queue.pop_front() {
        let (coord, _, _) = TileGrid::canvas_to_tile(cx, cy);
        touched.insert(coord);

        for (nx, ny) in [(cx - 1, cy), (cx + 1, cy), (cx, cy - 1), (cx, cy + 1)] {
            if nx < 0 || ny < 0 || nx >= doc_width as i32 || ny >= doc_height as i32 {
                continue;
            }
            let idx = (ny as usize) * w + (nx as usize);
            if plan.visited[idx] {
                continue;
            }
            let px_c = read_pixel_or_zero(grid, nx, ny);
            if color_dist(target, px_c) <= tol {
                plan.visited[idx] = true;
                queue.push_back((nx, ny));
            }
        }
    }
    plan.tiles = touched.into_iter().collect();
    plan
}

/// Executes a previously computed [`BucketFillPlan`], painting every planned pixel
/// with `fill_color`. Writes go through [`TileGrid::set_pixel`] so touched tiles
/// are marked dirty and re-uploaded to the GPU tile cache.
pub fn execute_bucket_fill(grid: &mut TileGrid, plan: &BucketFillPlan, fill_color: [f32; 4]) {
    let w = plan.doc_width;
    for (idx, &seen) in plan.visited.iter().enumerate() {
        if seen {
            let px = (idx % w) as i32;
            let py = (idx / w) as i32;
            grid.set_pixel(px, py, fill_color);
        }
    }
}

/// Contiguous scanline flood fill bounded by `[0, width) x [0, height)`.
///
/// Convenience wrapper planning then executing a [`BucketFillPlan`]; returns the
/// touched [`TileCoord`]s. Prefer [`plan_bucket_fill`] + [`execute_bucket_fill`]
/// when the affected tiles must be snapshotted before any pixel write.
pub fn apply_bucket_fill(
    grid: &mut TileGrid,
    seed: (i32, i32),
    doc_width: u32,
    doc_height: u32,
    fill_color: [f32; 4],
    tolerance: f32,
) -> Vec<TileCoord> {
    let plan = plan_bucket_fill(grid, seed, doc_width, doc_height, fill_color, tolerance);
    let tiles = plan.tiles().to_vec();
    execute_bucket_fill(grid, &plan, fill_color);
    tiles
}

fn color_dist(a: [f32; 4], b: [f32; 4]) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    let da = a[3] - b[3];
    ((dr * dr + dg * dg + db * db + da * da) * 0.25).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill_rect(grid: &mut TileGrid, x0: i32, y0: i32, x1: i32, y1: i32, rgba: [f32; 4]) {
        for y in y0..y1 {
            for x in x0..x1 {
                grid.set_pixel(x, y, rgba);
            }
        }
    }

    #[test]
    fn eraser_clears_alpha_and_medium() {
        let mut grid = TileGrid::new();
        fill_rect(&mut grid, 10, 10, 30, 30, [1.0, 0.0, 0.0, 1.0]);
        let (c, lx, ly) = TileGrid::canvas_to_tile(20, 20);
        let tile = grid.get_or_create_tile(c);
        let mut m = tile.get_medium(lx, ly).unwrap();
        m.wetness = 1.0;
        tile.set_medium(lx, ly, m).unwrap();

        let params = ToolParams {
            radius_px: 8.0,
            strength: 1.0,
            hardness: 1.0,
            ..Default::default()
        };
        apply_eraser_dab(&mut grid, Vec2::new(20.5, 20.5), &params);
        let after = grid.get_tile(c).unwrap().get_pixel(lx, ly).unwrap();
        assert_eq!(after[3], 0.0);
        assert_eq!(grid.get_medium_at(20, 20).unwrap().wetness, 0.0);
    }

    #[test]
    fn smudge_drags_blue_pigment_into_yellow_region_with_configurable_mix() {
        let mut grid = TileGrid::new();
        fill_rect(&mut grid, 10, 10, 30, 30, [0.02, 0.08, 0.85, 1.0]);
        fill_rect(&mut grid, 30, 10, 50, 30, [0.95, 0.85, 0.02, 1.0]);

        let params = ToolParams {
            radius_px: 8.0,
            strength: 0.9,
            hardness: 0.8,
            smudge_mix_mode: SmudgeMixMode::Pigment,
            smudge_color_mix: 1.0,
            ..Default::default()
        };
        apply_smudge_dab(
            &mut grid,
            Vec2::new(25.0, 20.0),
            Vec2::new(33.0, 20.0),
            &params,
        );

        let (c, lx, ly) = TileGrid::canvas_to_tile(33, 20);
        let smeared = grid.get_tile(c).unwrap().get_pixel(lx, ly).unwrap();
        assert!(
            smeared[2] > 0.08 && smeared[1] > smeared[0],
            "got {smeared:?}"
        );

        // Direct mode & 0% color_mix leaves underlying RGB untouched.
        let mut grid2 = TileGrid::new();
        fill_rect(&mut grid2, 10, 10, 30, 30, [0.02, 0.08, 0.85, 1.0]);
        fill_rect(&mut grid2, 30, 10, 50, 30, [0.95, 0.85, 0.02, 1.0]);
        let zero_mix = ToolParams {
            smudge_color_mix: 0.0,
            ..params
        };
        apply_smudge_dab(
            &mut grid2,
            Vec2::new(25.0, 20.0),
            Vec2::new(33.0, 20.0),
            &zero_mix,
        );
        let unmixed = grid2.get_tile(c).unwrap().get_pixel(lx, ly).unwrap();
        assert!((unmixed[0] - 0.95).abs() < 1e-4);
    }

    #[test]
    fn blur_softens_hard_step_edge() {
        let mut grid = TileGrid::new();
        fill_rect(&mut grid, 10, 10, 20, 30, [1.0, 1.0, 1.0, 1.0]);
        fill_rect(&mut grid, 20, 10, 30, 30, [0.0, 0.0, 0.0, 1.0]);

        let params = ToolParams {
            radius_px: 8.0,
            strength: 1.0,
            hardness: 1.0,
            ..Default::default()
        };
        apply_blur_dab(&mut grid, Vec2::new(20.0, 20.0), &params);
        let (c, lx, ly) = TileGrid::canvas_to_tile(20, 20);
        let edge = grid.get_tile(c).unwrap().get_pixel(lx, ly).unwrap();
        assert!(
            edge[0] > 0.15 && edge[0] < 0.85,
            "expected softened edge: {edge:?}"
        );
    }

    #[test]
    fn liquify_push_displaces_edge_forward() {
        let mut grid = TileGrid::new();
        fill_rect(&mut grid, 10, 10, 20, 30, [1.0, 0.0, 0.0, 1.0]);

        let params = ToolParams {
            radius_px: 10.0,
            strength: 1.0,
            liquify_mode: LiquifyMode::Push,
            ..Default::default()
        };
        apply_liquify_dab(
            &mut grid,
            Vec2::new(18.0, 20.0),
            Vec2::new(24.0, 20.0),
            &params,
        );
        let (c, lx, ly) = TileGrid::canvas_to_tile(22, 20);
        let pushed = grid.get_tile(c).unwrap().get_pixel(lx, ly).unwrap();
        assert!(
            pushed[0] > 0.5 && pushed[3] > 0.5,
            "expected red pushed to x=22: {pushed:?}"
        );
    }

    #[test]
    fn lasso_fill_fills_polygon_interior_and_skips_exterior() {
        let mut grid = TileGrid::new();
        let tri = vec![
            Vec2::new(10.0, 10.0),
            Vec2::new(40.0, 10.0),
            Vec2::new(25.0, 35.0),
        ];
        apply_lasso_fill(&mut grid, &tri, [0.2, 0.8, 0.3, 1.0], false);

        let (c_in, lx_in, ly_in) = TileGrid::canvas_to_tile(25, 18);
        let inside = grid
            .get_tile(c_in)
            .unwrap()
            .get_pixel(lx_in, ly_in)
            .unwrap();
        assert!((inside[1] - 0.8).abs() < 1e-5 && inside[3] > 0.99);

        let (c_out, lx_out, ly_out) = TileGrid::canvas_to_tile(5, 5);
        let outside = grid
            .get_tile(c_out)
            .map_or([0.0; 4], |t| t.get_pixel(lx_out, ly_out).unwrap());
        assert_eq!(outside[3], 0.0);
    }

    #[test]
    fn eyedropper_and_bucket_fill_work_together() {
        let mut grid = TileGrid::new();
        for i in 4..=12 {
            grid.set_pixel(i, 4, [0.0, 0.0, 0.0, 1.0]);
            grid.set_pixel(i, 12, [0.0, 0.0, 0.0, 1.0]);
            grid.set_pixel(4, i, [0.0, 0.0, 0.0, 1.0]);
            grid.set_pixel(12, i, [0.0, 0.0, 0.0, 1.0]);
        }
        assert!(pick_color(&grid, 8, 8).is_none());
        assert!(pick_color(&grid, 4, 4).is_some());

        apply_bucket_fill(&mut grid, (8, 8), 32, 32, [0.1, 0.7, 0.9, 1.0], 0.1);
        let filled = pick_color(&grid, 8, 8).unwrap();
        assert!((filled.b - 0.9).abs() < 1e-5);
        assert!(pick_color(&grid, 2, 2).is_none());
    }

    #[test]
    fn fast_drag_across_tile_boundary_snapshots_intermediate_tiles_for_undo() {
        let mut grid = TileGrid::new();
        // Paint across tiles (0,0), (1,0), and (2,0) across y=128.
        for x in 240..540 {
            grid.set_pixel(x, 128, [0.9, 0.2, 0.2, 1.0]);
        }
        let params = ToolParams {
            radius_px: 12.0,
            strength: 0.9,
            ..Default::default()
        };
        let mut session = crate::ToolSession::begin(
            ToolKind::Eraser,
            params,
            [1024, 512],
            [0.0; 4],
            1,
            Vec2::new(240.0, 128.0),
            &mut grid,
        );
        // Single high-speed jump spanning from tile 0 across tile 1 into tile 2!
        let touched = session.move_to(Vec2::new(530.0, 128.0), &mut grid);
        assert!(touched.contains(&TileCoord { x: 1, y: 0 }));

        let (mid_c, mid_lx, mid_ly) = TileGrid::canvas_to_tile(384, 128);
        let after_erase = grid
            .get_tile(mid_c)
            .unwrap()
            .get_pixel(mid_lx, mid_ly)
            .unwrap();
        assert!(after_erase[3] < 0.2);

        let entry = session.end(&mut grid).history_entry.unwrap();
        let mut history = crate::HistoryStack::default();
        history.push(entry);
        let undone = history.pop_undo().unwrap();
        crate::HistoryStack::apply_entry(&mut grid, &undone, true);

        let restored = grid
            .get_tile(mid_c)
            .unwrap()
            .get_pixel(mid_lx, mid_ly)
            .unwrap();
        assert!((restored[0] - 0.9).abs() < 1e-5 && restored[3] > 0.99);
    }
}
