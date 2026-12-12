//! Custom lossless `.slop` project format storing per-frame layer documents,
//! sparse raster tiles + wet medium state, animation timeline metadata,
//! and per-layer/per-group ZIP export exclusions.
//!
//! Two wire versions coexist, auto-detected by [`decode_slop_project`] from
//! the header magic:
//! - **v1** (`SLOP0001`): the original uncompressed format — every legacy
//!   `.slop` file remains readable forever, no migration needed. Its writer
//!   is preserved as [`encode_slop_project_v1`] for fixtures/migration tests.
//! - **v2** (`SLOP\x02`, see [`crate::project_v2`]): the production format
//!   written by [`encode_slop_project`] — empty-tile elision, adaptive
//!   RGBA8/RGBA16F tile packing, planar channel layout + `flate2`
//!   compression, and content-addressed asset deduplication. Opening a v1
//!   project and re-saving it upgrades the file to v2 on disk.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use layer_psd::{BlendMode, Document, Layer, LayerId, LayerKind, ValueCorrection};
use paint_core::wet_paint::SurfaceMedium;
use paint_core::{TILE_SIZE, TileCoord, TileGrid};
use paint_pigment::LinearRgba;

use crate::onion_skin::OnionStepMode;
use crate::project_v2;
use crate::timeline::{
    AnimCel, AnimError, AnimTrack, AudioCueMarker, FrameTag, PlaybackLoopMode, Timeline,
};

const PROJECT_MAGIC: &[u8; 8] = b"SLOP0001";

/// Complete saveable studio project holding per-frame independent layer documents.
#[derive(Debug, Clone)]
pub struct SlopProject {
    pub width: u32,
    pub height: u32,
    pub timeline: Timeline,
    /// Per-frame layer stacks (`0..total_frames`).
    pub frame_docs: BTreeMap<u32, Document>,
    /// Layer/Group IDs excluded from PNG-ZIP export.
    pub export_excluded: HashSet<LayerId>,
    /// Deduplicated font asset table: content hash (FNV-1a-64, see
    /// [`slop_font_asset_id`]) -> font file bytes. Text layers reference
    /// entries through [`layer_psd::TextBoxSpec::font_asset_id`]; `None`
    /// selects the application's bundled fallback font. `.slop` v1 files
    /// carry no fonts (they predate text layers).
    pub fonts: BTreeMap<u64, Vec<u8>>,
}

/// Content hash used to key font bytes in a `.slop` v2 project's font asset
/// table ([`SlopProject::fonts`] / `TextBoxSpec::font_asset_id`): FNV-1a-64
/// over the raw font file bytes.
#[must_use]
pub fn slop_font_asset_id(bytes: &[u8]) -> u64 {
    project_v2::fnv1a64(bytes)
}

