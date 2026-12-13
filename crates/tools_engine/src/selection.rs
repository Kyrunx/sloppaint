//! Selection mask generation, boolean combinations, morphological expansion,
//! feathering, inversion, and pixel fill/delete operations.

use std::collections::{HashSet, VecDeque};

use glam::Vec2;
use paint_core::{TileCoord, TileGrid};

/// Shape/method used by [`crate::ToolKind::Select`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectShape {
    #[default]
    Rect,
    Ellipse,
    Lasso,
    MagicWand,
}

/// Boolean combination mode for applying a new selection onto an existing mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionOp {
    #[default]
    Replace,
    Add,
    Subtract,
    Intersect,
}

/// Interactive options for [`crate::ToolKind::Select`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionOptions {
    pub shape: SelectShape,
    pub op: SelectionOp,
    pub feather_px: f32,
    pub wand_tolerance: f32,
    pub anti_alias: bool,
}

impl Default for SelectionOptions {
    fn default() -> Self {
        Self {
            shape: SelectShape::Rect,
            op: SelectionOp::Replace,
            feather_px: 0.0,
            wand_tolerance: 0.12,
            anti_alias: true,
        }
    }
}

/// Bounded per-pixel alpha selection mask in `[0.0, 1.0]`.
#[derive(Debug, Clone, Default)]
pub struct SelectionMask {
    /// Inclusive-min, exclusive-max bounding box `[x0, y0, x1, y1]` in canvas pixels.
    bounds: Option<[i32; 4]>,
    data: Vec<f32>,
}

