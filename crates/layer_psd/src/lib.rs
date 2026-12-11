//! Document layer stack, blend modes, value/color correction adjustments,
//! and pure-Rust `.psd` import/export.

pub mod adjustments;
pub mod blend;
pub mod document;
pub mod psd;

pub use adjustments::{ValueCorrection, apply_correction, apply_correction_to_grid};
pub use blend::{BlendMode, blend_pixel};
pub use document::{Document, Layer, LayerError, LayerId, LayerKind};
pub use paint_core::CanvasBackground;
pub use psd::{PsdError, export_psd, import_psd};
