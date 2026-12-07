//! Layer hierarchy, clipping masks, alpha lock, value-check overlay,
//! and document compositing.

use paint_core::TileGrid;
use paint_pigment::LinearRgba;

use crate::adjustments::{ValueCorrection, apply_correction};
use crate::blend::{BlendMode, blend_pixel};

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
    pub kind: LayerKind,
}

impl Layer {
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
        let first = Layer::new_raster(LayerId(1), "Layer 1");
        Ok(Self {
            width,
            height,
            layers: vec![first],
            active_layer: LayerId(1),
            value_check_overlay: false,
            next_id: 2,
        })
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
        self.layers.push(Layer::new_adjustment(id, name, correction));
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

    /// Removes a top-level layer by ID (refuses to delete the final layer).
    ///
    /// # Errors
    ///
    /// Returns [`LayerError::CannotRemoveLastLayer`] or [`LayerError::NotFound`].
    pub fn remove_layer(&mut self, id: LayerId) -> Result<Layer, LayerError> {
        if self.layers.len() <= 1 {
            return Err(LayerError::CannotRemoveLastLayer);
        }
        let pos = self
            .layers
            .iter()
            .position(|l| l.id == id)
            .ok_or(LayerError::NotFound(id))?;
        let removed = self.layers.remove(pos);
        if self.active_layer == id {
            let fallback = pos.min(self.layers.len() - 1);
            self.active_layer = self.layers[fallback].id;
        }
        Ok(removed)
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
                let mut layer_buf = render_layer_buffer(base, width, height);
                // Apply clipped layers using base alpha as mask.
                for clipped in &layers[(i + 1)..clip_end] {
                    if !clipped.visible {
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
                            let clip_buf = render_layer_buffer(clipped, width, height);
                            for idx in 0..pixel_count {
                                let base_a = layer_buf[idx][3];
                                if base_a > 0.0 && clip_buf[idx][3] > 0.0 {
                                    let blended = blend_pixel(
                                        layer_buf[idx],
                                        clip_buf[idx],
                                        clipped.blend_mode,
                                        clipped.opacity,
                                    );
                                    // Clipping mask preserves base alpha.
                                    layer_buf[idx] =
                                        [blended[0], blended[1], blended[2], base_a];
                                }
                            }
                        }
                    }
                }

                for idx in 0..pixel_count {
                    target[idx] = blend_pixel(
                        target[idx],
                        layer_buf[idx],
                        base.blend_mode,
                        base.opacity,
                    );
                }
            }
        }

        i = clip_end;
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
}