impl SelectionMask {
    /// Creates an empty (unselected) mask.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// `true` when no pixels have non-zero selection coverage.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bounds.is_none() || self.data.iter().all(|&v| v <= 0.0)
    }

    /// Bounding box `[x0, y0, x1, y1]` (`x1 > x0`, `y1 > y0`), or `None` when empty.
    #[must_use]
    pub fn bounds(&self) -> Option<[i32; 4]> {
        self.bounds
    }

    /// Clears the selection.
    pub fn clear(&mut self) {
        self.bounds = None;
        self.data.clear();
    }

    /// Returns selection coverage in `[0.0, 1.0]` at canvas pixel `(px, py)`.
    #[must_use]
    pub fn coverage_at(&self, px: i32, py: i32) -> f32 {
        let Some([x0, y0, x1, y1]) = self.bounds else {
            return 0.0;
        };
        if px < x0 || px >= x1 || py < y0 || py >= y1 {
            return 0.0;
        }
        let w = (x1 - x0) as usize;
        self.data[(py - y0) as usize * w + (px - x0) as usize]
    }

    /// Selects the entire `[0, doc_w) x [0, doc_h)` canvas.
    #[must_use]
    pub fn select_all(doc_w: u32, doc_h: u32) -> Self {
        if doc_w == 0 || doc_h == 0 {
            return Self::empty();
        }
        Self {
            bounds: Some([0, 0, doc_w as i32, doc_h as i32]),
            data: vec![1.0; (doc_w * doc_h) as usize],
        }
    }

    /// Builds a rectangular selection between two arbitrary corner points.
    #[must_use]
    pub fn from_rect(a: Vec2, b: Vec2) -> Self {
        let x0 = a.x.min(b.x).floor() as i32;
        let y0 = a.y.min(b.y).floor() as i32;
        let x1 = a.x.max(b.x).ceil() as i32;
        let y1 = a.y.max(b.y).ceil() as i32;
        if x1 <= x0 || y1 <= y0 {
            return Self::empty();
        }
        let w = (x1 - x0) as usize;
        let h = (y1 - y0) as usize;
        Self {
            bounds: Some([x0, y0, x1, y1]),
            data: vec![1.0; w * h],
        }
    }

    /// Builds an elliptical selection inscribed inside the `[a, b]` bounding box.
    #[must_use]
    pub fn from_ellipse(a: Vec2, b: Vec2, anti_alias: bool) -> Self {
        let x0 = a.x.min(b.x).floor() as i32;
        let y0 = a.y.min(b.y).floor() as i32;
        let x1 = a.x.max(b.x).ceil() as i32;
        let y1 = a.y.max(b.y).ceil() as i32;
        if x1 <= x0 || y1 <= y0 {
            return Self::empty();
        }
        let cx = (a.x + b.x) * 0.5;
        let cy = (a.y + b.y) * 0.5;
        let rx = ((a.x - b.x).abs() * 0.5).max(0.5);
        let ry = ((a.y - b.y).abs() * 0.5).max(0.5);
        let w = (x1 - x0) as usize;
        let h = (y1 - y0) as usize;
        let mut data = vec![0.0f32; w * h];
        let offs = if anti_alias {
            &[(0.25f32, 0.25f32), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)][..]
        } else {
            &[(0.5f32, 0.5f32)][..]
        };

        for py in y0..y1 {
            for px in x0..x1 {
                let mut hits = 0u32;
                for &(ox, oy) in offs {
                    let dx = (px as f32 + ox - cx) / rx;
                    let dy = (py as f32 + oy - cy) / ry;
                    if dx * dx + dy * dy <= 1.0 {
                        hits += 1;
                    }
                }
                data[(py - y0) as usize * w + (px - x0) as usize] = hits as f32 / offs.len() as f32;
            }
        }
        trim_mask([x0, y0, x1, y1], data)
    }

    /// Builds a freehand/polygon lasso selection mask.
    #[must_use]
    pub fn from_polygon(poly: &[Vec2], anti_alias: bool) -> Self {
        if poly.len() < 3 {
            return Self::empty();
        }
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for pt in poly {
            min_x = min_x.min(pt.x);
            max_x = max_x.max(pt.x);
            min_y = min_y.min(pt.y);
            max_y = max_y.max(pt.y);
        }
        let x0 = min_x.floor() as i32;
        let y0 = min_y.floor() as i32;
        let x1 = max_x.ceil() as i32;
        let y1 = max_y.ceil() as i32;
        if x1 <= x0 || y1 <= y0 {
            return Self::empty();
        }

        let w = (x1 - x0) as usize;
        let h = (y1 - y0) as usize;
        let mut data = vec![0.0f32; w * h];
        let offs = if anti_alias {
            &[(0.25f32, 0.25f32), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)][..]
        } else {
            &[(0.5f32, 0.5f32)][..]
        };

        for py in y0..y1 {
            for px in x0..x1 {
                let mut hits = 0u32;
                for &(ox, oy) in offs {
                    if crate::tools::point_in_polygon(
                        Vec2::new(px as f32 + ox, py as f32 + oy),
                        poly,
                    ) {
                        hits += 1;
                    }
                }
                data[(py - y0) as usize * w + (px - x0) as usize] = hits as f32 / offs.len() as f32;
            }
        }
        trim_mask([x0, y0, x1, y1], data)
    }

    /// Contiguous magic-wand color selection inside `[0, doc_w) x [0, doc_h)`.
    #[must_use]
    pub fn from_magic_wand(
        grid: &TileGrid,
        seed: (i32, i32),
        doc_w: u32,
        doc_h: u32,
        tolerance: f32,
    ) -> Self {
        if seed.0 < 0
            || seed.1 < 0
            || seed.0 >= doc_w as i32
            || seed.1 >= doc_h as i32
            || doc_w == 0
            || doc_h == 0
        {
            return Self::empty();
        }

        let read_px = |x: i32, y: i32| -> [f32; 4] {
            let (c, lx, ly) = TileGrid::canvas_to_tile(x, y);
            grid.get_tile(c)
                .and_then(|t| t.get_pixel(lx, ly).ok())
                .unwrap_or([0.0; 4])
        };

        let target = read_px(seed.0, seed.1);
        let tol = tolerance.clamp(0.0, 1.0);
        let w = doc_w as usize;
        let h = doc_h as usize;
        let mut mask = vec![0.0f32; w * h];
        let mut queue = VecDeque::new();
        queue.push_back(seed);
        mask[seed.1 as usize * w + seed.0 as usize] = 1.0;

        while let Some((cx, cy)) = queue.pop_front() {
            for (nx, ny) in [(cx - 1, cy), (cx + 1, cy), (cx, cy - 1), (cx, cy + 1)] {
                if nx < 0 || ny < 0 || nx >= doc_w as i32 || ny >= doc_h as i32 {
                    continue;
                }
                let idx = ny as usize * w + nx as usize;
                if mask[idx] > 0.0 {
                    continue;
                }
                let c = read_px(nx, ny);
                let dist = (((c[0] - target[0]).powi(2)
                    + (c[1] - target[1]).powi(2)
                    + (c[2] - target[2]).powi(2)
                    + (c[3] - target[3]).powi(2))
                    * 0.25)
                    .sqrt();
                if dist <= tol {
                    mask[idx] = 1.0;
                    queue.push_back((nx, ny));
                }
            }
        }
        trim_mask([0, 0, doc_w as i32, doc_h as i32], mask)
    }

    /// Combines `other` into `self` using `op`.
    pub fn combine(&mut self, other: &Self, op: SelectionOp) {
        if matches!(op, SelectionOp::Replace) {
            *self = other.clone();
            return;
        }
        match (self.bounds, other.bounds) {
            (None, None) => {}
            (None, Some(_)) => {
                if matches!(op, SelectionOp::Add) {
                    *self = other.clone();
                } else {
                    self.clear();
                }
            }
            (Some(_), None) => {
                if matches!(op, SelectionOp::Intersect) {
                    self.clear();
                }
            }
            (Some(a), Some(b)) => {
                let bounds = match op {
                    SelectionOp::Add => [
                        a[0].min(b[0]),
                        a[1].min(b[1]),
                        a[2].max(b[2]),
                        a[3].max(b[3]),
                    ],
                    SelectionOp::Subtract => a,
                    SelectionOp::Intersect => [
                        a[0].max(b[0]),
                        a[1].max(b[1]),
                        a[2].min(b[2]),
                        a[3].min(b[3]),
                    ],
                    SelectionOp::Replace => b,
                };
                if bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
                    self.clear();
                    return;
                }
                let w = (bounds[2] - bounds[0]) as usize;
                let h = (bounds[3] - bounds[1]) as usize;
                let mut out = vec![0.0f32; w * h];
                for py in bounds[1]..bounds[3] {
                    for px in bounds[0]..bounds[2] {
                        let va = self.coverage_at(px, py);
                        let vb = other.coverage_at(px, py);
                        let v = match op {
                            SelectionOp::Add => (va + vb).clamp(0.0, 1.0),
                            SelectionOp::Subtract => (va - vb).clamp(0.0, 1.0),
                            SelectionOp::Intersect => va.min(vb).clamp(0.0, 1.0),
                            SelectionOp::Replace => vb,
                        };
                        out[(py - bounds[1]) as usize * w + (px - bounds[0]) as usize] = v;
                    }
                }
                *self = trim_mask(bounds, out);
            }
        }
    }

    /// Inverts the selection within `[0, doc_w) x [0, doc_h)`.
    pub fn invert(&mut self, doc_w: u32, doc_h: u32) {
        if doc_w == 0 || doc_h == 0 {
            return;
        }
        let w = doc_w as usize;
        let h = doc_h as usize;
        let mut out = vec![0.0f32; w * h];
        for py in 0..doc_h as i32 {
            for px in 0..doc_w as i32 {
                out[py as usize * w + px as usize] =
                    (1.0 - self.coverage_at(px, py)).clamp(0.0, 1.0);
            }
        }
        *self = trim_mask([0, 0, doc_w as i32, doc_h as i32], out);
    }

    /// Feathers (softens) selection edges using a separable box blur of radius `radius_px`.
    pub fn feather(&mut self, radius_px: f32) {
        let r = radius_px.round() as i32;
        if r <= 0 {
            return;
        }
        let Some([x0, y0, x1, y1]) = self.bounds else {
            return;
        };
        let nb = [x0 - r, y0 - r, x1 + r, y1 + r];
        let w = (nb[2] - nb[0]) as usize;
        let h = (nb[3] - nb[1]) as usize;
        let mut horiz = vec![0.0f32; w * h];
        let norm = (2 * r + 1) as f32;

        for py in nb[1]..nb[3] {
            for px in nb[0]..nb[2] {
                let mut sum = 0.0;
                for dx in -r..=r {
                    sum += self.coverage_at(px + dx, py);
                }
                horiz[(py - nb[1]) as usize * w + (px - nb[0]) as usize] = sum / norm;
            }
        }
        let mut vert = vec![0.0f32; w * h];
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let mut sum = 0.0;
                for dy in -r..=r {
                    let sy = y + dy;
                    if sy >= 0 && sy < h as i32 {
                        sum += horiz[sy as usize * w + x as usize];
                    }
                }
                vert[y as usize * w + x as usize] = (sum / norm).clamp(0.0, 1.0);
            }
        }
        *self = trim_mask(nb, vert);
    }

    /// Expands (`delta_px > 0`) or contracts (`delta_px < 0`) the selection mask.
    pub fn expand_contract(&mut self, delta_px: i32) {
        if delta_px == 0 {
            return;
        }
        let Some([x0, y0, x1, y1]) = self.bounds else {
            return;
        };
        let r = delta_px.abs();
        let nb = if delta_px > 0 {
            [x0 - r, y0 - r, x1 + r, y1 + r]
        } else {
            [x0, y0, x1, y1]
        };
        let w = (nb[2] - nb[0]) as usize;
        let h = (nb[3] - nb[1]) as usize;
        let mut out = vec![0.0f32; w * h];
        let r2 = (r * r) as f32 + 0.25;

        for py in nb[1]..nb[3] {
            for px in nb[0]..nb[2] {
                let mut acc = if delta_px > 0 { 0.0f32 } else { 1.0f32 };
                for dy in -r..=r {
                    for dx in -r..=r {
                        if (dx * dx + dy * dy) as f32 <= r2 {
                            let c = self.coverage_at(px + dx, py + dy);
                            acc = if delta_px > 0 { acc.max(c) } else { acc.min(c) };
                        }
                    }
                }
                out[(py - nb[1]) as usize * w + (px - nb[0]) as usize] = acc;
            }
        }
        *self = trim_mask(nb, out);
    }

    /// Deletes (clears proportionally) all pixels and medium wetness inside `self` on `grid`.
    pub fn delete_selected(&self, grid: &mut TileGrid) -> Vec<TileCoord> {
        let Some([x0, y0, x1, y1]) = self.bounds else {
            return Vec::new();
        };
        let mut touched = HashSet::new();
        for py in y0..y1 {
            for px in x0..x1 {
                let cov = self.coverage_at(px, py).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let (coord, lx, ly) = TileGrid::canvas_to_tile(px, py);
                let Some(tile) = grid.get_tile_mut(coord) else {
                    continue;
                };
                let Ok(mut val) = tile.get_pixel(lx, ly) else {
                    continue;
                };
                let mut med = tile.get_medium(lx, ly).unwrap_or_default();
                let has_medium = med.wetness > 0.0 || med.impasto > 0.0 || med.pigment_load > 0.0;
                if val[3] <= 0.0 && !has_medium {
                    continue;
                }
                let remain = 1.0 - cov;
                val[3] = (val[3] * remain).clamp(0.0, 1.0);
                if val[3] <= 1e-5 {
                    val = [0.0; 4];
                }
                let _ = tile.set_pixel(lx, ly, val);
                med.wetness *= remain;
                med.impasto *= remain;
                med.pigment_load *= remain;
                let _ = tile.set_medium(lx, ly, med);
                touched.insert(coord);
            }
        }
        touched.into_iter().collect()
    }

    /// Fills all pixels inside `self` on `grid` with `rgba`.
    pub fn fill_selected(
        &self,
        grid: &mut TileGrid,
        rgba: [f32; 4],
        alpha_lock: bool,
    ) -> Vec<TileCoord> {
        let Some([x0, y0, x1, y1]) = self.bounds else {
            return Vec::new();
        };
        if rgba[3] <= 0.0 {
            return Vec::new();
        }
        let mut touched = HashSet::new();
        for py in y0..y1 {
            for px in x0..x1 {
                let cov = self.coverage_at(px, py) * rgba[3].clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let (coord, lx, ly) = TileGrid::canvas_to_tile(px, py);
                let dst = grid
                    .get_tile(coord)
                    .and_then(|t| t.get_pixel(lx, ly).ok())
                    .unwrap_or([0.0; 4]);
                if alpha_lock && dst[3] <= 0.0001 {
                    continue;
                }
                let out_a = if alpha_lock {
                    dst[3]
                } else {
                    cov + dst[3] * (1.0 - cov)
                };
                if out_a <= 1e-5 {
                    continue;
                }
                let mix_t = if alpha_lock { cov } else { cov / out_a };
                let out = [
                    dst[0] + (rgba[0] - dst[0]) * mix_t,
                    dst[1] + (rgba[1] - dst[1]) * mix_t,
                    dst[2] + (rgba[2] - dst[2]) * mix_t,
                    out_a,
                ];
                grid.set_pixel(px, py, out);
                touched.insert(coord);
            }
        }
        touched.into_iter().collect()
    }
}

