//! Pure-Rust text layout and glyph rasterization for the Text tool.
//!
//! [`TextRasterizer`] wraps a parsed [`fontdue::Font`] (TrueType/OpenType with
//! zero OS font-API dependencies — identical output on Linux, Windows, macOS,
//! Android, and iOS) and turns a [`TextBoxSpec`] into anti-aliased glyph
//! coverage composited onto a [`TileGrid`] with straight-alpha source-over
//! blending that matches the GPU layer composite path.
//!
//! Layout happens in-crate (hard newlines, optional word wrap, kerning, letter
//! spacing, and left/center/right alignment) so the exact ink bounding box and
//! affected tiles are known *before* the `TileGrid` is mutated — callers can
//! snapshot those tiles into the undo history first, including tiles that do
//! not exist yet.

use std::collections::{HashMap, HashSet};

use paint_core::{TileCoord, TileGrid};
use serde::{Deserialize, Serialize};

use crate::history::HistoryBuilder;
use crate::tools::tiles_in_rect;

/// Errors produced by font parsing and text rasterization.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolsError {
    /// Font bytes could not be parsed as TrueType/OpenType data.
    #[error("invalid or corrupt font data: {0}")]
    InvalidFont(String),
    /// A text specification contains a value that cannot be laid out.
    #[error("invalid text specification: {0}")]
    InvalidSpec(String),
}

/// Horizontal alignment of a text box relative to its wrap width.
///
/// Alignment only has an effect when [`TextBoxSpec::max_width_px`] is `Some`;
/// without a wrap width, text is laid out from the origin left-aligned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextAlign {
    /// Lines start at the text-box origin.
    #[default]
    Left,
    /// Lines are centered inside the wrap width.
    Center,
    /// Lines are right-aligned against the wrap width's right edge.
    Right,
}

/// Editable description of a rendered text layer.
///
/// The rasterized pixels live in the layer's [`TileGrid`]; this spec keeps the
/// text re-editable and is persisted alongside the tiles in `.slop` v2
/// projects. `font_asset_id` references deduplicated font bytes in the project
/// asset table; `None` selects the application's bundled fallback font.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextBoxSpec {
    /// Editable text content. `\n` (and `\r\n`) start a new line.
    pub text: String,
    /// Canvas top-left anchor of the text box, in pixels.
    pub origin_px: [f32; 2],
    /// Optional word-wrap width in pixels; lines longer than this wrap.
    pub max_width_px: Option<f32>,
    /// Font size in pixels per em. Defaults to `32.0`; clamped to `4.0..=512.0` at layout time.
    pub font_size_px: f32,
    /// Line height as a multiplier of the font's natural line size. Defaults to `1.2`.
    pub line_height: f32,
    /// Extra spacing added between glyphs, in pixels. Defaults to `0.0`.
    pub letter_spacing_px: f32,
    /// Horizontal alignment relative to [`Self::max_width_px`].
    pub align: TextAlign,
    /// Straight (non-premultiplied) linear-RGBA text color.
    pub color: [f32; 4],
    /// Content hash of the project's deduplicated font bytes (`None` = bundled fallback).
    pub font_asset_id: Option<u64>,
}

impl Default for TextBoxSpec {
    fn default() -> Self {
        Self {
            text: String::new(),
            origin_px: [0.0, 0.0],
            max_width_px: None,
            font_size_px: 32.0,
            line_height: 1.2,
            letter_spacing_px: 0.0,
            align: TextAlign::default(),
            color: [0.0, 0.0, 0.0, 1.0],
            font_asset_id: None,
        }
    }
}

impl TextBoxSpec {
    /// Returns a copy with every field replaced by a layout-safe value:
    /// non-finite numbers fall back to defaults, `font_size_px` is clamped to
    /// `4.0..=512.0`, `line_height` to `0.1..=4.0`, `letter_spacing_px` to
    /// `±font_size_px`, color channels to `0.0..=1.0`, and a non-positive or
    /// non-finite wrap width becomes `None` (no wrapping).
    #[must_use]
    pub fn sanitized(&self) -> TextBoxSpec {
        let mut out = self.clone();
        out.font_size_px = finite_or(out.font_size_px, 32.0).clamp(4.0, 512.0);
        out.line_height = finite_or(out.line_height, 1.2).clamp(0.1, 4.0);
        out.letter_spacing_px =
            finite_or(out.letter_spacing_px, 0.0).clamp(-out.font_size_px, out.font_size_px);
        for channel in &mut out.color {
            *channel = finite_or(*channel, 0.0).clamp(0.0, 1.0);
        }
        for coord in &mut out.origin_px {
            *coord = finite_or(*coord, 0.0);
        }
        out.max_width_px = out
            .max_width_px
            .filter(|w| finite_or(*w, 0.0) > 0.0)
            .map(|w| finite_or(w, 1.0));
        out
    }
}

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// A glyph positioned on the canvas and ready for rasterization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedGlyph {
    /// Font glyph index (fontdue `.notdef` index `0` for unmapped characters).
    pub glyph_index: u16,
    /// Canvas x pixel of the coverage bitmap's left edge.
    pub x: i32,
    /// Canvas y pixel of the coverage bitmap's top edge (y grows downward).
    pub y: i32,
    /// Coverage bitmap width in pixels.
    pub width: usize,
    /// Coverage bitmap height in pixels.
    pub height: usize,
    /// Index of the text line this glyph belongs to.
    pub line: usize,
}

/// Metrics of one laid-out text line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineInfo {
    /// Canvas y coordinate of the line baseline (y grows downward).
    pub baseline_y: f32,
    /// Canvas x coordinate of the line's left edge after alignment.
    pub start_x: f32,
    /// Advance width of the line (kerning included, trailing letter spacing excluded).
    pub width: f32,
}

/// Output of [`TextRasterizer::layout`]: positioned glyphs plus geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct TextLayout {
    /// Visible glyphs (zero-sized bitmaps such as spaces are not included).
    pub glyphs: Vec<PlacedGlyph>,
    /// One entry per visual line (hard breaks and word wraps included).
    pub lines: Vec<LineInfo>,
    /// Union of all glyph ink rectangles `(min_x, min_y, max_x, max_y)`;
    /// a zero-area box at the text origin when no glyph is visible.
    pub ink_bbox: [f32; 4],
    /// Advance-based text box union — the full laid-out region, useful for
    /// UI overlays and cursors.
    pub box_bbox: [f32; 4],
    /// Caret rectangle `(x, y_top, y_bottom)` in canvas pixels for every
    /// character insertion position of the normalized buffer (hard `\n`
    /// included) plus one final entry at the end of the last line:
    /// `caret_positions.len() == buffer.chars().count() + 1`. Entry `i` is
    /// the caret just before character `i`; the caret before a `\n` sits at
    /// the end of its line.
    pub caret_positions: Vec<[f32; 3]>,
}

