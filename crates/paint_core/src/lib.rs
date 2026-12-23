//! Core canvas data model: tiled pixel storage, coordinate math, wet-paint
//! surface state, and stroke geometry.
//!
//! The canvas is partitioned into fixed-size square tiles of [`TILE_SIZE`]
//! pixels. Tiles are addressed by signed [`TileCoord`]s so canvases can grow
//! in any direction (useful for infinite-canvas workflows). This CPU-side
//! model is the source of truth that GPU compute shaders will synchronize
//! with in Phase 1.
//!
//! Phase 1 additions:
//! - [`wet_paint`]: per-pixel [`wet_paint::SurfaceMedium`], brush reservoir
//!   state, stylus samples, and the GPU dab layout.
//! - [`stroke::StrokeEngine`]: centripetal Catmull-Rom stroke interpolation
//!   with arc-length even dab spacing and tile dispatch.

pub mod background;
pub mod brush;
pub mod stroke;
pub mod surface;
pub mod wet_paint;

pub use background::{CanvasBackground, MAX_PAPER_TOOTH};
pub use brush::{BrushPressureCurves, BrushTiltSettings, PressureCurve, TiltEval};
pub use stroke::{SmoothingMode, StrokeStabilizer};

use std::collections::HashMap;

use bytemuck::Zeroable;

use crate::wet_paint::SurfaceMedium;

/// Edge length of a canvas tile, in pixels.
pub const TILE_SIZE: u32 = 256;

/// Signed tile coordinate. `(0, 0)` is the tile containing canvas pixel
/// `(0, 0)`; negative coordinates address tiles above/left of the origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileCoord {
    /// Tile column (may be negative).
    pub x: i32,
    /// Tile row (may be negative).
    pub y: i32,
}

/// Errors returned by [`CanvasTile`] pixel accessors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("local pixel ({local_x}, {local_y}) is outside the {TILE_SIZE}x{TILE_SIZE} tile")]
pub struct TileError {
    /// Requested local x coordinate.
    pub local_x: u32,
    /// Requested local y coordinate.
    pub local_y: u32,
}

/// A single [`TILE_SIZE`] x [`TILE_SIZE`] tile of linear-RGBA32F pixels.
#[derive(Debug, Clone)]
pub struct CanvasTile {
    pixels: Vec<[f32; 4]>,
    /// Per-pixel wet-paint surface state, indexed like [`Self::pixels`].
    medium: Vec<SurfaceMedium>,
    dirty: bool,
    version: u64,
}

impl Default for CanvasTile {
    fn default() -> Self {
        Self::new()
    }
}

impl CanvasTile {
    /// Creates a tile filled with transparent black `[0.0, 0.0, 0.0, 0.0]`.
    ///
    /// A freshly created tile starts dirty so the renderer will upload it.
    #[must_use]
    pub fn new() -> Self {
        let count = (TILE_SIZE * TILE_SIZE) as usize;
        Self {
            pixels: vec![[0.0; 4]; count],
            medium: vec![SurfaceMedium::zeroed(); count],
            dirty: true,
            version: 0,
        }
    }

    /// Returns `true` if the tile has not been flushed to the GPU yet.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Monotonic mutation counter, incremented on every successful
    /// [`Self::set_pixel`] that actually changes a pixel.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Reads the pixel at local coordinates `(local_x, local_y)`.
    ///
    /// # Errors
    ///
    /// Returns [`TileError`] if either coordinate is `>= TILE_SIZE`.
    pub fn get_pixel(&self, local_x: u32, local_y: u32) -> Result<[f32; 4], TileError> {
        let index = self.index(local_x, local_y)?;
        Ok(self.pixels[index])
    }

    /// Writes a linear-RGBA pixel at local coordinates `(local_x, local_y)`.
    ///
    /// Marks the tile dirty and bumps its version counter.
    ///
    /// # Errors
    ///
    /// Returns [`TileError`] if either coordinate is `>= TILE_SIZE`.
    pub fn set_pixel(
        &mut self,
        local_x: u32,
        local_y: u32,
        rgba: [f32; 4],
    ) -> Result<(), TileError> {
        let index = self.index(local_x, local_y)?;
        self.pixels[index] = rgba;
        self.dirty = true;
        self.version += 1;
        Ok(())
    }

