//! Pure-Rust painting tools and tile-level undo/redo history engine:
//! Brush, Eraser, Smudge, Blur, Liquify, Lasso Fill, Eyedropper, and Bucket Fill.

pub mod history;
pub mod selection;
pub mod session;
pub mod tools;
pub mod transform;

pub use history::{HistoryBuilder, HistoryEntry, HistoryStack, TilePatch};
pub use selection::{SelectShape, SelectionMask, SelectionOp, SelectionOptions};
pub use session::{ToolCommit, ToolSession};
pub use tools::{
    BucketFillPlan, LiquifyMode, SmudgeMixMode, ToolKind, ToolParams, apply_blur_dab,
    apply_bucket_fill, apply_eraser_dab, apply_lasso_fill, apply_liquify_dab, apply_smudge_dab,
    execute_bucket_fill, pick_color, plan_bucket_fill, tiles_in_radius,
};
pub use transform::{
    CanvasClipboard, FloatingTransform, TransformParams, copy_selected_pixels, cut_selected_pixels,
};