impl TextLayout {
    /// Returns every [`TileCoord`] intersecting at least one placed glyph's
    /// coverage bitmap — the exact set of tiles [`TextRasterizer::rasterize`]
    /// will mutate (and therefore undo must restore).
    #[must_use]
    pub fn affected_tiles(&self) -> HashSet<TileCoord> {
        let mut tiles = HashSet::new();
        for glyph in &self.glyphs {
            let x1 = glyph
                .x
                .saturating_add(glyph.width.min(i32::MAX as usize) as i32);
            let y1 = glyph
                .y
                .saturating_add(glyph.height.min(i32::MAX as usize) as i32);
            for coord in tiles_in_rect(glyph.x, glyph.y, x1, y1) {
                tiles.insert(coord);
            }
        }
        tiles
    }
}

/// Where one character of the normalized buffer ended up during layout.
#[derive(Debug, Clone, Copy, PartialEq)]
enum CharPlace {
    /// Placed at `(line, position_in_line)` within the wrapped lines.
    At(usize, usize),
    /// Dropped by word wrap; its caret attaches after the given line's end.
    AfterLine(usize),
    /// Dropped leading space (or unreachable fallback); its caret attaches at
    /// the given line's start.
    StartOfLine(usize),
}

/// Result of rasterizing text onto a [`TileGrid`].
#[derive(Debug, Clone, PartialEq)]
pub struct TextCommit {
    /// Tiles whose pixels changed (including newly allocated ones).
    pub touched_tiles: Vec<TileCoord>,
    /// Ink bounding box `(min_x, min_y, max_x, max_y)` in canvas pixels.
    pub ink_bbox: [f32; 4],
    /// Number of visual lines laid out.
    pub line_count: usize,
}

/// Pure-Rust text rasterizer: lays out a [`TextBoxSpec`] with kerning, word
/// wrap, and alignment, then stamps anti-aliased glyph coverage onto a
/// [`TileGrid`] using source-over compositing.
#[derive(Debug, Clone)]
pub struct TextRasterizer {
    font: fontdue::Font,
}

