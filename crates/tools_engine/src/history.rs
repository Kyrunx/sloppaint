//! Copy-on-write tile snapshot undo/redo history stack.

use std::collections::HashMap;

use paint_core::{CanvasTile, TileCoord, TileGrid};

/// Before/after state of a single [`CanvasTile`] modified by a tool action.
#[derive(Debug, Clone)]
pub struct TilePatch {
    pub coord: TileCoord,
    pub before: Option<CanvasTile>,
    pub after: Option<CanvasTile>,
}

/// One undoable operation targeting a specific layer.
#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub label: String,
    pub layer_id: u64,
    pub patches: Vec<TilePatch>,
}

impl HistoryEntry {
    /// Estimated heap memory occupied by before/after tile snapshots in this entry.
    #[must_use]
    pub fn estimated_bytes(&self) -> usize {
        entry_bytes(self)
    }
}

/// Incrementally snapshots tiles before mutation and finalizes a [`HistoryEntry`].
#[derive(Debug)]
pub struct HistoryBuilder {
    label: String,
    layer_id: u64,
    before_tiles: HashMap<TileCoord, Option<CanvasTile>>,
}

impl HistoryBuilder {
    /// Starts recording a new undoable edit on `layer_id`.
    #[must_use]
    pub fn new(label: impl Into<String>, layer_id: u64) -> Self {
        Self {
            label: label.into(),
            layer_id,
            before_tiles: HashMap::new(),
        }
    }

    /// Captures the pre-edit state of `coord` if not already captured for this entry.
    pub fn snapshot_before(&mut self, grid: &TileGrid, coord: TileCoord) {
        self.before_tiles
            .entry(coord)
            .or_insert_with(|| grid.get_tile(coord).cloned());
    }

    /// Captures pre-edit state for every coordinate in `coords`.
    pub fn snapshot_many(&mut self, grid: &TileGrid, coords: &[TileCoord]) {
        for &coord in coords {
            self.snapshot_before(grid, coord);
        }
    }

    /// Rewinds every tile captured so far back to its pre-edit snapshot in `grid`
    /// and returns the modified [`TileCoord`]s.
    pub fn restore_before(&self, grid: &mut TileGrid) -> Vec<TileCoord> {
        let mut coords = Vec::with_capacity(self.before_tiles.len());
        for (&coord, before) in &self.before_tiles {
            match before {
                Some(tile) => grid.insert_tile(coord, tile.clone()),
                None => {
                    grid.remove_tile(coord);
                }
            }
            coords.push(coord);
        }
        coords
    }

    /// Aborts an in-progress edit, rewinding captured tiles without emitting a [`HistoryEntry`].
    pub fn rollback(self, grid: &mut TileGrid) -> Vec<TileCoord> {
        self.restore_before(grid)
    }

    /// Finalizes the [`HistoryEntry`] by recording the post-edit tiles from `grid`.
    #[must_use]
    pub fn finish(self, grid: &TileGrid) -> HistoryEntry {
        let patches = self
            .before_tiles
            .into_iter()
            .map(|(coord, before)| TilePatch {
                coord,
                before,
                after: grid.get_tile(coord).cloned(),
            })
            .collect();
        HistoryEntry {
            label: self.label,
            layer_id: self.layer_id,
            patches,
        }
    }
}

/// Default memory ceiling for undo/redo tile history (512 MiB).
pub const DEFAULT_HISTORY_MAX_BYTES: usize = 512 * 1024 * 1024;

fn single_tile_bytes() -> usize {
    let pixels = (paint_core::TILE_SIZE * paint_core::TILE_SIZE) as usize;
    pixels
        * (std::mem::size_of::<[f32; 4]>()
            + std::mem::size_of::<paint_core::wet_paint::SurfaceMedium>())
}

fn entry_bytes(entry: &HistoryEntry) -> usize {
    let tile_bytes = single_tile_bytes();
    entry
        .patches
        .iter()
        .map(|p| (usize::from(p.before.is_some()) + usize::from(p.after.is_some())) * tile_bytes)
        .sum()
}

/// Resolves mutable [`TileGrid`] storage for a target layer during history dispatch.
pub trait GridResolver {
    fn grid_mut(&mut self, layer_id: u64) -> Option<&mut TileGrid>;
}

impl GridResolver for TileGrid {
    fn grid_mut(&mut self, _layer_id: u64) -> Option<&mut TileGrid> {
        Some(self)
    }
}

/// Outcome of dispatching an undo or redo step through [`HistoryStack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryDispatch {
    pub layer_id: u64,
    pub touched_tiles: Vec<TileCoord>,
}