/// Saves `project` to disk in the lossless custom `.slop` binary format.
pub fn save_slop_project(project: &SlopProject, path: &Path) -> Result<(), AnimError> {
    let bytes = encode_slop_project(project)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Loads a [`SlopProject`] from disk, validating headers and chunk bounds.
pub fn load_slop_project(path: &Path) -> Result<SlopProject, AnimError> {
    let bytes = std::fs::read(path)?;
    decode_slop_project(&bytes)
}

/// Serializes `project` to an in-memory compact `.slop` v2 byte buffer
/// (magic `SLOP\x02`: empty-tile elision, adaptive RGBA8/RGBA16F tile
/// packing, planar channel layout + deflate compression, content-addressed
/// asset dedup). All new saves use this; [`decode_slop_project`]
/// auto-detects v1 vs v2 on load.
pub fn encode_slop_project(project: &SlopProject) -> Result<Vec<u8>, AnimError> {
    project_v2::encode_slop_project_v2(project)
}

/// Serializes `project` to the legacy uncompressed `.slop` v1 byte buffer
/// (magic `SLOP0001`, per-pixel linear-f32 tiles).
///
/// Preserved for compatibility fixtures and migration tests: every existing
/// v1 file stays readable through [`decode_slop_project`]'s auto-detection,
/// and re-saving a loaded v1 project via [`encode_slop_project`] upgrades it
/// to v2 on disk. Note that the v1 writer does **not** persist editable
/// text-layer metadata (`Layer::text_data`) or fonts — save through
/// [`encode_slop_project`] (v2) to keep text layers re-editable.
pub fn encode_slop_project_v1(project: &SlopProject) -> Result<Vec<u8>, AnimError> {
    let mut w = Vec::with_capacity(64 * 1024);
    w.extend_from_slice(PROJECT_MAGIC);
    write_u32(&mut w, project.width);
    write_u32(&mut w, project.height);
    encode_timeline_meta(&mut w, &project.timeline);
    encode_exclusions(&mut w, &project.export_excluded);

    // Per-frame layer documents.
    write_u32(&mut w, project.frame_docs.len() as u32);
    for (&frame_idx, doc) in &project.frame_docs {
        write_u32(&mut w, frame_idx);
        encode_document(&mut w, doc)?;
    }

    Ok(w)
}

/// Writes timeline metadata (playback, onion skin, tracks/cels, tags, cues)
/// in the shared v1/v2 field order.
pub(crate) fn encode_timeline_meta(w: &mut Vec<u8>, tl: &Timeline) {
    write_f32(w, tl.fps);
    write_u32(w, tl.total_frames);
    write_u32(w, tl.playback.current_frame);
    w.push(match tl.playback.loop_mode {
        PlaybackLoopMode::Loop => 0,
        PlaybackLoopMode::PingPong => 1,
        PlaybackLoopMode::Once => 2,
    });
    write_opt_range(w, tl.playback.play_range);

    // Onion skin config.
    w.push(u8::from(tl.onion_skin.enabled));
    write_u32(w, tl.onion_skin.prev_frames);
    write_u32(w, tl.onion_skin.next_frames);
    write_rgba(w, tl.onion_skin.prev_tint);
    write_rgba(w, tl.onion_skin.next_tint);
    write_f32(w, tl.onion_skin.base_opacity);
    write_f32(w, tl.onion_skin.falloff_exponent);
    write_f32(w, tl.onion_skin.tint_strength);
    w.push(u8::from(tl.onion_skin.behind_current));
    w.push(match tl.onion_skin.step_mode {
        OnionStepMode::AllFrames => 0,
        OnionStepMode::KeyframesOnly => 1,
    });

    // Tracks & cels.
    write_u32(w, tl.tracks.len() as u32);
    for track in &tl.tracks {
        write_u64(w, track.id);
        write_str(w, &track.name);
        w.push(u8::from(track.visible));
        w.push(u8::from(track.locked));
        write_u32(w, track.cels.len() as u32);
        for cel in &track.cels {
            write_u64(w, cel.id);
            write_u32(w, cel.start_frame);
            write_u32(w, cel.duration);
            match cel.layer_id {
                Some(lid) => {
                    w.push(1);
                    write_u64(w, lid.0);
                }
                None => w.push(0),
            }
            match &cel.label {
                Some(lbl) => {
                    w.push(1);
                    write_str(w, lbl);
                }
                None => w.push(0),
            }
        }
    }

    // Tags & cues.
    write_u32(w, tl.tags.len() as u32);
    for tag in &tl.tags {
        write_str(w, &tag.name);
        write_u32(w, tag.start_frame);
        write_u32(w, tag.end_frame);
        w.extend_from_slice(&tag.color);
    }
    write_u32(w, tl.cues.len() as u32);
    for cue in &tl.cues {
        write_u32(w, cue.frame);
        write_str(w, &cue.label);
        write_f32(w, cue.offset_sec);
    }
}

/// Writes the export-exclusion set in the shared v1/v2 field order.
pub(crate) fn encode_exclusions(w: &mut Vec<u8>, excluded: &HashSet<LayerId>) {
    write_u32(w, excluded.len() as u32);
    for id in excluded {
        write_u64(w, id.0);
    }
}

/// Deserializes a `.slop` project buffer, auto-detecting the format version
/// from the header magic: `SLOP0001` = legacy v1 (uncompressed),
/// `SLOP\x02` = compact v2. Truncated headers, bad magic bytes, and corrupt
/// payloads all return typed [`AnimError`]s without panicking.
pub fn decode_slop_project(bytes: &[u8]) -> Result<SlopProject, AnimError> {
    if !bytes.starts_with(b"SLOP") {
        return Err(AnimError::InvalidConfig(
            "invalid .slop project header magic",
        ));
    }
    match bytes.get(4) {
        Some(0x02) => project_v2::decode_slop_project_v2(bytes),
        Some(0x30) if bytes.get(4..8) == Some(&b"0001"[..]) => decode_slop_project_v1(bytes),
        _ => Err(AnimError::InvalidConfig(
            "invalid .slop project header magic",
        )),
    }
}

/// Legacy v1 decoder (magic `SLOP0001`). Preserved byte-for-byte compatible
/// with the original reader so every existing `.slop` file loads identically
/// — layers, pixels, `SurfaceMedium`, timeline/ruler metadata, and export
/// exclusions — with no migration step.
fn decode_slop_project_v1(bytes: &[u8]) -> Result<SlopProject, AnimError> {
    let mut r = Reader::new(bytes);
    let magic = r.read_bytes(8)?;
    if magic != PROJECT_MAGIC {
        return Err(AnimError::InvalidConfig(
            "invalid .slop project header magic",
        ));
    }

    let width = r.read_u32()?;
    let height = r.read_u32()?;
    let timeline = decode_timeline_meta(&mut r)?;
    let export_excluded = decode_exclusions(&mut r)?;

    let doc_count = r.read_u32()? as usize;
    let mut frame_docs = BTreeMap::new();
    for _ in 0..doc_count {
        let frame_idx = r.read_u32()?;
        let doc = decode_document(&mut r, width, height)?;
        frame_docs.insert(frame_idx, doc);
    }

    Ok(SlopProject {
        width,
        height,
        timeline,
        frame_docs,
        export_excluded,
        // v1 predates text layers: no font table, no editable text metadata.
        fonts: BTreeMap::new(),
    })
}

/// Reads timeline metadata (playback, onion skin, tracks/cels, tags, cues)
/// in the shared v1/v2 field order.
pub(crate) fn decode_timeline_meta(r: &mut Reader<'_>) -> Result<Timeline, AnimError> {
    let fps = r.read_f32()?;
    let total_frames = r.read_u32()?;
    let mut timeline = Timeline::new(total_frames.max(1), if fps > 0.0 { fps } else { 24.0 })?;
    timeline.tracks.clear();

    let cur_frame = r.read_u32()?;
    timeline.playback.current_frame = cur_frame.min(timeline.total_frames - 1);
    timeline.playback.loop_mode = match r.read_u8()? {
        1 => PlaybackLoopMode::PingPong,
        2 => PlaybackLoopMode::Once,
        _ => PlaybackLoopMode::Loop,
    };
    timeline.playback.play_range = r.read_opt_range()?;

    timeline.onion_skin.enabled = r.read_u8()? != 0;
    timeline.onion_skin.prev_frames = r.read_u32()?;
    timeline.onion_skin.next_frames = r.read_u32()?;
    timeline.onion_skin.prev_tint = r.read_rgba()?;
    timeline.onion_skin.next_tint = r.read_rgba()?;
    timeline.onion_skin.base_opacity = r.read_f32()?;
    timeline.onion_skin.falloff_exponent = r.read_f32()?;
    timeline.onion_skin.tint_strength = r.read_f32()?;
    timeline.onion_skin.behind_current = r.read_u8()? != 0;
    timeline.onion_skin.step_mode = if r.read_u8()? == 1 {
        OnionStepMode::KeyframesOnly
    } else {
        OnionStepMode::AllFrames
    };

    let track_count = r.read_u32()? as usize;
    for _ in 0..track_count {
        let tid = r.read_u64()?;
        let tname = r.read_str()?;
        let mut track = AnimTrack::new(tid, tname);
        track.visible = r.read_u8()? != 0;
        track.locked = r.read_u8()? != 0;
        let cel_count = r.read_u32()? as usize;
        for _ in 0..cel_count {
            let cid = r.read_u64()?;
            let start_frame = r.read_u32()?;
            let duration = r.read_u32()?.max(1);
            let layer_id = if r.read_u8()? != 0 {
                Some(LayerId(r.read_u64()?))
            } else {
                None
            };
            let label = if r.read_u8()? != 0 {
                Some(r.read_str()?)
            } else {
                None
            };
            let _ = track.insert_cel(AnimCel {
                id: cid,
                start_frame,
                duration,
                layer_id,
                label,
            });
        }
        timeline.tracks.push(track);
    }
    if timeline.tracks.is_empty() {
        timeline.add_track("Track 1");
    }

    let tag_count = r.read_u32()? as usize;
    for _ in 0..tag_count {
        let name = r.read_str()?;
        let start_frame = r.read_u32()?;
        let end_frame = r.read_u32()?;
        let c = r.read_bytes(4)?;
        timeline.tags.push(FrameTag {
            name,
            start_frame,
            end_frame,
            color: [c[0], c[1], c[2], c[3]],
        });
    }
    let cue_count = r.read_u32()? as usize;
    for _ in 0..cue_count {
        let frame = r.read_u32()?;
        let label = r.read_str()?;
        let offset_sec = r.read_f32()?;
        timeline.cues.push(AudioCueMarker {
            frame,
            label,
            offset_sec,
        });
    }

    Ok(timeline)
}

/// Reads the export-exclusion set in the shared v1/v2 field order.
pub(crate) fn decode_exclusions(r: &mut Reader<'_>) -> Result<HashSet<LayerId>, AnimError> {
    let excl_count = r.read_u32()? as usize;
    let mut export_excluded = HashSet::with_capacity(excl_count.min(4096));
    for _ in 0..excl_count {
        export_excluded.insert(LayerId(r.read_u64()?));
    }
    Ok(export_excluded)
}

pub(crate) fn encode_document(w: &mut Vec<u8>, doc: &Document) -> Result<(), AnimError> {
    write_u64(w, doc.active_layer.0);
    write_u64(w, doc.next_layer_id());
    w.push(u8::from(doc.value_check_overlay));
    write_u32(w, doc.layers.len() as u32);
    for layer in &doc.layers {
        encode_layer(w, layer)?;
    }
    Ok(())
}

fn encode_layer(w: &mut Vec<u8>, layer: &Layer) -> Result<(), AnimError> {
    write_u64(w, layer.id.0);
    write_str(w, &layer.name);
    w.push(u8::from(layer.visible));
    write_f32(w, layer.opacity);
    w.push(blend_to_u8(layer.blend_mode));
    w.push(u8::from(layer.alpha_lock));
    w.push(u8::from(layer.clipping_mask));
    w.push(u8::from(layer.wetness_locked));

    match &layer.kind {
        LayerKind::Raster(grid) => {
            w.push(0);
            let tiles = grid.tiles();
            write_u32(w, tiles.len() as u32);
            for (&coord, tile) in tiles {
                write_i32(w, coord.x);
                write_i32(w, coord.y);
                let count = (TILE_SIZE * TILE_SIZE) as usize;
                for i in 0..count {
                    let y = (i / TILE_SIZE as usize) as u32;
                    let x = (i % TILE_SIZE as usize) as u32;
                    let px = tile.get_pixel(x, y).unwrap_or([0.0; 4]);
                    write_f32(w, px[0]);
                    write_f32(w, px[1]);
                    write_f32(w, px[2]);
                    write_f32(w, px[3]);
                }
                for i in 0..count {
                    let y = (i / TILE_SIZE as usize) as u32;
                    let x = (i % TILE_SIZE as usize) as u32;
                    let m = tile.get_medium(x, y).unwrap_or_default();
                    write_f32(w, m.wetness);
                    write_f32(w, m.impasto);
                    write_f32(w, m.pigment_load);
                }
            }
        }
        LayerKind::Group { children } => {
            w.push(1);
            write_u32(w, children.len() as u32);
            for child in children {
                encode_layer(w, child)?;
            }
        }
        LayerKind::Adjustment(corr) => {
            w.push(2);
            encode_correction(w, corr);
        }
    }
    Ok(())
}

pub(crate) fn decode_document(
    r: &mut Reader<'_>,
    width: u32,
    height: u32,
) -> Result<Document, AnimError> {
    let mut doc = Document::new(width.max(1), height.max(1))
        .map_err(|_| AnimError::InvalidConfig("invalid frame document dimensions"))?;
    doc.layers.clear();
    let active_id = LayerId(r.read_u64()?);
    let next_id = r.read_u64()?;
    doc.value_check_overlay = r.read_u8()? != 0;
    let layer_count = r.read_u32()? as usize;
    for _ in 0..layer_count {
        doc.layers.push(decode_layer(r)?);
    }
    if doc.layers.is_empty() {
        doc.add_raster_layer("Layer 1");
    } else {
        doc.active_layer = active_id;
        doc.set_next_layer_id(next_id);
    }
    Ok(doc)
}

fn decode_layer(r: &mut Reader<'_>) -> Result<Layer, AnimError> {
    let id = LayerId(r.read_u64()?);
    let name = r.read_str()?;
    let visible = r.read_u8()? != 0;
    let opacity = r.read_f32()?.clamp(0.0, 1.0);
    let blend_mode = u8_to_blend(r.read_u8()?);
    let alpha_lock = r.read_u8()? != 0;
    let clipping_mask = r.read_u8()? != 0;
    let wetness_locked = r.read_u8()? != 0;
    let kind_tag = r.read_u8()?;

    let kind = match kind_tag {
        0 => {
            let mut grid = TileGrid::new();
            let tile_count = r.read_u32()? as usize;
            let count = (TILE_SIZE * TILE_SIZE) as usize;
            for _ in 0..tile_count {
                let tx = r.read_i32()?;
                let ty = r.read_i32()?;
                let tile = grid.get_or_create_tile(TileCoord { x: tx, y: ty });
                let px_slice = tile.pixels_mut();
                for px in px_slice.iter_mut().take(count) {
                    *px = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
                }
                let med_slice = tile.medium_mut();
                for m in med_slice.iter_mut().take(count) {
                    *m = SurfaceMedium {
                        wetness: r.read_f32()?,
                        impasto: r.read_f32()?,
                        pigment_load: r.read_f32()?,
                        _pad: 0.0,
                    };
                }
            }
            LayerKind::Raster(grid)
        }
        1 => {
            let child_count = r.read_u32()? as usize;
            let mut children = Vec::with_capacity(child_count.min(256));
            for _ in 0..child_count {
                children.push(decode_layer(r)?);
            }
            LayerKind::Group { children }
        }
        2 => LayerKind::Adjustment(decode_correction(r)?),
        _ => return Err(AnimError::InvalidConfig("unknown layer kind tag in .slop")),
    };

    Ok(Layer {
        id,
        name,
        visible,
        opacity,
        blend_mode,
        alpha_lock,
        clipping_mask,
        wetness_locked,
        // v1 files predate text layers; they load with no editable text.
        text_data: None,
        kind,
    })
}

pub(crate) fn encode_correction(w: &mut Vec<u8>, corr: &ValueCorrection) {
    match corr {
        ValueCorrection::BrightnessContrast {
            brightness,
            contrast,
        } => {
            w.push(0);
            write_f32(w, *brightness);
            write_f32(w, *contrast);
        }
        ValueCorrection::Levels {
            in_black,
            gamma,
            in_white,
            out_black,
            out_white,
        } => {
            w.push(1);
            write_f32(w, *in_black);
            write_f32(w, *gamma);
            write_f32(w, *in_white);
            write_f32(w, *out_black);
            write_f32(w, *out_white);
        }
        ValueCorrection::ToneCurve { points } => {
            w.push(2);
            write_u32(w, points.len() as u32);
            for pt in points {
                write_f32(w, pt[0]);
                write_f32(w, pt[1]);
            }
        }
        ValueCorrection::HueSaturation {
            hue_deg,
            saturation,
            lightness,
        } => {
            w.push(3);
            write_f32(w, *hue_deg);
            write_f32(w, *saturation);
            write_f32(w, *lightness);
        }
        ValueCorrection::ColorBalance {
            shadows,
            midtones,
            highlights,
        } => {
            w.push(4);
            for arr in [shadows, midtones, highlights] {
                for &v in arr {
                    write_f32(w, v);
                }
            }
        }
        ValueCorrection::GrayscaleValueMap => w.push(5),
    }
}

pub(crate) fn decode_correction(r: &mut Reader<'_>) -> Result<ValueCorrection, AnimError> {
    match r.read_u8()? {
        0 => Ok(ValueCorrection::BrightnessContrast {
            brightness: r.read_f32()?,
            contrast: r.read_f32()?,
        }),
        1 => Ok(ValueCorrection::Levels {
            in_black: r.read_f32()?,
            gamma: r.read_f32()?,
            in_white: r.read_f32()?,
            out_black: r.read_f32()?,
            out_white: r.read_f32()?,
        }),
        2 => {
            let n = r.read_u32()? as usize;
            let mut points = Vec::with_capacity(n.min(256));
            for _ in 0..n {
                points.push([r.read_f32()?, r.read_f32()?]);
            }
            Ok(ValueCorrection::ToneCurve { points })
        }
        3 => Ok(ValueCorrection::HueSaturation {
            hue_deg: r.read_f32()?,
            saturation: r.read_f32()?,
            lightness: r.read_f32()?,
        }),
        4 => Ok(ValueCorrection::ColorBalance {
            shadows: [r.read_f32()?, r.read_f32()?, r.read_f32()?],
            midtones: [r.read_f32()?, r.read_f32()?, r.read_f32()?],
            highlights: [r.read_f32()?, r.read_f32()?, r.read_f32()?],
        }),
        _ => Ok(ValueCorrection::GrayscaleValueMap),
    }
}

pub(crate) fn blend_to_u8(mode: BlendMode) -> u8 {
    match mode {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
        BlendMode::Screen => 2,
        BlendMode::Overlay => 3,
        BlendMode::Darken => 4,
        BlendMode::Lighten => 5,
        BlendMode::ColorDodge => 6,
        BlendMode::ColorBurn => 7,
        BlendMode::LinearDodge => 8,
        BlendMode::LinearBurn => 9,
        BlendMode::SoftLight => 10,
        BlendMode::HardLight => 11,
        BlendMode::LinearLight => 12,
        BlendMode::Difference => 13,
        BlendMode::Exclusion => 14,
        BlendMode::Hue => 15,
        BlendMode::Saturation => 16,
        BlendMode::Color => 17,
        BlendMode::Luminosity => 18,
    }
}

pub(crate) fn u8_to_blend(v: u8) -> BlendMode {
    match v {
        1 => BlendMode::Multiply,
        2 => BlendMode::Screen,
        3 => BlendMode::Overlay,
        4 => BlendMode::Darken,
        5 => BlendMode::Lighten,
        6 => BlendMode::ColorDodge,
        7 => BlendMode::ColorBurn,
        8 => BlendMode::LinearDodge,
        9 => BlendMode::LinearBurn,
        10 => BlendMode::SoftLight,
        11 => BlendMode::HardLight,
        12 => BlendMode::LinearLight,
        13 => BlendMode::Difference,
        14 => BlendMode::Exclusion,
        15 => BlendMode::Hue,
        16 => BlendMode::Saturation,
        17 => BlendMode::Color,
        18 => BlendMode::Luminosity,
        _ => BlendMode::Normal,
    }
}

pub(crate) fn write_u32(w: &mut Vec<u8>, v: u32) {
    w.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn write_i32(w: &mut Vec<u8>, v: i32) {
    w.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn write_u64(w: &mut Vec<u8>, v: u64) {
    w.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn write_f32(w: &mut Vec<u8>, v: f32) {
    w.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn write_str(w: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    write_u32(w, b.len() as u32);
    w.extend_from_slice(b);
}
pub(crate) fn write_rgba(w: &mut Vec<u8>, c: LinearRgba) {
    write_f32(w, c.r);
    write_f32(w, c.g);
    write_f32(w, c.b);
    write_f32(w, c.a);
}
pub(crate) fn write_opt_range(w: &mut Vec<u8>, r: Option<(u32, u32)>) {
    match r {
        Some((s, e)) => {
            w.push(1);
            write_u32(w, s);
            write_u32(w, e);
        }
        None => w.push(0),
    }
}

pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    pub(crate) fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], AnimError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(AnimError::Overflow("project offset"))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or(AnimError::InvalidConfig(
                "unexpected EOF reading .slop project",
            ))?;
        self.pos = end;
        Ok(slice)
    }
    pub(crate) fn read_u8(&mut self) -> Result<u8, AnimError> {
        Ok(self.read_bytes(1)?[0])
    }
    pub(crate) fn read_u32(&mut self) -> Result<u32, AnimError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub(crate) fn read_i32(&mut self) -> Result<i32, AnimError> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub(crate) fn read_u64(&mut self) -> Result<u64, AnimError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
    pub(crate) fn read_f32(&mut self) -> Result<f32, AnimError> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub(crate) fn read_str(&mut self) -> Result<String, AnimError> {
        let len = self.read_u32()? as usize;
        let b = self.read_bytes(len)?;
        Ok(String::from_utf8_lossy(b).into_owned())
    }
    pub(crate) fn read_rgba(&mut self) -> Result<LinearRgba, AnimError> {
        Ok(LinearRgba {
            r: self.read_f32()?,
            g: self.read_f32()?,
            b: self.read_f32()?,
            a: self.read_f32()?,
        })
    }
    pub(crate) fn read_opt_range(&mut self) -> Result<Option<(u32, u32)>, AnimError> {
        if self.read_u8()? == 0 {
            Ok(None)
        } else {
            Ok(Some((self.read_u32()?, self.read_u32()?)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onion_skin::OnionStepMode;
    use crate::timeline::{AudioCueMarker, FrameTag, PlaybackLoopMode};
    use layer_psd::Layer;
    use paint_core::{CanvasBackground, TileCoord};
    use std::collections::{BTreeMap, HashSet};

    /// Rich project exercising groups, adjustments, blend modes, opacity,
    /// wet medium, onion skin, playback range, tags, cues, and exclusions.
    fn build_rich_project() -> SlopProject {
        let mut doc = Document::new(64, 64).unwrap();
        let base_id = doc.active_layer;
        {
            let layer = doc.find_layer_mut(base_id).unwrap();
            layer.name = "Base Sketch".to_string();
            layer.blend_mode = BlendMode::Multiply;
            layer.opacity = 0.75;
            layer.alpha_lock = true;
            layer.clipping_mask = true;
            if let LayerKind::Raster(grid) = &mut layer.kind {
                let tile = grid.get_or_create_tile(TileCoord { x: 0, y: 0 });
                for (i, px) in tile.pixels_mut().iter_mut().enumerate() {
                    *px = if i % 7 == 0 {
                        [0.2, 0.4, 0.6, 1.0]
                    } else {
                        [0.0; 4]
                    };
                }
                tile.medium_mut()[3].wetness = 0.5;
                tile.medium_mut()[3].impasto = 0.25;
                tile.medium_mut()[3].pigment_load = 0.125;
            }
        }
        doc.value_check_overlay = true;

        let child_a = Layer::new_raster(doc.alloc_id(), "Child A");
        let mut child_b = Layer::new_raster(doc.alloc_id(), "Child B");
        child_b.blend_mode = BlendMode::Screen;
        child_b.opacity = 0.5;
        if let LayerKind::Raster(grid) = &mut child_b.kind {
            grid.set_pixel(5, 6, [0.9, 0.1, 0.2, 0.8]);
        }
        let group_id = doc.alloc_id();
        doc.layers.push(Layer::new_group(
            group_id,
            "Group G",
            vec![child_a, child_b],
        ));

        let mut adjustment = Layer::new_raster(doc.alloc_id(), "Adjust");
        adjustment.kind = LayerKind::Adjustment(ValueCorrection::HueSaturation {
            hue_deg: 30.0,
            saturation: 0.2,
            lightness: -0.1,
        });
        doc.layers.push(adjustment);

        let mut tl = Timeline::new(3, 24.0).unwrap();
        tl.playback.current_frame = 2;
        tl.playback.loop_mode = PlaybackLoopMode::PingPong;
        tl.playback.play_range = Some((1, 3));
        tl.onion_skin.enabled = true;
        tl.onion_skin.prev_frames = 2;
        tl.onion_skin.next_frames = 1;
        tl.onion_skin.prev_tint = LinearRgba {
            r: 0.0,
            g: 0.5,
            b: 1.0,
            a: 1.0,
        };
        tl.onion_skin.next_tint = LinearRgba {
            r: 1.0,
            g: 0.2,
            b: 0.6,
            a: 1.0,
        };
        tl.onion_skin.base_opacity = 0.35;
        tl.onion_skin.falloff_exponent = 1.5;
        tl.onion_skin.tint_strength = 0.8;
        tl.onion_skin.behind_current = true;
        tl.onion_skin.step_mode = OnionStepMode::KeyframesOnly;
        tl.add_tag(FrameTag {
            name: "Intro".to_string(),
            start_frame: 0,
            end_frame: 1,
            color: [255, 128, 0, 255],
        })
        .unwrap();
        tl.cues.push(AudioCueMarker {
            frame: 2,
            label: "click".to_string(),
            offset_sec: 0.5,
        });

        let mut frame_docs = BTreeMap::new();
        frame_docs.insert(0, doc);
        frame_docs.insert(1, Document::new(64, 64).unwrap());

        let mut export_excluded = HashSet::new();
        export_excluded.insert(group_id);

        SlopProject {
            width: 64,
            height: 64,
            timeline: tl,
            frame_docs,
            export_excluded,
            fonts: BTreeMap::new(),
        }
    }

    /// Batch B.2 (1): a v1 `.slop` byte payload — written by the preserved
    /// v1 writer — loads through the auto-detecting reader with every field
    /// (names, hierarchy, blend modes, opacity, pixels, `SurfaceMedium`,
    /// timeline metadata, exclusions) identical.
    #[test]
    fn legacy_v1_payload_round_trips_with_full_fidelity() {
        let project = build_rich_project();
        let v1 = encode_slop_project_v1(&project).unwrap();
        assert!(v1.starts_with(b"SLOP0001"));

        let loaded = decode_slop_project(&v1).unwrap();
        assert_eq!(loaded.width, 64);
        assert_eq!(loaded.height, 64);

        // Timeline metadata.
        let tl = &loaded.timeline;
        assert_eq!(tl.fps, 24.0);
        assert_eq!(tl.total_frames, 3);
        assert_eq!(tl.playback.current_frame, 2);
        assert_eq!(tl.playback.loop_mode, PlaybackLoopMode::PingPong);
        assert_eq!(tl.playback.play_range, Some((1, 3)));
        assert!(tl.onion_skin.enabled);
        assert_eq!(tl.onion_skin.prev_frames, 2);
        assert_eq!(tl.onion_skin.next_frames, 1);
        assert_eq!(
            tl.onion_skin.prev_tint,
            LinearRgba {
                r: 0.0,
                g: 0.5,
                b: 1.0,
                a: 1.0
            }
        );
        assert_eq!(
            tl.onion_skin.next_tint,
            LinearRgba {
                r: 1.0,
                g: 0.2,
                b: 0.6,
                a: 1.0
            }
        );
        assert_eq!(tl.onion_skin.base_opacity, 0.35);
        assert_eq!(tl.onion_skin.falloff_exponent, 1.5);
        assert_eq!(tl.onion_skin.tint_strength, 0.8);
        assert!(tl.onion_skin.behind_current);
        assert_eq!(tl.onion_skin.step_mode, OnionStepMode::KeyframesOnly);
        assert_eq!(tl.tags.len(), 1);
        assert_eq!(tl.tags[0].name, "Intro");
        assert_eq!(tl.tags[0].start_frame, 0);
        assert_eq!(tl.tags[0].end_frame, 1);
        assert_eq!(tl.tags[0].color, [255, 128, 0, 255]);
        assert_eq!(tl.cues.len(), 1);
        assert_eq!(tl.cues[0].frame, 2);
        assert_eq!(tl.cues[0].label, "click");
        assert_eq!(tl.cues[0].offset_sec, 0.5);
        assert_eq!(tl.tracks.len(), 1);
        assert_eq!(tl.tracks[0].name, "Track 1");

        // Export exclusions.
        let group_id = project.frame_docs[&0].layers[1].id;
        assert_eq!(loaded.export_excluded.len(), 1);
        assert!(loaded.export_excluded.contains(&group_id));

        // Document structure: base + group (2 children) + adjustment.
        assert_eq!(loaded.frame_docs.len(), 2);
        let doc = &loaded.frame_docs[&0];
        assert_eq!(doc.layers.len(), 3);
        assert!(doc.value_check_overlay);
        assert_eq!(doc.active_layer, project.frame_docs[&0].active_layer);

        let base = &doc.layers[0];
        assert_eq!(base.name, "Base Sketch");
        assert_eq!(base.blend_mode, BlendMode::Multiply);
        assert_eq!(base.opacity, 0.75);
        assert!(base.alpha_lock);
        assert!(base.clipping_mask);
        assert!(!base.wetness_locked);

        let LayerKind::Group { children } = &doc.layers[1].kind else {
            panic!("expected group layer");
        };
        assert_eq!(doc.layers[1].name, "Group G");
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].name, "Child A");
        assert_eq!(children[1].name, "Child B");
        assert_eq!(children[1].blend_mode, BlendMode::Screen);
        assert_eq!(children[1].opacity, 0.5);

        match &doc.layers[2].kind {
            LayerKind::Adjustment(ValueCorrection::HueSaturation {
                hue_deg,
                saturation,
                lightness,
            }) => {
                assert_eq!(*hue_deg, 30.0);
                assert_eq!(*saturation, 0.2);
                assert_eq!(*lightness, -0.1);
            }
            other => panic!("unexpected adjustment kind: {other:?}"),
        }
        assert_eq!(doc.layers[2].name, "Adjust");

        // Pixels + SurfaceMedium (v1 is lossless f32 — exact equality).
        let LayerKind::Raster(grid) = &base.kind else {
            panic!("expected raster base layer");
        };
        let tile = grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        assert_eq!(tile.get_pixel(0, 0).unwrap(), [0.2, 0.4, 0.6, 1.0]);
        assert_eq!(tile.get_pixel(1, 0).unwrap(), [0.0; 4]);
        let medium = tile.get_medium(3, 0).unwrap();
        assert_eq!(medium.wetness, 0.5);
        assert_eq!(medium.impasto, 0.25);
        assert_eq!(medium.pigment_load, 0.125);
        let LayerKind::Raster(child_grid) = &children[1].kind else {
            panic!("expected raster child");
        };
        let (coord, lx, ly) = TileGrid::canvas_to_tile(5, 6);
        assert_eq!(
            child_grid
                .get_tile(coord)
                .unwrap()
                .get_pixel(lx, ly)
                .unwrap(),
            [0.9, 0.1, 0.2, 0.8]
        );
    }

    /// Batch B.2 (2): v2 round-trip fidelity across elided empty tiles
    /// (including negative `TileCoord`s), dry RGBA8-quantized tiles, and
    /// wet/impasto RGBA16F tiles.
    #[test]
    fn v2_round_trip_preserves_empty_dry_and_wet_tiles() {
        let mut doc = Document::new(256, 256).unwrap();
        let dry_id = doc.active_layer;
        {
            let layer = doc.find_layer_mut(dry_id).unwrap();
            layer.name = "Dry".to_string();
            layer.blend_mode = BlendMode::Overlay;
            if let LayerKind::Raster(grid) = &mut layer.kind {
                let tile = grid.get_or_create_tile(TileCoord { x: 0, y: 0 });
                for (y, row) in tile.pixels_mut().chunks_mut(TILE_SIZE as usize).enumerate() {
                    for (x, px) in row.iter_mut().enumerate() {
                        *px = [
                            (x % 5) as f32 / 5.0,
                            (y % 5) as f32 / 5.0,
                            ((x + y) % 5) as f32 / 5.0,
                            1.0,
                        ];
                    }
                }
                // Elided empty tile at a negative coordinate.
                grid.get_or_create_tile(TileCoord { x: -1, y: -2 });
            }
        }
        let wet_id = doc.add_raster_layer("Wet");
        {
            let layer = doc.find_layer_mut(wet_id).unwrap();
            if let LayerKind::Raster(grid) = &mut layer.kind {
                let tile = grid.get_or_create_tile(TileCoord { x: 1, y: 1 });
                for px in tile.pixels_mut().iter_mut() {
                    // HDR red (> 1.0) forces the RGBA16F path.
                    *px = [0.7, 1.5, 0.3, 1.0];
                }
                for m in tile.medium_mut().iter_mut() {
                    m.wetness = 0.85;
                    m.impasto = 0.42;
                    m.pigment_load = 1.2;
                }
            }
        }

        let project = SlopProject {
            width: 256,
            height: 256,
            timeline: Timeline::new(1, 12.0).unwrap(),
            frame_docs: BTreeMap::from([(0, doc)]),
            export_excluded: HashSet::new(),
            fonts: BTreeMap::new(),
        };

        let v2 = encode_slop_project(&project).unwrap();
        assert!(v2.starts_with(b"SLOP\x02"));

        let loaded = decode_slop_project(&v2).unwrap();
        let doc = &loaded.frame_docs[&0];
        assert_eq!(doc.layers.len(), 2);

        // Dry layer: RGBA8 quantization within 1/255 per channel.
        let dry_layer = doc.find_layer(dry_id).unwrap();
        assert_eq!(dry_layer.name, "Dry");
        assert_eq!(dry_layer.blend_mode, BlendMode::Overlay);
        let LayerKind::Raster(dry_grid) = &dry_layer.kind else {
            panic!("expected raster dry layer");
        };
        assert_eq!(dry_grid.tiles().len(), 2, "dry tile + elided empty tile");

        // Elided empty tile at the negative coordinate is cleanly
        // reconstructed: transparent, zeroed medium, dirty for GPU upload.
        let empty = dry_grid
            .get_tile(TileCoord { x: -1, y: -2 })
            .expect("elided tile coordinate must be reconstructed");
        assert!(empty.pixels().iter().all(|p| *p == [0.0; 4]));
        assert!(
            empty
                .medium()
                .iter()
                .all(|m| m.wetness == 0.0 && m.impasto == 0.0 && m.pigment_load == 0.0)
        );
        assert!(empty.is_dirty());

        let dry_tile = dry_grid.get_tile(TileCoord { x: 0, y: 0 }).unwrap();
        for (y, row) in dry_tile.pixels().chunks(TILE_SIZE as usize).enumerate() {
            for (x, px) in row.iter().enumerate() {
                let expected = [
                    (x % 5) as f32 / 5.0,
                    (y % 5) as f32 / 5.0,
                    ((x + y) % 5) as f32 / 5.0,
                    1.0,
                ];
                for c in 0..4 {
                    assert!(
                        (px[c] - expected[c]).abs() < 1.0 / 255.0,
                        "dry RGBA8 mismatch at ({x}, {y}) channel {c}: {} vs {}",
                        px[c],
                        expected[c]
                    );
                }
            }
        }
        // Dry tiles omit the medium array entirely; load reconstructs zeros.
        assert!(
            dry_tile
                .medium()
                .iter()
                .all(|m| m.wetness == 0.0 && m.impasto == 0.0 && m.pigment_load == 0.0)
        );

        // Wet layer: RGBA16F round trip within 1e-3.
        let wet_layer = doc.find_layer(wet_id).unwrap();
        assert_eq!(wet_layer.name, "Wet");
        let LayerKind::Raster(wet_grid) = &wet_layer.kind else {
            panic!("expected raster wet layer");
        };
        let wet_tile = wet_grid.get_tile(TileCoord { x: 1, y: 1 }).unwrap();
        for px in wet_tile.pixels() {
            assert!((px[0] - 0.7).abs() < 1e-3, "wet R: {}", px[0]);
            assert!((px[1] - 1.5).abs() < 1e-3, "wet G: {}", px[1]);
            assert!((px[2] - 0.3).abs() < 1e-3, "wet B: {}", px[2]);
            assert!((px[3] - 1.0).abs() < 1e-3, "wet A: {}", px[3]);
        }
        for m in wet_tile.medium() {
            assert!((m.wetness - 0.85).abs() < 1e-3, "wetness: {}", m.wetness);
            assert!((m.impasto - 0.42).abs() < 1e-3, "impasto: {}", m.impasto);
            assert!(
                (m.pigment_load - 1.2).abs() < 1e-3,
                "pigment: {}",
                m.pigment_load
            );
            assert_eq!(m._pad, 0.0);
        }
    }

    /// Batch C.2: canvas backgrounds (checkerboard / solid / tiled texture)
    /// round-trip through the v2 codec. Two frames share one tiled texture so
    /// the asset-table dedup `Duplicate` path is exercised alongside `Absent`.
    #[test]
    fn v2_round_trip_preserves_canvas_backgrounds() {
        let rgba: Vec<u8> = (0..4 * 4 * 4).map(|i| (i % 251) as u8).collect();
        let tiled = || CanvasBackground::TiledTexture {
            rgba: rgba.clone(),
            width: 4,
            height: 4,
            tile_scale: 128.0,
            tint: [0.9, 0.8, 0.7, 1.0],
            paper_tooth: 0.65,
        };

        let mut doc0 = Document::new(64, 64).unwrap();
        doc0.background = tiled();
        let mut doc1 = Document::new(64, 64).unwrap();
        doc1.background = CanvasBackground::SolidColor {
            tint: [0.25, 0.5, 0.75, 1.0],
        };
        let mut doc2 = Document::new(64, 64).unwrap();
        doc2.background = CanvasBackground::TransparentCheckerboard;
        let mut doc3 = Document::new(64, 64).unwrap();
        doc3.background = tiled(); // identical pixels -> asset-table duplicate

        let project = SlopProject {
            width: 64,
            height: 64,
            timeline: Timeline::new(4, 12.0).unwrap(),
            frame_docs: BTreeMap::from([(0, doc0), (1, doc1), (2, doc2), (3, doc3)]),
            export_excluded: HashSet::new(),
            fonts: BTreeMap::new(),
        };

        let v2 = encode_slop_project(&project).unwrap();
        assert!(v2.starts_with(b"SLOP\x02"));
        let loaded = decode_slop_project(&v2).unwrap();

        // Frames 0 and 3: tiled texture survives pixel-for-pixel (Absent + Duplicate).
        for frame in [0u32, 3] {
            match &loaded.frame_docs[&frame].background {
                CanvasBackground::TiledTexture {
                    rgba: got,
                    width,
                    height,
                    tile_scale,
                    tint,
                    paper_tooth,
                } => {
                    assert_eq!((*width, *height), (4, 4), "frame {frame}");
                    assert_eq!(got, &rgba, "frame {frame}");
                    assert!((tile_scale - 128.0).abs() < 1e-6, "frame {frame}");
                    assert!((paper_tooth - 0.65).abs() < 1e-6, "frame {frame}");
                    let expected = [0.9f32, 0.8, 0.7, 1.0];
                    for c in 0..4 {
                        assert!((tint[c] - expected[c]).abs() < 1e-6, "frame {frame}");
                    }
                }
                other => panic!("frame {frame}: expected tiled background, got {other:?}"),
            }
        }

        // Frame 1: solid color.
        assert_eq!(
            loaded.frame_docs[&1].background,
            CanvasBackground::SolidColor {
                tint: [0.25, 0.5, 0.75, 1.0]
            }
        );

        // Frame 2: checkerboard.
        assert_eq!(
            loaded.frame_docs[&2].background,
            CanvasBackground::TransparentCheckerboard
        );
    }

    /// Batch C.2: legacy v1 files carry no background field; loading one
    /// yields the default transparent-checkerboard background (backward
    /// compatibility) rather than failing or reading garbage.
    #[test]
    fn v1_file_decodes_to_default_checkerboard_background() {
        let mut doc = Document::new(32, 32).unwrap();
        doc.background = CanvasBackground::SolidColor {
            tint: [0.1, 0.2, 0.3, 1.0],
        };
        let project = SlopProject {
            width: 32,
            height: 32,
            timeline: Timeline::new(1, 12.0).unwrap(),
            frame_docs: BTreeMap::from([(0, doc)]),
            export_excluded: HashSet::new(),
            fonts: BTreeMap::new(),
        };

        let v1 = encode_slop_project_v1(&project).unwrap();
        assert!(v1.starts_with(b"SLOP0001"));
        let loaded = decode_slop_project(&v1).unwrap();
        assert_eq!(
            loaded.frame_docs[&0].background,
            CanvasBackground::TransparentCheckerboard
        );
    }

    /// Batch B.2 (3): realistic 1024x1024 multi-layer canvas (16 tiles per
    /// layer x 3 layers) — v2 must be at least 80% smaller than v1.
    #[test]
    fn v2_file_is_at_least_80_percent_smaller_than_v1() {
        let mut doc = Document::new(1024, 1024).unwrap();
        let flat_id = doc.active_layer;
        let strokes_id = doc.add_raster_layer("Strokes");
        let wet_id = doc.add_raster_layer("Wet Paint");

        fill_flat(&mut doc, flat_id, [0.25, 0.5, 0.75, 1.0]);
        fill_gradient_strokes(&mut doc, strokes_id);
        fill_wet(&mut doc, wet_id);

        let project = SlopProject {
            width: 1024,
            height: 1024,
            timeline: Timeline::new(1, 24.0).unwrap(),
            frame_docs: BTreeMap::from([(0, doc)]),
            export_excluded: HashSet::new(),
            fonts: BTreeMap::new(),
        };

        let v1 = encode_slop_project_v1(&project).unwrap();
        let v2 = encode_slop_project(&project).unwrap();
        assert!(v2.starts_with(b"SLOP\x02"));

        let v1_len = v1.len();
        let v2_len = v2.len();
        let ratio = v2_len as f64 / v1_len as f64;
        assert!(
            ratio <= 0.20,
            "v2 must be >= 80% smaller than v1: v1 = {v1_len} B, v2 = {v2_len} B ({:.1}% of v1)",
            ratio * 100.0
        );
        eprintln!(
            "[slop benchmark] v1 = {v1_len} bytes, v2 = {v2_len} bytes -> {:.2}% reduction",
            (1.0 - ratio) * 100.0
        );

        // v2 must still decode with the full layer structure intact.
        let loaded = decode_slop_project(&v2).unwrap();
        assert_eq!(loaded.width, 1024);
        assert_eq!(loaded.height, 1024);
        assert_eq!(loaded.frame_docs[&0].layers.len(), 3);
    }

    fn raster_grid(doc: &mut Document, id: LayerId) -> &mut TileGrid {
        let layer = doc.find_layer_mut(id).unwrap();
        match &mut layer.kind {
            LayerKind::Raster(grid) => grid,
            _ => panic!("expected raster layer"),
        }
    }

    fn fill_flat(doc: &mut Document, id: LayerId, rgba: [f32; 4]) {
        let grid = raster_grid(doc, id);
        for ty in 0..4i32 {
            for tx in 0..4i32 {
                let tile = grid.get_or_create_tile(TileCoord { x: tx, y: ty });
                for px in tile.pixels_mut().iter_mut() {
                    *px = rgba;
                }
            }
        }
    }

    fn fill_gradient_strokes(doc: &mut Document, id: LayerId) {
        let grid = raster_grid(doc, id);
        for ty in 0..4i32 {
            for tx in 0..4i32 {
                let tile = grid.get_or_create_tile(TileCoord { x: tx, y: ty });
                for (i, px) in tile.pixels_mut().iter_mut().enumerate() {
                    let x = (tx * TILE_SIZE as i32 + (i % TILE_SIZE as usize) as i32) as f32;
                    let y = (ty * TILE_SIZE as i32 + (i / TILE_SIZE as usize) as i32) as f32;
                    let gx = (x % 256.0) / 255.0;
                    let gy = (y % 256.0) / 255.0;
                    let band = (y % 64.0) < 24.0;
                    *px = if band {
                        [0.9, 0.2, 0.2, 1.0]
                    } else {
                        [gx, gy, 0.5, 1.0]
                    };
                }
            }
        }
    }

    fn fill_wet(doc: &mut Document, id: LayerId) {
        let grid = raster_grid(doc, id);
        for ty in 0..4i32 {
            for tx in 0..4i32 {
                let tile = grid.get_or_create_tile(TileCoord { x: tx, y: ty });
                for (i, px) in tile.pixels_mut().iter_mut().enumerate() {
                    let x = (i % TILE_SIZE as usize) as f32 / 255.0;
                    *px = [0.4 + 0.2 * x, 0.2, 0.6, 1.0];
                }
                for (i, m) in tile.medium_mut().iter_mut().enumerate() {
                    let x = (i % TILE_SIZE as usize) as f32 / 255.0;
                    m.wetness = 0.15 + 0.75 * x;
                    m.impasto = 0.3;
                    m.pigment_load = 0.5 * x;
                }
            }
        }
    }

    /// Batch B.2 (4): truncated headers, bad magic bytes, and unknown
    /// versions all return typed errors without panicking.
    #[test]
    fn corrupt_and_truncated_slop_inputs_return_typed_errors() {
        let mut doc = Document::new(16, 16).unwrap();
        if let Some(LayerKind::Raster(grid)) =
            doc.find_layer_mut(doc.active_layer).map(|l| &mut l.kind)
        {
            grid.set_pixel(3, 4, [0.5, 0.25, 0.75, 1.0]);
        }
        let project = SlopProject {
            width: 16,
            height: 16,
            timeline: Timeline::new(1, 12.0).unwrap(),
            frame_docs: BTreeMap::from([(0, doc)]),
            export_excluded: HashSet::new(),
            fonts: BTreeMap::new(),
        };
        let v1 = encode_slop_project_v1(&project).unwrap();
        let v2 = encode_slop_project(&project).unwrap();
        assert!(decode_slop_project(&v1).is_ok());
        assert!(decode_slop_project(&v2).is_ok());

        // Empty input + bad magic.
        assert!(decode_slop_project(&[]).is_err());
        assert!(decode_slop_project(b"XXXX0001payload").is_err());
        let mut bad_version = v2.clone();
        bad_version[4] = 0x09; // Unknown major version byte.
        assert!(decode_slop_project(&bad_version).is_err());
        let mut bad_v1 = v1.clone();
        bad_v1[7] = b'2'; // "SLOP0002" -> unsupported legacy version.
        assert!(decode_slop_project(&bad_v1).is_err());

        // Truncation sweep over representative prefix lengths.
        for bytes in [v1.as_slice(), v2.as_slice()] {
            let mut cuts = vec![0usize, 1, 4, 5, 8, 9, 16, 32, 64, 128];
            cuts.push(bytes.len() / 4);
            cuts.push(bytes.len() / 2);
            cuts.push((bytes.len() * 3) / 4);
            cuts.push(bytes.len() - 1);
            for cut in cuts {
                assert!(
                    decode_slop_project(&bytes[..cut]).is_err(),
                    "truncated prefix of {cut} of {} bytes must fail",
                    bytes.len()
                );
            }
        }
    }
}
