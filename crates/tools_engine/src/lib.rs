//! Pure-Rust painting tools and tile-level undo/redo history engine:
//! Brush, Eraser, Smudge, Blur, Liquify, Lasso Fill, Eyedropper, Bucket Fill,
//! and the pure-Rust Text rasterizer ([`text`]).

pub mod history;
pub mod selection;
pub mod session;
pub mod text;
pub mod tools;
pub mod transform;

pub use history::{
    DEFAULT_HISTORY_MAX_BYTES, GridResolver, HistoryBuilder, HistoryDispatch, HistoryEntry,
    HistoryStack, TilePatch,
};
pub use selection::{SelectShape, SelectionMask, SelectionOp, SelectionOptions};
pub use session::{ToolCommit, ToolSession};
pub use text::{
    LineInfo, PlacedGlyph, TextAlign, TextBoxSpec, TextCommit, TextLayout, TextRasterizer,
    ToolsError,
};
pub use tools::{
    BucketFillPlan, LiquifyMode, SmudgeMixMode, ToolKind, ToolParams, apply_blur_dab,
    apply_bucket_fill, apply_eraser_dab, apply_lasso_fill, apply_liquify_dab, apply_smudge_dab,
    execute_bucket_fill, pick_color, plan_bucket_fill, tiles_in_radius,
};
pub use transform::{
    CanvasClipboard, FloatingTransform, TransformParams, copy_selected_pixels, cut_selected_pixels,
};
