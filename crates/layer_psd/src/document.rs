//! Layer hierarchy, clipping masks, alpha lock, value-check overlay,
//! and document compositing.

use paint_core::{CanvasBackground, TILE_SIZE, TileGrid};
use paint_pigment::LinearRgba;

use crate::adjustments::{ValueCorrection, apply_correction};
use crate::blend::{BlendMode, blend_clipped_pixel, blend_pixel};
use crate::text_spec::TextBoxSpec;

/// Unique identifier for a [`Layer`] inside a [`Document`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayerId(pub u64);

/// Payload carried by a [`Layer`].
#[derive(Debug, Clone)]
pub enum LayerKind {
    /// Sparse 256x256-tiled linear RGBA32F raster paint + wet surface medium.
    Raster(TileGrid),
    /// Folder containing nested child layers in bottom-to-top paint order.
    Group { children: Vec<Layer> },
    /// Non-destructive value/color adjustment affecting layers beneath it.
    Adjustment(ValueCorrection),
}

/// A single layer or folder in the document stack.
#[derive(Debug, Clone)]
pub struct Layer {
    pub id: LayerId,
    pub name: String,
    pub visible: bool,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub alpha_lock: bool,
    pub clipping_mask: bool,
    pub wetness_locked: bool,
    /// Editable text-box metadata for text layers. The rasterized pixels live
    /// in [`LayerKind::Raster`]; this spec keeps the text re-editable and is
    /// persisted (with deduplicated font bytes) in `.slop` v2 projects.
    /// `None` for ordinary raster/group/adjustment layers and for `.slop` v1
    /// files, which predate text layers.
    pub text_data: Option<TextBoxSpec>,
    pub kind: LayerKind,
}

/// Metadata snapshot of a [`Layer`] (all editable flags + optional adjustment filter).
#[derive(Debug, Clone, PartialEq)]
pub struct LayerMetaSnapshot {
    pub name: String,
    pub visible: bool,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub alpha_lock: bool,
    pub clipping_mask: bool,
    pub adjustment: Option<ValueCorrection>,
}

/// Structural shape of a [`LayerOutlineNode`] without duplicating raster tile grids.
#[derive(Debug, Clone, PartialEq)]
pub enum LayerOutlineKind {
    Leaf,
    Group {
        meta: LayerMetaSnapshot,
        children: Vec<LayerOutlineNode>,
    },
}

/// Lightweight tree descriptor preserving layer hierarchy and group metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerOutlineNode {
    pub id: LayerId,
    pub kind: LayerOutlineKind,
}

impl Layer {
    /// Captures all editable metadata and optional adjustment curve for undo/redo.
    #[must_use]
    pub fn meta_snapshot(&self) -> LayerMetaSnapshot {
        LayerMetaSnapshot {
            name: self.name.clone(),
            visible: self.visible,
            opacity: self.opacity,
            blend_mode: self.blend_mode,
            alpha_lock: self.alpha_lock,
            clipping_mask: self.clipping_mask,
            adjustment: match &self.kind {
                LayerKind::Adjustment(corr) => Some(corr.clone()),
                LayerKind::Raster(_) | LayerKind::Group { .. } => None,
            },
        }
    }

    /// Restores editable metadata and optional adjustment curve onto `self`.
    pub fn apply_meta_snapshot(&mut self, meta: &LayerMetaSnapshot) {
        self.name.clone_from(&meta.name);
        self.visible = meta.visible;
        self.opacity = meta.opacity;
        self.blend_mode = meta.blend_mode;
        self.alpha_lock = meta.alpha_lock;
        self.clipping_mask = meta.clipping_mask;
        if let (LayerKind::Adjustment(corr), Some(src)) = (&mut self.kind, &meta.adjustment) {
            *corr = src.clone();
        }
    }

    /// Creates a visible raster layer with [`BlendMode::Normal`] and full opacity.
    #[must_use]
    pub fn new_raster(id: LayerId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            alpha_lock: false,
            clipping_mask: false,
            wetness_locked: false,
            text_data: None,
            kind: LayerKind::Raster(TileGrid::new()),
        }
    }

    /// Creates a folder group layer.
    #[must_use]
    pub fn new_group(id: LayerId, name: impl Into<String>, children: Vec<Layer>) -> Self {
        Self {
            id,
            name: name.into(),
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            alpha_lock: false,
            clipping_mask: false,
            wetness_locked: false,
            text_data: None,
            kind: LayerKind::Group { children },
        }
    }

    /// Creates a non-destructive value/color adjustment layer.
    #[must_use]
    pub fn new_adjustment(
        id: LayerId,
        name: impl Into<String>,
        correction: ValueCorrection,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            alpha_lock: false,
            clipping_mask: false,
            wetness_locked: false,
            text_data: None,
            kind: LayerKind::Adjustment(correction),
        }
    }
}

/// Errors returned by [`Document`] manipulation methods.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LayerError {
    #[error("layer {0:?} not found")]
    NotFound(LayerId),
    #[error("cannot remove the last remaining layer")]
    CannotRemoveLastLayer,
    #[error("document dimensions {width}x{height} cannot be zero")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("target layer {0:?} is not a raster layer")]
    NotRasterLayer(LayerId),
    #[error("cannot merge layer: {0}")]
    CannotMerge(&'static str),
}

/// Undo metadata returned by [`Document::merge_layer_down`] and [`Document::merge_group`].
#[derive(Debug, Clone)]
pub struct MergeOutcome {
    pub parent_id: Option<LayerId>,
    pub index: usize,
    pub removed: Vec<Layer>,
    pub merged_id: LayerId,
    pub prev_active: LayerId,
}

/// Full multi-layer painting document.
#[derive(Debug, Clone)]
pub struct Document {
    pub width: u32,
    pub height: u32,
    /// Bottom-to-top layer stack.
    pub layers: Vec<Layer>,
    pub active_layer: LayerId,
    /// When `true`, flattening applies a grayscale Rec. 709 value check overlay.
    pub value_check_overlay: bool,
    /// Canvas background rendered underneath Layer 0 (checkerboard/solid/tiled).
    pub background: CanvasBackground,
    next_id: u64,
}

