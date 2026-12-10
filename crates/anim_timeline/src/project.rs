//! Custom lossless `.slop` project format storing per-frame layer documents,
//! sparse linear-f32 raster tiles + wet medium state, animation timeline metadata,
//! and per-layer/per-group ZIP export exclusions.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use layer_psd::{BlendMode, Document, Layer, LayerId, LayerKind, ValueCorrection};
use paint_core::wet_paint::SurfaceMedium;
use paint_core::{TILE_SIZE, TileCoord, TileGrid};
use paint_pigment::LinearRgba;

use crate::onion_skin::OnionStepMode;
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

/// Serializes `project` to an in-memory `.slop` byte buffer.
pub fn encode_slop_project(project: &SlopProject) -> Result<Vec<u8>, AnimError> {
    let mut w = Vec::with_capacity(64 * 1024);
    w.extend_from_slice(PROJECT_MAGIC);
    write_u32(&mut w, project.width);
    write_u32(&mut w, project.height);

    // Timeline metadata.
    let tl = &project.timeline;
    write_f32(&mut w, tl.fps);
    write_u32(&mut w, tl.total_frames);
    write_u32(&mut w, tl.playback.current_frame);
    w.push(match tl.playback.loop_mode {
        PlaybackLoopMode::Loop => 0,
        PlaybackLoopMode::PingPong => 1,
        PlaybackLoopMode::Once => 2,
    });
    write_opt_range(&mut w, tl.playback.play_range);

    // Onion skin config.
    w.push(u8::from(tl.onion_skin.enabled));
    write_u32(&mut w, tl.onion_skin.prev_frames);
    write_u32(&mut w, tl.onion_skin.next_frames);
    write_rgba(&mut w, tl.onion_skin.prev_tint);
    write_rgba(&mut w, tl.onion_skin.next_tint);
    write_f32(&mut w, tl.onion_skin.base_opacity);
    write_f32(&mut w, tl.onion_skin.falloff_exponent);
    write_f32(&mut w, tl.onion_skin.tint_strength);
    w.push(u8::from(tl.onion_skin.behind_current));
    w.push(match tl.onion_skin.step_mode {
        OnionStepMode::AllFrames => 0,
        OnionStepMode::KeyframesOnly => 1,
    });

    // Tracks & cels.
    write_u32(&mut w, tl.tracks.len() as u32);
    for track in &tl.tracks {
        write_u64(&mut w, track.id);
        write_str(&mut w, &track.name);
        w.push(u8::from(track.visible));
        w.push(u8::from(track.locked));
        write_u32(&mut w, track.cels.len() as u32);
        for cel in &track.cels {
            write_u64(&mut w, cel.id);
            write_u32(&mut w, cel.start_frame);
            write_u32(&mut w, cel.duration);
            match cel.layer_id {
                Some(lid) => {
                    w.push(1);
                    write_u64(&mut w, lid.0);
                }
                None => w.push(0),
            }
            match &cel.label {
                Some(lbl) => {
                    w.push(1);
                    write_str(&mut w, lbl);
                }
                None => w.push(0),
            }
        }
    }

    // Tags & cues.
    write_u32(&mut w, tl.tags.len() as u32);
    for tag in &tl.tags {
        write_str(&mut w, &tag.name);
        write_u32(&mut w, tag.start_frame);
        write_u32(&mut w, tag.end_frame);
        w.extend_from_slice(&tag.color);
    }
    write_u32(&mut w, tl.cues.len() as u32);
    for cue in &tl.cues {
        write_u32(&mut w, cue.frame);
        write_str(&mut w, &cue.label);
        write_f32(&mut w, cue.offset_sec);
    }

    // Export exclusions.
    write_u32(&mut w, project.export_excluded.len() as u32);
    for id in &project.export_excluded {
        write_u64(&mut w, id.0);
    }

    // Per-frame layer documents.
    write_u32(&mut w, project.frame_docs.len() as u32);
    for (&frame_idx, doc) in &project.frame_docs {
        write_u32(&mut w, frame_idx);
        encode_document(&mut w, doc)?;
    }

    Ok(w)
}

/// Deserializes a `.slop` project buffer safely with explicit bounds checking.
pub fn decode_slop_project(bytes: &[u8]) -> Result<SlopProject, AnimError> {
    let mut r = Reader::new(bytes);
    let magic = r.read_bytes(8)?;
    if magic != PROJECT_MAGIC {
        return Err(AnimError::InvalidConfig(
            "invalid .slop project header magic",
        ));
    }

    let width = r.read_u32()?;
    let height = r.read_u32()?;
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

    let excl_count = r.read_u32()? as usize;
    let mut export_excluded = HashSet::with_capacity(excl_count.min(4096));
    for _ in 0..excl_count {
        export_excluded.insert(LayerId(r.read_u64()?));
    }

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
    })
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
        kind,
    })
}

fn encode_correction(w: &mut Vec<u8>, corr: &ValueCorrection) {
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

fn decode_correction(r: &mut Reader<'_>) -> Result<ValueCorrection, AnimError> {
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

fn blend_to_u8(mode: BlendMode) -> u8 {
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

fn u8_to_blend(v: u8) -> BlendMode {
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
