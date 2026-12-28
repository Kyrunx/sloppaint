//! Pure text-box metadata types shared by [`crate::Layer`], project serializers,
//! and the text rasterizer in `tools_engine`.

use serde::{Deserialize, Serialize};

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
/// The rasterized pixels live in the layer's `TileGrid`; this spec keeps the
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_clamps_ranges_and_replaces_non_finite_values() {
        let raw = TextBoxSpec {
            text: "hi".to_string(),
            origin_px: [f32::NAN, f32::INFINITY],
            max_width_px: Some(-10.0),
            font_size_px: f32::NAN,
            line_height: 99.0,
            letter_spacing_px: -1000.0,
            align: TextAlign::Center,
            color: [-0.5, 1.5, f32::NAN, 0.7],
            font_asset_id: Some(42),
        };
        let clean = raw.sanitized();
        assert_eq!(clean.origin_px, [0.0, 0.0]);
        assert_eq!(clean.max_width_px, None);
        assert_eq!(clean.font_size_px, 32.0);
        assert_eq!(clean.line_height, 4.0);
        assert_eq!(clean.letter_spacing_px, -32.0);
        assert_eq!(clean.color, [0.0, 1.0, 0.0, 0.7]);
        assert_eq!(clean.font_asset_id, Some(42));
    }
}