impl Document {
    /// Creates a new document with a single empty `"Layer 1"` raster layer.
    ///
    /// # Errors
    ///
    /// Returns [`LayerError::InvalidDimensions`] if `width == 0` or `height == 0`.
    pub fn new(width: u32, height: u32) -> Result<Self, LayerError> {
        if width == 0 || height == 0 {
            return Err(LayerError::InvalidDimensions { width, height });
        }
        Ok(Self::new_clamped(width, height))
    }

    /// Creates a new document with a single empty `"Layer 1"` raster layer,
    /// clamping zero dimensions to at least `1x1` so callers in infallible contexts
    /// need no fallback unwrap.
    #[must_use]
    pub fn new_clamped(width: u32, height: u32) -> Self {
        let first = Layer::new_raster(LayerId(1), "Layer 1");
        Self {
            width: width.max(1),
            height: height.max(1),
            layers: vec![first],
            active_layer: LayerId(1),
            value_check_overlay: false,
            background: CanvasBackground::default(),
            next_id: 2,
        }
    }

    /// Returns the internal monotonic next layer ID counter (used by project serializers).
    #[must_use]
    pub fn next_layer_id(&self) -> u64 {
        self.next_id
    }

    /// Restores the internal monotonic next layer ID counter safely (`>= max existing ID + 1`).
    pub fn set_next_layer_id(&mut self, next_id: u64) {
        self.next_id = self.next_id.max(next_id);
    }

    /// Allocates a fresh unique [`LayerId`].
    pub fn alloc_id(&mut self) -> LayerId {
        let id = LayerId(self.next_id);
        self.next_id += 1;
        id
    }

    /// Adds a new empty raster layer on top of the stack and returns its ID.
    pub fn add_raster_layer(&mut self, name: impl Into<String>) -> LayerId {
        let id = self.alloc_id();
        self.layers.push(Layer::new_raster(id, name));
        self.active_layer = id;
        id
    }

    /// Adds a group folder on top of the stack and returns its ID.
    pub fn add_group(&mut self, name: impl Into<String>, children: Vec<Layer>) -> LayerId {
        let id = self.alloc_id();
        self.layers.push(Layer::new_group(id, name, children));
        id
    }

    /// Adds a non-destructive adjustment layer on top of the stack.
    pub fn add_adjustment_layer(
        &mut self,
        name: impl Into<String>,
        correction: ValueCorrection,
    ) -> LayerId {
        let id = self.alloc_id();
        self.layers
            .push(Layer::new_adjustment(id, name, correction));
        id
    }

    /// Finds a layer anywhere in the hierarchy by ID.
    #[must_use]
    pub fn find_layer(&self, id: LayerId) -> Option<&Layer> {
        find_in_slice(&self.layers, id)
    }

    /// Mutably finds a layer anywhere in the hierarchy by ID.
    pub fn find_layer_mut(&mut self, id: LayerId) -> Option<&mut Layer> {
        find_in_slice_mut(&mut self.layers, id)
    }

    /// Removes a layer anywhere in the hierarchy by ID (refuses to delete the final top-level layer).
    ///
    /// # Errors
    ///
    /// Returns [`LayerError::CannotRemoveLastLayer`] or [`LayerError::NotFound`].
    pub fn remove_layer(&mut self, id: LayerId) -> Result<Layer, LayerError> {
        if self.layers.len() <= 1 && self.layers.iter().any(|l| l.id == id) {
            return Err(LayerError::CannotRemoveLastLayer);
        }
        let removed = take_layer_in_slice(&mut self.layers, id).ok_or(LayerError::NotFound(id))?;
        if (self.active_layer == id || self.find_layer(self.active_layer).is_none())
            && let Some(first) = self.layers.first()
        {
            self.active_layer = first.id;
        }
        Ok(removed)
    }

    /// Returns `true` if `ancestor_id` equals `descendant_id` or contains it inside a nested group.
    #[must_use]
    pub fn layer_contains(&self, ancestor_id: LayerId, descendant_id: LayerId) -> bool {
        self.find_layer(ancestor_id)
            .is_some_and(|l| layer_subtree_contains(l, descendant_id))
    }

    /// Moves `source_id` directly above (`place_above = true`) or below (`place_above = false`)
    /// `target_id` anywhere in the layer/group hierarchy.
    pub fn move_layer_relative(
        &mut self,
        source_id: LayerId,
        target_id: LayerId,
        place_above: bool,
    ) -> bool {
        if source_id == target_id
            || self.layer_contains(source_id, target_id)
            || self.find_layer(target_id).is_none()
        {
            return false;
        }
        let Some(source) = take_layer_in_slice(&mut self.layers, source_id) else {
            return false;
        };
        insert_relative_in_slice(&mut self.layers, target_id, source, place_above)
    }

    /// Groups `source_id` onto `target_id`: if `target_id` is already a group, moves `source_id`
    /// inside it; otherwise wraps `[target, source]` into a new layer group in place.
    pub fn group_layers(&mut self, source_id: LayerId, target_id: LayerId) -> bool {
        if source_id == target_id
            || self.layer_contains(source_id, target_id)
            || self.layer_contains(target_id, source_id)
            || self.find_layer(target_id).is_none()
        {
            return false;
        }
        let Some(source) = take_layer_in_slice(&mut self.layers, source_id) else {
            return false;
        };
        let new_group_id = self.alloc_id();
        if group_with_target_in_slice(&mut self.layers, target_id, source, new_group_id) {
            self.active_layer = source_id;
            true
        } else {
            false
        }
    }

    /// Moves a top-level layer one slot toward the top of the stack.
    pub fn move_layer_up(&mut self, id: LayerId) -> bool {
        if let Some(pos) = self.layers.iter().position(|l| l.id == id)
            && pos + 1 < self.layers.len()
        {
            self.layers.swap(pos, pos + 1);
            return true;
        }
        false
    }

