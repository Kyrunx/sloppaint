//! Interactive text-editing session state (pure CPU; the renderer owns GPU
//! tile synchronization and undo history).
//!
//! An [`ActiveTextSession`] accumulates the text buffer, caret position, and
//! [`TextBoxSpec`] while the user types. Every change re-lays the text out,
//! rewinds every tile the session has touched back to its pristine
//! pre-session state, and re-rasterizes the preview — so live preview pixels
//! never accumulate (source-over ink stacking on stale previews). The
//! [`HistoryBuilder`] snapshots the original tiles on first touch, so the
//! whole session collapses into a single undo entry when finalized with
//! [`ActiveTextSession::finish`].

use std::collections::HashMap;

use layer_psd::LayerId;
use paint_core::{CanvasTile, TileCoord, TileGrid};
use tools_engine::{HistoryBuilder, TextAlign, TextBoxSpec, TextRasterizer};

/// Live text editing session targeting one raster layer.
pub struct ActiveTextSession {
    layer_id: LayerId,
    rasterizer: TextRasterizer,
    font_asset_id: Option<u64>,
    spec: TextBoxSpec,
    caret: usize,
    builder: HistoryBuilder,
    /// Pristine tile state for every tile this session touched
    /// (`None` = the tile did not exist before the session).
    originals: HashMap<TileCoord, Option<CanvasTile>>,
    caret_rect: [f32; 3],
    box_bbox: [f32; 4],
    has_pixels: bool,
}

impl ActiveTextSession {
    /// Creates a session for `spec` on `layer_id`, recording pre-edit
    /// snapshots into `builder` as the preview evolves.
    #[must_use]
    pub fn new(
        rasterizer: TextRasterizer,
        font_asset_id: Option<u64>,
        layer_id: LayerId,
        spec: TextBoxSpec,
        builder: HistoryBuilder,
    ) -> Self {
        let layout = rasterizer.layout(&spec);
        let caret_rect = layout.caret_positions.first().copied().unwrap_or([
            spec.origin_px[0],
            spec.origin_px[1],
            spec.origin_px[1],
        ]);
        Self {
            layer_id,
            rasterizer,
            font_asset_id,
            caret: 0,
            spec,
            builder,
            originals: HashMap::new(),
            caret_rect,
            box_bbox: layout.box_bbox,
            has_pixels: false,
        }
    }

    /// The raster layer this session edits.
    #[must_use]
    pub fn layer_id(&self) -> LayerId {
        self.layer_id
    }

    /// The live text-box spec (buffer, origin, layout options, color, font).
    #[must_use]
    pub fn spec(&self) -> &TextBoxSpec {
        &self.spec
    }

    /// Content hash of the project font this session uses (`None` = bundled
    /// fallback font).
    #[must_use]
    pub fn font_asset_id(&self) -> Option<u64> {
        self.font_asset_id
    }

    /// Full font name of the active rasterizer, if the font carries one.
    #[must_use]
    pub fn font_name(&self) -> Option<&str> {
        self.rasterizer.font_name()
    }