fn trim_mask(bounds: [i32; 4], data: Vec<f32>) -> SelectionMask {
    let w = (bounds[2] - bounds[0]) as usize;
    let h = (bounds[3] - bounds[1]) as usize;
    let mut min_x = w;
    let mut max_x = 0usize;
    let mut min_y = h;
    let mut max_y = 0usize;

    for y in 0..h {
        for x in 0..w {
            if data[y * w + x] > 1e-4 {
                min_x = min_x.min(x);
                max_x = max_x.max(x + 1);
                min_y = min_y.min(y);
                max_y = max_y.max(y + 1);
            }
        }
    }
    if min_x >= max_x || min_y >= max_y {
        return SelectionMask::empty();
    }
    let nw = max_x - min_x;
    let nh = max_y - min_y;
    let mut trimmed = Vec::with_capacity(nw * nh);
    for y in min_y..max_y {
        trimmed.extend_from_slice(&data[y * w + min_x..y * w + max_x]);
    }
    SelectionMask {
        bounds: Some([
            bounds[0] + min_x as i32,
            bounds[1] + min_y as i32,
            bounds[0] + max_x as i32,
            bounds[1] + max_y as i32,
        ]),
        data: trimmed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_boolean_ops_add_subtract_intersect() {
        let mut a = SelectionMask::from_rect(Vec2::new(0.0, 0.0), Vec2::new(20.0, 20.0));
        let b = SelectionMask::from_rect(Vec2::new(10.0, 10.0), Vec2::new(30.0, 30.0));

        let mut added = a.clone();
        added.combine(&b, SelectionOp::Add);
        assert_eq!(added.coverage_at(5, 5), 1.0);
        assert_eq!(added.coverage_at(25, 25), 1.0);

        let mut sub = a.clone();
        sub.combine(&b, SelectionOp::Subtract);
        assert_eq!(sub.coverage_at(5, 5), 1.0);
        assert_eq!(sub.coverage_at(15, 15), 0.0);

        a.combine(&b, SelectionOp::Intersect);
        assert_eq!(a.bounds(), Some([10, 10, 20, 20]));
    }

    #[test]
    fn magic_wand_feather_invert_and_fill() {
        let mut grid = TileGrid::new();
        for y in 4..12 {
            for x in 4..12 {
                grid.set_pixel(x, y, [0.9, 0.1, 0.1, 1.0]);
            }
        }
        let mut wand = SelectionMask::from_magic_wand(&grid, (6, 6), 24, 24, 0.05);
        assert_eq!(wand.bounds(), Some([4, 4, 12, 12]));

        wand.expand_contract(1);
        assert_eq!(wand.bounds(), Some([3, 3, 13, 13]));

        wand.feather(1.0);
        assert!(wand.coverage_at(3, 3) > 0.0 && wand.coverage_at(3, 3) < 1.0);

        let mut full = SelectionMask::from_rect(Vec2::new(0.0, 0.0), Vec2::new(4.0, 4.0));
        full.invert(8, 8);
        assert_eq!(full.coverage_at(1, 1), 0.0);
        assert_eq!(full.coverage_at(6, 6), 1.0);

        let touched = full.fill_selected(&mut grid, [0.1, 0.8, 0.2, 1.0], false);
        assert!(!touched.is_empty());
        let (c, lx, ly) = TileGrid::canvas_to_tile(6, 6);
        assert!((grid.get_tile(c).unwrap().get_pixel(lx, ly).unwrap()[1] - 0.8).abs() < 1e-5);
    }

    #[test]
    fn delete_selected_erases_alpha_and_decays_medium_wetness() {
        let mut grid = TileGrid::new();
        let (coord, lx, ly) = TileGrid::canvas_to_tile(5, 5);
        grid.set_pixel(5, 5, [0.8, 0.2, 0.2, 1.0]);
        grid.get_tile_mut(coord)
            .unwrap()
            .set_medium(
                lx,
                ly,
                paint_core::wet_paint::SurfaceMedium {
                    wetness: 0.9,
                    impasto: 0.6,
                    pigment_load: 0.8,
                    ..Default::default()
                },
            )
            .unwrap();
        grid.set_pixel(15, 15, [0.1, 0.7, 0.3, 1.0]);

        let mask = SelectionMask::from_rect(Vec2::new(4.0, 4.0), Vec2::new(8.0, 8.0));
        let touched = mask.delete_selected(&mut grid);
        assert_eq!(touched, vec![coord]);
        assert_eq!(
            grid.get_tile(coord).unwrap().get_pixel(lx, ly).unwrap(),
            [0.0; 4]
        );
        let med = grid.get_medium_at(5, 5).unwrap();
        assert!(med.wetness < 1e-5);
        assert!(med.impasto < 1e-5);
        assert!(med.pigment_load < 1e-5);
        let (c2, x2, y2) = TileGrid::canvas_to_tile(15, 15);
        assert_eq!(
            grid.get_tile(c2).unwrap().get_pixel(x2, y2).unwrap()[3],
            1.0
        );
    }
}