    /// Moves a top-level layer one slot toward the bottom of the stack.
    pub fn move_layer_down(&mut self, id: LayerId) -> bool {
        if let Some(pos) = self.layers.iter().position(|l| l.id == id)
            && pos > 0
        {
            self.layers.swap(pos, pos - 1);
            return true;
        }
        false
    }

    /// Returns `(parent_group_id, index_in_slice)` for `id`, if present.
    #[must_use]
    pub fn layer_parent_and_index(&self, id: LayerId) -> Option<(Option<LayerId>, usize)> {
        find_parent_and_index(&self.layers, None, id)
    }

    /// Replaces `remove_count` layers starting at `index` inside `parent` (`None` = root)
    /// with `replacement`, updating `next_id`. Used for atomic merge undo/redo.
    pub fn replace_layers_at(
        &mut self,
        parent: Option<LayerId>,
        index: usize,
        remove_count: usize,
        replacement: Vec<Layer>,
    ) -> bool {
        for layer in &replacement {
            let max_id = max_layer_id_in_subtree(layer);
            self.set_next_layer_id(max_id.saturating_add(1));
        }
        let slice = match parent {
            None => &mut self.layers,
            Some(pid) => {
                let Some(parent_layer) = self.find_layer_mut(pid) else {
                    return false;
                };
                match &mut parent_layer.kind {
                    LayerKind::Group { children } => children,
                    LayerKind::Raster(_) | LayerKind::Adjustment(_) => return false,
                }
            }
        };
        if index > slice.len() || index.saturating_add(remove_count) > slice.len() {
            return false;
        }
        slice.splice(index..index + remove_count, replacement);
        true
    }

    /// Flattens layer `id` onto the sibling layer directly beneath it using the
    /// exact document compositor (opacity, blend mode, clipping, adjustments, groups).
    ///
    /// # Errors
    ///
    /// Returns [`LayerError::NotFound`] or [`LayerError::CannotMerge`].
    pub fn merge_layer_down(&mut self, id: LayerId) -> Result<MergeOutcome, LayerError> {
        let (parent_id, idx) = self
            .layer_parent_and_index(id)
            .ok_or(LayerError::NotFound(id))?;
        if idx == 0 {
            return Err(LayerError::CannotMerge("no layer directly below"));
        }
        let prev_active = self.active_layer;
        let width = self.width;
        let height = self.height;
        let merged_id = self.alloc_id();

        let slice = match parent_id {
            None => &mut self.layers,
            Some(pid) => {
                let parent_layer = self.find_layer_mut(pid).ok_or(LayerError::NotFound(pid))?;
                match &mut parent_layer.kind {
                    LayerKind::Group { children } => children,
                    LayerKind::Raster(_) | LayerKind::Adjustment(_) => {
                        return Err(LayerError::CannotMerge("parent is not a group"));
                    }
                }
            }
        };

        if matches!(slice[idx - 1].kind, LayerKind::Adjustment(_)) {
            return Err(LayerError::CannotMerge(
                "cannot merge onto an adjustment layer",
            ));
        }

        let upper = slice.remove(idx);
        let lower = slice.remove(idx - 1);
        let merged_name = lower.name.clone();
        let merged_visible = lower.visible || upper.visible;
        let merged_clip = lower.clipping_mask;
        let merged_blend = lower.blend_mode;
        let merged_opacity = lower.opacity;

        let mut lower_for_comp = lower.clone();
        lower_for_comp.visible = true;
        lower_for_comp.blend_mode = BlendMode::Normal;
        lower_for_comp.opacity = 1.0;

        let mut buf = vec![[0.0f32; 4]; (width as usize).saturating_mul(height as usize)];
        composite_stack(&[lower_for_comp, upper.clone()], width, height, &mut buf);

        let mut merged = Layer::new_raster(merged_id, merged_name);
        merged.visible = merged_visible;
        merged.clipping_mask = merged_clip;
        merged.blend_mode = merged_blend;
        merged.opacity = merged_opacity;
        merged.kind = LayerKind::Raster(rgba_buffer_to_sparse_grid(width, height, &buf));

        slice.insert(idx - 1, merged);
        self.active_layer = merged_id;

        Ok(MergeOutcome {
            parent_id,
            index: idx - 1,
            removed: vec![lower, upper],
            merged_id,
            prev_active,
        })
    }

    /// Flattens a group folder `id` and all of its nested children into a single raster layer.
    ///
    /// # Errors
    ///
    /// Returns [`LayerError::NotFound`] or [`LayerError::CannotMerge`].
    pub fn merge_group(&mut self, id: LayerId) -> Result<MergeOutcome, LayerError> {
        let (parent_id, idx) = self
            .layer_parent_and_index(id)
            .ok_or(LayerError::NotFound(id))?;
        let prev_active = self.active_layer;
        let width = self.width;
        let height = self.height;
        let merged_id = self.alloc_id();

        let slice = match parent_id {
            None => &mut self.layers,
            Some(pid) => {
                let parent_layer = self.find_layer_mut(pid).ok_or(LayerError::NotFound(pid))?;
                match &mut parent_layer.kind {
                    LayerKind::Group { children } => children,
                    LayerKind::Raster(_) | LayerKind::Adjustment(_) => {
                        return Err(LayerError::CannotMerge("parent is not a group"));
                    }
                }
            }
        };

        if !matches!(slice[idx].kind, LayerKind::Group { .. }) {
            return Err(LayerError::CannotMerge("layer is not a group"));
        }

        let group = slice.remove(idx);
        let group_name = group.name.clone();
        let group_visible = group.visible;
        let group_clip = group.clipping_mask;
        let group_blend = group.blend_mode;
        let group_opacity = group.opacity;

        // Temporarily force visibility on and neutral blend/opacity while compositing
        // so a hidden or Multiply/translucent group preserves its outer compositing
        // settings instead of losing them during flatten.
        let mut group_for_comp = group.clone();
        group_for_comp.visible = true;
        group_for_comp.blend_mode = BlendMode::Normal;
        group_for_comp.opacity = 1.0;
        let mut buf = vec![[0.0f32; 4]; (width as usize).saturating_mul(height as usize)];
        composite_stack(&[group_for_comp], width, height, &mut buf);

        let mut merged = Layer::new_raster(merged_id, group_name);
        merged.visible = group_visible;
        merged.clipping_mask = group_clip;
        merged.blend_mode = group_blend;
        merged.opacity = group_opacity;
        merged.kind = LayerKind::Raster(rgba_buffer_to_sparse_grid(width, height, &buf));

        slice.insert(idx, merged);
        self.active_layer = merged_id;

        Ok(MergeOutcome {
            parent_id,
            index: idx,
            removed: vec![group],
            merged_id,
            prev_active,
        })
    }