/// Bounded undo/redo stack of tile-level [`HistoryEntry`] diffs.
#[derive(Debug)]
pub struct HistoryStack {
    undo_stack: Vec<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for HistoryStack {
    fn default() -> Self {
        Self::with_limits(64, DEFAULT_HISTORY_MAX_BYTES)
    }
}

impl HistoryStack {
    /// Creates a history stack retaining up to `max_entries` undo steps under [`DEFAULT_HISTORY_MAX_BYTES`].
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self::with_limits(max_entries, DEFAULT_HISTORY_MAX_BYTES)
    }

    /// Creates a history stack retaining up to `max_entries` steps and `max_bytes` total memory.
    #[must_use]
    pub fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
        }
    }

    /// Updates the soft byte cap enforced on subsequent pushes.
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1);
    }

    /// Estimated RAM in bytes occupied by retained undo and redo tile snapshots.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.undo_stack.iter().map(entry_bytes).sum::<usize>()
            + self.redo_stack.iter().map(entry_bytes).sum::<usize>()
    }

    /// Pushes a committed entry onto the undo stack and clears redo history.
    pub fn push(&mut self, entry: HistoryEntry) {
        if entry.patches.is_empty() {
            return;
        }
        self.redo_stack.clear();
        let incoming_bytes = entry_bytes(&entry);
        while !self.undo_stack.is_empty()
            && (self.undo_stack.len() >= self.max_entries
                || self.total_bytes().saturating_add(incoming_bytes) > self.max_bytes)
        {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(entry);
    }

    /// Undoes the latest entry using `resolver`, pushes it onto the redo stack,
    /// and returns the target layer ID alongside modified [`TileCoord`]s.
    pub fn undo_with(&mut self, resolver: &mut impl GridResolver) -> Option<HistoryDispatch> {
        let entry = self.undo_stack.pop()?;
        let touched_tiles = if let Some(grid) = resolver.grid_mut(entry.layer_id) {
            Self::apply_entry(grid, &entry, true)
        } else {
            Vec::new()
        };
        let layer_id = entry.layer_id;
        self.redo_stack.push(entry);
        Some(HistoryDispatch {
            layer_id,
            touched_tiles,
        })
    }

    /// Redoes the latest undone entry using `resolver`, pushes it back onto the
    /// undo stack (preserving remaining redo entries), and returns affected coords.
    pub fn redo_with(&mut self, resolver: &mut impl GridResolver) -> Option<HistoryDispatch> {
        let entry = self.redo_stack.pop()?;
        let touched_tiles = if let Some(grid) = resolver.grid_mut(entry.layer_id) {
            Self::apply_entry(grid, &entry, false)
        } else {
            Vec::new()
        };
        let layer_id = entry.layer_id;
        self.undo_stack.push(entry);
        Some(HistoryDispatch {
            layer_id,
            touched_tiles,
        })
    }

    /// Applies an entry's `before` (`undo = true`) or `after` (`undo = false`) tiles to `grid`
    /// and returns the modified [`TileCoord`]s.
    pub fn apply_entry(grid: &mut TileGrid, entry: &HistoryEntry, undo: bool) -> Vec<TileCoord> {
        apply_patches(grid, &entry.patches, undo);
        entry.patches.iter().map(|p| p.coord).collect()
    }

    /// Number of available undo steps.
    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    /// Number of available redo steps.
    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }
}