    /// The current text buffer.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.spec.text
    }

    /// Caret position as a character index into [`Self::text`].
    #[must_use]
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// Caret rectangle `(x, y_top, y_bottom)` in canvas pixels.
    #[must_use]
    pub fn caret_rect(&self) -> [f32; 3] {
        self.caret_rect
    }

    /// Advance-based laid-out region `(min_x, min_y, max_x, max_y)` in canvas
    /// pixels — the text-box outline for overlays.
    #[must_use]
    pub fn box_bbox(&self) -> [f32; 4] {
        self.box_bbox
    }

    /// `true` when the buffer holds no visible (non-whitespace) text.
    #[must_use]
    pub fn is_empty_text(&self) -> bool {
        self.spec.text.trim().is_empty()
    }

    /// Swaps the font (and its project asset id) used for layout/rasterizing.
    pub fn set_font(&mut self, rasterizer: TextRasterizer, font_asset_id: Option<u64>) {
        self.rasterizer = rasterizer;
        self.font_asset_id = font_asset_id;
    }

    /// Inserts `text` at the caret (normalizing `\r\n`/`\r` to `\n`), then
    /// re-renders the preview and returns the tiles to re-composite.
    pub fn insert_str(&mut self, grid: &mut TileGrid, text: &str) -> Vec<TileCoord> {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let byte_idx = self.byte_index_at(self.caret);
        self.spec.text.insert_str(byte_idx, &normalized);
        self.caret += normalized.chars().count();
        self.refresh_preview(grid)
    }

    /// Deletes the character before the caret; returns the tiles to
    /// re-composite (empty when the caret sits at the buffer start).
    pub fn backspace(&mut self, grid: &mut TileGrid) -> Vec<TileCoord> {
        if self.caret == 0 {
            return Vec::new();
        }
        let byte_idx = self.byte_index_at(self.caret);
        let prev_boundary = self.spec.text[..byte_idx]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0);
        self.spec.text.replace_range(prev_boundary..byte_idx, "");
        self.caret -= 1;
        self.refresh_preview(grid)
    }

    /// Deletes the character at the caret; returns the tiles to re-composite
    /// (empty at the buffer end).
    pub fn delete_forward(&mut self, grid: &mut TileGrid) -> Vec<TileCoord> {
        let byte_idx = self.byte_index_at(self.caret);
        let removed = self.spec.text[byte_idx..].chars().next();
        let Some(ch) = removed else {
            return Vec::new();
        };
        self.spec
            .text
            .replace_range(byte_idx..byte_idx + ch.len_utf8(), "");
        self.refresh_preview(grid)
    }

    /// Moves the caret by `delta` characters (clamped to the buffer); returns
    /// `true` when the caret actually moved. No pixels change.
    pub fn move_caret(&mut self, delta: isize) -> bool {
        let count = self.spec.text.chars().count() as isize;
        let next = (self.caret as isize + delta).clamp(0, count) as usize;
        let changed = next != self.caret;
        self.caret = next;
        if changed {
            self.recompute_caret_rect();
        }
        changed
    }

    /// Moves the caret to the buffer start; returns `true` when it moved.
    pub fn caret_home(&mut self) -> bool {
        self.set_caret(0)
    }

    /// Moves the caret to the buffer end; returns `true` when it moved.
    pub fn caret_end(&mut self) -> bool {
        let count = self.spec.text.chars().count();
        self.set_caret(count)
    }

    /// Changes the font size (px per em) and re-renders the preview.
    pub fn set_font_size(&mut self, grid: &mut TileGrid, size_px: f32) -> Vec<TileCoord> {
        self.spec.font_size_px = size_px;
        self.refresh_preview(grid)
    }

    /// Changes the line-height multiplier and re-renders the preview.
    pub fn set_line_height(&mut self, grid: &mut TileGrid, line_height: f32) -> Vec<TileCoord> {
        self.spec.line_height = line_height;
        self.refresh_preview(grid)
    }

    /// Changes the letter spacing (px) and re-renders the preview.
    pub fn set_letter_spacing(
        &mut self,
        grid: &mut TileGrid,
        letter_spacing_px: f32,
    ) -> Vec<TileCoord> {
        self.spec.letter_spacing_px = letter_spacing_px;
        self.refresh_preview(grid)
    }

    /// Changes the horizontal alignment and re-renders the preview.
    pub fn set_align(&mut self, grid: &mut TileGrid, align: TextAlign) -> Vec<TileCoord> {
        self.spec.align = align;
        self.refresh_preview(grid)
    }

    /// Enables/disables word wrap at `width_px` and re-renders the preview.
    pub fn set_wrap(
        &mut self,
        grid: &mut TileGrid,
        enabled: bool,
        width_px: f32,
    ) -> Vec<TileCoord> {
        self.spec.max_width_px = if enabled { Some(width_px) } else { None };
        self.refresh_preview(grid)
    }

    /// Rewinds every tile this session touched to its pristine state and
    /// re-rasterizes the current spec cleanly; returns the tiles whose pixels
    /// changed (the set to re-composite on the GPU).
    pub fn refresh_preview(&mut self, grid: &mut TileGrid) -> Vec<TileCoord> {
        let layout = self.rasterizer.layout(&self.spec);
        // First touch wins: the undo entry keeps the pre-session pixels even
        // when later edits widen the affected area.
        for coord in layout.affected_tiles() {
            self.originals
                .entry(coord)
                .or_insert_with(|| grid.get_tile(coord).cloned());
        }
        self.restore_tiles(grid);
        let caret = layout
            .caret_positions
            .get(
                self.caret
                    .min(layout.caret_positions.len().saturating_sub(1)),
            )
            .copied();
        if let Some(caret) = caret {
            self.caret_rect = caret;
        }
        self.box_bbox = layout.box_bbox;
        let commit = self
            .rasterizer
            .rasterize(grid, &self.spec, &mut self.builder);
        self.has_pixels = !commit.touched_tiles.is_empty();
        commit.touched_tiles
    }

    /// Rewinds every tile this session touched to its pristine state and
    /// returns the affected tile coordinates (for GPU re-composite).
    pub fn restore_preview(&mut self, grid: &mut TileGrid) -> Vec<TileCoord> {
        let coords: Vec<TileCoord> = self.originals.keys().copied().collect();
        self.restore_tiles(grid);
        coords
    }

    /// Finalizes the undo entry for this session. Returns `None` when nothing
    /// visible was ever rasterized (empty/whitespace text or invisible
    /// glyphs), so callers can discard the session without pushing an empty
    /// history entry.
    pub fn finish(self, grid: &TileGrid) -> Option<tools_engine::HistoryEntry> {
        if !self.has_pixels || self.is_empty_text() {
            return None;
        }
        Some(self.builder.finish(grid))
    }

    fn restore_tiles(&mut self, grid: &mut TileGrid) {
        for (coord, tile) in &self.originals {
            match tile {
                Some(tile) => {
                    grid.insert_tile(*coord, tile.clone());
                }
                None => {
                    grid.remove_tile(*coord);
                }
            }
        }
    }

    fn set_caret(&mut self, next: usize) -> bool {
        let changed = next != self.caret;
        self.caret = next;
        if changed {
            self.recompute_caret_rect();
        }
        changed
    }

    fn recompute_caret_rect(&mut self) {
        let layout = self.rasterizer.layout(&self.spec);
        if let Some(caret) = layout.caret_positions.get(
            self.caret
                .min(layout.caret_positions.len().saturating_sub(1)),
        ) {
            self.caret_rect = *caret;
        }
        self.box_bbox = layout.box_bbox;
    }

    fn byte_index_at(&self, char_index: usize) -> usize {
        self.spec
            .text
            .char_indices()
            .nth(char_index)
            .map(|(i, _)| i)
            .unwrap_or(self.spec.text.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_session(layer_id: LayerId) -> ActiveTextSession {
        let rasterizer = TextRasterizer::from_font_bytes(include_bytes!("fonts/DejaVuSans.ttf"))
            .expect("bundled font must parse");
        let spec = TextBoxSpec {
            origin_px: [40.0, 40.0],
            font_size_px: 32.0,
            color: [1.0, 0.0, 0.0, 1.0],
            ..Default::default()
        };
        ActiveTextSession::new(
            rasterizer,
            None,
            layer_id,
            spec,
            HistoryBuilder::new("Text", layer_id.0),
        )
    }

    #[test]
    fn insert_backspace_and_caret_move_update_buffer_and_pixels() {
        let mut grid = TileGrid::new();
        let mut session = test_session(LayerId(1));

        let touched = session.insert_str(&mut grid, "Hello");
        assert!(!touched.is_empty());
        assert_eq!(session.text(), "Hello");
        assert_eq!(session.caret(), 5);
        assert!(session.box_bbox()[2] > session.box_bbox()[0]);

        let touched = session.backspace(&mut grid);
        assert!(!touched.is_empty());
        assert_eq!(session.text(), "Hell");
        assert_eq!(session.caret(), 4);

        // Move to the start, delete forward twice, then back to the end.
        assert!(session.caret_home());
        assert_eq!(session.caret(), 0);
        session.delete_forward(&mut grid);
        session.delete_forward(&mut grid);
        assert_eq!(session.text(), "ll");
        assert!(session.caret_end());
        session.insert_str(&mut grid, "o");
        assert_eq!(session.text(), "llo");

        // Backspace at the buffer start is a no-op.
        session.caret_home();
        let touched = session.backspace(&mut grid);
        assert!(touched.is_empty());
        assert_eq!(session.text(), "llo");
    }

    #[test]
    fn cancel_restores_exact_pre_session_pixels() {
        let mut grid = TileGrid::new();
        // Base pixel in a different tile than the text (TILE_SIZE = 256).
        grid.set_pixel(300, 300, [0.2, 0.9, 0.3, 1.0]);
        let tile_count = grid.tiles().len();

        let mut session = test_session(LayerId(1));
        session.insert_str(&mut grid, "AgQy");
        assert_ne!(
            grid.tiles().len(),
            tile_count,
            "preview must allocate tiles"
        );

        let restored = session.restore_preview(&mut grid);
        assert!(!restored.is_empty());
        assert_eq!(grid.tiles().len(), tile_count);
        let (coord, lx, ly) = TileGrid::canvas_to_tile(300, 300);
        let tile = grid.get_tile(coord).expect("original tile back");
        let px = tile.get_pixel(lx, ly).unwrap();
        assert_eq!(px, [0.2, 0.9, 0.3, 1.0]);
    }

    #[test]
    fn finish_returns_entry_for_text_and_none_for_empty() {
        let mut grid = TileGrid::new();
        let mut session = test_session(LayerId(1));
        session.insert_str(&mut grid, "Hi");
        let entry = session.finish(&grid);
        let entry = entry.expect("visible text must finalize an undo entry");
        assert_eq!(entry.label, "Text");
        assert_eq!(entry.layer_id, 1);
        assert!(!entry.patches.is_empty());
        // Every patch recorded the pre-session state (tile absent).
        assert!(entry.patches.iter().all(|patch| patch.before.is_none()));

        let mut whitespace = test_session(LayerId(1));
        whitespace.insert_str(&mut grid, "   ");
        assert!(
            whitespace.finish(&grid).is_none(),
            "whitespace must not commit"
        );

        let truly_empty = test_session(LayerId(1));
        assert!(truly_empty.finish(&grid).is_none());
    }

    #[test]
    fn spec_changes_relayout_preview_and_keep_pixels_clean() {
        let mut grid = TileGrid::new();
        let mut session = test_session(LayerId(1));
        session.insert_str(&mut grid, "Wrap test line");

        let narrow = session.set_wrap(&mut grid, true, 90.0);
        assert!(!narrow.is_empty());
        let wide_bbox = session.box_bbox();
        assert!(
            wide_bbox[3] - wide_bbox[1] > 40.0,
            "wrapped text grows taller"
        );

        // Switching wrap off re-flows onto one line and leaves no residue.
        let unwrapped = session.set_wrap(&mut grid, false, 90.0);
        assert!(!unwrapped.is_empty());
        let flat_bbox = session.box_bbox();
        assert!(flat_bbox[3] - flat_bbox[1] < wide_bbox[3] - wide_bbox[1]);

        // Alignment Right shifts the caret/box inside the wrap width.
        session.set_wrap(&mut grid, true, 300.0);
        let left_caret = session.caret_rect()[0];
        session.set_align(&mut grid, TextAlign::Right);
        let right_caret = session.caret_rect()[0];
        assert!(right_caret > left_caret);

        // Font size changes ink extents: 12 px single-line text is much
        // shorter than the 32 px wrapped box.
        let small = session.set_font_size(&mut grid, 12.0);
        assert!(!small.is_empty());
        assert!(session.box_bbox()[3] - session.box_bbox()[1] < 30.0);
    }

    #[test]
    fn font_swap_relayouts_with_new_rasterizer() {
        let mut grid = TileGrid::new();
        let mut session = test_session(LayerId(1));
        session.insert_str(&mut grid, "AB");
        let before = session.box_bbox();

        let other = TextRasterizer::from_font_bytes(include_bytes!("fonts/DejaVuSans.ttf"))
            .expect("bundled font must parse");
        session.set_font(other, Some(1234));
        let touched = session.set_letter_spacing(&mut grid, 20.0);
        assert!(!touched.is_empty());
        assert_eq!(session.font_asset_id(), Some(1234));
        assert!(session.box_bbox()[2] - session.box_bbox()[0] > before[2] - before[0]);
    }

    #[test]
    fn restore_of_pristine_clean_tile_marks_tile_dirty_for_gpu_upload() {
        let mut grid = TileGrid::new();
        grid.set_pixel(45, 45, [0.1, 0.4, 0.8, 1.0]);
        let coord = TileCoord { x: 0, y: 0 };
        grid.get_tile_mut(coord)
            .expect("tile must exist")
            .mark_clean();
        assert!(!grid.get_tile(coord).unwrap().is_dirty());

        let mut session = test_session(LayerId(1));
        let touched = session.insert_str(&mut grid, "Text");
        assert!(touched.contains(&coord));

        let restored = session.restore_preview(&mut grid);
        assert!(restored.contains(&coord));
        let tile = grid.get_tile(coord).expect("restored tile must exist");
        assert!(
            tile.is_dirty(),
            "restored clean tile must be dirty so GpuTileCache re-uploads it"
        );
        assert_eq!(tile.get_pixel(45, 45).unwrap(), [0.1, 0.4, 0.8, 1.0]);
    }
}
