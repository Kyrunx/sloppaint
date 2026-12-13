//! Animation frame rendering, PNG sequence export, and configurable sprite sheet
//! atlas packing with JSON metadata manifests.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use layer_psd::Document;
use paint_pigment::LinearRgba;

use crate::binio::write_file_ensuring_parent;
use crate::error::AnimError;
use crate::onion_skin::render_clean_frame_rgba;
use crate::timeline::{FrameTag, Timeline};

/// Packing strategy for sprite sheet atlas generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpriteSheetLayout {
    /// Grid with optional explicit column/row counts (`None` picks near-square / auto fit).
    Grid {
        columns: Option<u32>,
        rows: Option<u32>,
    },
    /// Single horizontal strip (`N x 1`).
    HorizontalStrip,
    /// Single vertical strip (`1 x N`).
    VerticalStrip,
    /// Shelf-packed atlas of optionally transparent-trimmed frame rects.
    PackedShelf,
}

impl Default for SpriteSheetLayout {
    fn default() -> Self {
        Self::Grid {
            columns: None,
            rows: None,
        }
    }
}

/// Configuration for [`build_sprite_sheet`] and [`export_sprite_sheet_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpriteSheetConfig {
    /// Packing arrangement.
    pub layout: SpriteSheetLayout,
    /// Outer margin / inter-frame spacing in pixels to avoid texture bleed.
    pub padding_px: u32,
    /// Round final sheet width and height up to the next power of two.
    pub power_of_two: bool,
    /// Optional inclusive `(start, end)` frame range (`None` exports `0..total_frames`).
    pub frame_range: Option<(u32, u32)>,
    /// Trim fully transparent border margins per frame while recording source offsets.
    pub trim_transparent: bool,
}

impl Default for SpriteSheetConfig {
    fn default() -> Self {
        Self {
            layout: SpriteSheetLayout::default(),
            padding_px: 2,
            power_of_two: false,
            frame_range: None,
            trim_transparent: false,
        }
    }
}

/// Single rendered 8-bit sRGB RGBA animation frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedFrame {
    pub frame: u32,
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

/// Packed sprite rectangle + timing metadata for one frame in the atlas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpriteFrameRect {
    pub frame: u32,
    pub duration_ms: u32,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub trimmed_offset_x: u32,
    pub trimmed_offset_y: u32,
    pub source_width: u32,
    pub source_height: u32,
}

/// Exported sprite sheet image buffer and JSON metadata manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct SpriteSheetOutput {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
    pub manifest: SpriteSheetManifest,
}

/// JSON-serializable sprite sheet metadata manifest compatible with game engines (Godot, Unity, Phaser, Aseprite-style).
#[derive(Debug, Clone, PartialEq)]
pub struct SpriteSheetManifest {
    pub sheet_width: u32,
    pub sheet_height: u32,
    pub fps: f32,
    pub frames: Vec<SpriteFrameRect>,
    pub tags: Vec<FrameTag>,
}

impl SpriteSheetManifest {
    /// Formats the sprite sheet manifest as deterministic formatted JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut s = String::from("{\n");
        let _ = writeln!(s, "  \"meta\": {{");
        let _ = writeln!(s, "    \"fps\": {:.3},", self.fps);
        let _ = writeln!(
            s,
            "    \"size\": {{ \"w\": {}, \"h\": {} }}",
            self.sheet_width, self.sheet_height
        );
        s.push_str("  },\n  \"frames\": [\n");
        for (i, f) in self.frames.iter().enumerate() {
            let comma = if i + 1 < self.frames.len() { "," } else { "" };
            let _ = writeln!(
                s,
                "    {{ \"frame\": {}, \"duration_ms\": {}, \"rect\": {{ \"x\": {}, \"y\": {}, \"w\": {}, \"h\": {} }}, \"trimmedOffset\": {{ \"x\": {}, \"y\": {} }}, \"sourceSize\": {{ \"w\": {}, \"h\": {} }} }}{comma}",
                f.frame,
                f.duration_ms,
                f.x,
                f.y,
                f.width,
                f.height,
                f.trimmed_offset_x,
                f.trimmed_offset_y,
                f.source_width,
                f.source_height
            );
        }
        s.push_str("  ],\n  \"tags\": [\n");
        for (i, t) in self.tags.iter().enumerate() {
            let comma = if i + 1 < self.tags.len() { "," } else { "" };
            let escaped = escape_json_str(&t.name);
            let _ = writeln!(
                s,
                "    {{ \"name\": \"{escaped}\", \"from\": {}, \"to\": {} }}{comma}",
                t.start_frame, t.end_frame
            );
        }
        s.push_str("  ]\n}\n");
        s
    }
}

