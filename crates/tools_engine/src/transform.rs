//! Interactive affine transform tool (translate, scale, rotate, flip) with
//! bilinear resampling for selected regions or whole layers.

use std::collections::HashSet;

use glam::{Mat2, Vec2};
use paint_core::{TILE_SIZE, TileCoord, TileGrid};

use crate::history::{HistoryBuilder, HistoryEntry};
use crate::selection::SelectionMask;

/// Affine transform parameters relative to the lifted source center.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransformParams {
    pub translate: Vec2,
    pub scale: Vec2,
    pub rotation_rad: f32,
}

impl Default for TransformParams {
    fn default() -> Self {
        Self {
            translate: Vec2::ZERO,
            scale: Vec2::ONE,
            rotation_rad: 0.0,
        }
    }
}

/// Copied rectangular canvas region (`[x0, y0, x1, y1]` + straight linear RGBA pixels).
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasClipboard {
    pub bounds: [i32; 4],
    pub pixels: Vec<[f32; 4]>,
}

/// Copies pixels inside `selection` (or all non-empty pixels on `grid` when selection is empty).
#[must_use]
pub fn copy_selected_pixels(grid: &TileGrid, selection: &SelectionMask) -> Option<CanvasClipboard> {
    let bounds = if let Some(b) = selection.bounds() {
        b
    } else {
        compute_non_empty_bounds(grid)?
    };
    let [x0, y0, x1, y1] = bounds;
    let w = (x1 - x0) as usize;
    let h = (y1 - y0) as usize;
    let mut pixels = vec![[0.0f32; 4]; w * h];
    let mut any = false;

    for py in y0..y1 {
        for px in x0..x1 {
            let cov = if selection.is_empty() {
                1.0
            } else {
                selection.coverage_at(px, py)
            };
            if cov <= 0.0 {
                continue;
            }
            let (coord, lx, ly) = TileGrid::canvas_to_tile(px, py);
            let Some(tile) = grid.get_tile(coord) else {
                continue;
            };
            let Ok(orig) = tile.get_pixel(lx, ly) else {
                continue;
            };
            if orig[3] <= 0.0 {
                continue;
            }
            any = true;
            pixels[(py - y0) as usize * w + (px - x0) as usize] =
                [orig[0], orig[1], orig[2], orig[3] * cov];
        }
    }

    any.then_some(CanvasClipboard { bounds, pixels })
}

/// Cuts pixels inside `selection` (or whole active layer) into a [`CanvasClipboard`] and undo entry.
#[must_use]
pub fn cut_selected_pixels(
    grid: &mut TileGrid,
    layer_id: u64,
    selection: &SelectionMask,
) -> Option<(CanvasClipboard, HistoryEntry, Vec<TileCoord>)> {
    let clip = copy_selected_pixels(grid, selection)?;
    let [x0, y0, x1, y1] = clip.bounds;
    let w = (x1 - x0) as usize;

    let mut candidate_tiles = HashSet::new();
    for py in y0..y1 {
        for px in x0..x1 {
            if clip.pixels[(py - y0) as usize * w + (px - x0) as usize][3] > 0.0 {
                let (coord, _, _) = TileGrid::canvas_to_tile(px, py);
                candidate_tiles.insert(coord);
            }
        }
    }
    let tile_vec: Vec<TileCoord> = candidate_tiles.iter().copied().collect();
    let mut builder = HistoryBuilder::new("Cut", layer_id);
    builder.snapshot_many(grid, &tile_vec);

    let mut touched = HashSet::new();
    for py in y0..y1 {
        for px in x0..x1 {
            let cov = if selection.is_empty() {
                1.0
            } else {
                selection.coverage_at(px, py)
            };
            if cov <= 0.0 {
                continue;
            }
            let (coord, lx, ly) = TileGrid::canvas_to_tile(px, py);
            let Some(tile) = grid.get_tile(coord) else {
                continue;
            };
            let Ok(orig) = tile.get_pixel(lx, ly) else {
                continue;
            };
            if orig[3] <= 0.0 {
                continue;
            }
            let rem_a = (orig[3] * (1.0 - cov)).clamp(0.0, 1.0);
            let cleared = if rem_a <= 1e-5 {
                [0.0; 4]
            } else {
                [orig[0], orig[1], orig[2], rem_a]
            };
            grid.set_pixel(px, py, cleared);
            touched.insert(coord);
        }
    }

    let entry = builder.finish(grid);
    Some((clip, entry, touched.into_iter().collect()))
}