    fn index(&self, local_x: u32, local_y: u32) -> Result<usize, TileError> {
        if local_x >= TILE_SIZE || local_y >= TILE_SIZE {
            return Err(TileError { local_x, local_y });
        }
        Ok((local_y * TILE_SIZE + local_x) as usize)
    }

    /// Reads the [`SurfaceMedium`] at local coordinates `(local_x, local_y)`.
    ///
    /// # Errors
    ///
    /// Returns [`TileError`] if either coordinate is `>= TILE_SIZE`.
    pub fn get_medium(&self, local_x: u32, local_y: u32) -> Result<SurfaceMedium, TileError> {
        let index = self.index(local_x, local_y)?;
        Ok(self.medium[index])
    }

    /// Writes the [`SurfaceMedium`] at local coordinates `(local_x, local_y)`.
    ///
    /// Marks the tile dirty and bumps its version counter.
    ///
    /// # Errors
    ///
    /// Returns [`TileError`] if either coordinate is `>= TILE_SIZE`.
    pub fn set_medium(
        &mut self,
        local_x: u32,
        local_y: u32,
        medium: SurfaceMedium,
    ) -> Result<(), TileError> {
        let index = self.index(local_x, local_y)?;
        self.medium[index] = medium;
        self.dirty = true;
        self.version += 1;
        Ok(())
    }

    /// Read-only slice of all `TILE_SIZE * TILE_SIZE` linear-RGBA pixels.
    #[must_use]
    pub fn pixels(&self) -> &[[f32; 4]] {
        &self.pixels
    }

    /// Mutable slice of all `TILE_SIZE * TILE_SIZE` linear-RGBA pixels.
    /// Marks the tile dirty and bumps its version counter.
    pub fn pixels_mut(&mut self) -> &mut [[f32; 4]] {
        self.dirty = true;
        self.version += 1;
        &mut self.pixels
    }

    /// Read-only slice of all `TILE_SIZE * TILE_SIZE` [`SurfaceMedium`] cells.
    #[must_use]
    pub fn medium(&self) -> &[SurfaceMedium] {
        &self.medium
    }

    /// Mutable slice of all `TILE_SIZE * TILE_SIZE` [`SurfaceMedium`] cells.
    /// Marks the tile dirty and bumps its version counter.
    pub fn medium_mut(&mut self) -> &mut [SurfaceMedium] {
        self.dirty = true;
        self.version += 1;
        &mut self.medium
    }

    /// Marks the tile dirty for GPU re-upload without incrementing `version`.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Clears the dirty flag on this tile.
    pub fn mark_clean(&mut self) {
        self.dirty = false;
    }
}

/// A sparse grid of [`CanvasTile`]s covering the canvas plane.
#[derive(Debug, Clone, Default)]
pub struct TileGrid {
    tiles: HashMap<TileCoord, CanvasTile>,
}

impl TileGrid {
    /// Creates an empty grid. Tiles are created lazily on demand.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the union of all [`TileCoord`]s whose bounding square overlaps at least
    /// one finite, positive-radius dab (`ceil` + Euclidean tile division).
    #[must_use]
    pub fn touched_tiles(dabs: &[wet_paint::BrushDabGpu]) -> Vec<TileCoord> {
        let mut set = std::collections::HashSet::new();
        let ts = TILE_SIZE as i32;
        for dab in dabs {
            if !dab.radius.is_finite()
                || dab.radius <= 0.0
                || !dab.pos[0].is_finite()
                || !dab.pos[1].is_finite()
            {
                continue;
            }
            let min_x = (dab.pos[0] - dab.radius).floor() as i32;
            let max_x = (dab.pos[0] + dab.radius).ceil() as i32;
            let min_y = (dab.pos[1] - dab.radius).floor() as i32;
            let max_y = (dab.pos[1] + dab.radius).ceil() as i32;

            let tmin_x = min_x.div_euclid(ts);
            let tmax_x = max_x.div_euclid(ts);
            let tmin_y = min_y.div_euclid(ts);
            let tmax_y = max_y.div_euclid(ts);

            for ty in tmin_y..=tmax_y {
                for tx in tmin_x..=tmax_x {
                    set.insert(TileCoord { x: tx, y: ty });
                }
            }
        }
        set.into_iter().collect()
    }

