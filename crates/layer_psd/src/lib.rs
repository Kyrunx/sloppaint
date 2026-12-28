//! Document layer stack, blend modes, value/color correction adjustments,
//! and pure-Rust `.psd` import/export.

pub mod adjustments;
pub mod blend;
pub mod document;
pub mod psd;
pub mod text_spec;

pub use adjustments::{ValueCorrection, apply_correction, apply_correction_to_grid};
pub use blend::{BlendMode, blend_clipped_pixel, blend_pixel};
pub use document::{
    Document, Layer, LayerError, LayerId, LayerKind, LayerMetaSnapshot, LayerOutlineKind,
    LayerOutlineNode, MergeOutcome, mark_layer_subtree_dirty,
};
pub use paint_core::CanvasBackground;
pub use psd::{PsdError, export_psd, import_psd};
pub use text_spec::{TextAlign, TextBoxSpec};