fn escape_json_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Renders every frame in `range` (or `0..total_frames`) into 8-bit sRGB RGBA frames.
pub fn render_animation_frames(
    timeline: &Timeline,
    doc: &Document,
    range: Option<(u32, u32)>,
) -> Result<Vec<RenderedFrame>, AnimError> {
    if timeline.total_frames == 0 {
        return Err(AnimError::EmptyTimeline);
    }
    let (start, end) = match range {
        Some((s, e)) => {
            if e >= timeline.total_frames || e < s {
                return Err(AnimError::FrameOutOfRange {
                    frame: e.max(s),
                    total_frames: timeline.total_frames,
                });
            }
            (s, e)
        }
        None => (0, timeline.total_frames - 1),
    };

    let mut out = Vec::with_capacity((end - start + 1) as usize);
    for frame in start..=end {
        let linear = render_clean_frame_rgba(timeline, doc, frame);
        let mut rgba8 = Vec::with_capacity(linear.len() * 4);
        for px in linear {
            let srgb = LinearRgba {
                r: px[0],
                g: px[1],
                b: px[2],
                a: px[3],
            }
            .to_srgb_u8();
            rgba8.extend_from_slice(&srgb);
        }
        out.push(RenderedFrame {
            frame,
            width: doc.width,
            height: doc.height,
            rgba8,
        });
    }
    Ok(out)
}

/// Encodes an RGBA8 image slice into in-memory PNG bytes.
pub fn encode_rgba8_png(width: u32, height: u32, rgba8: &[u8]) -> Result<Vec<u8>, AnimError> {
    if width == 0 || height == 0 {
        return Err(AnimError::InvalidConfig("PNG dimensions must be > 0"));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(AnimError::Overflow("PNG buffer size"))?;
    if rgba8.len() != expected {
        return Err(AnimError::InvalidConfig(
            "RGBA8 byte length does not match width * height * 4",
        ));
    }
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| AnimError::PngEncode(e.to_string()))?;
        writer
            .write_image_data(rgba8)
            .map_err(|e| AnimError::PngEncode(e.to_string()))?;
    }
    Ok(png_bytes)
}

/// Exports `frames` as sequentially numbered PNG files (`<prefix>_0000.png`, ...).
pub fn export_png_sequence(
    frames: &[RenderedFrame],
    dir: &Path,
    prefix: &str,
) -> Result<Vec<PathBuf>, AnimError> {
    if frames.is_empty() {
        return Err(AnimError::EmptyTimeline);
    }
    std::fs::create_dir_all(dir)?;
    let mut paths = Vec::with_capacity(frames.len());
    for f in frames {
        let path = dir.join(format!("{prefix}_{:04}.png", f.frame));
        let png = encode_rgba8_png(f.width, f.height, &f.rgba8)?;
        std::fs::write(&path, png)?;
        paths.push(path);
    }
    Ok(paths)
}

struct PreparedSprite<'a> {
    src: &'a RenderedFrame,
    off_x: u32,
    off_y: u32,
    crop_w: u32,
    crop_h: u32,
}

/// One individual layer exported as its own sprite sheet atlas sharing uniform dimensions.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerSpriteSheetOutput {
    pub layer_name: String,
    pub file_stem: String,
    pub sheet: SpriteSheetOutput,
}