    /// Maps canvas pixel `(px, py)` to its tile plus the local pixel offset
    /// inside that tile.
    ///
    /// Uses Euclidean division so negative canvas coordinates map correctly:
    /// e.g. `(-1, -1)` -> tile `(-1, -1)`, local `(255, 255)`, and
    /// `(-256, -256)` -> tile `(-1, -1)`, local `(0, 0)`.
    #[must_use]
    pub fn canvas_to_tile(px: i32, py: i32) -> (TileCoord, u32, u32) {
        let tile = TILE_SIZE as i32;
        let coord = TileCoord {
            x: px.div_euclid(tile),
            y: py.div_euclid(tile),
        };
        let local_x = px.rem_euclid(tile) as u32;
        let local_y = py.rem_euclid(tile) as u32;
        (coord, local_x, local_y)
    }

    /// Returns a reference to the tile at `coord`, if it exists.
    #[must_use]
    pub fn get_tile(&self, coord: TileCoord) -> Option<&CanvasTile> {
        self.tiles.get(&coord)
    }

    /// Returns a mutable reference to an existing tile at `coord`, if present.
    pub fn get_tile_mut(&mut self, coord: TileCoord) -> Option<&mut CanvasTile> {
        self.tiles.get_mut(&coord)
    }

    /// Inserts or replaces the tile at `coord`, marking it dirty so GPU caches
    /// always re-upload restored snapshots.
    pub fn insert_tile(&mut self, coord: TileCoord, mut tile: CanvasTile) {
        tile.mark_dirty();
        self.tiles.insert(coord, tile);
    }

    /// Removes and returns the tile at `coord`, if present.
    pub fn remove_tile(&mut self, coord: TileCoord) -> Option<CanvasTile> {
        self.tiles.remove(&coord)
    }

    /// Returns a mutable reference to the tile at `coord`, creating a fresh
    /// transparent-black tile if it does not exist yet.
    pub fn get_or_create_tile(&mut self, coord: TileCoord) -> &mut CanvasTile {
        self.tiles.entry(coord).or_default()
    }

    /// Writes a linear-RGBA pixel at canvas coordinates `(px, py)`, creating
    /// the containing tile on demand.
    pub fn set_pixel(&mut self, px: i32, py: i32, rgba: [f32; 4]) {
        let (coord, local_x, local_y) = Self::canvas_to_tile(px, py);
        let tile = self.get_or_create_tile(coord);
        // `local_x`/`local_y` are always < TILE_SIZE by construction of
        // `canvas_to_tile` (Euclidean remainder), so this cannot fail.
        let _ = tile.set_pixel(local_x, local_y, rgba);
    }

    /// Returns the [`SurfaceMedium`] at canvas coordinates `(px, py)`, or
    /// `None` if no tile exists there yet.
    #[must_use]
    pub fn get_medium_at(&self, px: i32, py: i32) -> Option<SurfaceMedium> {
        let (coord, local_x, local_y) = Self::canvas_to_tile(px, py);
        self.tiles.get(&coord)?.get_medium(local_x, local_y).ok()
    }

    /// Returns the coordinates of all tiles currently flagged dirty.
    #[must_use]
    pub fn dirty_tiles(&self) -> Vec<TileCoord> {
        self.tiles
            .iter()
            .filter(|(_, tile)| tile.is_dirty())
            .map(|(coord, _)| *coord)
            .collect()
    }

    /// Marks every existing tile at `coords` dirty for GPU re-upload without bumping versions.
    pub fn mark_coords_dirty(&mut self, coords: &[TileCoord]) {
        for coord in coords {
            if let Some(tile) = self.tiles.get_mut(coord) {
                tile.mark_dirty();
            }
        }
    }

    /// Marks every tile in the grid dirty for GPU re-upload without bumping versions.
    pub fn mark_all_dirty(&mut self) {
        for tile in self.tiles.values_mut() {
            tile.mark_dirty();
        }
    }

    /// Read-only view of all allocated tiles.
    #[must_use]
    pub fn tiles(&self) -> &HashMap<TileCoord, CanvasTile> {
        &self.tiles
    }

