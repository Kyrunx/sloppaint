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

    /// Pops the latest undo entry, applies `before` tiles onto `grid`, and returns
    /// `(layer_id, affected_coords)`.
    pub fn undo_on<F>(&mut self, mut get_grid: F) -> Option<(u64, Vec<TileCoord>)>
    where
        F: FnMut(u64) -> Option<&'static mut TileGrid>,
    {
        let entry = self.undo_stack.pop()?;
        let coords: Vec<TileCoord> = entry.patches.iter().map(|p| p.coord).collect();
        if let Some(grid) = get_grid(entry.layer_id) {
            apply_patches(grid, &entry.patches, true);
        }
        let layer_id = entry.layer_id;
        self.redo_stack.push(entry);
        Some((layer_id, coords))
    }

    /// Applies the top undo entry directly to `grid` if `entry.layer_id == expected_layer_id`,
    /// or pops & returns the entry for caller-managed multi-layer dispatch.
    pub fn pop_undo(&mut self) -> Option<HistoryEntry> {
        self.undo_stack.pop()
    }

    /// Pops the top redo entry for caller-managed multi-layer dispatch.
    pub fn pop_redo(&mut self) -> Option<HistoryEntry> {
        self.redo_stack.pop()
    }

    /// Moves an undone entry back onto the redo stack.
    pub fn push_redo(&mut self, entry: HistoryEntry) {
        self.redo_stack.push(entry);
    }

    /// Moves a redone entry back onto the undo stack without clearing redo.
    pub fn push_undo_keep_redo(&mut self, entry: HistoryEntry) {
        self.undo_stack.push(entry);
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
                let target = grid.get_or_create_tile(patch.coord);
                target.pixels_mut().copy_from_slice(tile_copy.pixels());
                target.medium_mut().copy_from_slice(tile_copy.medium());
            }
            None => {
                grid.tiles_mut().remove(&patch.coord);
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

        let undone = stack.pop_undo().unwrap();
        HistoryStack::apply_entry(&mut grid, &undone, true);
        stack.push_redo(undone);
        assert_eq!(
            grid.get_tile(coord).unwrap().get_pixel(10, 10).unwrap(),
            [0.2, 0.4, 0.6, 1.0]
        );

        let redone = stack.pop_redo().unwrap();
        HistoryStack::apply_entry(&mut grid, &redone, false);
        stack.push_undo_keep_redo(redone);
        assert_eq!(
            grid.get_tile(coord).unwrap().get_pixel(10, 10).unwrap(),
            [0.9, 0.1, 0.1, 1.0]
        );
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