/// Packs rendered frames into a sprite sheet atlas and generates its [`SpriteSheetManifest`].
pub fn build_sprite_sheet(
    timeline: &Timeline,
    frames: &[RenderedFrame],
    cfg: &SpriteSheetConfig,
) -> Result<SpriteSheetOutput, AnimError> {
    if frames.is_empty() {
        return Err(AnimError::EmptyTimeline);
    }
    let crops: Vec<(u32, u32, u32, u32)> = frames
        .iter()
        .map(|f| {
            if cfg.trim_transparent {
                trim_bounds(f)
            } else {
                (0, 0, f.width, f.height)
            }
        })
        .collect();
    build_sprite_sheet_with_crops(timeline, frames, &crops, cfg)
}

fn build_sprite_sheet_with_crops(
    timeline: &Timeline,
    frames: &[RenderedFrame],
    crops: &[(u32, u32, u32, u32)],
    cfg: &SpriteSheetConfig,
) -> Result<SpriteSheetOutput, AnimError> {
    if frames.is_empty() {
        return Err(AnimError::EmptyTimeline);
    }
    if frames.len() != crops.len() {
        return Err(AnimError::InvalidConfig("crop table length mismatch"));
    }

    let prepared: Vec<PreparedSprite<'_>> = frames
        .iter()
        .zip(crops.iter())
        .map(|(f, &(ox, oy, cw, ch))| PreparedSprite {
            src: f,
            off_x: ox,
            off_y: oy,
            crop_w: cw.max(1),
            crop_h: ch.max(1),
        })
        .collect();

    let pad = cfg.padding_px;
    let duration_ms = ((1000.0 / timeline.fps.max(0.1)).round() as u32).max(1);
    let mut placements: Vec<(u32, u32)> = Vec::with_capacity(prepared.len());
    let (mut sheet_w, mut sheet_h) = match cfg.layout {
        SpriteSheetLayout::HorizontalStrip => {
            let mut x = pad;
            let mut max_h = 1u32;
            for p in &prepared {
                placements.push((x, pad));
                x = x.saturating_add(p.crop_w).saturating_add(pad);
                max_h = max_h.max(p.crop_h);
            }
            (x.max(1), max_h.saturating_add(pad.saturating_mul(2)))
        }
        SpriteSheetLayout::VerticalStrip => {
            let mut y = pad;
            let mut max_w = 1u32;
            for p in &prepared {
                placements.push((pad, y));
                y = y.saturating_add(p.crop_h).saturating_add(pad);
                max_w = max_w.max(p.crop_w);
            }
            (max_w.saturating_add(pad.saturating_mul(2)), y.max(1))
        }
        SpriteSheetLayout::Grid { columns, rows } => {
            let n = (prepared.len() as u32).max(1);
            let cols = match (columns, rows) {
                (Some(c), _) => c.max(1),
                (None, Some(r)) => n.div_ceil(r.max(1)).max(1),
                (None, None) => (n as f32).sqrt().ceil().max(1.0) as u32,
            };
            let cell_w = prepared.iter().map(|p| p.crop_w).max().unwrap_or(1);
            let cell_h = prepared.iter().map(|p| p.crop_h).max().unwrap_or(1);
            let min_rows = n.div_ceil(cols).max(1);
            let rows = rows.map_or(min_rows, |r| r.max(min_rows));
            let stride_x = cell_w
                .checked_add(pad)
                .ok_or(AnimError::Overflow("sheet stride x"))?;
            let stride_y = cell_h
                .checked_add(pad)
                .ok_or(AnimError::Overflow("sheet stride y"))?;
            for idx in 0..prepared.len() {
                let c = (idx as u32) % cols;
                let r = (idx as u32) / cols;
                let x = pad
                    .checked_add(
                        c.checked_mul(stride_x)
                            .ok_or(AnimError::Overflow("sheet cell x"))?,
                    )
                    .ok_or(AnimError::Overflow("sheet cell x"))?;
                let y = pad
                    .checked_add(
                        r.checked_mul(stride_y)
                            .ok_or(AnimError::Overflow("sheet cell y"))?,
                    )
                    .ok_or(AnimError::Overflow("sheet cell y"))?;
                placements.push((x, y));
            }
            let w = cols
                .checked_mul(cell_w)
                .and_then(|cw| {
                    (cols + 1)
                        .checked_mul(pad)
                        .and_then(|pw| cw.checked_add(pw))
                })
                .ok_or(AnimError::Overflow("sprite sheet width"))?;
            let h = rows
                .checked_mul(cell_h)
                .and_then(|ch| {
                    (rows + 1)
                        .checked_mul(pad)
                        .and_then(|ph| ch.checked_add(ph))
                })
                .ok_or(AnimError::Overflow("sprite sheet height"))?;
            (w.max(1), h.max(1))
        }
        SpriteSheetLayout::PackedShelf => {
            let total_area: u64 = prepared
                .iter()
                .map(|p| u64::from(p.crop_w + pad) * u64::from(p.crop_h + pad))
                .sum();
            let max_item_w = prepared.iter().map(|p| p.crop_w).max().unwrap_or(1);
            let target_w = ((total_area as f64).sqrt().ceil() as u32)
                .max(max_item_w + pad * 2)
                .max(1);
            let mut cur_x = pad;
            let mut cur_y = pad;
            let mut shelf_h = 0u32;
            let mut used_w = pad;
            for p in &prepared {
                if cur_x > pad && cur_x + p.crop_w + pad > target_w {
                    cur_x = pad;
                    cur_y = cur_y.saturating_add(shelf_h).saturating_add(pad);
                    shelf_h = 0;
                }
                placements.push((cur_x, cur_y));
                cur_x = cur_x.saturating_add(p.crop_w).saturating_add(pad);
                used_w = used_w.max(cur_x);
                shelf_h = shelf_h.max(p.crop_h);
            }
            (
                used_w.max(1),
                cur_y.saturating_add(shelf_h).saturating_add(pad),
            )
        }
    };

    if cfg.power_of_two {
        sheet_w = sheet_w.next_power_of_two();
        sheet_h = sheet_h.next_power_of_two();
    }

    let total_bytes = (sheet_w as usize)
        .checked_mul(sheet_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(AnimError::Overflow("sprite sheet RGBA buffer"))?;
    let mut sheet_rgba = vec![0u8; total_bytes];

    let mut frame_rects = Vec::with_capacity(prepared.len());
    for (p, &(dst_x, dst_y)) in prepared.iter().zip(placements.iter()) {
        blit_cropped_rgba8(
            &p.src.rgba8,
            p.src.width,
            p.off_x,
            p.off_y,
            p.crop_w,
            p.crop_h,
            &mut sheet_rgba,
            sheet_w,
            dst_x,
            dst_y,
        );
        frame_rects.push(SpriteFrameRect {
            frame: p.src.frame,
            duration_ms,
            x: dst_x,
            y: dst_y,
            width: p.crop_w,
            height: p.crop_h,
            trimmed_offset_x: p.off_x,
            trimmed_offset_y: p.off_y,
            source_width: p.src.width,
            source_height: p.src.height,
        });
    }

    Ok(SpriteSheetOutput {
        width: sheet_w,
        height: sheet_h,
        rgba8: sheet_rgba,
        manifest: SpriteSheetManifest {
            sheet_width: sheet_w,
            sheet_height: sheet_h,
            fps: timeline.fps,
            frames: frame_rects,
            tags: timeline.tags.clone(),
        },
    })
}

/// Renders and exports `<dir>/<stem>.png` + `<dir>/<stem>.json` sprite sheet artifacts.
pub fn export_sprite_sheet_files(
    timeline: &Timeline,
    doc: &Document,
    cfg: &SpriteSheetConfig,
    dir: &Path,
    stem: &str,
) -> Result<(PathBuf, PathBuf, SpriteSheetManifest), AnimError> {
    let frames = render_animation_frames(timeline, doc, cfg.frame_range)?;
    let sheet = build_sprite_sheet(timeline, &frames, cfg)?;
    std::fs::create_dir_all(dir)?;

    let png_path = dir.join(format!("{stem}.png"));
    let json_path = dir.join(format!("{stem}.json"));

    let png_bytes = encode_rgba8_png(sheet.width, sheet.height, &sheet.rgba8)?;
    std::fs::write(&png_path, png_bytes)?;
    std::fs::write(&json_path, sheet.manifest.to_json())?;

    Ok((png_path, json_path, sheet.manifest))
}

/// Renders one separate sprite sheet per visible raster layer across animation frames, sharing
/// identical output sheet dimensions and aligned per-frame rects across all layers.
pub fn build_per_layer_sprite_sheets(
    timeline: &Timeline,
    frame_docs: &std::collections::BTreeMap<u32, Document>,
    fallback_doc: &Document,
    cfg: &SpriteSheetConfig,
) -> Result<Vec<LayerSpriteSheetOutput>, AnimError> {
    if timeline.total_frames == 0 {
        return Err(AnimError::EmptyTimeline);
    }
    let (start, end) = match cfg.frame_range {
        Some((s, e)) => {
            if e >= timeline.total_frames || e < s {
                return Err(AnimError::FrameOutOfRange {
                    frame: e.max(s),
                    total_frames: timeline.total_frames,
                });
            }
            (s, e)
        }
        None => (0, timeline.total_frames - 1),
    };

    // Collect distinct raster layer slots keyed by `(layer.name, duplicate_rank)` in draw order.
    let mut ordered_keys: Vec<(String, usize)> = Vec::new();
    let mut seen_keys: std::collections::HashSet<(String, usize)> =
        std::collections::HashSet::new();
    for frame in start..=end {
        let doc = frame_docs.get(&frame).unwrap_or(fallback_doc);
        let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        collect_raster_slot_keys(&doc.layers, &mut counts, &mut ordered_keys, &mut seen_keys);
    }
    if ordered_keys.is_empty() {
        return Err(AnimError::InvalidConfig("no exportable raster layers"));
    }

    let frame_count = (end - start + 1) as usize;
    let mut per_layer_frames: Vec<(String, Vec<RenderedFrame>)> = ordered_keys
        .iter()
        .map(|(name, _)| (name.clone(), Vec::with_capacity(frame_count)))
        .collect();

    for frame in start..=end {
        let doc = frame_docs.get(&frame).unwrap_or(fallback_doc);
        let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut by_key: std::collections::HashMap<(String, usize), &layer_psd::Layer> =
            std::collections::HashMap::new();
        map_raster_slots_by_key(&doc.layers, &mut counts, &mut by_key);

        let blank_len = (doc.width.max(1) as usize)
            .checked_mul(doc.height.max(1) as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(AnimError::Overflow("frame RGBA buffer"))?;

        for (slot_idx, key) in ordered_keys.iter().enumerate() {
            let rgba8 = if let Some(layer) = by_key.get(key) {
                if layer.visible {
                    let mut single_doc = Document::new(doc.width.max(1), doc.height.max(1))
                        .map_err(|_| AnimError::InvalidConfig("invalid export dimensions"))?;
                    single_doc.layers.clear();
                    let mut cloned = (*layer).clone();
                    cloned.visible = true;
                    cloned.clipping_mask = false;
                    single_doc.layers.push(cloned);
                    single_doc.flatten_srgb_u8()
                } else {
                    vec![0u8; blank_len]
                }
            } else {
                vec![0u8; blank_len]
            };
            per_layer_frames[slot_idx].1.push(RenderedFrame {
                frame,
                width: doc.width.max(1),
                height: doc.height.max(1),
                rgba8,
            });
        }
    }

    // Drop completely invisible layers only if unused? Keep all layers that had any visible instance,
    // or all discovered layers so every layer stays consistent across exports.
    let mut shared_crops: Vec<(u32, u32, u32, u32)> = Vec::with_capacity(frame_count);
    for fi in 0..frame_count {
        let base_w = per_layer_frames[0].1[fi].width;
        let base_h = per_layer_frames[0].1[fi].height;
        if cfg.trim_transparent {
            let mut min_x = base_w;
            let mut min_y = base_h;
            let mut max_x = 0u32;
            let mut max_y = 0u32;
            for (_, frames) in &per_layer_frames {
                let f = &frames[fi];
                let (ox, oy, cw, ch) = trim_bounds(f);
                // Ignore dummy (0,0,1,1) empty sentinel when checking alpha directly:
                let has_alpha = f.rgba8.as_chunks::<4>().0.iter().any(|px| px[3] > 0);
                if has_alpha {
                    min_x = min_x.min(ox);
                    min_y = min_y.min(oy);
                    max_x = max_x.max(ox + cw);
                    max_y = max_y.max(oy + ch);
                }
            }
            if min_x < max_x && min_y < max_y {
                shared_crops.push((min_x, min_y, max_x - min_x, max_y - min_y));
            } else {
                shared_crops.push((0, 0, 1, 1));
            }
        } else {
            shared_crops.push((0, 0, base_w, base_h));
        }
    }

    let mut used_stems: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut results = Vec::with_capacity(per_layer_frames.len());
    for (layer_name, frames) in per_layer_frames {
        let sheet = build_sprite_sheet_with_crops(timeline, &frames, &shared_crops, cfg)?;
        let raw_stem = sanitize_zip_stem(&layer_name);
        let cnt = used_stems.entry(raw_stem.clone()).or_insert(0);
        *cnt += 1;
        let file_stem = if *cnt == 1 {
            raw_stem
        } else {
            format!("{raw_stem}_{}", *cnt)
        };
        results.push(LayerSpriteSheetOutput {
            layer_name,
            file_stem,
            sheet,
        });
    }
    Ok(results)
}

/// Exports pre-rendered RGBA8 frames (`width x height`) as numbered `.png` files into `out_dir`.
pub fn export_3d_png_sequence(
    frames_rgba8: &[Vec<u8>],
    width: u32,
    height: u32,
    out_dir: &Path,
    stem: &str,
) -> Result<Vec<PathBuf>, AnimError> {
    if frames_rgba8.is_empty() {
        return Err(AnimError::InvalidConfig("no 3D turntable frames to export"));
    }
    std::fs::create_dir_all(out_dir)?;
    let mut written = Vec::with_capacity(frames_rgba8.len());
    let clean_stem = if stem.trim().is_empty() {
        "turntable"
    } else {
        stem.trim()
    };
    for (idx, rgba) in frames_rgba8.iter().enumerate() {
        let bytes = encode_rgba8_png(width, height, rgba)?;
        let out_path = out_dir.join(format!("{clean_stem}_{:04}.png", idx + 1));
        std::fs::write(&out_path, bytes)?;
        written.push(out_path);
    }
    Ok(written)
}

/// Encodes pre-rendered RGBA8 turntable frames (`width x height`) into a looping GIF file at `out_path`.
pub fn export_3d_turntable_gif(
    frames_rgba8: &[Vec<u8>],
    width: u32,
    height: u32,
    fps: f32,
    out_path: &Path,
) -> Result<(), AnimError> {
    let delay_cs = (100.0 / fps.clamp(1.0, 60.0)).round().clamp(2.0, 500.0) as u16;
    let gif_bytes = crate::gif::encode_animated_gif(frames_rgba8, width, height, delay_cs)?;
    write_file_ensuring_parent(out_path, &gif_bytes)?;
    Ok(())
}

fn collect_raster_slot_keys(
    layers: &[layer_psd::Layer],
    counts: &mut std::collections::HashMap<String, usize>,
    ordered: &mut Vec<(String, usize)>,
    seen: &mut std::collections::HashSet<(String, usize)>,
) {
    for layer in layers {
        match &layer.kind {
            layer_psd::LayerKind::Group { children } => {
                collect_raster_slot_keys(children, counts, ordered, seen);
            }
            layer_psd::LayerKind::Raster(_) => {
                let rank = counts.entry(layer.name.clone()).or_insert(0);
                let key = (layer.name.clone(), *rank);
                *rank += 1;
                if seen.insert(key.clone()) {
                    ordered.push(key);
                }
            }
            layer_psd::LayerKind::Adjustment(_) => {}
        }
    }
}

fn map_raster_slots_by_key<'a>(
    layers: &'a [layer_psd::Layer],
    counts: &mut std::collections::HashMap<String, usize>,
    out: &mut std::collections::HashMap<(String, usize), &'a layer_psd::Layer>,
) {
    for layer in layers {
        match &layer.kind {
            layer_psd::LayerKind::Group { children } => {
                map_raster_slots_by_key(children, counts, out);
            }
            layer_psd::LayerKind::Raster(_) => {
                let rank = counts.entry(layer.name.clone()).or_insert(0);
                let key = (layer.name.clone(), *rank);
                *rank += 1;
                out.insert(key, layer);
            }
            layer_psd::LayerKind::Adjustment(_) => {}
        }
    }
}

fn trim_bounds(frame: &RenderedFrame) -> (u32, u32, u32, u32) {
    let mut min_x = frame.width;
    let mut min_y = frame.height;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    for y in 0..frame.height {
        for x in 0..frame.width {
            let idx = ((y as usize) * (frame.width as usize) + (x as usize)) * 4;
            if frame.rgba8[idx + 3] > 0 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x + 1);
                max_y = max_y.max(y + 1);
            }
        }
    }
    if min_x < max_x && min_y < max_y {
        (min_x, min_y, max_x - min_x, max_y - min_y)
    } else {
        (0, 0, 1, 1)
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_cropped_rgba8(
    src: &[u8],
    src_stride_px: u32,
    sx: u32,
    sy: u32,
    cw: u32,
    ch: u32,
    dst: &mut [u8],
    dst_stride_px: u32,
    dx: u32,
    dy: u32,
) {
    let copy_bytes = (cw as usize) * 4;
    for row in 0..ch {
        let s_off = (((sy + row) as usize) * (src_stride_px as usize) + (sx as usize)) * 4;
        let d_off = (((dy + row) as usize) * (dst_stride_px as usize) + (dx as usize)) * 4;
        if s_off + copy_bytes <= src.len() && d_off + copy_bytes <= dst.len() {
            dst[d_off..d_off + copy_bytes].copy_from_slice(&src[s_off..s_off + copy_bytes]);
        }
    }
}

/// Renders all frames from per-frame independent documents, falling back to `fallback_doc` if omitted.
pub fn render_per_frame_animation_frames(
    timeline: &Timeline,
    frame_docs: &std::collections::BTreeMap<u32, Document>,
    fallback_doc: &Document,
    range: Option<(u32, u32)>,
) -> Result<Vec<RenderedFrame>, AnimError> {
    if timeline.total_frames == 0 {
        return Err(AnimError::EmptyTimeline);
    }
    let (start, end) = match range {
        Some((s, e)) => {
            if e >= timeline.total_frames || e < s {
                return Err(AnimError::FrameOutOfRange {
                    frame: e.max(s),
                    total_frames: timeline.total_frames,
                });
            }
            (s, e)
        }
        None => (0, timeline.total_frames - 1),
    };

    let mut out = Vec::with_capacity((end - start + 1) as usize);
    for frame in start..=end {
        let doc = frame_docs.get(&frame).unwrap_or(fallback_doc);
        out.push(RenderedFrame {
            frame,
            width: doc.width,
            height: doc.height,
            rgba8: doc.flatten_srgb_u8(),
        });
    }
    Ok(out)
}

/// Exports enabled layers from `doc` as separate named PNG files inside a `.zip` archive.
///
/// Any layer or group whose ID appears in `excluded_ids` is skipped (skipping a group skips
/// all of its descendants). Each PNG inherits its layer name (deduplicated with `_N` suffixes).
pub fn export_layers_zip(
    doc: &Document,
    excluded_ids: &std::collections::HashSet<layer_psd::LayerId>,
    include_hidden: bool,
    zip_path: &Path,
) -> Result<Vec<String>, AnimError> {
    let mut used_names: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    collect_layer_png_entries(
        doc.width,
        doc.height,
        &doc.layers,
        excluded_ids,
        include_hidden,
        &mut used_names,
        &mut entries,
    )?;
    if entries.is_empty() {
        return Err(AnimError::InvalidConfig(
            "no exportable raster layers enabled",
        ));
    }

    let exported_names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
    let zip_bytes = build_zip_archive(&entries);
    write_file_ensuring_parent(zip_path, &zip_bytes)?;
    Ok(exported_names)
}

fn collect_layer_png_entries(
    width: u32,
    height: u32,
    layers: &[layer_psd::Layer],
    excluded_ids: &std::collections::HashSet<layer_psd::LayerId>,
    include_hidden: bool,
    used_names: &mut std::collections::HashMap<String, usize>,
    out: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), AnimError> {
    for layer in layers {
        if excluded_ids.contains(&layer.id) {
            continue;
        }
        if !include_hidden && !layer.visible {
            continue;
        }
        match &layer.kind {
            layer_psd::LayerKind::Group { children } => {
                collect_layer_png_entries(
                    width,
                    height,
                    children,
                    excluded_ids,
                    include_hidden,
                    used_names,
                    out,
                )?;
            }
            layer_psd::LayerKind::Raster(_grid) => {
                let mut single_doc = Document::new(width.max(1), height.max(1))
                    .map_err(|_| AnimError::InvalidConfig("invalid export dimensions"))?;
                single_doc.layers.clear();
                let mut cloned = layer.clone();
                cloned.visible = true;
                cloned.clipping_mask = false;
                single_doc.layers.push(cloned);

                let rgba8 = single_doc.flatten_srgb_u8();
                let png_bytes = encode_rgba8_png(width, height, &rgba8)?;
                let base = sanitize_zip_stem(&layer.name);
                let count = used_names.entry(base.clone()).or_insert(0);
                *count += 1;
                let file_name = if *count == 1 {
                    format!("{base}.png")
                } else {
                    format!("{base}_{}.png", *count)
                };
                out.push((file_name, png_bytes));
            }
            layer_psd::LayerKind::Adjustment(_) => {}
        }
    }
    Ok(())
}

fn sanitize_zip_stem(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ => c,
        })
        .collect();
    if cleaned.is_empty() {
        "layer".to_string()
    } else {
        cleaned
    }
}