    /// Applies `f` to every `(TileCoord, &mut CanvasTile)` in the grid.
    pub fn for_each_tile_mut(&mut self, mut f: impl FnMut(TileCoord, &mut CanvasTile)) {
        for (&coord, tile) in &mut self.tiles {
            f(coord, tile);
        }
    }

    /// Removes all tiles from the grid.
    pub fn clear(&mut self) {
        self.tiles.clear();
    }

    /// Dries all surface wetness across existing tiles (`wetness = 0.0`).
    pub fn dry_all(&mut self) {
        for tile in self.tiles.values_mut() {
            for cell in tile.medium_mut() {
                cell.wetness = 0.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_new_is_transparent_black_and_dirty() {
        let tile = CanvasTile::new();
        assert!(tile.is_dirty());
        assert_eq!(tile.version(), 0);
        assert_eq!(tile.get_pixel(0, 0).unwrap(), [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(
            tile.get_pixel(TILE_SIZE - 1, TILE_SIZE - 1).unwrap(),
            [0.0, 0.0, 0.0, 0.0]
        );
    }

    #[test]
    fn canvas_to_tile_positive_coordinates() {
        assert_eq!(
            TileGrid::canvas_to_tile(0, 0),
            (TileCoord { x: 0, y: 0 }, 0, 0)
        );
        assert_eq!(
            TileGrid::canvas_to_tile(255, 255),
            (TileCoord { x: 0, y: 0 }, 255, 255)
        );
        assert_eq!(
            TileGrid::canvas_to_tile(256, 0),
            (TileCoord { x: 1, y: 0 }, 0, 0)
        );
    }

    #[test]
    fn canvas_to_tile_negative_coordinates() {
        assert_eq!(
            TileGrid::canvas_to_tile(-1, -1),
            (TileCoord { x: -1, y: -1 }, 255, 255)
        );
        assert_eq!(
            TileGrid::canvas_to_tile(-256, -256),
            (TileCoord { x: -1, y: -1 }, 0, 0)
        );
        // Mixed-sign coordinates stay consistent across axes.
        assert_eq!(
            TileGrid::canvas_to_tile(-257, 300),
            (TileCoord { x: -2, y: 1 }, 255, 44)
        );
    }

    #[test]
    fn set_pixel_creates_tile_and_tracks_version() {
        let mut grid = TileGrid::new();
        assert!(grid.get_tile(TileCoord { x: 0, y: 0 }).is_none());

        grid.set_pixel(10, 20, [1.0, 0.5, 0.25, 1.0]);
        let tile = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        assert_eq!(tile.get_pixel(10, 20).unwrap(), [1.0, 0.5, 0.25, 1.0]);
        assert_eq!(tile.version(), 1);
        assert!(tile.is_dirty());
    }

    #[test]
    fn dirty_tracking_and_clear() {
        let mut grid = TileGrid::new();
        grid.get_or_create_tile(TileCoord { x: 0, y: 0 });
        grid.get_or_create_tile(TileCoord { x: 1, y: -1 });

        let mut dirty = grid.dirty_tiles();
        dirty.sort_by_key(|c| (c.x, c.y));
        assert_eq!(
            dirty,
            vec![TileCoord { x: 0, y: 0 }, TileCoord { x: 1, y: -1 }]
        );

        grid.get_or_create_tile(TileCoord { x: 0, y: 0 })
            .mark_clean();
        grid.get_or_create_tile(TileCoord { x: 1, y: -1 })
            .mark_clean();
        assert!(grid.dirty_tiles().is_empty());
        assert!(!grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap().is_dirty());

        // Mutating a tile re-dirties it and bumps its version.
        grid.set_pixel(300, 5, [0.0, 1.0, 0.0, 1.0]);
        assert_eq!(grid.dirty_tiles(), vec![TileCoord { x: 1, y: 0 }]);
        assert_eq!(
            grid.get_tile(TileCoord { x: 1, y: 0 }).unwrap().version(),
            1
        );
    }

    #[test]
    fn bulk_accessors_mark_dirty_and_bump_version_for_gpu_resync() {
        let mut grid = TileGrid::new();
        let coord = TileCoord { x: 0, y: 0 };
        grid.get_or_create_tile(coord).mark_clean();
        let v0 = grid.get_tile(coord).unwrap().version();
        assert!(!grid.get_tile(coord).unwrap().is_dirty());

        // Undo/redo restores tiles through the bulk accessors; they must mark the
        // tile dirty and bump the version so the GPU tile cache re-uploads it.
        {
            let tile = grid.get_or_create_tile(coord);
            tile.pixels_mut()[0] = [1.0, 0.0, 0.0, 1.0];
        }
        let tile = grid.get_tile(coord).unwrap();
        assert!(
            tile.is_dirty(),
            "pixels_mut must dirty the tile for GPU re-upload"
        );
        assert_eq!(tile.version(), v0 + 1);
        grid.get_or_create_tile(coord).mark_clean();

        {
            let tile = grid.get_or_create_tile(coord);
            tile.medium_mut()[0] = SurfaceMedium {
                wetness: 1.0,
                impasto: 0.0,
                pigment_load: 0.0,
                _pad: 0.0,
            };
        }
        let tile = grid.get_tile(coord).unwrap();
        assert!(
            tile.is_dirty(),
            "medium_mut must dirty the tile for GPU re-upload"
        );
        assert_eq!(tile.version(), v0 + 2);
    }

    #[test]
    fn tile_out_of_bounds_errors() {
        let mut tile = CanvasTile::new();
        let err = tile.get_pixel(TILE_SIZE, 0).unwrap_err();
        assert_eq!(err.local_x, TILE_SIZE);
        assert_eq!(err.local_y, 0);

        let err = tile.set_pixel(0, TILE_SIZE, [1.0; 4]).unwrap_err();
        assert_eq!(err.local_x, 0);
        assert_eq!(err.local_y, TILE_SIZE);
        // Failed writes must not mutate version or pixels.
        assert_eq!(tile.version(), 0);
        assert!(tile.is_dirty()); // still dirty from creation
    }

    #[test]
    fn tile_medium_starts_zeroed() {
        let tile = CanvasTile::new();
        let m = tile.get_medium(0, 0).unwrap();
        assert_eq!(m.wetness, 0.0);
        assert_eq!(m.impasto, 0.0);
        assert_eq!(m.pigment_load, 0.0);
        assert_eq!(
            tile.get_medium(TILE_SIZE - 1, TILE_SIZE - 1).unwrap(),
            SurfaceMedium::default()
        );
    }

    #[test]
    fn set_medium_tracks_version_and_dirty() {
        let mut tile = CanvasTile::new();
        let medium = SurfaceMedium {
            wetness: 0.8,
            impasto: 0.4,
            pigment_load: 0.2,
            _pad: 0.0,
        };
        tile.set_medium(7, 9, medium).unwrap();
        assert_eq!(tile.get_medium(7, 9).unwrap(), medium);
        assert!(tile.is_dirty());
        assert_eq!(tile.version(), 1);
    }

    #[test]
    fn medium_out_of_bounds_errors_and_does_not_mutate() {
        let mut tile = CanvasTile::new();
        let err = tile
            .set_medium(TILE_SIZE, 0, SurfaceMedium::default())
            .unwrap_err();
        assert_eq!(err.local_x, TILE_SIZE);

        let err = tile.get_medium(0, TILE_SIZE).unwrap_err();
        assert_eq!(err.local_y, TILE_SIZE);

        assert_eq!(tile.version(), 0);
    }

    #[test]
    fn grid_get_medium_at_requires_existing_tile() {
        let mut grid = TileGrid::new();
        assert!(grid.get_medium_at(10, 10).is_none());

        grid.get_or_create_tile(TileCoord { x: 0, y: 0 });
        let medium = SurfaceMedium {
            wetness: 0.5,
            impasto: 0.0,
            pigment_load: 0.0,
            _pad: 0.0,
        };
        grid.get_or_create_tile(TileCoord { x: 0, y: 0 })
            .set_medium(10, 10, medium)
            .unwrap();

        let read = grid.get_medium_at(10, 10);
        assert_eq!(read, Some(medium));
        // Negative coords map into the neighboring tile via Euclidean math.
        assert_eq!(grid.get_medium_at(266, 10), None);
    }

    #[test]
    fn insert_tile_marks_clean_snapshot_dirty_including_negative_and_boundary_coords() {
        let mut grid = TileGrid::new();
        for &(px, py) in &[(-1, -1), (-256, -256), (0, 0), (255, 255), (256, 0)] {
            let (coord, lx, ly) = TileGrid::canvas_to_tile(px, py);
            let mut snapshot = CanvasTile::new();
            snapshot.set_pixel(lx, ly, [0.25, 0.5, 0.75, 1.0]).unwrap();
            let v_snap = snapshot.version();
            snapshot.mark_clean();
            assert!(!snapshot.is_dirty());

            grid.insert_tile(coord, snapshot);
            let inserted = grid.get_tile(coord).unwrap();
            assert!(
                inserted.is_dirty(),
                "insert_tile must re-mark clean snapshots dirty at {coord:?}"
            );
            assert_eq!(inserted.version(), v_snap);
            assert_eq!(inserted.get_pixel(lx, ly).unwrap(), [0.25, 0.5, 0.75, 1.0]);
        }
    }

    #[test]
    fn remove_tile_and_get_tile_mut_lifecycle_consistency() {
        let mut grid = TileGrid::new();
        let neg = TileCoord { x: -1, y: -2 };
        let pos = TileCoord { x: 2, y: 1 };

        // `get_tile_mut` does not allocate absent tiles.
        assert!(grid.get_tile_mut(neg).is_none());
        assert!(grid.tiles().is_empty());

        grid.set_pixel(-1, -257, [0.8, 0.1, 0.2, 1.0]);
        assert!(grid.get_tile_mut(neg).is_some());
        assert!(grid.get_tile_mut(pos).is_none());

        let removed = grid.remove_tile(neg).expect("existing tile removed");
        assert_eq!(removed.get_pixel(255, 255).unwrap(), [0.8, 0.1, 0.2, 1.0]);
        assert!(grid.get_tile(neg).is_none());
        assert!(grid.remove_tile(neg).is_none());
    }

    #[test]
    fn mark_coords_dirty_and_mark_all_dirty_preserve_versions() {
        let mut grid = TileGrid::new();
        let a = TileCoord { x: 0, y: 0 };
        let b = TileCoord { x: -1, y: 1 };
        let absent = TileCoord { x: 9, y: 9 };

        grid.set_pixel(1, 1, [1.0, 0.0, 0.0, 1.0]);
        grid.set_pixel(-1, 256, [0.0, 1.0, 0.0, 1.0]);
        let va = grid.get_tile(a).unwrap().version();
        let vb = grid.get_tile(b).unwrap().version();
        grid.get_tile_mut(a).unwrap().mark_clean();
        grid.get_tile_mut(b).unwrap().mark_clean();

        grid.mark_coords_dirty(&[a, absent]);
        assert!(grid.get_tile(a).unwrap().is_dirty());
        assert!(!grid.get_tile(b).unwrap().is_dirty());
        assert!(grid.get_tile(absent).is_none());
        assert_eq!(grid.get_tile(a).unwrap().version(), va);

        grid.get_tile_mut(a).unwrap().mark_clean();
        grid.mark_all_dirty();
        assert!(grid.get_tile(a).unwrap().is_dirty());
        assert!(grid.get_tile(b).unwrap().is_dirty());
        assert_eq!(grid.get_tile(a).unwrap().version(), va);
        assert_eq!(grid.get_tile(b).unwrap().version(), vb);
    }

    #[test]
    fn tile_grid_clear_and_dry_all_behave_cleanly() {
        let mut grid = TileGrid::new();
        let coord = TileCoord { x: 0, y: 0 };
        grid.set_pixel(4, 4, [0.9, 0.1, 0.2, 1.0]);
        grid.get_tile_mut(coord)
            .unwrap()
            .set_medium(
                4,
                4,
                wet_paint::SurfaceMedium {
                    wetness: 0.9,
                    impasto: 0.6,
                    pigment_load: 0.5,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(grid.get_medium_at(4, 4).unwrap().wetness > 0.8);

        grid.dry_all();
        let dried = grid.get_medium_at(4, 4).unwrap();
        assert_eq!(dried.wetness, 0.0);
        assert_eq!(dried.impasto, 0.6);
        assert!(grid.get_tile(coord).unwrap().is_dirty());

        grid.clear();
        assert!(grid.tiles().is_empty());
        assert!(grid.get_tile(coord).is_none());
    }
}
