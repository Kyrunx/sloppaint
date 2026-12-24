//! Unified studio undo/redo stack covering both tile-level pixel diffs and
//! structural layer tree / metadata operations in a single timeline.

use layer_psd::{
    Document, Layer, LayerId, LayerKind, LayerMetaSnapshot, LayerOutlineNode,
    mark_layer_subtree_dirty,
};
use paint_core::{TILE_SIZE, TileCoord, wet_paint::SurfaceMedium};
use tools_engine::{DEFAULT_HISTORY_MAX_BYTES, HistoryEntry, HistoryStack};

/// Inverse-capable structural layer operation stored in [`StudioHistory`].
#[derive(Debug, Clone)]
pub enum LayerHistoryOp {
    /// Metadata or live adjustment parameter change on an existing layer.
    SetMeta {
        id: LayerId,
        before: LayerMetaSnapshot,
        after: LayerMetaSnapshot,
    },
    /// Creation/insertion of a raster, group, or adjustment layer subtree.
    InsertLayer {
        parent_id: Option<LayerId>,
        index: usize,
        layer: Layer,
        prev_active: LayerId,
        next_active: LayerId,
    },
    /// Removal of a layer subtree (retained here so undo restores tiles & metadata).
    RemoveLayer {
        parent_id: Option<LayerId>,
        index: usize,
        layer: Layer,
        prev_active: LayerId,
    },
    /// Reordering or grouping layers via lightweight tree outlines (no pixel clones).
    ReorderTree {
        before: Vec<LayerOutlineNode>,
        after: Vec<LayerOutlineNode>,
        before_active: LayerId,
        after_active: LayerId,
    },
    /// Atomic replacement of a contiguous layer slice (used by Merge Down / Merge Group).
    ReplaceLayers {
        parent_id: Option<LayerId>,
        index: usize,
        before: Vec<Layer>,
        after: Vec<Layer>,
        before_active: LayerId,
        after_active: LayerId,
    },
}

/// Single step on the studio undo/redo stack.
#[derive(Debug, Clone)]
pub enum StudioHistoryStep {
    Tiles(HistoryEntry),
    Layer(LayerHistoryOp),
}

/// GPU/compositor refresh scope reported after an undo or redo step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudioHistoryOutcome {
    pub recomposite_all: bool,
    pub touched_tiles: Vec<TileCoord>,
}

/// Bounded chronological undo/redo stack across canvas pixels and layer structure.
#[derive(Debug)]
pub struct StudioHistory {
    undo_stack: Vec<StudioHistoryStep>,
    redo_stack: Vec<StudioHistoryStep>,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for StudioHistory {
    fn default() -> Self {
        Self::with_limits(64, DEFAULT_HISTORY_MAX_BYTES)
    }
}

impl StudioHistory {
    /// Creates a stack bounded by `max_entries` under [`DEFAULT_HISTORY_MAX_BYTES`].
    #[cfg(test)]
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self::with_limits(max_entries, DEFAULT_HISTORY_MAX_BYTES)
    }

    /// Creates a stack bounded by both step count and retained tile memory.
    #[must_use]
    pub fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
        }
    }

    /// Estimated heap bytes occupied by retained tile snapshots across undo and redo.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.undo_stack.iter().map(step_bytes).sum::<usize>()
            + self.redo_stack.iter().map(step_bytes).sum::<usize>()
    }

    /// Number of undoable steps currently available.
    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    /// Number of redoable steps currently available.
    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    /// Updates the maximum retained undo/redo byte budget, trimming oldest steps if needed.
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1);
        while !self.redo_stack.is_empty() && self.total_bytes() > self.max_bytes {
            self.redo_stack.remove(0);
        }
        while self.undo_stack.len() > 1 && self.total_bytes() > self.max_bytes {
            self.undo_stack.remove(0);
        }
    }

    /// Pushes a tile-level edit entry onto the stack if non-empty.
    pub fn push(&mut self, entry: HistoryEntry) {
        if entry.patches.is_empty() {
            return;
        }
        self.push_step(StudioHistoryStep::Tiles(entry));
    }

    /// Pushes a structural layer operation onto the stack.
    pub fn push_layer(&mut self, op: LayerHistoryOp) {
        self.push_step(StudioHistoryStep::Layer(op));
    }

    fn push_step(&mut self, step: StudioHistoryStep) {
        self.redo_stack.clear();
        let incoming = step_bytes(&step);
        while !self.undo_stack.is_empty()
            && (self.undo_stack.len() >= self.max_entries
                || self.total_bytes().saturating_add(incoming) > self.max_bytes)
        {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(step);
    }

    /// Undoes the newest step against `doc` and pushes it onto redo history.
    pub fn undo_on(&mut self, doc: &mut Document) -> Option<StudioHistoryOutcome> {
        let step = self.undo_stack.pop()?;
        let outcome = apply_step(doc, &step, true);
        self.redo_stack.push(step);
        Some(outcome)
    }

    /// Redoes the newest undone step against `doc` and pushes it back onto undo history.
    pub fn redo_on(&mut self, doc: &mut Document) -> Option<StudioHistoryOutcome> {
        let step = self.redo_stack.pop()?;
        let outcome = apply_step(doc, &step, false);
        self.undo_stack.push(step);
        Some(outcome)
    }
}

fn single_tile_bytes() -> usize {
    let pixels = (TILE_SIZE * TILE_SIZE) as usize;
    pixels * (std::mem::size_of::<[f32; 4]>() + std::mem::size_of::<SurfaceMedium>())
}