/// Builds a standard uncompressed (`STORE`, method `0`) ZIP archive containing `entries`.
#[must_use]
pub fn build_zip_archive(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(data);
        let size = data.len() as u32;
        let local_off = out.len() as u32;

        // Local file header (30 bytes + name + data)
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // compression = 0 (STORE)
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header (46 bytes + name)
        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd.extend_from_slice(&0u16.to_le_bytes()); // compression = 0
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&local_off.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);

    // End of central directory (22 bytes)
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_archive_structural_invariants_and_crc32_match_spec() {
        // Known IEEE CRC-32 test vector: CRC32(b"123456789") == 0xCBF43926.
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);

        let entries = vec![
            ("layer_a.txt".to_string(), b"123456789".to_vec()),
            ("layer_b.txt".to_string(), b"hello-zip".to_vec()),
        ];
        let zip = build_zip_archive(&entries);

        // End of Central Directory (EOCD) signature sits at tail (`len - 22`).
        assert!(zip.len() >= 22);
        let eocd_start = zip.len() - 22;
        assert_eq!(&zip[eocd_start..eocd_start + 4], b"PK\x05\x06");

        let disk_entries = u16::from_le_bytes([zip[eocd_start + 8], zip[eocd_start + 9]]);
        let total_entries = u16::from_le_bytes([zip[eocd_start + 10], zip[eocd_start + 11]]);
        let cd_size = u32::from_le_bytes(zip[eocd_start + 12..eocd_start + 16].try_into().unwrap());
        let cd_offset =
            u32::from_le_bytes(zip[eocd_start + 16..eocd_start + 20].try_into().unwrap()) as usize;

        assert_eq!(disk_entries, 2);
        assert_eq!(total_entries, 2);
        assert_eq!(cd_offset + cd_size as usize, eocd_start);

        // Central directory starts directly with PK\x01\x02 and matching first-entry CRC.
        assert_eq!(&zip[cd_offset..cd_offset + 4], b"PK\x01\x02");
        let cd_crc = u32::from_le_bytes(zip[cd_offset + 16..cd_offset + 20].try_into().unwrap());
        assert_eq!(cd_crc, 0xCBF4_3926);
    }
}