    /// Re-inserts `layer` at `parent` (`None` = root) and `index` (clamped), updating `next_id`.
    pub fn insert_layer_at(&mut self, parent: Option<LayerId>, index: usize, layer: Layer) -> bool {
        let max_id = max_layer_id_in_subtree(&layer);
        self.set_next_layer_id(max_id.saturating_add(1));
        match parent {
            None => {
                let idx = index.min(self.layers.len());
                self.layers.insert(idx, layer);
                true
            }
            Some(pid) => {
                let Some(parent_layer) = self.find_layer_mut(pid) else {
                    return false;
                };
                if let LayerKind::Group { children } = &mut parent_layer.kind {
                    let idx = index.min(children.len());
                    children.insert(idx, layer);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Captures the current layer hierarchy without cloning raster tile grids.
    #[must_use]
    pub fn outline(&self) -> Vec<LayerOutlineNode> {
        outline_slice(&self.layers)
    }

    /// Restores the layer hierarchy to match `outline`, preserving all existing leaf layers by ID.
    pub fn apply_outline(&mut self, outline: &[LayerOutlineNode]) -> bool {
        let mut expected = std::collections::HashSet::new();
        collect_outline_leaf_ids(outline, &mut expected);
        let mut actual = std::collections::HashSet::new();
        collect_tree_leaf_ids(&self.layers, &mut actual);
        if expected != actual {
            return false;
        }
        let prev = std::mem::take(&mut self.layers);
        let mut leaves = std::collections::HashMap::new();
        drain_tree_leaves(prev, &mut leaves);
        self.layers = rebuild_from_outline(outline, &mut leaves);
        if self.find_layer(self.active_layer).is_none()
            && let Some(first) = self.layers.first()
        {
            self.active_layer = first.id;
        }
        true
    }

    /// Returns a mutable reference to the active layer's [`TileGrid`] if it is a raster layer.
    pub fn active_raster_mut(&mut self) -> Option<&mut TileGrid> {
        let id = self.active_layer;
        match &mut self.find_layer_mut(id)?.kind {
            LayerKind::Raster(grid) => Some(grid),
            LayerKind::Group { .. } | LayerKind::Adjustment(_) => None,
        }
    }

    /// Composites the entire layer stack into a row-major `width * height`
    /// linear-RGBA buffer (supports groups, clipping masks, blend modes,
    /// non-destructive adjustments, and optional `value_check_overlay`).
    #[must_use]
    pub fn flatten_rgba(&self) -> Vec<[f32; 4]> {
        let mut buf = vec![[0.0f32; 4]; (self.width * self.height) as usize];
        composite_stack(&self.layers, self.width, self.height, &mut buf);
        if self.value_check_overlay {
            for px in &mut buf {
                *px = apply_correction(&ValueCorrection::GrayscaleValueMap, *px);
            }
        }
        buf
    }

    /// Composites the document into row-major 8-bit sRGB RGBA bytes.
    #[must_use]
    pub fn flatten_srgb_u8(&self) -> Vec<u8> {
        let linear = self.flatten_rgba();
        let mut out = Vec::with_capacity(linear.len() * 4);
        for px in linear {
            let srgb = LinearRgba {
                r: px[0],
                g: px[1],
                b: px[2],
                a: px[3],
            }
            .to_srgb_u8();
            out.extend_from_slice(&srgb);
        }
        out
    }
}

fn find_in_slice(layers: &[Layer], id: LayerId) -> Option<&Layer> {
    for layer in layers {
        if layer.id == id {
            return Some(layer);
        }
        if let LayerKind::Group { children } = &layer.kind
            && let Some(found) = find_in_slice(children, id)
        {
            return Some(found);
        }
    }
    None
}

fn find_in_slice_mut(layers: &mut [Layer], id: LayerId) -> Option<&mut Layer> {
    for layer in layers {
        if layer.id == id {
            return Some(layer);
        }
        if let LayerKind::Group { children } = &mut layer.kind
            && let Some(found) = find_in_slice_mut(children, id)
        {
            return Some(found);
        }
    }
    None
}

fn composite_stack(layers: &[Layer], width: u32, height: u32, target: &mut [[f32; 4]]) {
    let pixel_count = (width * height) as usize;
    let mut i = 0;
    while i < layers.len() {
        let base = &layers[i];
        // Collect any contiguous clipping-mask layers directly above `base`.
        let mut clip_end = i + 1;
        while clip_end < layers.len() && layers[clip_end].clipping_mask {
            clip_end += 1;
        }

        if !base.visible {
            i = clip_end;
            continue;
        }

        match &base.kind {
            LayerKind::Adjustment(correction) => {
                apply_adjustment_to_buffer(target, correction, base.opacity);
            }
            LayerKind::Raster(_) | LayerKind::Group { .. } => {
                let mut layer_buf = render_layer_buffer(base, width, height);
                // Apply clipped layers using base alpha as mask.
                for clipped in &layers[(i + 1)..clip_end] {
                    if !clipped.visible {
                        continue;
                    }
                    match &clipped.kind {
                        LayerKind::Adjustment(corr) => {
                            apply_adjustment_to_buffer(&mut layer_buf, corr, clipped.opacity);
                        }
                        LayerKind::Raster(_) | LayerKind::Group { .. } => {
                            let clip_buf = render_layer_buffer(clipped, width, height);
                            for idx in 0..pixel_count {
                                layer_buf[idx] = blend_clipped_pixel(
                                    layer_buf[idx],
                                    clip_buf[idx],
                                    clipped.blend_mode,
                                    clipped.opacity,
                                );
                            }
                        }
                    }
                }

                for idx in 0..pixel_count {
                    target[idx] =
                        blend_pixel(target[idx], layer_buf[idx], base.blend_mode, base.opacity);
                }
            }
        }

        i = clip_end;
    }
}

fn apply_adjustment_to_buffer(buf: &mut [[f32; 4]], correction: &ValueCorrection, opacity: f32) {
    let op = opacity.clamp(0.0, 1.0);
    for px in buf.iter_mut() {
        let adj = apply_correction(correction, *px);
        *px = [
            px[0] + (adj[0] - px[0]) * op,
            px[1] + (adj[1] - px[1]) * op,
            px[2] + (adj[2] - px[2]) * op,
            px[3],
        ];
    }
}

fn render_layer_buffer(layer: &Layer, width: u32, height: u32) -> Vec<[f32; 4]> {
    let count = (width * height) as usize;
    let mut buf = vec![[0.0f32; 4]; count];
    match &layer.kind {
        LayerKind::Raster(grid) => {
            for y in 0..height {
                for x in 0..width {
                    let (coord, lx, ly) = TileGrid::canvas_to_tile(x as i32, y as i32);
                    if let Some(tile) = grid.get_tile(coord)
                        && let Ok(px) = tile.get_pixel(lx, ly)
                    {
                        buf[(y * width + x) as usize] = px;
                    }
                }
            }
        }
        LayerKind::Group { children } => {
            composite_stack(children, width, height, &mut buf);
        }
        LayerKind::Adjustment(_) => {}
    }
    buf
}

fn layer_subtree_contains(layer: &Layer, id: LayerId) -> bool {
    if layer.id == id {
        return true;
    }
    if let LayerKind::Group { children } = &layer.kind {
        return children.iter().any(|c| layer_subtree_contains(c, id));
    }
    false
}

fn take_layer_in_slice(layers: &mut Vec<Layer>, id: LayerId) -> Option<Layer> {
    if let Some(pos) = layers.iter().position(|l| l.id == id) {
        return Some(layers.remove(pos));
    }
    for layer in layers {
        if let LayerKind::Group { children } = &mut layer.kind
            && let Some(found) = take_layer_in_slice(children, id)
        {
            return Some(found);
        }
    }
    None
}

fn insert_relative_in_slice(
    layers: &mut Vec<Layer>,
    target_id: LayerId,
    source: Layer,
    place_above: bool,
) -> bool {
    let mut pending = Some(source);
    insert_relative_rec(layers, target_id, &mut pending, place_above)
}

fn insert_relative_rec(
    layers: &mut Vec<Layer>,
    target_id: LayerId,
    pending: &mut Option<Layer>,
    place_above: bool,
) -> bool {
    if let Some(pos) = layers.iter().position(|l| l.id == target_id)
        && let Some(src) = pending.take()
    {
        let idx = if place_above { pos + 1 } else { pos };
        layers.insert(idx, src);
        return true;
    }
    for layer in layers {
        if let LayerKind::Group { children } = &mut layer.kind
            && insert_relative_rec(children, target_id, pending, place_above)
        {
            return true;
        }
    }
    false
}

fn group_with_target_in_slice(
    layers: &mut [Layer],
    target_id: LayerId,
    source: Layer,
    new_group_id: LayerId,
) -> bool {
    let mut pending = Some(source);
    group_with_target_rec(layers, target_id, &mut pending, new_group_id)
}

fn group_with_target_rec(
    layers: &mut [Layer],
    target_id: LayerId,
    pending: &mut Option<Layer>,
    new_group_id: LayerId,
) -> bool {
    if let Some(pos) = layers.iter().position(|l| l.id == target_id)
        && let Some(src) = pending.take()
    {
        if let LayerKind::Group { children } = &mut layers[pos].kind {
            children.push(src);
        } else {
            let placeholder = Layer::new_raster(new_group_id, String::new());
            let target = std::mem::replace(&mut layers[pos], placeholder);
            let group_name = format!("{} Group", target.name);
            layers[pos] = Layer::new_group(new_group_id, group_name, vec![target, src]);
        }
        return true;
    }
    for layer in layers {
        if let LayerKind::Group { children } = &mut layer.kind
            && group_with_target_rec(children, target_id, pending, new_group_id)
        {
            return true;
        }
    }
    false
}

/// Converts a flat document-sized linear RGBA buffer into a sparse dirty [`TileGrid`],
/// omitting completely transparent tiles.
fn rgba_buffer_to_sparse_grid(width: u32, height: u32, buf: &[[f32; 4]]) -> TileGrid {
    let mut grid = TileGrid::new();
    let tiles_x = width.div_ceil(TILE_SIZE);
    let tiles_y = height.div_ceil(TILE_SIZE);
    let w = width as usize;
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let ox = tx * TILE_SIZE;
            let oy = ty * TILE_SIZE;
            let tw = TILE_SIZE.min(width.saturating_sub(ox));
            let th = TILE_SIZE.min(height.saturating_sub(oy));
            let mut has_opaque = false;
            'scan: for ly in 0..th {
                let row_off = (oy + ly) as usize * w + ox as usize;
                for lx in 0..tw {
                    if let Some(px) = buf.get(row_off + lx as usize)
                        && px[3] > 0.0
                    {
                        has_opaque = true;
                        break 'scan;
                    }
                }
            }
            if !has_opaque {
                continue;
            }
            for ly in 0..th {
                let y = (oy + ly) as i32;
                let row_off = (oy + ly) as usize * w + ox as usize;
                for lx in 0..tw {
                    if let Some(&px) = buf.get(row_off + lx as usize)
                        && px[3] > 0.0
                    {
                        grid.set_pixel((ox + lx) as i32, y, px);
                    }
                }
            }
        }
    }
    grid.mark_all_dirty();
    grid
}

/// Marks every raster tile inside `layer` (including nested children) dirty for GPU upload.
pub fn mark_layer_subtree_dirty(layer: &mut Layer) {
    match &mut layer.kind {
        LayerKind::Raster(grid) => grid.mark_all_dirty(),
        LayerKind::Group { children } => {
            for child in children {
                mark_layer_subtree_dirty(child);
            }
        }
        LayerKind::Adjustment(_) => {}
    }
}

fn max_layer_id_in_subtree(layer: &Layer) -> u64 {
    let mut m = layer.id.0;
    if let LayerKind::Group { children } = &layer.kind {
        for c in children {
            m = m.max(max_layer_id_in_subtree(c));
        }
    }
    m
}

fn find_parent_and_index(
    layers: &[Layer],
    parent: Option<LayerId>,
    target: LayerId,
) -> Option<(Option<LayerId>, usize)> {
    for (idx, layer) in layers.iter().enumerate() {
        if layer.id == target {
            return Some((parent, idx));
        }
        if let LayerKind::Group { children } = &layer.kind
            && let Some(found) = find_parent_and_index(children, Some(layer.id), target)
        {
            return Some(found);
        }
    }
    None
}

fn outline_slice(layers: &[Layer]) -> Vec<LayerOutlineNode> {
    layers
        .iter()
        .map(|l| match &l.kind {
            LayerKind::Group { children } => LayerOutlineNode {
                id: l.id,
                kind: LayerOutlineKind::Group {
                    meta: l.meta_snapshot(),
                    children: outline_slice(children),
                },
            },
            LayerKind::Raster(_) | LayerKind::Adjustment(_) => LayerOutlineNode {
                id: l.id,
                kind: LayerOutlineKind::Leaf,
            },
        })
        .collect()
}

fn collect_outline_leaf_ids(
    nodes: &[LayerOutlineNode],
    ids: &mut std::collections::HashSet<LayerId>,
) {
    for node in nodes {
        match &node.kind {
            LayerOutlineKind::Leaf => {
                ids.insert(node.id);
            }
            LayerOutlineKind::Group { children, .. } => {
                collect_outline_leaf_ids(children, ids);
            }
        }
    }
}

fn collect_tree_leaf_ids(layers: &[Layer], ids: &mut std::collections::HashSet<LayerId>) {
    for layer in layers {
        match &layer.kind {
            LayerKind::Raster(_) | LayerKind::Adjustment(_) => {
                ids.insert(layer.id);
            }
            LayerKind::Group { children } => collect_tree_leaf_ids(children, ids),
        }
    }
}

fn drain_tree_leaves(layers: Vec<Layer>, leaves: &mut std::collections::HashMap<LayerId, Layer>) {
    for layer in layers {
        match layer.kind {
            LayerKind::Group { children } => drain_tree_leaves(children, leaves),
            LayerKind::Raster(_) | LayerKind::Adjustment(_) => {
                leaves.insert(layer.id, layer);
            }
        }
    }
}

fn rebuild_from_outline(
    nodes: &[LayerOutlineNode],
    leaves: &mut std::collections::HashMap<LayerId, Layer>,
) -> Vec<Layer> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        match &node.kind {
            LayerOutlineKind::Leaf => {
                if let Some(leaf) = leaves.remove(&node.id) {
                    out.push(leaf);
                }
            }
            LayerOutlineKind::Group { meta, children } => {
                let mut grp =
                    Layer::new_group(node.id, &meta.name, rebuild_from_outline(children, leaves));
                grp.apply_meta_snapshot(meta);
                out.push(grp);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_flattens_multiply_and_clipping_mask() {
        let mut doc = Document::new(4, 4).unwrap();
        let base_id = doc.active_layer;
        if let Some(Layer {
            kind: LayerKind::Raster(grid),
            ..
        }) = doc.find_layer_mut(base_id)
        {
            // Fill only (0, 0) and (1, 0) with opaque white.
            grid.set_pixel(0, 0, [1.0, 1.0, 1.0, 1.0]);
            grid.set_pixel(1, 0, [1.0, 1.0, 1.0, 1.0]);
        }

        let clip_id = doc.add_raster_layer("Shadow Clip");
        if let Some(layer) = doc.find_layer_mut(clip_id) {
            layer.clipping_mask = true;
            layer.blend_mode = BlendMode::Multiply;
            if let LayerKind::Raster(grid) = &mut layer.kind {
                // Paint over (0, 0) AND outside base at (2, 0).
                grid.set_pixel(0, 0, [0.5, 0.5, 0.5, 1.0]);
                grid.set_pixel(2, 0, [0.5, 0.5, 0.5, 1.0]);
            }
        }

        let flat = doc.flatten_rgba();
        // (0, 0) clipped onto white -> 0.5 gray
        assert!((flat[0][0] - 0.5).abs() < 1e-5);
        // (2, 0) had zero base alpha -> clipped out completely!
        assert_eq!(flat[2][3], 0.0);
    }

    #[test]
    fn value_check_overlay_converts_flattened_output_to_luminance() {
        let mut doc = Document::new(2, 2).unwrap();
        let id = doc.active_layer;
        if let Some(Layer {
            kind: LayerKind::Raster(grid),
            ..
        }) = doc.find_layer_mut(id)
        {
            grid.set_pixel(0, 0, [0.0, 1.0, 0.0, 1.0]);
        }
        doc.value_check_overlay = true;
        let flat = doc.flatten_rgba();
        assert!((flat[0][0] - 0.7152).abs() < 1e-4);
        assert_eq!(flat[0][0], flat[0][1]);
        assert_eq!(flat[0][1], flat[0][2]);
    }

    #[test]
    fn text_data_defaults_to_none_and_round_trips_through_clone() {
        let mut doc = Document::new(8, 8).unwrap();
        // Every constructor starts without text metadata.
        assert!(doc.layers[0].text_data.is_none());
        let group = Layer::new_group(LayerId(50), "Folder", vec![]);
        assert!(group.text_data.is_none());

        // Text metadata survives clone and lives alongside the raster tiles.
        let spec = TextBoxSpec {
            text: "Editable\nLayer".to_string(),
            origin_px: [12.0, 34.0],
            font_size_px: 48.0,
            font_asset_id: Some(0xDEAD_BEEF),
            ..Default::default()
        };
        let layer_id = doc.active_layer;
        doc.find_layer_mut(layer_id).unwrap().text_data = Some(spec.clone());
        let cloned = doc.clone();
        assert_eq!(cloned.find_layer(layer_id).unwrap().text_data, Some(spec));
        // The rasterized tiles are untouched by the metadata.
        assert!(matches!(
            cloned.find_layer(layer_id).unwrap().kind,
            LayerKind::Raster(_)
        ));
    }

    #[test]
    fn layer_drag_reorder_grouping_and_nested_delete_work() {
        let mut doc = Document::new(4, 4).unwrap();
        let l1 = doc.active_layer;
        let l2 = doc.add_raster_layer("Lineart");
        let l3 = doc.add_raster_layer("Shading");
        assert_eq!(
            doc.layers.iter().map(|l| l.id).collect::<Vec<_>>(),
            vec![l1, l2, l3]
        );

        // Move Shading (l3) below Base (l1).
        assert!(doc.move_layer_relative(l3, l1, false));
        assert_eq!(
            doc.layers.iter().map(|l| l.id).collect::<Vec<_>>(),
            vec![l3, l1, l2]
        );

        // Drop Lineart (l2) ON TOP of Base (l1) -> wraps into a Group [l1, l2].
        assert!(doc.group_layers(l2, l1));
        assert_eq!(doc.layers.len(), 2);
        let grp_id = doc.layers[1].id;
        assert!(doc.layer_contains(grp_id, l1));
        assert!(doc.layer_contains(grp_id, l2));
        // Grouping a group inside its own child must be rejected safely.
        assert!(!doc.group_layers(grp_id, l1));
        assert!(!doc.move_layer_relative(grp_id, l2, true));

        // Drop Shading (l3) onto the Group -> moves inside Group children.
        assert!(doc.group_layers(l3, grp_id));
        assert_eq!(doc.layers.len(), 1);
        assert!(doc.layer_contains(grp_id, l3));

        // Removing a child inside the sole top-level Group must succeed.
        assert!(doc.remove_layer(l2).is_ok());
        assert!(!doc.layer_contains(grp_id, l2));
        // Removing the sole top-level Group itself must still be rejected.
        assert!(matches!(
            doc.remove_layer(grp_id),
            Err(LayerError::CannotRemoveLastLayer)
        ));
    }

    #[test]
    fn layer_outline_and_meta_snapshot_round_trip_without_cloning_tiles() {
        let mut doc = Document::new(4, 4).unwrap();
        let l1 = doc.active_layer;
        if let Some(LayerKind::Raster(grid)) = doc.find_layer_mut(l1).map(|l| &mut l.kind) {
            grid.set_pixel(1, 1, [0.9, 0.2, 0.1, 1.0]);
        }
        let l2 = doc.add_raster_layer("Top");
        let before_outline = doc.outline();
        let before_l1 = doc.find_layer(l1).unwrap().meta_snapshot();

        assert!(doc.group_layers(l2, l1));
        assert_eq!(doc.layers.len(), 1);
        assert!(doc.apply_outline(&before_outline));
        assert_eq!(doc.layers.len(), 2);
        assert_eq!(doc.layers[0].id, l1);
        assert_eq!(doc.layers[1].id, l2);
        if let LayerKind::Raster(grid) = &doc.layers[0].kind {
            assert_eq!(
                grid.get_tile(paint_core::TileCoord { x: 0, y: 0 })
                    .unwrap()
                    .get_pixel(1, 1)
                    .unwrap(),
                [0.9, 0.2, 0.1, 1.0]
            );
        }

        // Removing and re-inserting at recorded parent/index restores exact layer.
        let loc = doc.layer_parent_and_index(l2).unwrap();
        let removed = doc.remove_layer(l2).unwrap();
        assert!(doc.insert_layer_at(loc.0, loc.1, removed));
        assert_eq!(doc.layers.len(), 2);
        doc.find_layer_mut(l1)
            .unwrap()
            .apply_meta_snapshot(&before_l1);
    }

    #[test]
    fn bottom_clipping_layer_acts_as_base_and_adjustment_opacity_blends() {
        let mut doc = Document::new(2, 2).unwrap();
        let l1 = doc.active_layer;
        if let Some(layer) = doc.find_layer_mut(l1) {
            layer.clipping_mask = true;
            if let LayerKind::Raster(grid) = &mut layer.kind {
                grid.set_pixel(0, 0, [0.4, 0.4, 0.4, 1.0]);
            }
        }
        let adj_id = doc.add_adjustment_layer(
            "Half Desat",
            ValueCorrection::BrightnessContrast {
                brightness: 0.4,
                contrast: 0.0,
            },
        );
        if let Some(adj) = doc.find_layer_mut(adj_id) {
            adj.opacity = 0.5;
        }
        let flat = doc.flatten_rgba();
        assert!(flat[0][3] > 0.99);
        assert!((flat[0][0] - 0.6).abs() < 1e-4, "got {:?}", flat[0]);
    }

    #[test]
    fn merge_layer_down_composites_blend_mode_and_opacity_accurately() {
        let mut doc = Document::new(4, 4).unwrap();
        let l1 = doc.active_layer;
        if let Some(Layer {
            kind: LayerKind::Raster(grid),
            ..
        }) = doc.find_layer_mut(l1)
        {
            grid.set_pixel(1, 1, [0.8, 0.8, 0.8, 1.0]);
        }
        let l2 = doc.add_raster_layer("Shadow");
        if let Some(layer) = doc.find_layer_mut(l2) {
            layer.blend_mode = BlendMode::Multiply;
            layer.opacity = 0.5;
            if let LayerKind::Raster(grid) = &mut layer.kind {
                grid.set_pixel(1, 1, [0.5, 0.25, 0.25, 1.0]);
            }
        }
        let expected = doc.flatten_rgba();
        let outcome = doc.merge_layer_down(l2).unwrap();
        assert_eq!(doc.layers.len(), 1);
        assert_eq!(doc.active_layer, outcome.merged_id);
        assert_eq!(outcome.removed.len(), 2);
        let after = doc.flatten_rgba();
        assert_eq!(expected.len(), after.len());
        for (a, b) in expected.iter().zip(after.iter()) {
            for c in 0..4 {
                assert!((a[c] - b[c]).abs() < 1e-4, "pixel mismatch {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn merge_layer_down_rejects_bottom_layer() {
        let mut doc = Document::new(4, 4).unwrap();
        let bottom = doc.active_layer;
        assert!(matches!(
            doc.merge_layer_down(bottom),
            Err(LayerError::CannotMerge(_))
        ));
    }

    #[test]
    fn merge_group_flattens_nested_children_preserving_visibility() {
        let mut doc = Document::new(4, 4).unwrap();
        let base = doc.active_layer;
        if let Some(Layer {
            kind: LayerKind::Raster(g),
            ..
        }) = doc.find_layer_mut(base)
        {
            g.set_pixel(0, 0, [1.0, 0.0, 0.0, 1.0]);
        }
        let mut child_a = Layer::new_raster(doc.alloc_id(), "A");
        if let LayerKind::Raster(g) = &mut child_a.kind {
            g.set_pixel(2, 2, [0.0, 1.0, 0.0, 1.0]);
        }
        let mut child_b = Layer::new_raster(doc.alloc_id(), "B");
        child_b.opacity = 0.5;
        if let LayerKind::Raster(g) = &mut child_b.kind {
            g.set_pixel(2, 2, [0.0, 0.0, 1.0, 1.0]);
        }
        let gid = doc.add_group("HiddenGrp", vec![child_a, child_b]);
        doc.find_layer_mut(gid).unwrap().visible = false;

        let outcome = doc.merge_group(gid).unwrap();
        assert_eq!(outcome.removed.len(), 1);
        let merged = doc.find_layer(outcome.merged_id).unwrap();
        assert!(!merged.visible, "hidden group visibility must be preserved");
        assert!(matches!(merged.kind, LayerKind::Raster(_)));
        if let LayerKind::Raster(g) = &merged.kind {
            let px = g
                .get_tile(paint_core::TileCoord { x: 0, y: 0 })
                .unwrap()
                .get_pixel(2, 2)
                .unwrap();
            assert!(px[3] > 0.99, "hidden group children must still merge");
            assert!(px[2] > 0.4 && px[1] > 0.4);
        }
    }

    #[test]
    fn merge_layer_down_preserves_lower_blend_opacity_and_hidden_pixels() {
        let mut doc = Document::new(4, 4).unwrap();
        let base = doc.active_layer;
        if let Some(layer) = doc.find_layer_mut(base) {
            layer.blend_mode = BlendMode::Multiply;
            layer.opacity = 0.6;
            layer.visible = false;
            if let LayerKind::Raster(g) = &mut layer.kind {
                g.set_pixel(1, 1, [0.5, 0.2, 0.8, 1.0]);
            }
        }
        let upper = doc.add_raster_layer("Upper");
        if let Some(layer) = doc.find_layer_mut(upper)
            && let LayerKind::Raster(g) = &mut layer.kind
        {
            g.set_pixel(2, 2, [0.2, 0.9, 0.3, 1.0]);
        }

        let outcome = doc.merge_layer_down(upper).unwrap();
        let merged = doc.find_layer(outcome.merged_id).unwrap();
        assert_eq!(merged.blend_mode, BlendMode::Multiply);
        assert!((merged.opacity - 0.6).abs() < 1e-6);
        assert!(merged.visible);
        if let LayerKind::Raster(g) = &merged.kind {
            let p_low = g
                .get_tile(paint_core::TileCoord { x: 0, y: 0 })
                .unwrap()
                .get_pixel(1, 1)
                .unwrap();
            let p_up = g
                .get_tile(paint_core::TileCoord { x: 0, y: 0 })
                .unwrap()
                .get_pixel(2, 2)
                .unwrap();
            assert!(p_low[3] > 0.99, "hidden lower pixel was erased: {p_low:?}");
            assert!(p_up[3] > 0.99, "upper pixel missing: {p_up:?}");
        }
    }

    #[test]
    fn merge_layer_down_rejects_adjustment_lower_layer() {
        let mut doc = Document::new(4, 4).unwrap();
        let _adj = doc.add_adjustment_layer(
            "Adj",
            ValueCorrection::BrightnessContrast {
                brightness: 0.2,
                contrast: 0.0,
            },
        );
        let top = doc.add_raster_layer("Top");
        assert!(matches!(
            doc.merge_layer_down(top),
            Err(LayerError::CannotMerge(_))
        ));
    }

    #[test]
    fn merge_group_preserves_blend_mode_and_opacity() {
        let mut doc = Document::new(4, 4).unwrap();
        let mut child = Layer::new_raster(doc.alloc_id(), "Shadow");
        if let LayerKind::Raster(g) = &mut child.kind {
            g.set_pixel(1, 1, [0.4, 0.5, 0.6, 1.0]);
        }
        let gid = doc.add_group("ShadowGrp", vec![child]);
        if let Some(layer) = doc.find_layer_mut(gid) {
            layer.blend_mode = BlendMode::Multiply;
            layer.opacity = 0.45;
        }
        let outcome = doc.merge_group(gid).unwrap();
        let merged = doc.find_layer(outcome.merged_id).unwrap();
        assert_eq!(merged.blend_mode, BlendMode::Multiply);
        assert!((merged.opacity - 0.45).abs() < 1e-6);
    }
}