fn layer_subtree_bytes(layer: &Layer) -> usize {
    match &layer.kind {
        LayerKind::Raster(grid) => grid.tiles().len() * single_tile_bytes(),
        LayerKind::Group { children } => children.iter().map(layer_subtree_bytes).sum(),
        LayerKind::Adjustment(_) => 0,
    }
}

fn step_bytes(step: &StudioHistoryStep) -> usize {
    match step {
        StudioHistoryStep::Tiles(entry) => entry.estimated_bytes(),
        StudioHistoryStep::Layer(op) => match op {
            LayerHistoryOp::InsertLayer { layer, .. }
            | LayerHistoryOp::RemoveLayer { layer, .. } => layer_subtree_bytes(layer),
            LayerHistoryOp::ReplaceLayers { before, after, .. } => {
                before.iter().map(layer_subtree_bytes).sum::<usize>()
                    + after.iter().map(layer_subtree_bytes).sum::<usize>()
            }
            LayerHistoryOp::SetMeta { .. } | LayerHistoryOp::ReorderTree { .. } => 0,
        },
    }
}

fn apply_step(doc: &mut Document, step: &StudioHistoryStep, undo: bool) -> StudioHistoryOutcome {
    match step {
        StudioHistoryStep::Tiles(entry) => {
            let mut touched_tiles = Vec::new();
            if let Some(layer) = doc.find_layer_mut(LayerId(entry.layer_id))
                && let LayerKind::Raster(grid) = &mut layer.kind
            {
                touched_tiles = HistoryStack::apply_entry(grid, entry, undo);
            }
            StudioHistoryOutcome {
                recomposite_all: false,
                touched_tiles,
            }
        }
        StudioHistoryStep::Layer(op) => {
            apply_layer_op(doc, op, undo);
            StudioHistoryOutcome {
                recomposite_all: true,
                touched_tiles: Vec::new(),
            }
        }
    }
}

fn apply_layer_op(doc: &mut Document, op: &LayerHistoryOp, undo: bool) {
    match op {
        LayerHistoryOp::SetMeta { id, before, after } => {
            if let Some(layer) = doc.find_layer_mut(*id) {
                layer.apply_meta_snapshot(if undo { before } else { after });
            }
        }
        LayerHistoryOp::InsertLayer {
            parent_id,
            index,
            layer,
            prev_active,
            next_active,
        } => {
            if undo {
                let _ = doc.remove_layer(layer.id);
                if doc.find_layer(*prev_active).is_some() {
                    doc.active_layer = *prev_active;
                }
            } else {
                let mut restored = layer.clone();
                mark_layer_subtree_dirty(&mut restored);
                if doc.insert_layer_at(*parent_id, *index, restored)
                    && doc.find_layer(*next_active).is_some()
                {
                    doc.active_layer = *next_active;
                }
            }
        }
        LayerHistoryOp::RemoveLayer {
            parent_id,
            index,
            layer,
            prev_active,
        } => {
            if undo {
                let mut restored = layer.clone();
                mark_layer_subtree_dirty(&mut restored);
                if doc.insert_layer_at(*parent_id, *index, restored)
                    && doc.find_layer(*prev_active).is_some()
                {
                    doc.active_layer = *prev_active;
                }
            } else {
                let _ = doc.remove_layer(layer.id);
            }
        }
        LayerHistoryOp::ReorderTree {
            before,
            after,
            before_active,
            after_active,
        } => {
            let (target_outline, target_active) = if undo {
                (before, *before_active)
            } else {
                (after, *after_active)
            };
            if doc.apply_outline(target_outline) && doc.find_layer(target_active).is_some() {
                doc.active_layer = target_active;
            }
        }
        LayerHistoryOp::ReplaceLayers {
            parent_id,
            index,
            before,
            after,
            before_active,
            after_active,
        } => {
            let (remove_count, replacement_src, target_active) = if undo {
                (after.len(), before, *before_active)
            } else {
                (before.len(), after, *after_active)
            };
            let mut restored: Vec<Layer> = replacement_src.clone();
            for layer in &mut restored {
                mark_layer_subtree_dirty(layer);
            }
            if doc.replace_layers_at(*parent_id, *index, remove_count, restored)
                && doc.find_layer(target_active).is_some()
            {
                doc.active_layer = target_active;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_max_bytes_trims_redo_stack_when_over_budget() {
        let mut doc = Document::new(256, 256).unwrap();
        let mut hist = StudioHistory::with_limits(16, usize::MAX);

        let mut big = Layer::new_raster(doc.alloc_id(), "Big");
        if let LayerKind::Raster(g) = &mut big.kind {
            g.set_pixel(1, 1, [1.0, 0.0, 0.0, 1.0]);
        }
        let tile_bytes = single_tile_bytes();
        hist.push_layer(LayerHistoryOp::InsertLayer {
            parent_id: None,
            index: 1,
            layer: big,
            prev_active: doc.active_layer,
            next_active: LayerId(99),
        });
        assert!(hist.undo_on(&mut doc).is_some());
        assert_eq!(hist.redo_len(), 1);
        assert_eq!(hist.undo_len(), 0);
        assert!(hist.total_bytes() >= tile_bytes);

        hist.set_max_bytes(1);
        assert_eq!(hist.redo_len(), 0);
        assert_eq!(hist.total_bytes(), 0);
    }
}