impl TextRasterizer {
    /// Parses TrueType/OpenType font bytes.
    ///
    /// # Errors
    ///
    /// Returns [`ToolsError::InvalidFont`] for empty, corrupt, or unsupported
    /// font data (bad magic, missing `head`/`hhea`/`maxp` tables, truncated
    /// outlines, and so on).
    pub fn from_font_bytes(bytes: &[u8]) -> Result<Self, ToolsError> {
        if bytes.is_empty() {
            return Err(ToolsError::InvalidFont("font data is empty".to_string()));
        }
        let font = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default())
            .map_err(|message| ToolsError::InvalidFont(message.to_string()))?;
        Ok(Self { font })
    }

    /// Full font name (name-table entry 4), if the font carries one.
    #[must_use]
    pub fn font_name(&self) -> Option<&str> {
        self.font.name()
    }

    /// Lays out `spec` without mutating anything: hard newlines, optional
    /// word wrap, kerning, letter spacing, and alignment are all applied.
    /// Non-finite or out-of-range spec values are sanitized (see
    /// [`TextBoxSpec::sanitized`]).
    #[must_use]
    pub fn layout(&self, spec: &TextBoxSpec) -> TextLayout {
        let spec = spec.sanitized();
        self.layout_sanitized(&spec)
    }

    /// Lays out `spec` onto `grid`, snapshotting every affected tile (including
    /// tiles that do not exist yet) into `builder` *before* mutating anything,
    /// then composites the glyph coverage with source-over blending.
    ///
    /// Callers finalize the undo entry with [`HistoryBuilder::finish`] and push
    /// it onto the [`crate::HistoryStack`]; tiles are marked dirty by the grid
    /// itself so the GPU tile cache re-uploads them.
    #[must_use]
    pub fn rasterize(
        &self,
        grid: &mut TileGrid,
        spec: &TextBoxSpec,
        builder: &mut HistoryBuilder,
    ) -> TextCommit {
        let spec = spec.sanitized();
        let layout = self.layout_sanitized(&spec);

        // Plan first: snapshot the exact affected tiles before any mutation so
        // undo restores the pre-text state (newly allocated tiles snapshot as
        // absent and are removed on undo).
        let planned: Vec<TileCoord> = layout.affected_tiles().into_iter().collect();
        builder.snapshot_many(grid, &planned);

        let mut raster_cache: HashMap<u16, (fontdue::Metrics, Vec<u8>)> = HashMap::new();
        let mut touched: HashSet<TileCoord> = HashSet::new();
        for glyph in &layout.glyphs {
            let (metrics, bitmap) = raster_cache.entry(glyph.glyph_index).or_insert_with(|| {
                self.font
                    .rasterize_indexed(glyph.glyph_index, spec.font_size_px)
            });
            let width = metrics.width.min(bitmap.len());
            for row in 0..metrics.height {
                let row_start = row * metrics.width;
                if row_start + metrics.width > bitmap.len() {
                    break;
                }
                for col in 0..width {
                    let coverage = bitmap[row_start + col];
                    if coverage == 0 {
                        continue;
                    }
                    let px = glyph.x + col as i32;
                    let py = glyph.y + row as i32;
                    let (coord, local_x, local_y) = TileGrid::canvas_to_tile(px, py);
                    let dst = grid
                        .get_tile(coord)
                        .and_then(|tile| tile.get_pixel(local_x, local_y).ok())
                        .unwrap_or([0.0; 4]);
                    let composited = source_over(spec.color, coverage as f32 / 255.0, dst);
                    // Never allocate a tile for a pixel that stays fully transparent.
                    if composited == [0.0; 4] && grid.get_tile(coord).is_none() {
                        continue;
                    }
                    grid.set_pixel(px, py, composited);
                    touched.insert(coord);
                }
            }
        }

        TextCommit {
            touched_tiles: touched.into_iter().collect(),
            ink_bbox: layout.ink_bbox,
            line_count: layout.lines.len(),
        }
    }

    fn layout_sanitized(&self, spec: &TextBoxSpec) -> TextLayout {
        let size = spec.font_size_px;
        let letter_spacing = spec.letter_spacing_px;
        let (ascent, descent, line_gap) = match self.font.horizontal_line_metrics(size) {
            Some(metrics) => (
                metrics.ascent.max(0.0),
                metrics.descent.min(0.0),
                metrics.line_gap.max(0.0),
            ),
            None => (size * 0.8, -size * 0.2, 0.0),
        };
        let line_size = (ascent - descent + line_gap).max(1.0);
        let line_step = line_size * spec.line_height;

        // Normalize line endings and split into hard-break paragraphs.
        let normalized = spec.text.replace("\r\n", "\n").replace('\r', "\n");

        let mut advance_cache: HashMap<u16, f32> = HashMap::new();
        let mut measure = |chars: &[char]| -> f32 {
            measure_chars(&self.font, chars, size, letter_spacing, &mut advance_cache)
        };

        // Pass 1: visual lines (hard breaks + optional greedy word wrap).
        // Also records where every character of `normalized` ended up: placed
        // characters map to `(line, position_in_line)`; characters dropped by
        // word wrap (boundary spaces) attach to a line edge instead.
        let mut line_chars: Vec<Vec<char>> = Vec::new();
        let mut char_places: Vec<CharPlace> = Vec::with_capacity(normalized.chars().count());
        for paragraph in normalized.split('\n') {
            let para_base_line = line_chars.len();
            let para_lines: Vec<Vec<char>> = match spec.max_width_px {
                Some(max_width) => wrap_paragraph(paragraph, max_width, &mut measure),
                None => vec![paragraph.chars().collect()],
            };
            line_chars.extend(para_lines);

            // Match paragraph characters against the line characters in order
            // (wrapping preserves order and only ever drops spaces).
            let mut cursor_line = para_base_line;
            let mut cursor_pos = 0usize;
            let mut last_placed_line: Option<usize> = None;
            for ch in paragraph.chars() {
                while cursor_line < line_chars.len() && cursor_pos >= line_chars[cursor_line].len()
                {
                    cursor_line += 1;
                    cursor_pos = 0;
                }
                let line_char = line_chars
                    .get(cursor_line)
                    .and_then(|chars| chars.get(cursor_pos))
                    .copied();
                if ch == ' ' {
                    if line_char == Some(' ') {
                        char_places.push(CharPlace::At(cursor_line, cursor_pos));
                        last_placed_line = Some(cursor_line);
                        cursor_pos += 1;
                    } else if let Some(prev_line) = last_placed_line {
                        char_places.push(CharPlace::AfterLine(prev_line));
                    } else {
                        char_places.push(CharPlace::StartOfLine(para_base_line));
                    }
                } else if line_char == Some(ch) {
                    char_places.push(CharPlace::At(cursor_line, cursor_pos));
                    last_placed_line = Some(cursor_line);
                    cursor_pos += 1;
                } else {
                    // Unreachable for well-formed wraps (order is preserved);
                    // keep the caret on the paragraph's first line edge.
                    char_places.push(CharPlace::StartOfLine(para_base_line));
                }
            }
        }

        // Pass 2: place glyphs and compute line geometry.
        let mut glyphs: Vec<PlacedGlyph> = Vec::new();
        let mut lines: Vec<LineInfo> = Vec::with_capacity(line_chars.len());
        let mut line_carets: Vec<Vec<[f32; 3]>> = Vec::with_capacity(line_chars.len());
        let mut line_ends: Vec<[f32; 3]> = Vec::with_capacity(line_chars.len());
        let mut raster_cache: HashMap<u16, (fontdue::Metrics, Vec<u8>)> = HashMap::new();

        for (line_index, chars) in line_chars.iter().enumerate() {
            let line_width = measure(chars);
            let start_x = match (spec.align, spec.max_width_px) {
                (TextAlign::Center, Some(max_width)) => {
                    spec.origin_px[0] + (max_width - line_width) / 2.0
                }
                (TextAlign::Right, Some(max_width)) => spec.origin_px[0] + (max_width - line_width),
                _ => spec.origin_px[0],
            };
            let baseline_y = spec.origin_px[1] + ascent + line_index as f32 * line_step;

            let mut pen_x = start_x;
            let mut prev_glyph: Option<u16> = None;
            let mut line_carets_one: Vec<[f32; 3]> = Vec::with_capacity(chars.len());
            for &ch in chars {
                let glyph_index = self.font.lookup_glyph_index(ch);
                if let Some(previous) = prev_glyph {
                    pen_x += self
                        .font
                        .horizontal_kern_indexed(previous, glyph_index, size)
                        .unwrap_or(0.0);
                }
                // Caret insertion point before this character (kern-adjusted
                // pen x, ascender top to descender bottom).
                line_carets_one.push([pen_x, baseline_y - ascent, baseline_y - descent]);
                let (metrics, _) = raster_cache
                    .entry(glyph_index)
                    .or_insert_with(|| self.font.rasterize_indexed(glyph_index, size));
                if metrics.width > 0 && metrics.height > 0 {
                    glyphs.push(PlacedGlyph {
                        glyph_index,
                        // Bitmap left edge relative to the (floored) pen x.
                        x: pen_x.floor() as i32 + metrics.xmin,
                        // Font y grows up; canvas y grows down. The bitmap's
                        // bottom edge sits at `baseline - ymin`, its top edge
                        // one bitmap-height above that.
                        y: (baseline_y - metrics.ymin as f32 - metrics.height as f32).floor()
                            as i32,
                        width: metrics.width,
                        height: metrics.height,
                        line: line_index,
                    });
                }
                pen_x += metrics.advance_width + letter_spacing;
                prev_glyph = Some(glyph_index);
            }
            // End-of-line caret (excludes the trailing letter spacing).
            let end_x = if chars.is_empty() {
                start_x
            } else {
                pen_x - letter_spacing
            };
            line_carets.push(line_carets_one);
            line_ends.push([end_x, baseline_y - ascent, baseline_y - descent]);

            lines.push(LineInfo {
                baseline_y,
                start_x,
                width: line_width,
            });
        }

        // Ink bounding box (exact pixel extents of every placed glyph).
        let mut ink_bbox = [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        for glyph in &glyphs {
            let x1 = glyph.x as f32 + glyph.width as f32;
            let y1 = glyph.y as f32 + glyph.height as f32;
            ink_bbox[0] = ink_bbox[0].min(glyph.x as f32);
            ink_bbox[1] = ink_bbox[1].min(glyph.y as f32);
            ink_bbox[2] = ink_bbox[2].max(x1);
            ink_bbox[3] = ink_bbox[3].max(y1);
        }
        if !ink_bbox[0].is_finite() {
            ink_bbox = [
                spec.origin_px[0],
                spec.origin_px[1],
                spec.origin_px[0],
                spec.origin_px[1],
            ];
        }

        // Advance-based text box (full laid-out region for UI overlays).
        let mut box_bbox = [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        for (index, line) in lines.iter().enumerate() {
            let x1 = line.start_x + line.width;
            let y0 = line.baseline_y - ascent;
            let y1 = line.baseline_y - descent;
            box_bbox[0] = box_bbox[0].min(line.start_x.min(spec.origin_px[0]));
            box_bbox[1] = box_bbox[1].min(y0);
            box_bbox[2] = box_bbox[2].max(x1.max(spec.origin_px[0]));
            box_bbox[3] = box_bbox[3].max(y1);
            let _ = index;
        }
        if !box_bbox[0].is_finite() {
            let line_step = line_size * spec.line_height;
            box_bbox = [
                spec.origin_px[0],
                spec.origin_px[1],
                spec.origin_px[0],
                spec.origin_px[1] + line_step,
            ];
        }

        // Caret rectangle `(x, y_top, y_bottom)` for every insertion position
        // of the normalized buffer plus the final end-of-text entry. Placed
        // characters use their per-character anchor; wrap-dropped characters
        // attach to the nearest line edge.
        let fallback_caret = [spec.origin_px[0], spec.origin_px[1], spec.origin_px[1]];
        let mut caret_positions: Vec<[f32; 3]> = Vec::with_capacity(normalized.chars().count() + 1);
        let mut place_idx = 0usize;
        let mut line_index = 0usize;
        for ch in normalized.chars() {
            if ch == '\n' {
                caret_positions.push(line_ends.get(line_index).copied().unwrap_or(fallback_caret));
                line_index += 1;
                continue;
            }
            let anchor = match char_places.get(place_idx) {
                Some(CharPlace::At(line, pos)) => line_carets
                    .get(*line)
                    .and_then(|anchors| anchors.get(*pos))
                    .copied(),
                Some(CharPlace::AfterLine(line)) => line_ends.get(*line).copied(),
                Some(CharPlace::StartOfLine(line)) => line_carets
                    .get(*line)
                    .and_then(|anchors| anchors.first())
                    .copied()
                    .or_else(|| {
                        lines.get(*line).map(|info| {
                            [
                                info.start_x,
                                info.baseline_y - ascent,
                                info.baseline_y - descent,
                            ]
                        })
                    }),
                None => None,
            };
            place_idx += 1;
            caret_positions.push(anchor.unwrap_or(fallback_caret));
        }
        caret_positions.push(line_ends.last().copied().unwrap_or(fallback_caret));

        TextLayout {
            glyphs,
            lines,
            ink_bbox,
            box_bbox,
            caret_positions,
        }
    }
}

/// Straight-alpha source-over compositing matching the GPU layer composite
/// path: `out_a = sa + da * (1 - sa)`, colors divided by the result alpha.
fn source_over(color: [f32; 4], coverage: f32, dst: [f32; 4]) -> [f32; 4] {
    let src_alpha = coverage * color[3].clamp(0.0, 1.0);
    if src_alpha <= 0.0 {
        return dst;
    }
    let dst_alpha = dst[3].clamp(0.0, 1.0);
    let out_alpha = src_alpha + dst_alpha * (1.0 - src_alpha);
    if out_alpha <= 0.0 {
        return [0.0; 4];
    }
    let inv = 1.0 - src_alpha;
    [
        (src_alpha * color[0] + inv * dst_alpha * dst[0]) / out_alpha,
        (src_alpha * color[1] + inv * dst_alpha * dst[1]) / out_alpha,
        (src_alpha * color[2] + inv * dst_alpha * dst[2]) / out_alpha,
        out_alpha,
    ]
}

/// Total advance width of `chars` at `size`, including kerning between
/// adjacent glyphs and `letter_spacing` after each glyph except the last.
fn measure_chars(
    font: &fontdue::Font,
    chars: &[char],
    size: f32,
    letter_spacing: f32,
    cache: &mut HashMap<u16, f32>,
) -> f32 {
    if chars.is_empty() {
        return 0.0;
    }
    let mut total = 0.0;
    let mut previous: Option<u16> = None;
    for &ch in chars {
        let glyph_index = font.lookup_glyph_index(ch);
        let advance = *cache
            .entry(glyph_index)
            .or_insert_with(|| font.metrics_indexed(glyph_index, size).advance_width);
        if let Some(previous) = previous {
            total += font
                .horizontal_kern_indexed(previous, glyph_index, size)
                .unwrap_or(0.0);
        }
        total += advance + letter_spacing;
        previous = Some(glyph_index);
    }
    total - letter_spacing
}

/// Greedy word wrap of one paragraph: breaks at spaces, hard-breaks a single
/// word that exceeds `max_width`, and always yields at least one line.
fn wrap_paragraph<F>(paragraph: &str, max_width: f32, measure: &mut F) -> Vec<Vec<char>>
where
    F: FnMut(&[char]) -> f32,
{
    let mut lines: Vec<Vec<char>> = Vec::new();
    let mut current: Vec<char> = Vec::new();
    let mut current_width = 0.0;
    let space_width = measure(&[' ']);

    let flush = |lines: &mut Vec<Vec<char>>, current: &mut Vec<char>| {
        lines.push(std::mem::take(current));
    };

    for word in paragraph.split(' ').filter(|word| !word.is_empty()) {
        let word_chars: Vec<char> = word.chars().collect();
        let word_width = measure(&word_chars);
        if current.is_empty() {
            if word_width <= max_width {
                current = word_chars;
                current_width = word_width;
            } else {
                // Word alone exceeds the wrap width: break it letter by letter.
                let mut run: Vec<char> = Vec::new();
                let mut run_width = 0.0;
                for ch in word_chars {
                    let ch_width = measure(&[ch]);
                    if !run.is_empty() && run_width + ch_width > max_width {
                        lines.push(std::mem::take(&mut run));
                    }
                    run_width += ch_width;
                    run.push(ch);
                }
                if !run.is_empty() {
                    lines.push(run);
                }
            }
        } else if current_width + space_width + word_width <= max_width {
            current.push(' ');
            current.extend(word_chars);
            current_width += space_width + word_width;
        } else {
            flush(&mut lines, &mut current);
            current_width = 0.0;
            if word_width <= max_width {
                current = word_chars;
                current_width = word_width;
            } else {
                let mut run: Vec<char> = Vec::new();
                let mut run_width = 0.0;
                for ch in word_chars {
                    let ch_width = measure(&[ch]);
                    if !run.is_empty() && run_width + ch_width > max_width {
                        lines.push(std::mem::take(&mut run));
                    }
                    run_width += ch_width;
                    run.push(ch);
                }
                if !run.is_empty() {
                    lines.push(run);
                }
            }
        }
    }
    // Always emit a final line (an empty one for empty paragraphs) so hard
    // breaks like "A\n\nB" keep their blank line.
    lines.push(current);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistoryStack;

    // ── minimal generated TTF fixture ───────────────────────────────────────
    //
    // A tiny, license-clean TrueType font generated in-test: 96 glyphs
    // (`.notdef` + printable ASCII 0x20..=0x7E), every glyph a solid box
    // outline (x 0..600, y 100..700, advance 700, 1000 upem). Boxes make
    // coverage and tile-crossing assertions exact.

    const NUM_GLYPHS: u16 = 96;
    const GLYPH_BYTES: usize = 34;

    fn u16b(value: u16) -> [u8; 2] {
        value.to_be_bytes()
    }
    fn i16b(value: i16) -> [u8; 2] {
        value.to_be_bytes()
    }
    fn u32b(value: u32) -> [u8; 4] {
        value.to_be_bytes()
    }

    /// OpenType table checksum: sum of big-endian u32 words (zero-padded tail).
    fn table_checksum(data: &[u8]) -> u32 {
        let mut sum = 0u32;
        let (chunks, remainder) = data.as_chunks::<4>();
        for chunk in chunks {
            sum = sum.wrapping_add(u32::from_be_bytes(*chunk));
        }
        if !remainder.is_empty() {
            let mut padded = [0u8; 4];
            padded[..remainder.len()].copy_from_slice(remainder);
            sum = sum.wrapping_add(u32::from_be_bytes(padded));
        }
        sum
    }

    /// One clockwise (y-up) rectangular contour: (0,100) -> (0,700) ->
    /// (600,700) -> (600,100), all on-curve, full i16 deltas (flags = 0x01).
    fn build_box_glyph() -> Vec<u8> {
        let mut glyph = Vec::new();
        glyph.extend_from_slice(&i16b(1)); // numberOfContours
        glyph.extend_from_slice(&i16b(0)); // xMin
        glyph.extend_from_slice(&i16b(100)); // yMin
        glyph.extend_from_slice(&i16b(600)); // xMax
        glyph.extend_from_slice(&i16b(700)); // yMax
        glyph.extend_from_slice(&u16b(3)); // endPtsOfContours[0]
        glyph.extend_from_slice(&u16b(0)); // instructionLength
        glyph.extend_from_slice(&[0x01; 4]); // flags: on-curve, i16 deltas
        for delta in [0i16, 0, 600, 0] {
            glyph.extend_from_slice(&i16b(delta));
        }
        for delta in [100i16, 600, 0, -600] {
            glyph.extend_from_slice(&i16b(delta));
        }
        assert_eq!(glyph.len(), GLYPH_BYTES);
        glyph
    }

    /// cmap format 4 mapping 0x20..=0x7E -> glyph ids 1..=95.
    fn build_cmap() -> Vec<u8> {
        let mut table = Vec::new();
        table.extend_from_slice(&u16b(0)); // version
        table.extend_from_slice(&u16b(1)); // numTables
        table.extend_from_slice(&u16b(3)); // platformID: Windows
        table.extend_from_slice(&u16b(1)); // encodingID: Unicode BMP
        table.extend_from_slice(&u32b(12)); // subtable offset (4-byte header + one 8-byte record)
        let seg_count: u16 = 2;
        table.extend_from_slice(&u16b(4)); // format
        table.extend_from_slice(&u16b(16 + 8 * seg_count)); // length = 32
        table.extend_from_slice(&u16b(0)); // language
        table.extend_from_slice(&u16b(seg_count * 2)); // segCountX2
        table.extend_from_slice(&u16b(4)); // searchRange
        table.extend_from_slice(&u16b(1)); // entrySelector
        table.extend_from_slice(&u16b(seg_count * 2 - 4)); // rangeShift
        table.extend_from_slice(&u16b(0x7E)); // endCode[0]
        table.extend_from_slice(&u16b(0xFFFF)); // endCode[1] (required terminator)
        table.extend_from_slice(&u16b(0)); // reservedPad
        table.extend_from_slice(&u16b(0x20)); // startCode[0]
        table.extend_from_slice(&u16b(0xFFFF)); // startCode[1]
        table.extend_from_slice(&u16b(65505)); // idDelta[0]: 1 - 0x20 (mod 65536)
        table.extend_from_slice(&u16b(1)); // idDelta[1]: 0xFFFF -> 0
        table.extend_from_slice(&u16b(0)); // idRangeOffset[0]
        table.extend_from_slice(&u16b(0)); // idRangeOffset[1]
        table
    }

    fn build_head() -> Vec<u8> {
        let mut table = Vec::new();
        table.extend_from_slice(&u32b(0x0001_0000)); // version 1.0
        table.extend_from_slice(&u32b(0x0001_0000)); // fontRevision 1.0
        table.extend_from_slice(&u32b(0)); // checkSumAdjustment
        table.extend_from_slice(&u32b(0x5F0F_3CF5)); // magicNumber
        table.extend_from_slice(&u16b(0x0003)); // flags
        table.extend_from_slice(&u16b(1000)); // unitsPerEm
        table.extend_from_slice(&0i64.to_be_bytes()); // created
        table.extend_from_slice(&0i64.to_be_bytes()); // modified
        table.extend_from_slice(&i16b(0)); // xMin
        table.extend_from_slice(&i16b(100)); // yMin
        table.extend_from_slice(&i16b(600)); // xMax
        table.extend_from_slice(&i16b(700)); // yMax
        table.extend_from_slice(&u16b(0)); // macStyle
        table.extend_from_slice(&u16b(8)); // lowestRecPPEM
        table.extend_from_slice(&i16b(2)); // fontDirectionHint
        table.extend_from_slice(&i16b(1)); // indexToLocFormat: long
        table.extend_from_slice(&i16b(0)); // glyphDataFormat
        assert_eq!(table.len(), 54);
        table
    }

    fn build_hhea() -> Vec<u8> {
        let mut table = Vec::new();
        table.extend_from_slice(&u32b(0x0001_0000)); // version
        table.extend_from_slice(&i16b(800)); // ascender
        table.extend_from_slice(&i16b(-200)); // descender
        table.extend_from_slice(&i16b(0)); // lineGap
        table.extend_from_slice(&u16b(700)); // advanceWidthMax
        table.extend_from_slice(&i16b(0)); // minLeftSideBearing
        table.extend_from_slice(&i16b(0)); // minRightSideBearing
        table.extend_from_slice(&i16b(600)); // xMaxExtent
        table.extend_from_slice(&i16b(1)); // caretSlopeRise
        table.extend_from_slice(&i16b(0)); // caretSlopeRun
        table.extend_from_slice(&i16b(0)); // caretOffset
        for _ in 0..4 {
            table.extend_from_slice(&i16b(0)); // reserved
        }
        table.extend_from_slice(&i16b(0)); // metricDataFormat
        table.extend_from_slice(&u16b(NUM_GLYPHS)); // numberOfHMetrics
        assert_eq!(table.len(), 36);
        table
    }

    fn build_maxp() -> Vec<u8> {
        let mut table = Vec::new();
        table.extend_from_slice(&u32b(0x0001_0000)); // version 1.0
        table.extend_from_slice(&u16b(NUM_GLYPHS));
        for value in [4u16, 1, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0] {
            table.extend_from_slice(&u16b(value));
        }
        assert_eq!(table.len(), 32);
        table
    }

    fn build_hmtx() -> Vec<u8> {
        let mut table = Vec::new();
        for _ in 0..NUM_GLYPHS {
            table.extend_from_slice(&u16b(700)); // advanceWidth
            table.extend_from_slice(&i16b(0)); // lsb
        }
        table
    }

    fn build_loca() -> Vec<u8> {
        let mut table = Vec::new();
        for index in 0..=NUM_GLYPHS {
            table.extend_from_slice(&u32b(u32::from(index) * GLYPH_BYTES as u32));
        }
        table
    }

    fn build_glyf() -> Vec<u8> {
        let glyph = build_box_glyph();
        let mut table = Vec::new();
        for _ in 0..NUM_GLYPHS {
            table.extend_from_slice(&glyph);
        }
        table
    }

    /// Assembles a valid minimal TrueType font (sfnt header + alphabetically
    /// sorted table directory with checksums).
    fn build_test_font() -> Vec<u8> {
        let tables: [(&[u8; 4], Vec<u8>); 7] = [
            (b"cmap", build_cmap()),
            (b"glyf", build_glyf()),
            (b"head", build_head()),
            (b"hhea", build_hhea()),
            (b"hmtx", build_hmtx()),
            (b"loca", build_loca()),
            (b"maxp", build_maxp()),
        ];
        let mut font = Vec::new();
        font.extend_from_slice(&u32b(0x0001_0000)); // sfnt version: TrueType
        let table_count = tables.len() as u32;
        font.extend_from_slice(&u16b(table_count as u16));
        let mut power = 1u32;
        let mut entry_selector = 0u16;
        while power * 2 <= table_count {
            power *= 2;
            entry_selector += 1;
        }
        let search_range = power * 16;
        font.extend_from_slice(&u16b(search_range as u16));
        font.extend_from_slice(&u16b(entry_selector));
        font.extend_from_slice(&u16b((table_count * 16 - search_range) as u16));

        let directory_offset = font.len();
        for _ in 0..tables.len() {
            font.extend_from_slice(&[0u8; 16]); // tag/checksum/offset/length placeholders
        }
        for (index, (tag, data)) in tables.iter().enumerate() {
            while font.len() % 4 != 0 {
                font.push(0);
            }
            let start = font.len();
            font.extend_from_slice(data);
            let entry = directory_offset + index * 16;
            font[entry..entry + 4].copy_from_slice(*tag);
            font[entry + 4..entry + 8].copy_from_slice(&table_checksum(data).to_be_bytes());
            font[entry + 8..entry + 12].copy_from_slice(&u32b(start as u32));
            font[entry + 12..entry + 16].copy_from_slice(&u32b(data.len() as u32));
        }
        font
    }

    fn test_rasterizer() -> TextRasterizer {
        TextRasterizer::from_font_bytes(&build_test_font()).expect("generated font must parse")
    }

    fn box_spec(text: &str, origin: [f32; 2], size: f32) -> TextBoxSpec {
        TextBoxSpec {
            text: text.to_string(),
            origin_px: origin,
            font_size_px: size,
            color: [1.0, 0.0, 0.0, 1.0],
            ..Default::default()
        }
    }

    #[test]
    fn corrupt_and_empty_font_bytes_return_typed_errors() {
        assert!(matches!(
            TextRasterizer::from_font_bytes(&[]),
            Err(ToolsError::InvalidFont(_))
        ));
        assert!(matches!(
            TextRasterizer::from_font_bytes(b"definitely not a font"),
            Err(ToolsError::InvalidFont(_))
        ));
        let font = build_test_font();
        // Truncated font: table directory or table data cut short.
        assert!(TextRasterizer::from_font_bytes(&font[..font.len() / 2]).is_err());
        assert!(TextRasterizer::from_font_bytes(&font[..12]).is_err());
        // Corrupt magic number.
        let mut corrupted = font.clone();
        corrupted[0] = 0xFF;
        assert!(matches!(
            TextRasterizer::from_font_bytes(&corrupted),
            Err(ToolsError::InvalidFont(_))
        ));
        // A valid font parses and reports no name (the fixture has no `name` table).
        let rasterizer = test_rasterizer();
        assert_eq!(rasterizer.font_name(), None);
    }

    #[test]
    fn multiline_text_rasterizes_across_tile_boundaries_without_panicking() {
        let rasterizer = test_rasterizer();
        // size 300 -> scale 0.3; box glyphs are 180x180 px with 210 px advance.
        // origin (100, 100): line 0 ink spans x 100..280 (crosses x=256) and
        // y 130..310 (crosses y=256); line 1 (CD) sits one line-step lower.
        let spec = box_spec("AB\nCD", [100.0, 100.0], 300.0);
        let layout = rasterizer.layout(&spec);
        assert_eq!(layout.glyphs.len(), 4);
        assert_eq!(layout.lines.len(), 2);

        let tiles = layout.affected_tiles();
        assert!(tiles.contains(&TileCoord { x: 0, y: 0 }));
        assert!(tiles.contains(&TileCoord { x: 1, y: 0 }));
        assert!(tiles.contains(&TileCoord { x: 0, y: 1 }));
        assert!(tiles.contains(&TileCoord { x: 1, y: 1 }));
        assert!(tiles.contains(&TileCoord { x: 0, y: 2 }));
        assert!(tiles.contains(&TileCoord { x: 1, y: 2 }));

        let mut grid = TileGrid::new();
        let mut builder = HistoryBuilder::new("Text", 1);
        let commit = rasterizer.rasterize(&mut grid, &spec, &mut builder);
        assert_eq!(commit.line_count, 2);
        assert_eq!(commit.touched_tiles.len(), tiles.len());

        // Interior of the first glyph ("A") must carry near-full coverage.
        let (coord, lx, ly) = TileGrid::canvas_to_tile(150, 200);
        let pixel = grid.get_tile(coord).unwrap().get_pixel(lx, ly).unwrap();
        assert!(
            pixel[3] > 0.9,
            "glyph interior must be opaque, got {pixel:?}"
        );
        assert!(pixel[0] > 0.9, "red channel must dominate, got {pixel:?}");
        // A pixel outside every glyph stays transparent and unallocated-adjacent.
        let (far, fx, fy) = TileGrid::canvas_to_tile(5, 5);
        assert!(
            grid.get_tile(far).is_none()
                || grid.get_tile(far).unwrap().get_pixel(fx, fy).unwrap()[3] == 0.0
        );
    }

    #[test]
    fn negative_origin_text_rasterizes_into_negative_tiles() {
        let rasterizer = test_rasterizer();
        let spec = box_spec("AB", [-300.0, -100.0], 300.0);
        let layout = rasterizer.layout(&spec);
        let tiles = layout.affected_tiles();
        assert!(tiles.contains(&TileCoord { x: -2, y: -1 }));
        assert!(tiles.contains(&TileCoord { x: -1, y: 0 }));

        let mut grid = TileGrid::new();
        let mut builder = HistoryBuilder::new("Text", 1);
        let commit = rasterizer.rasterize(&mut grid, &spec, &mut builder);
        assert!(!commit.touched_tiles.is_empty());
        // Ink exists inside negative tile (-2, -1).
        let (coord, lx, ly) = TileGrid::canvas_to_tile(-280, -20);
        assert!(grid.get_tile(coord).unwrap().get_pixel(lx, ly).unwrap()[3] > 0.9);
    }

    #[test]
    fn undo_restores_exact_pretext_pixels_and_redo_reapplies_text() {
        let rasterizer = test_rasterizer();
        let mut grid = TileGrid::new();
        let patch = [0.25f32, 0.5, 0.75, 1.0];
        // Pre-paint a distinctive pixel inside the future ink area of glyph "A".
        grid.set_pixel(120, 150, patch);
        // Tile (1, 0) does not exist yet; glyph "B" ink lands inside it.

        let spec = box_spec("AB", [100.0, 100.0], 300.0);
        let mut builder = HistoryBuilder::new("Text", 1);
        let commit = rasterizer.rasterize(&mut grid, &spec, &mut builder);
        let entry = builder.finish(&grid);

        assert!(commit.touched_tiles.contains(&TileCoord { x: 0, y: 0 }));
        assert!(commit.touched_tiles.contains(&TileCoord { x: 1, y: 0 }));
        // The newly allocated tile snapshots as absent; the pre-existing one as Some.
        let new_tile_patch = entry
            .patches
            .iter()
            .find(|p| p.coord == TileCoord { x: 1, y: 0 })
            .expect("tile (1,0) must be snapshotted");
        assert!(new_tile_patch.before.is_none());
        assert!(new_tile_patch.after.is_some());

        let mut stack = HistoryStack::default();
        stack.push(entry);

        // --- Undo: exact pre-text pixels + medium, new tile removed. ---
        let undone = stack.pop_undo().unwrap();
        let restored = HistoryStack::apply_entry(&mut grid, &undone, true);
        stack.push_redo(undone);
        assert!(restored.contains(&TileCoord { x: 1, y: 0 }));
        assert!(
            grid.get_tile(TileCoord { x: 1, y: 0 }).is_none(),
            "undo must remove the newly allocated tile"
        );
        assert_eq!(
            grid.get_tile(TileCoord { x: 0, y: 0 })
                .unwrap()
                .get_pixel(120, 150)
                .unwrap(),
            patch,
            "undo must restore exact pre-text pixels"
        );
        let (c0, lx0, ly0) = TileGrid::canvas_to_tile(150, 200);
        assert_eq!(
            grid.get_tile(c0).unwrap().get_pixel(lx0, ly0).unwrap(),
            [0.0; 4],
            "text pixels must be cleared on undo"
        );

        // --- Redo: rasterized text re-applied. ---
        let redone = stack.pop_redo().unwrap();
        HistoryStack::apply_entry(&mut grid, &redone, false);
        assert!(grid.get_tile(TileCoord { x: 1, y: 0 }).is_some());
        let redone_pixel = grid.get_tile(c0).unwrap().get_pixel(lx0, ly0).unwrap();
        assert!(redone_pixel[3] > 0.9 && redone_pixel[0] > 0.9);
    }

    #[test]
    fn layout_bbox_kerning_spacing_wrap_and_alignment() {
        let rasterizer = test_rasterizer();
        // size 100 -> scale 0.1: box glyphs 60x60 px (y font 10..70), advance 70.
        // ascent 80, descent -20, line gap 0 -> line size 100.
        let spec = box_spec("AB", [0.0, 0.0], 100.0);
        let layout = rasterizer.layout(&spec);
        // baseline0 = 0 + 80; ink top = 80 - 70 = 10, bottom = 80 - 10 = 70.
        // "A" ink x 0..60, "B" ink x 70..130.
        let epsilon = 1e-3;
        assert!((layout.ink_bbox[0] - 0.0).abs() < epsilon);
        assert!((layout.ink_bbox[1] - 10.0).abs() < epsilon);
        assert!((layout.ink_bbox[2] - 130.0).abs() < epsilon);
        assert!((layout.ink_bbox[3] - 70.0).abs() < epsilon);
        assert_eq!(layout.lines.len(), 1);
        assert!((layout.lines[0].baseline_y - 80.0).abs() < epsilon);
        assert!((layout.lines[0].width - 140.0).abs() < epsilon);

        // Line step = line size (100) * line height (1.2) = 120.
        let two_line = rasterizer.layout(&box_spec("A\nB", [0.0, 0.0], 100.0));
        assert_eq!(two_line.lines.len(), 2);
        let step = two_line.lines[1].baseline_y - two_line.lines[0].baseline_y;
        assert!((step - 120.0).abs() < epsilon, "line step was {step}");

        // Letter spacing 10: "AB" width = 70+10+70+10-10 = 150; "B" ink at x 80..140.
        let spaced = TextBoxSpec {
            letter_spacing_px: 10.0,
            ..box_spec("AB", [0.0, 0.0], 100.0)
        };
        let spaced_layout = rasterizer.layout(&spaced);
        assert!((spaced_layout.lines[0].width - 150.0).abs() < epsilon);
        assert!((spaced_layout.ink_bbox[2] - 140.0).abs() < epsilon);

        // Word wrap at 150 px: "AA AB" (140 + 70 + 140 = 350) wraps to "AA" / "AB".
        let wrapped_spec = TextBoxSpec {
            max_width_px: Some(150.0),
            ..box_spec("AA AB", [0.0, 0.0], 100.0)
        };
        let wrapped = rasterizer.layout(&wrapped_spec);
        assert_eq!(wrapped.lines.len(), 2, "expected wrap into 2 lines");
        assert!((wrapped.lines[0].width - 140.0).abs() < epsilon);
        assert!((wrapped.lines[1].width - 140.0).abs() < epsilon);

        // Center alignment inside a 300 px box: "AB" (140) starts at x = 80.
        let centered_spec = TextBoxSpec {
            max_width_px: Some(300.0),
            align: TextAlign::Center,
            ..box_spec("AB", [0.0, 0.0], 100.0)
        };
        let centered = rasterizer.layout(&centered_spec);
        assert!((centered.lines[0].start_x - 80.0).abs() < epsilon);
        assert!((centered.glyphs[0].x as f32 - 80.0).abs() < 1.0);

        // Right alignment: "AB" starts at x = 300 - 140 = 160.
        let right_spec = TextBoxSpec {
            max_width_px: Some(300.0),
            align: TextAlign::Right,
            ..box_spec("AB", [0.0, 0.0], 100.0)
        };
        let right = rasterizer.layout(&right_spec);
        assert!((right.lines[0].start_x - 160.0).abs() < epsilon);
    }

    #[test]
    fn caret_positions_track_every_insertion_point() {
        let rasterizer = test_rasterizer();
        let epsilon = 1e-3;

        // Empty buffer: exactly one caret at the origin, ascender top to
        // descender bottom (size 100: ascent 80, descent -20).
        let empty = rasterizer.layout(&box_spec("", [10.0, 20.0], 100.0));
        assert_eq!(empty.caret_positions.len(), 1);
        assert!((empty.caret_positions[0][0] - 10.0).abs() < epsilon);
        assert!((empty.caret_positions[0][1] - 20.0).abs() < epsilon);
        assert!((empty.caret_positions[0][2] - 120.0).abs() < epsilon);

        // "AB" at size 100 (advance 70): carets at x 0, 70, 140.
        let layout = rasterizer.layout(&box_spec("AB", [0.0, 0.0], 100.0));
        assert_eq!(layout.caret_positions.len(), 3);
        assert!((layout.caret_positions[0][0] - 0.0).abs() < epsilon);
        assert!((layout.caret_positions[1][0] - 70.0).abs() < epsilon);
        assert!((layout.caret_positions[2][0] - 140.0).abs() < epsilon);

        // Letter spacing shifts insertion points; the end-of-text caret
        // excludes the trailing spacing (70 + 10 + 70 = 150).
        let spaced = TextBoxSpec {
            letter_spacing_px: 10.0,
            ..box_spec("AB", [0.0, 0.0], 100.0)
        };
        let spaced_layout = rasterizer.layout(&spaced);
        assert!((spaced_layout.caret_positions[1][0] - 80.0).abs() < epsilon);
        assert!((spaced_layout.caret_positions[2][0] - 150.0).abs() < epsilon);

        // "A\nB": the caret before the newline sits at the end of line 0;
        // the caret after it at the start of line 1, one line step lower.
        let multiline = rasterizer.layout(&box_spec("A\nB", [0.0, 0.0], 100.0));
        assert_eq!(multiline.caret_positions.len(), 4);
        assert!((multiline.caret_positions[1][0] - 70.0).abs() < epsilon);
        assert!((multiline.caret_positions[2][0] - 0.0).abs() < epsilon);
        let caret_step = multiline.caret_positions[2][1] - multiline.caret_positions[0][1];
        assert!(
            (caret_step - 120.0).abs() < epsilon,
            "caret step was {caret_step}"
        );

        // Word wrap: "AA AB" (width 150) wraps to "AA" / "AB"; the dropped
        // boundary space attaches to the end of line 0, the rest follow the
        // visual lines.
        let wrapped = rasterizer.layout(&TextBoxSpec {
            max_width_px: Some(150.0),
            ..box_spec("AA AB", [0.0, 0.0], 100.0)
        });
        assert_eq!(wrapped.caret_positions.len(), 6);
        assert!((wrapped.caret_positions[2][0] - 140.0).abs() < epsilon);
        assert!((wrapped.caret_positions[3][0] - 0.0).abs() < epsilon);
        assert!((wrapped.caret_positions[4][0] - 70.0).abs() < epsilon);
        assert!((wrapped.caret_positions[5][0] - 140.0).abs() < epsilon);
        let wrap_step = wrapped.caret_positions[3][1] - wrapped.caret_positions[2][1];
        assert!((wrap_step - 120.0).abs() < epsilon);
    }

    #[test]
    fn empty_and_invisible_text_is_a_noop() {
        let rasterizer = test_rasterizer();
        let mut grid = TileGrid::new();
        let mut builder = HistoryBuilder::new("Text", 1);

        // Empty text: one (empty) line, no glyphs, no tiles touched.
        let commit =
            rasterizer.rasterize(&mut grid, &box_spec("", [10.0, 10.0], 32.0), &mut builder);
        assert!(commit.touched_tiles.is_empty());
        assert_eq!(commit.line_count, 1);
        assert!(grid.tiles().is_empty());

        // Fully transparent color never allocates tiles.
        let invisible = TextBoxSpec {
            color: [1.0, 1.0, 1.0, 0.0],
            ..box_spec("AB", [0.0, 0.0], 100.0)
        };
        let mut builder = HistoryBuilder::new("Text", 1);
        let commit = rasterizer.rasterize(&mut grid, &invisible, &mut builder);
        assert!(commit.touched_tiles.is_empty());
        assert!(grid.tiles().is_empty());
    }

    #[test]
    fn out_of_range_spec_values_are_clamped_not_panicking() {
        let rasterizer = test_rasterizer();
        // Absurd size, NaN everything, negative wrap width: must sanitize and lay out.
        let spec = TextBoxSpec {
            text: "AB".to_string(),
            origin_px: [f32::NAN, f32::INFINITY],
            max_width_px: Some(-50.0),
            font_size_px: f32::MAX,
            line_height: f32::NAN,
            letter_spacing_px: f32::INFINITY,
            align: TextAlign::Center,
            color: [f32::NAN, 2.0, -1.0, 0.5],
            font_asset_id: None,
        };
        let layout = rasterizer.layout(&spec);
        assert_eq!(layout.glyphs.len(), 2);
        assert!(layout.ink_bbox.iter().all(|v| v.is_finite()));

        let sanitized = spec.sanitized();
        assert_eq!(sanitized.font_size_px, 512.0);
        assert_eq!(sanitized.line_height, 1.2);
        assert_eq!(sanitized.max_width_px, None);
        assert_eq!(sanitized.origin_px, [0.0, 0.0]);
        assert_eq!(sanitized.color, [0.0, 1.0, 0.0, 0.5]);

        // Clamped 512 px text still rasterizes without panicking.
        let mut grid = TileGrid::new();
        let mut builder = HistoryBuilder::new("Text", 1);
        let commit = rasterizer.rasterize(&mut grid, &spec, &mut builder);
        assert!(!commit.touched_tiles.is_empty());
    }

    #[test]
    fn text_color_blends_source_over_existing_pixels() {
        let rasterizer = test_rasterizer();
        let mut grid = TileGrid::new();
        // Opaque blue backdrop inside the future glyph area.
        grid.set_pixel(150, 200, [0.0, 0.0, 1.0, 1.0]);
        // 50% red text over it -> straight-alpha source-over: out = (0.5, 0, 0.5).
        let spec = TextBoxSpec {
            color: [1.0, 0.0, 0.0, 0.5],
            ..box_spec("A", [100.0, 100.0], 300.0)
        };
        let mut builder = HistoryBuilder::new("Text", 1);
        let _commit = rasterizer.rasterize(&mut grid, &spec, &mut builder);
        let (coord, lx, ly) = TileGrid::canvas_to_tile(150, 200);
        let pixel = grid.get_tile(coord).unwrap().get_pixel(lx, ly).unwrap();
        assert!((pixel[0] - 0.5).abs() < 0.02, "r was {}", pixel[0]);
        assert!(pixel[1].abs() < 0.02);
        assert!((pixel[2] - 0.5).abs() < 0.02, "b was {}", pixel[2]);
        assert!((pixel[3] - 1.0).abs() < 1e-6, "alpha was {}", pixel[3]);
    }
}