/// Active floating transform session lifting pixels from a layer [`TileGrid`].
#[derive(Debug)]
pub struct FloatingTransform {
    pub layer_id: u64,
    /// Bounding box `[x0, y0, x1, y1]` of the lifted source pixels.
    pub src_bounds: [i32; 4],
    /// Source pixels in row-major `(x1 - x0) * (y1 - y0)` order (straight linear RGBA).
    src_pixels: Vec<[f32; 4]>,
    /// Premultiplied `[r*a, g*a, b*a, a]` copy for fast bilinear resampling during live preview.
    src_premult: Vec<[f32; 4]>,
    /// Unmodified background grid underneath the lifted region.
    base_grid: TileGrid,
    prev_dest_bounds: Option<[i32; 4]>,
    pub params: TransformParams,
}

impl FloatingTransform {
    /// Lifts pixels inside `selection` (or all non-empty pixels on `grid` if `selection` is empty).
    /// Returns `None` if there are no opaque pixels to transform.
    #[must_use]
    pub fn begin(layer_id: u64, grid: &TileGrid, selection: &SelectionMask) -> Option<Self> {
        let bounds = if let Some(b) = selection.bounds() {
            b
        } else {
            compute_non_empty_bounds(grid)?
        };
        let [x0, y0, x1, y1] = bounds;
        let w = (x1 - x0) as usize;
        let h = (y1 - y0) as usize;
        let mut src_pixels = vec![[0.0f32; 4]; w * h];

        let mut base_grid = clone_tile_grid(grid);
        let mut any_pixel = false;

        for py in y0..y1 {
            for px in x0..x1 {
                let cov = if selection.is_empty() {
                    1.0
                } else {
                    selection.coverage_at(px, py)
                };
                if cov <= 0.0 {
                    continue;
                }
                let (coord, lx, ly) = TileGrid::canvas_to_tile(px, py);
                let Some(tile) = grid.get_tile(coord) else {
                    continue;
                };
                let Ok(orig) = tile.get_pixel(lx, ly) else {
                    continue;
                };
                if orig[3] <= 0.0 {
                    continue;
                }
                any_pixel = true;
                src_pixels[(py - y0) as usize * w + (px - x0) as usize] =
                    [orig[0], orig[1], orig[2], orig[3] * cov];

                // Clear lifted coverage from the underlying base grid.
                let rem_a = (orig[3] * (1.0 - cov)).clamp(0.0, 1.0);
                let cleared = if rem_a <= 1e-5 {
                    [0.0; 4]
                } else {
                    [orig[0], orig[1], orig[2], rem_a]
                };
                base_grid.set_pixel(px, py, cleared);
            }
        }

        if !any_pixel {
            return None;
        }

        let src_premult = src_pixels
            .iter()
            .map(|c| [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]])
            .collect();