fn apply_patches(grid: &mut TileGrid, patches: &[TilePatch], use_before: bool) {
    for patch in patches {
        let src = if use_before {
            &patch.before
        } else {
            &patch.after
        };
        match src {
            Some(tile_copy) => {
                grid.insert_tile(patch.coord, tile_copy.clone());
            }
            None => {
                grid.remove_tile(patch.coord);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_and_redo_restore_exact_tile_pixels() {
        let mut grid = TileGrid::new();
        let coord = TileCoord { x: 0, y: 0 };
        grid.set_pixel(10, 10, [0.2, 0.4, 0.6, 1.0]);

        let mut builder = HistoryBuilder::new("Paint", 1);
        builder.snapshot_before(&grid, coord);
        grid.set_pixel(10, 10, [0.9, 0.1, 0.1, 1.0]);
        let entry = builder.finish(&grid);

        let mut stack = HistoryStack::new(16);
        stack.push(entry);
        assert_eq!(stack.undo_len(), 1);

        let undo_dispatch = stack.undo_with(&mut grid).unwrap();
        assert_eq!(undo_dispatch.layer_id, 1);
        assert_eq!(undo_dispatch.touched_tiles, vec![coord]);
        assert!(grid.get_tile(coord).unwrap().is_dirty());
        assert_eq!(
            grid.get_tile(coord).unwrap().get_pixel(10, 10).unwrap(),
            [0.2, 0.4, 0.6, 1.0]
        );

        let redo_dispatch = stack.redo_with(&mut grid).unwrap();
        assert_eq!(redo_dispatch.layer_id, 1);
        assert_eq!(redo_dispatch.touched_tiles, vec![coord]);
        assert!(grid.get_tile(coord).unwrap().is_dirty());
        assert_eq!(
            grid.get_tile(coord).unwrap().get_pixel(10, 10).unwrap(),
            [0.9, 0.1, 0.1, 1.0]
        );
    }

    #[test]
    fn history_stack_dispatch_routes_by_layer_removes_new_tiles_and_handles_missing_layers() {
        struct MapResolver(HashMap<u64, TileGrid>);
        impl GridResolver for MapResolver {
            fn grid_mut(&mut self, layer_id: u64) -> Option<&mut TileGrid> {
                self.0.get_mut(&layer_id)
            }
        }

        let mut resolver = MapResolver(HashMap::new());
        resolver.0.insert(10, TileGrid::new());
        resolver.0.insert(20, TileGrid::new());

        let new_coord = TileCoord { x: 1, y: 0 };
        let mut stack = HistoryStack::new(16);

        // Layer 10 allocates a brand-new tile; layer 20 modifies an existing pixel.
        let mut b1 = HistoryBuilder::new("Layer 10 New Tile", 10);
        b1.snapshot_before(&resolver.0[&10], new_coord);
        resolver
            .0
            .get_mut(&10)
            .unwrap()
            .set_pixel(260, 10, [1.0, 0.2, 0.3, 1.0]);
        stack.push(b1.finish(&resolver.0[&10]));

        resolver
            .0
            .get_mut(&20)
            .unwrap()
            .set_pixel(5, 5, [0.1, 0.1, 0.9, 1.0]);
        let c0 = TileCoord { x: 0, y: 0 };
        let mut b2 = HistoryBuilder::new("Layer 20 Edit", 20);
        b2.snapshot_before(&resolver.0[&20], c0);
        resolver
            .0
            .get_mut(&20)
            .unwrap()
            .set_pixel(5, 5, [0.9, 0.9, 0.1, 1.0]);
        stack.push(b2.finish(&resolver.0[&20]));

        // Undo layer 20, then undo layer 10 (removes newly allocated tile).
        let d2 = stack.undo_with(&mut resolver).unwrap();
        assert_eq!(d2.layer_id, 20);
        assert_eq!(
            resolver.0[&20]
                .get_tile(c0)
                .unwrap()
                .get_pixel(5, 5)
                .unwrap(),
            [0.1, 0.1, 0.9, 1.0]
        );

        let d1 = stack.undo_with(&mut resolver).unwrap();
        assert_eq!(d1.layer_id, 10);
        assert!(resolver.0[&10].get_tile(new_coord).is_none());
        assert!(stack.undo_with(&mut resolver).is_none());

        // Redo layer 10 re-materializes the tile dirty.
        let r1 = stack.redo_with(&mut resolver).unwrap();
        assert_eq!(r1.layer_id, 10);
        assert!(resolver.0[&10].get_tile(new_coord).unwrap().is_dirty());

        // If layer 20 is deleted before redo, dispatch cleanly moves entry without touching missing layer.
        resolver.0.remove(&20);
        let r2 = stack.redo_with(&mut resolver).unwrap();
        assert_eq!(r2.layer_id, 20);
        assert!(r2.touched_tiles.is_empty());
        assert_eq!(stack.undo_len(), 2);
        assert_eq!(stack.redo_len(), 0);
    }

    #[test]
    fn history_stack_evicts_oldest_entries_to_stay_within_byte_budget() {
        let mut grid = TileGrid::new();
        let coord = TileCoord { x: 0, y: 0 };
        grid.set_pixel(1, 1, [0.1, 0.1, 0.1, 1.0]);

        let tile_sz = single_tile_bytes();
        // Allow at most 2 entries worth of tiles (~4 CanvasTiles across before+after).
        let mut stack = HistoryStack::with_limits(64, tile_sz * 4);

        for i in 0..50 {
            let mut b = HistoryBuilder::new(format!("Step {i}"), 1);
            b.snapshot_before(&grid, coord);
            grid.set_pixel(1, 1, [(i as f32) * 0.01, 0.2, 0.3, 1.0]);
            stack.push(b.finish(&grid));
        }

        assert!(stack.undo_len() <= 2);
        assert!(stack.total_bytes() <= tile_sz * 4);
    }
}