        Some(Self {
            layer_id,
            src_bounds: bounds,
            src_pixels,
            src_premult,
            base_grid,
            prev_dest_bounds: Some(bounds),
            params: TransformParams::default(),
        })
    }

    /// Creates a live [`FloatingTransform`] from pasted clipboard pixels above `grid`.
    #[must_use]
    pub fn from_clipboard(layer_id: u64, grid: &TileGrid, clip: &CanvasClipboard) -> Option<Self> {
        if clip.pixels.iter().all(|p| p[3] <= 0.0) {
            return None;
        }
        let src_premult = clip
            .pixels
            .iter()
            .map(|c| [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]])
            .collect();
        Some(Self {
            layer_id,
            src_bounds: clip.bounds,
            src_pixels: clip.pixels.clone(),
            src_premult,
            base_grid: clone_tile_grid(grid),
            prev_dest_bounds: None,
            params: TransformParams::default(),
        })
    }

    /// Snapshots the currently floating pixels at original bounds into a [`CanvasClipboard`].
    #[must_use]
    pub fn to_clipboard(&self) -> CanvasClipboard {
        CanvasClipboard {
            bounds: self.src_bounds,
            pixels: self.src_pixels.clone(),
        }
    }

    /// Geometric center of the lifted source bounds in canvas space.
    #[must_use]
    pub fn src_center(&self) -> Vec2 {
        let [x0, y0, x1, y1] = self.src_bounds;
        Vec2::new((x0 + x1) as f32 * 0.5, (y0 + y1) as f32 * 0.5)
    }

    /// Transformed 4 corners `[TL, TR, BR, BL]` in canvas space for bounding-box gizmo rendering.
    #[must_use]
    pub fn transformed_corners(&self) -> [Vec2; 4] {
        let [x0, y0, x1, y1] = self.src_bounds;
        let c = self.src_center();
        let rot = Mat2::from_angle(self.params.rotation_rad);
        let corners = [
            Vec2::new(x0 as f32, y0 as f32),
            Vec2::new(x1 as f32, y0 as f32),
            Vec2::new(x1 as f32, y1 as f32),
            Vec2::new(x0 as f32, y1 as f32),
        ];
        corners.map(|p| {
            let local = (p - c) * self.params.scale;
            c + self.params.translate + rot * local
        })
    }

    /// Axis-aligned destination pixel bounds `[dx0, dy0, dx1, dy1]` covering the transform.
    #[must_use]
    pub fn dest_bounds(&self) -> [i32; 4] {
        let corners = self.transformed_corners();
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in corners {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
        [
            min_x.floor() as i32 - 1,
            min_y.floor() as i32 - 1,
            max_x.ceil() as i32 + 1,
            max_y.ceil() as i32 + 1,
        ]
    }

    /// Flips horizontally around the lifted center.
    pub fn flip_horizontal(&mut self) {
        self.params.scale.x = -self.params.scale.x;
    }

    /// Flips vertically around the lifted center.
    pub fn flip_vertical(&mut self) {
        self.params.scale.y = -self.params.scale.y;
    }

    /// Resets transform parameters to identity.
    pub fn reset(&mut self) {
        self.params = TransformParams::default();
    }

    /// Renders live preview of `base_grid` + transformed floating pixels directly into `grid`
    /// using per-tile slice loops and incremental affine stepping (zero per-pixel HashMap lookups).
    pub fn preview_into(&mut self, grid: &mut TileGrid) -> Vec<TileCoord> {
        let mut touched: HashSet<TileCoord> = HashSet::new();
        let curr_bounds = self.dest_bounds();
        let ts = TILE_SIZE as i32;
        let ts_u = TILE_SIZE as usize;

        // 1. Restore `prev_dest_bounds ∪ curr_bounds` per tile from `base_grid`.
        let restore_bounds = match self.prev_dest_bounds {
            Some(prev) => [
                prev[0].min(curr_bounds[0]),
                prev[1].min(curr_bounds[1]),
                prev[2].max(curr_bounds[2]),
                prev[3].max(curr_bounds[3]),
            ],
            None => curr_bounds,
        };
        let [rx0, ry0, rx1, ry1] = restore_bounds;
        if rx1 > rx0 && ry1 > ry0 {
            for ty in ry0.div_euclid(ts)..=(ry1 - 1).div_euclid(ts) {
                for tx in rx0.div_euclid(ts)..=(rx1 - 1).div_euclid(ts) {
                    let coord = TileCoord { x: tx, y: ty };
                    let ox = tx * ts;
                    let oy = ty * ts;
                    let cx0 = rx0.max(ox);
                    let cx1 = rx1.min(ox + ts);
                    let cy0 = ry0.max(oy);
                    let cy1 = ry1.min(oy + ts);

                    let base_pixels = self.base_grid.get_tile(coord).map(|t| t.pixels());
                    let Some(dst_tile) = grid.tiles_mut().get_mut(&coord) else {
                        // Only allocate missing tile if base_grid has non-zero pixels in rect.
                        if let Some(bp) = base_pixels {
                            let mut any = false;
                            'chk: for py in cy0..cy1 {
                                let row = (py - oy) as usize * ts_u;
                                for px in cx0..cx1 {
                                    if bp[row + (px - ox) as usize][3] > 0.0 {
                                        any = true;
                                        break 'chk;
                                    }
                                }
                            }
                            if any {
                                let dst = grid.get_or_create_tile(coord).pixels_mut();
                                for py in cy0..cy1 {
                                    let row = (py - oy) as usize * ts_u;
                                    let x_s = row + (cx0 - ox) as usize;
                                    let x_e = row + (cx1 - ox) as usize;
                                    dst[x_s..x_e].copy_from_slice(&bp[x_s..x_e]);
                                }
                                touched.insert(coord);
                            }
                        }
                        continue;
                    };

                    let dst = dst_tile.pixels_mut();
                    let mut tile_dirty = false;
                    match base_pixels {
                        Some(bp) => {
                            for py in cy0..cy1 {
                                let row = (py - oy) as usize * ts_u;
                                for px in cx0..cx1 {
                                    let idx = row + (px - ox) as usize;
                                    if dst[idx] != bp[idx] {
                                        dst[idx] = bp[idx];
                                        tile_dirty = true;
                                    }
                                }
                            }
                        }
                        None => {
                            for py in cy0..cy1 {
                                let row = (py - oy) as usize * ts_u;
                                for px in cx0..cx1 {
                                    let idx = row + (px - ox) as usize;
                                    if dst[idx] != [0.0; 4] {
                                        dst[idx] = [0.0; 4];
                                        tile_dirty = true;
                                    }
                                }
                            }
                        }
                    }
                    if tile_dirty {
                        touched.insert(coord);
                    }
                }
            }
        }
        self.prev_dest_bounds = Some(curr_bounds);

        // 2. Forward resample lifted pixels into `curr_bounds` tile-by-tile using incremental stepping.
        let [dx0, dy0, dx1, dy1] = curr_bounds;
        if dx1 <= dx0 || dy1 <= dy0 {
            return touched.into_iter().collect();
        }
        let center = self.src_center();
        let inv_rot = Mat2::from_angle(-self.params.rotation_rad);
        let sx = if self.params.scale.x.abs() < 1e-4 {
            1e-4 * self.params.scale.x.signum().max(1.0)
        } else {
            self.params.scale.x
        };
        let sy = if self.params.scale.y.abs() < 1e-4 {
            1e-4 * self.params.scale.y.signum().max(1.0)
        } else {
            self.params.scale.y
        };
        let step_x = {
            let u = inv_rot * Vec2::new(1.0, 0.0);
            Vec2::new(u.x / sx, u.y / sy)
        };
        let step_y = {
            let u = inv_rot * Vec2::new(0.0, 1.0);
            Vec2::new(u.x / sx, u.y / sy)
        };
        let inv_origin = {
            let u = inv_rot * (Vec2::ZERO - center - self.params.translate);
            center + Vec2::new(u.x / sx, u.y / sy)
        };

        for ty in dy0.div_euclid(ts)..=(dy1 - 1).div_euclid(ts) {
            for tx in dx0.div_euclid(ts)..=(dx1 - 1).div_euclid(ts) {
                let coord = TileCoord { x: tx, y: ty };
                let ox = tx * ts;
                let oy = ty * ts;
                let cx0 = dx0.max(ox);
                let cx1 = dx1.min(ox + ts);
                let cy0 = dy0.max(oy);
                let cy1 = dy1.min(oy + ts);

                let mut updates: Vec<(usize, [f32; 4])> = Vec::new();
                let mut wrote_any = false;
                let tile_exists = grid.get_tile(coord).is_some();

                for py in cy0..cy1 {
                    let row = (py - oy) as usize * ts_u;
                    let mut src_p =
                        inv_origin + step_x * (cx0 as f32 + 0.5) + step_y * (py as f32 + 0.5);
                    for px in cx0..cx1 {
                        let sampled = self.sample_src_bilinear(src_p);
                        src_p += step_x;
                        if sampled[3] <= 1e-5 {
                            continue;
                        }
                        let idx = row + (px - ox) as usize;
                        updates.push((idx, sampled));
                        if tile_exists || sampled[3] > 0.0 {
                            wrote_any = true;
                        }
                    }
                }

                if wrote_any {
                    let dst = grid.get_or_create_tile(coord).pixels_mut();
                    for (idx, s) in updates {
                        let bg = dst[idx];
                        let out_a = s[3] + bg[3] * (1.0 - s[3]);
                        dst[idx] = if out_a > 1e-5 {
                            let t = s[3] / out_a;
                            [
                                bg[0] + (s[0] - bg[0]) * t,
                                bg[1] + (s[1] - bg[1]) * t,
                                bg[2] + (s[2] - bg[2]) * t,
                                out_a,
                            ]
                        } else {
                            [0.0; 4]
                        };
                    }
                    touched.insert(coord);
                }
            }
        }

        touched.into_iter().collect()
    }

    /// Restores the original un-transformed pixels onto `grid`.
    pub fn cancel(self, grid: &mut TileGrid) -> Vec<TileCoord> {
        let mut coords: HashSet<TileCoord> = grid.tiles().keys().copied().collect();
        *grid = self.base_grid;
        let [x0, y0, x1, y1] = self.src_bounds;
        let w = (x1 - x0) as usize;
        for py in y0..y1 {
            for px in x0..x1 {
                let s = self.src_pixels[(py - y0) as usize * w + (px - x0) as usize];
                if s[3] <= 0.0 {
                    continue;
                }
                let (coord, lx, ly) = TileGrid::canvas_to_tile(px, py);
                let bg = grid
                    .get_tile(coord)
                    .and_then(|t| t.get_pixel(lx, ly).ok())
                    .unwrap_or([0.0; 4]);
                let out_a = s[3] + bg[3] * (1.0 - s[3]);
                let out = if out_a > 1e-5 {
                    let t = s[3] / out_a;
                    [
                        bg[0] + (s[0] - bg[0]) * t,
                        bg[1] + (s[1] - bg[1]) * t,
                        bg[2] + (s[2] - bg[2]) * t,
                        out_a,
                    ]
                } else {
                    [0.0; 4]
                };
                grid.set_pixel(px, py, out);
                coords.insert(coord);
            }
        }
        coords.into_iter().collect()
    }

    /// Commits the transform and builds an undoable [`HistoryEntry`].
    #[must_use]
    pub fn commit(mut self, grid: &mut TileGrid) -> (HistoryEntry, Vec<TileCoord>) {
        // Restore original state first so `HistoryBuilder` snapshots pre-transform pixels!
        let mut original = clone_tile_grid(&self.base_grid);
        let [x0, y0, x1, y1] = self.src_bounds;
        let w = (x1 - x0) as usize;
        for py in y0..y1 {
            for px in x0..x1 {
                let s = self.src_pixels[(py - y0) as usize * w + (px - x0) as usize];
                if s[3] <= 0.0 {
                    continue;
                }
                let (coord, lx, ly) = TileGrid::canvas_to_tile(px, py);
                let bg = original
                    .get_tile(coord)
                    .and_then(|t| t.get_pixel(lx, ly).ok())
                    .unwrap_or([0.0; 4]);
                let out_a = s[3] + bg[3] * (1.0 - s[3]);
                let out = if out_a > 1e-5 {
                    let t = s[3] / out_a;
                    [
                        bg[0] + (s[0] - bg[0]) * t,
                        bg[1] + (s[1] - bg[1]) * t,
                        bg[2] + (s[2] - bg[2]) * t,
                        out_a,
                    ]
                } else {
                    [0.0; 4]
                };
                original.set_pixel(px, py, out);
            }
        }

        let touched = self.preview_into(grid);
        let mut builder = HistoryBuilder::new("Transform", self.layer_id);
        let mut all_coords: HashSet<TileCoord> = touched.iter().copied().collect();
        all_coords.extend(original.tiles().keys().copied());
        let coords_vec: Vec<TileCoord> = all_coords.into_iter().collect();
        builder.snapshot_many(&original, &coords_vec);
        let entry = builder.finish(grid);
        (entry, coords_vec)
    }

    fn sample_src_bilinear(&self, pos: Vec2) -> [f32; 4] {
        let [x0, y0, x1, y1] = self.src_bounds;
        let w = (x1 - x0) as usize;
        let fx = pos.x - 0.5;
        let fy = pos.y - 0.5;
        let ix0 = fx.floor() as i32;
        let iy0 = fy.floor() as i32;
        let tx = (fx - ix0 as f32).clamp(0.0, 1.0);
        let ty = (fy - iy0 as f32).clamp(0.0, 1.0);

        let read = |px: i32, py: i32| -> [f32; 4] {
            if px < x0 || px >= x1 || py < y0 || py >= y1 {
                return [0.0; 4];
            }
            self.src_premult[(py - y0) as usize * w + (px - x0) as usize]
        };
        let p00 = read(ix0, iy0);
        let p10 = read(ix0 + 1, iy0);
        let p01 = read(ix0, iy0 + 1);
        let p11 = read(ix0 + 1, iy0 + 1);

        let lerp4 = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] {
            [
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                a[2] + (b[2] - a[2]) * t,
                a[3] + (b[3] - a[3]) * t,
            ]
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

fn clone_tile_grid(src: &TileGrid) -> TileGrid {
    let mut dst = TileGrid::new();
    for (&coord, tile) in src.tiles() {
        let t = dst.get_or_create_tile(coord);
        t.pixels_mut().copy_from_slice(tile.pixels());
        t.medium_mut().copy_from_slice(tile.medium());
    }
    dst
}

fn compute_non_empty_bounds(grid: &TileGrid) -> Option<[i32; 4]> {
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    let ts = TILE_SIZE as i32;

    for (&coord, tile) in grid.tiles() {
        let ox = coord.x * ts;
        let oy = coord.y * ts;
        let pixels = tile.pixels();
        for ly in 0..TILE_SIZE {
            for lx in 0..TILE_SIZE {
                if pixels[(ly * TILE_SIZE + lx) as usize][3] > 0.0 {
                    let px = ox + lx as i32;
                    let py = oy + ly as i32;
                    min_x = min_x.min(px);
                    min_y = min_y.min(py);
                    max_x = max_x.max(px + 1);
                    max_y = max_y.max(py + 1);
                }
            }
        }
    }
    if min_x < max_x && min_y < max_y {
        Some([min_x, min_y, max_x, max_y])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform_translates_and_commits_undoable_history() {
        let mut grid = TileGrid::new();
        for y in 10..20 {
            for x in 10..20 {
                grid.set_pixel(x, y, [0.9, 0.2, 0.1, 1.0]);
            }
        }
        let sel = SelectionMask::from_rect(Vec2::new(10.0, 10.0), Vec2::new(20.0, 20.0));
        let mut ft = FloatingTransform::begin(1, &grid, &sel).unwrap();
        ft.params.translate = Vec2::new(30.0, 0.0);
        ft.preview_into(&mut grid);

        let (c, lx_old, ly_old) = TileGrid::canvas_to_tile(15, 15);
        assert_eq!(
            grid.get_tile(c).unwrap().get_pixel(lx_old, ly_old).unwrap()[3],
            0.0
        );

        let (c2, lx_new, ly_new) = TileGrid::canvas_to_tile(45, 15);
        assert!(
            grid.get_tile(c2)
                .unwrap()
                .get_pixel(lx_new, ly_new)
                .unwrap()[0]
                > 0.8
        );

        let (entry, _) = ft.commit(&mut grid);
        assert_eq!(entry.label, "Transform");
        assert!(!entry.patches.is_empty());
    }

    #[test]
    fn copy_cut_paste_round_trip_preserves_and_undoes_pixels() {
        let mut grid = TileGrid::new();
        for y in 4..10 {
            for x in 4..10 {
                grid.set_pixel(x, y, [0.2, 0.7, 0.9, 1.0]);
            }
        }
        let sel = SelectionMask::from_rect(Vec2::new(4.0, 4.0), Vec2::new(10.0, 10.0));
        let (clip, cut_entry, _) = cut_selected_pixels(&mut grid, 1, &sel).expect("cut succeeds");
        assert_eq!(clip.bounds, [4, 4, 10, 10]);
        assert!(!cut_entry.patches.is_empty());

        let (c, lx, ly) = TileGrid::canvas_to_tile(6, 6);
        assert_eq!(grid.get_tile(c).unwrap().get_pixel(lx, ly).unwrap()[3], 0.0);

        let mut paste_grid = TileGrid::new();
        let mut ft = FloatingTransform::from_clipboard(2, &paste_grid, &clip).expect("paste");
        ft.params.translate = Vec2::new(20.0, 0.0);
        ft.preview_into(&mut paste_grid);
        let (pc, plx, ply) = TileGrid::canvas_to_tile(26, 6);
        assert!(
            paste_grid
                .get_tile(pc)
                .unwrap()
                .get_pixel(plx, ply)
                .unwrap()[2]
                > 0.8
        );
    }
}
