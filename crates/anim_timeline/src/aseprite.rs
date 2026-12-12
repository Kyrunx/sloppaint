//! Aseprite (`.aseprite` / `.ase` / `.aesprite`) binary importer producing
//! hierarchical multi-layer, multi-frame [`SlopProject`] documents, timeline tags,
//! and optional palette swatches.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read as _;
use std::path::Path;

use flate2::read::ZlibDecoder;
use layer_psd::{BlendMode, Document, Layer, LayerId, LayerKind};
use paint_core::TileGrid;
use paint_pigment::LinearRgba;

use crate::project::SlopProject;
use crate::timeline::{AnimError, FrameTag, Timeline};

const ASE_MAGIC_HEADER: u16 = 0xA5E0;
const ASE_MAGIC_FRAME: u16 = 0xF1FA;
const CHUNK_OLD_PALETTE: u16 = 0x0004;
const CHUNK_OLD_PALETTE_6BIT: u16 = 0x0011;
const CHUNK_LAYER: u16 = 0x2004;
const CHUNK_CEL: u16 = 0x2005;
const CHUNK_TAGS: u16 = 0x2018;
const CHUNK_PALETTE: u16 = 0x2019;

const MAX_DIM: u32 = 16_384;
const MAX_FRAMES: usize = 16_384;
const MAX_LAYERS: usize = 4_096;
const MAX_DECOMPRESS_BYTES: usize = 64 * 1024 * 1024;

/// Decoded Aseprite document package containing multi-frame layers, timeline, and palette.
#[derive(Debug, Clone)]
pub struct ImportedAseprite {
    pub project: SlopProject,
    pub palette: Vec<[u8; 4]>,
    pub layer_count: usize,
}

#[derive(Clone, Debug)]
struct AseLayerMeta {
    visible: bool,
    layer_type: u16,
    child_level: u16,
    blend_mode: BlendMode,
    opacity: f32,
    name: String,
}

#[derive(Clone, Debug)]
enum AseCelPayload {
    Image {
        width: u16,
        height: u16,
        raw: Vec<u8>,
    },
    Linked {
        frame_index: u16,
    },
}

#[derive(Clone, Debug)]
struct AseCel {
    x: i16,
    y: i16,
    opacity: u8,
    payload: AseCelPayload,
}

struct ResolvedCel<'a> {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
    raw: &'a [u8],
    opacity: f32,
}

struct BinCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinCursor<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    const fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], AnimError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| AnimError::AsepriteParse("offset overflow".to_string()))?;
        if end > self.data.len() {
            return Err(AnimError::AsepriteParse(
                "unexpected end of Aseprite binary stream".to_string(),
            ));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, AnimError> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, AnimError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_i16(&mut self) -> Result<i16, AnimError> {
        let b = self.read_bytes(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, AnimError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_string(&mut self) -> Result<String, AnimError> {
        let len = usize::from(self.read_u16()?);
        let bytes = self.read_bytes(len)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn map_ase_blend_mode(code: u16) -> BlendMode {
    match code {
        0 => BlendMode::Normal,
        1 => BlendMode::Multiply,
        2 => BlendMode::Screen,
        3 => BlendMode::Overlay,
        4 => BlendMode::Darken,
        5 => BlendMode::Lighten,
        6 => BlendMode::ColorDodge,
        7 => BlendMode::ColorBurn,
        8 => BlendMode::HardLight,
        9 => BlendMode::SoftLight,
        10 => BlendMode::Difference,
        11 => BlendMode::Exclusion,
        12 => BlendMode::Hue,
        13 => BlendMode::Saturation,
        14 => BlendMode::Color,
        15 => BlendMode::Luminosity,
        16 => BlendMode::LinearDodge,
        _ => BlendMode::Normal,
    }
}

/// Loads and parses an Aseprite file from disk.
pub fn load_aseprite_file(path: &Path) -> Result<ImportedAseprite, AnimError> {
    let bytes = std::fs::read(path)?;
    import_aseprite(&bytes)
}

/// Parses an in-memory Aseprite `.ase` / `.aseprite` binary file into layered frames & tags.
pub fn import_aseprite(bytes: &[u8]) -> Result<ImportedAseprite, AnimError> {
    if bytes.len() < 128 {
        return Err(AnimError::AsepriteParse(
            "file smaller than 128-byte Aseprite header".to_string(),
        ));
    }

    let mut hdr = BinCursor::new(&bytes[..128]);
    let _file_size = hdr.read_u32()?;
    let magic = hdr.read_u16()?;
    if magic != ASE_MAGIC_HEADER {
        return Err(AnimError::AsepriteParse(format!(
            "invalid Aseprite header magic 0x{magic:04X}"
        )));
    }
    let num_frames = usize::from(hdr.read_u16()?).max(1);
    if num_frames > MAX_FRAMES {
        return Err(AnimError::AsepriteParse(format!(
            "frame count {num_frames} exceeds safety limit"
        )));
    }
    let width = u32::from(hdr.read_u16()?);
    let height = u32::from(hdr.read_u16()?);
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return Err(AnimError::AsepriteParse(format!(
            "invalid sprite dimensions {width}x{height}"
        )));
    }
    let bpp = hdr.read_u16()?;
    if !matches!(bpp, 8 | 16 | 32) {
        return Err(AnimError::AsepriteParse(format!(
            "unsupported Aseprite color depth {bpp} bpp"
        )));
    }
    let header_flags = hdr.read_u32()?;
    let layer_opacity_valid = (header_flags & 1) != 0;
    let header_speed_ms = u32::from(hdr.read_u16()?);
    let _res0 = hdr.read_u32()?;
    let _res1 = hdr.read_u32()?;
    let transparent_idx = hdr.read_u8()?;
    let _ignore_trans = hdr.read_bytes(3)?;
    let num_colors_raw = hdr.read_u16()?;
    let num_palette_colors = if num_colors_raw == 0 {
        256
    } else {
        usize::from(num_colors_raw)
    };
    let _px_w = hdr.read_u8()?;
    let _px_h = hdr.read_u8()?;
    let _grid_x = hdr.read_i16()?;
    let _grid_y = hdr.read_i16()?;
    let _grid_w = hdr.read_u16()?;
    let _grid_h = hdr.read_u16()?;

    let mut cur = BinCursor::new(&bytes[128..]);
    let mut palette = vec![[0u8, 0, 0, 255]; num_palette_colors.max(256)];
    let mut has_new_palette = false;
    let mut palette_entries_seen = 0usize;
    let mut layers_meta: Vec<AseLayerMeta> = Vec::new();
    let mut frame_cels: Vec<HashMap<u16, AseCel>> = Vec::with_capacity(num_frames);
    let mut frame_durations_ms: Vec<u32> = Vec::with_capacity(num_frames);
    let mut tags: Vec<FrameTag> = Vec::new();

    for frame_idx in 0..num_frames {
        if cur.remaining() < 16 {
            if frame_idx > 0 {
                break;
            }
            return Err(AnimError::AsepriteParse(
                "truncated Aseprite frame header".to_string(),
            ));
        }
        let frame_start = cur.pos;
        let frame_bytes = usize::try_from(cur.read_u32()?)
            .map_err(|_| AnimError::AsepriteParse("frame size overflow".to_string()))?;
        let f_magic = cur.read_u16()?;
        if f_magic != ASE_MAGIC_FRAME {
            return Err(AnimError::AsepriteParse(format!(
                "invalid frame {frame_idx} magic 0x{f_magic:04X}"
            )));
        }
        let old_chunks = cur.read_u16()?;
        let duration_ms = u32::from(cur.read_u16()?);
        frame_durations_ms.push(if duration_ms > 0 {
            duration_ms
        } else {
            header_speed_ms.max(100)
        });
        let _future = cur.read_bytes(2)?;
        let new_chunks = cur.read_u32()?;
        let chunk_count = if new_chunks != 0 {
            new_chunks
        } else {
            u32::from(old_chunks)
        };
        let frame_end = frame_start
            .checked_add(frame_bytes.max(16))
            .unwrap_or(bytes.len())
            .min(bytes.len());

        let mut cels_this_frame: HashMap<u16, AseCel> = HashMap::new();
        for _ in 0..chunk_count {
            if cur.pos + 6 > frame_end {
                break;
            }
            let chunk_size = usize::try_from(cur.read_u32()?)
                .map_err(|_| AnimError::AsepriteParse("chunk size overflow".to_string()))?;
            let chunk_type = cur.read_u16()?;
            if chunk_size < 6 {
                return Err(AnimError::AsepriteParse(
                    "invalid chunk size < 6".to_string(),
                ));
            }
            let payload_len = chunk_size - 6;
            if payload_len > frame_end.saturating_sub(cur.pos) {
                return Err(AnimError::AsepriteParse(
                    "chunk payload exceeds frame boundary".to_string(),
                ));
            }
            let payload = cur.read_bytes(payload_len)?;
            let mut pc = BinCursor::new(payload);

            match chunk_type {
                CHUNK_PALETTE => {
                    if pc.remaining() >= 20 {
                        let new_size = usize::try_from(pc.read_u32()?).unwrap_or(256).min(65_536);
                        let first = usize::try_from(pc.read_u32()?).unwrap_or(0);
                        let last = usize::try_from(pc.read_u32()?).unwrap_or(0);
                        let _reserved = pc.read_bytes(8)?;
                        if new_size > palette.len() {
                            palette.resize(new_size, [0, 0, 0, 255]);
                        }
                        if last >= first && last < palette.len() {
                            for (offset, entry) in palette[first..=last].iter_mut().enumerate() {
                                if pc.remaining() < 6 {
                                    break;
                                }
                                let e_flags = pc.read_u16()?;
                                let r = pc.read_u8()?;
                                let g = pc.read_u8()?;
                                let b = pc.read_u8()?;
                                let a = pc.read_u8()?;
                                *entry = [r, g, b, a];
                                palette_entries_seen = palette_entries_seen.max(first + offset + 1);
                                if (e_flags & 1) != 0 && pc.remaining() >= 2 {
                                    let _ = pc.read_string();
                                }
                            }
                            has_new_palette = true;
                        }
                    }
                }
                CHUNK_OLD_PALETTE | CHUNK_OLD_PALETTE_6BIT if !has_new_palette => {
                    if pc.remaining() >= 2 {
                        let packets = pc.read_u16()?;
                        let mut color_idx = 0usize;
                        for _ in 0..packets {
                            if pc.remaining() < 2 {
                                break;
                            }
                            color_idx = color_idx.saturating_add(usize::from(pc.read_u8()?));
                            let raw_cnt = pc.read_u8()?;
                            let cnt = if raw_cnt == 0 {
                                256
                            } else {
                                usize::from(raw_cnt)
                            };
                            for _ in 0..cnt {
                                if pc.remaining() < 3 {
                                    break;
                                }
                                let mut r = pc.read_u8()?;
                                let mut g = pc.read_u8()?;
                                let mut b = pc.read_u8()?;
                                if chunk_type == CHUNK_OLD_PALETTE_6BIT {
                                    r = ((u16::from(r.min(63)) * 255) / 63) as u8;
                                    g = ((u16::from(g.min(63)) * 255) / 63) as u8;
                                    b = ((u16::from(b.min(63)) * 255) / 63) as u8;
                                }
                                if color_idx < palette.len() {
                                    palette[color_idx] = [r, g, b, 255];
                                    palette_entries_seen = palette_entries_seen.max(color_idx + 1);
                                }
                                color_idx += 1;
                            }
                        }
                    }
                }
                CHUNK_LAYER => {
                    if layers_meta.len() >= MAX_LAYERS {
                        return Err(AnimError::AsepriteParse(
                            "layer count exceeds safety limit".to_string(),
                        ));
                    }
                    let flags = pc.read_u16()?;
                    let layer_type = pc.read_u16()?;
                    let child_level = pc.read_u16()?;
                    let _def_w = pc.read_u16()?;
                    let _def_h = pc.read_u16()?;
                    let blend_code = pc.read_u16()?;
                    let raw_op = pc.read_u8()?;
                    let _reserved = pc.read_bytes(3)?;
                    let name = pc.read_string()?;
                    layers_meta.push(AseLayerMeta {
                        visible: (flags & 1) != 0,
                        layer_type,
                        child_level,
                        blend_mode: map_ase_blend_mode(blend_code),
                        opacity: if layer_opacity_valid {
                            f32::from(raw_op) / 255.0
                        } else {
                            1.0
                        },
                        name,
                    });
                }
                CHUNK_CEL => {
                    let layer_index = pc.read_u16()?;
                    let x = pc.read_i16()?;
                    let y = pc.read_i16()?;
                    let opacity = pc.read_u8()?;
                    let cel_type = pc.read_u16()?;
                    let _z_index = pc.read_i16()?;
                    let _future = pc.read_bytes(5)?;

                    match cel_type {
                        0 => {
                            let cw = pc.read_u16()?;
                            let ch = pc.read_u16()?;
                            let expected = checked_pixel_bytes(cw, ch, bpp)?;
                            let raw = pc.read_bytes(expected)?.to_vec();
                            cels_this_frame.insert(
                                layer_index,
                                AseCel {
                                    x,
                                    y,
                                    opacity,
                                    payload: AseCelPayload::Image {
                                        width: cw,
                                        height: ch,
                                        raw,
                                    },
                                },
                            );
                        }
                        1 => {
                            let linked_frame = pc.read_u16()?;
                            cels_this_frame.insert(
                                layer_index,
                                AseCel {
                                    x,
                                    y,
                                    opacity,
                                    payload: AseCelPayload::Linked {
                                        frame_index: linked_frame,
                                    },
                                },
                            );
                        }
                        2 => {
                            let cw = pc.read_u16()?;
                            let ch = pc.read_u16()?;
                            let expected = checked_pixel_bytes(cw, ch, bpp)?;
                            let compressed = pc.read_bytes(pc.remaining())?;
                            let raw = decompress_ase_zlib(compressed, expected)?;
                            cels_this_frame.insert(
                                layer_index,
                                AseCel {
                                    x,
                                    y,
                                    opacity,
                                    payload: AseCelPayload::Image {
                                        width: cw,
                                        height: ch,
                                        raw,
                                    },
                                },
                            );
                        }
                        _ => {
                            // Tilemap cels (3) and future extensions are safely skipped.
                        }
                    }
                }
                CHUNK_TAGS if pc.remaining() >= 10 => {
                    let count = pc.read_u16()?;
                    let _reserved = pc.read_bytes(8)?;
                    for _ in 0..count {
                        if pc.remaining() < 19 {
                            break;
                        }
                        let from = u32::from(pc.read_u16()?);
                        let to = u32::from(pc.read_u16()?);
                        let _dir = pc.read_u8()?;
                        let _repeat = pc.read_u16()?;
                        let _future = pc.read_bytes(6)?;
                        let r = pc.read_u8()?;
                        let g = pc.read_u8()?;
                        let b = pc.read_u8()?;
                        let _extra = pc.read_u8()?;
                        let name = pc.read_string()?;
                        tags.push(FrameTag {
                            name,
                            start_frame: from,
                            end_frame: to.max(from),
                            color: [r, g, b, 255],
                        });
                    }
                }
                _ => {}
            }
        }
        cur.pos = frame_end;
        frame_cels.push(cels_this_frame);
    }

    if layers_meta.is_empty() {
        layers_meta.push(AseLayerMeta {
            visible: true,
            layer_type: 0,
            child_level: 0,
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
            name: "Layer 1".to_string(),
        });
    }

    let avg_ms = if frame_durations_ms.is_empty() {
        100.0
    } else {
        let sum: u64 = frame_durations_ms.iter().map(|&d| u64::from(d)).sum();
        (sum as f32 / frame_durations_ms.len() as f32).clamp(1.0, 10_000.0)
    };
    let fps = (1000.0 / avg_ms).clamp(1.0, 120.0);

    let total_frames = frame_cels.len().max(1) as u32;
    let mut timeline = Timeline::new(total_frames, fps)?;
    timeline.tags = tags;

    let mut frame_docs = BTreeMap::new();
    let track_id = timeline.tracks[0].id;
    for frame_idx in 0..total_frames {
        let doc = build_frame_document(
            width,
            height,
            bpp,
            transparent_idx,
            &palette,
            &layers_meta,
            &frame_cels,
            frame_idx as usize,
        )?;
        let active_layer = doc.active_layer;
        let _ = timeline.add_cel(track_id, frame_idx, 1, Some(active_layer));
        frame_docs.insert(frame_idx, doc);
    }

    let palette_out: Vec<[u8; 4]> = palette
        .into_iter()
        .take(palette_entries_seen.min(256))
        .collect();
    let raster_layers = layers_meta.iter().filter(|l| l.layer_type == 0).count();

    Ok(ImportedAseprite {
        project: SlopProject {
            width,
            height,
            timeline,
            frame_docs,
            export_excluded: HashSet::new(),
            fonts: BTreeMap::new(),
        },
        palette: palette_out,
        layer_count: raster_layers.max(1),
    })
}

fn checked_pixel_bytes(w: u16, h: u16, bpp: u16) -> Result<usize, AnimError> {
    let bytes_per_px = usize::from(bpp / 8);
    let total = usize::from(w)
        .checked_mul(usize::from(h))
        .and_then(|px| px.checked_mul(bytes_per_px))
        .ok_or(AnimError::Overflow("Aseprite cel buffer size"))?;
    if total > MAX_DECOMPRESS_BYTES {
        return Err(AnimError::AsepriteParse(format!(
            "cel pixel buffer {w}x{h}x{bpp}bpp exceeds safety cap"
        )));
    }
    Ok(total)
}

fn decompress_ase_zlib(compressed: &[u8], expected_len: usize) -> Result<Vec<u8>, AnimError> {
    let decoder = ZlibDecoder::new(compressed);
    let mut out = Vec::with_capacity(expected_len.min(MAX_DECOMPRESS_BYTES));
    decoder
        .take((MAX_DECOMPRESS_BYTES + 1) as u64)
        .read_to_end(&mut out)
        .map_err(|e| AnimError::AsepriteParse(format!("invalid zlib cel payload: {e}")))?;
    if out.len() != expected_len {
        return Err(AnimError::AsepriteParse(format!(
            "decompressed cel byte count {} does not match expected {}",
            out.len(),
            expected_len
        )));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn build_frame_document(
    width: u32,
    height: u32,
    bpp: u16,
    transparent_idx: u8,
    palette: &[[u8; 4]],
    layers_meta: &[AseLayerMeta],
    frame_cels: &[HashMap<u16, AseCel>],
    frame_idx: usize,
) -> Result<Document, AnimError> {
    let mut doc = Document::new(width, height)
        .map_err(|_| AnimError::AsepriteParse("invalid document dimensions".to_string()))?;
    doc.layers.clear();

    // Pre-build flat nodes first, preserving IDs `1..=N` consistently across frames.
    let mut built_nodes: Vec<(u16, Layer)> = Vec::with_capacity(layers_meta.len());
    let mut first_raster_id: Option<LayerId> = None;

    for (idx, meta) in layers_meta.iter().enumerate() {
        let id = doc.alloc_id();
        let mut layer = match meta.layer_type {
            1 => Layer::new_group(id, meta.name.clone(), Vec::new()),
            0 => {
                let mut grid = TileGrid::new();
                if let Some(rc) = resolve_cel_pixels(frame_cels, frame_idx, idx as u16) {
                    populate_grid_from_ase_cel(
                        &mut grid,
                        width,
                        height,
                        rc.x,
                        rc.y,
                        rc.width,
                        rc.height,
                        bpp,
                        transparent_idx,
                        palette,
                        rc.raw,
                        rc.opacity,
                    );
                }
                if first_raster_id.is_none() {
                    first_raster_id = Some(id);
                }
                let mut l = Layer::new_raster(id, meta.name.clone());
                l.kind = LayerKind::Raster(grid);
                l
            }
            _ => continue,
        };
        layer.visible = meta.visible;
        layer.blend_mode = meta.blend_mode;
        layer.opacity = meta.opacity.clamp(0.0, 1.0);
        built_nodes.push((meta.child_level, layer));
    }

    if built_nodes.is_empty() {
        let id = doc.add_raster_layer("Layer 1");
        doc.active_layer = id;
        return Ok(doc);
    }

    doc.layers = nest_layers_by_child_level(built_nodes);
    if let Some(fid) = first_raster_id {
        doc.active_layer = fid;
    } else if let Some(first) = doc.layers.first() {
        doc.active_layer = first.id;
    }
    Ok(doc)
}

fn resolve_cel_pixels(
    frame_cels: &[HashMap<u16, AseCel>],
    start_frame: usize,
    layer_index: u16,
) -> Option<ResolvedCel<'_>> {
    let mut cur_frame = start_frame;
    let mut cur_opacity = frame_cels
        .get(start_frame)
        .and_then(|m| m.get(&layer_index))
        .map(|c| f32::from(c.opacity) / 255.0)
        .unwrap_or(1.0);
    let mut hops = 0usize;
    while hops <= frame_cels.len() {
        let cel = frame_cels.get(cur_frame)?.get(&layer_index)?;
        match &cel.payload {
            AseCelPayload::Image { width, height, raw } => {
                return Some(ResolvedCel {
                    x: cel.x,
                    y: cel.y,
                    width: *width,
                    height: *height,
                    raw,
                    opacity: cur_opacity,
                });
            }
            AseCelPayload::Linked { frame_index } => {
                let next = usize::from(*frame_index);
                if next == cur_frame || next >= frame_cels.len() {
                    return None;
                }
                cur_frame = next;
                if let Some(target_cel) =
                    frame_cels.get(cur_frame).and_then(|m| m.get(&layer_index))
                {
                    cur_opacity = cur_opacity.min(f32::from(target_cel.opacity) / 255.0);
                }
            }
        }
        hops += 1;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn populate_grid_from_ase_cel(
    grid: &mut TileGrid,
    canvas_w: u32,
    canvas_h: u32,
    x_off: i16,
    y_off: i16,
    cw: u16,
    ch: u16,
    bpp: u16,
    transparent_idx: u8,
    palette: &[[u8; 4]],
    raw: &[u8],
    cel_opacity: f32,
) {
    let cw_i = i32::from(cw);
    let ch_i = i32::from(ch);
    let ox = i32::from(x_off);
    let oy = i32::from(y_off);
    let bpp_bytes = usize::from(bpp / 8);

    for py in 0..ch_i {
        let cy = oy + py;
        if cy < 0 || cy >= canvas_h as i32 {
            continue;
        }
        for px in 0..cw_i {
            let cx = ox + px;
            if cx < 0 || cx >= canvas_w as i32 {
                continue;
            }
            let src_idx = ((py as usize) * (cw as usize) + (px as usize)) * bpp_bytes;
            let Some(chunk) = raw.get(src_idx..src_idx + bpp_bytes) else {
                continue;
            };
            let [r, g, b, a] = match bpp {
                32 => [chunk[0], chunk[1], chunk[2], chunk[3]],
                16 => [chunk[0], chunk[0], chunk[0], chunk[1]],
                8 => {
                    let idx = chunk[0];
                    if idx == transparent_idx {
                        [0, 0, 0, 0]
                    } else {
                        *palette.get(usize::from(idx)).unwrap_or(&[0, 0, 0, 255])
                    }
                }
                _ => [0, 0, 0, 0],
            };
            if a == 0 {
                continue;
            }
            let eff_a = ((f32::from(a) * cel_opacity).round().clamp(0.0, 255.0)) as u8;
            if eff_a == 0 {
                continue;
            }
            let lin = LinearRgba::from_srgb_u8(r, g, b, eff_a);
            grid.set_pixel(cx, cy, [lin.r, lin.g, lin.b, lin.a]);
        }
    }
}

fn nest_layers_by_child_level(flat: Vec<(u16, Layer)>) -> Vec<Layer> {
    let mut root: Vec<Layer> = Vec::new();
    let mut group_stack: Vec<(u16, Layer)> = Vec::new();

    for (level, layer) in flat {
        while let Some((top_lvl, _)) = group_stack.last() {
            if level <= *top_lvl {
                if let Some((_, finished_grp)) = group_stack.pop() {
                    if let Some((_, parent_grp)) = group_stack.last_mut() {
                        if let LayerKind::Group { children } = &mut parent_grp.kind {
                            children.push(finished_grp);
                        }
                    } else {
                        root.push(finished_grp);
                    }
                }
            } else {
                break;
            }
        }

        if matches!(layer.kind, LayerKind::Group { .. }) {
            group_stack.push((level, layer));
        } else if let Some((_, parent_grp)) = group_stack.last_mut() {
            if let LayerKind::Group { children } = &mut parent_grp.kind {
                children.push(layer);
            }
        } else {
            root.push(layer);
        }
    }

    while let Some((_, finished_grp)) = group_stack.pop() {
        if let Some((_, parent_grp)) = group_stack.last_mut() {
            if let LayerKind::Group { children } = &mut parent_grp.kind {
                children.push(finished_grp);
            }
        } else {
            root.push(finished_grp);
        }
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    fn push_str(buf: &mut Vec<u8>, s: &str) {
        buf.extend_from_slice(&(s.len() as u16).to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
    }

    fn wrap_chunk(chunk_type: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(6 + payload.len());
        out.extend_from_slice(&((6 + payload.len()) as u32).to_le_bytes());
        out.extend_from_slice(&chunk_type.to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn wrap_frame(duration_ms: u16, chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut body = Vec::new();
        for c in chunks {
            body.extend_from_slice(c);
        }
        let mut out = Vec::with_capacity(16 + body.len());
        out.extend_from_slice(&((16 + body.len()) as u32).to_le_bytes());
        out.extend_from_slice(&ASE_MAGIC_FRAME.to_le_bytes());
        out.extend_from_slice(&(chunks.len() as u16).to_le_bytes());
        out.extend_from_slice(&duration_ms.to_le_bytes());
        out.extend_from_slice(&[0u8; 2]);
        out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn build_header(frames: u16, w: u16, h: u16, bpp: u16, transparent_idx: u8) -> Vec<u8> {
        let mut hdr = vec![0u8; 128];
        hdr[4..6].copy_from_slice(&ASE_MAGIC_HEADER.to_le_bytes());
        hdr[6..8].copy_from_slice(&frames.to_le_bytes());
        hdr[8..10].copy_from_slice(&w.to_le_bytes());
        hdr[10..12].copy_from_slice(&h.to_le_bytes());
        hdr[12..14].copy_from_slice(&bpp.to_le_bytes());
        hdr[14..18].copy_from_slice(&1u32.to_le_bytes()); // layer opacity valid
        hdr[18..20].copy_from_slice(&100u16.to_le_bytes());
        hdr[28] = transparent_idx;
        hdr
    }

    fn make_layer_chunk(
        visible: bool,
        layer_type: u16,
        child_level: u16,
        blend: u16,
        opacity: u8,
        name: &str,
    ) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&(u16::from(visible)).to_le_bytes());
        p.extend_from_slice(&layer_type.to_le_bytes());
        p.extend_from_slice(&child_level.to_le_bytes());
        p.extend_from_slice(&0u16.to_le_bytes());
        p.extend_from_slice(&0u16.to_le_bytes());
        p.extend_from_slice(&blend.to_le_bytes());
        p.push(opacity);
        p.extend_from_slice(&[0u8; 3]);
        push_str(&mut p, name);
        wrap_chunk(CHUNK_LAYER, &p)
    }

    fn make_zlib_cel_chunk(
        layer_idx: u16,
        x: i16,
        y: i16,
        w: u16,
        h: u16,
        pixels: &[u8],
    ) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&layer_idx.to_le_bytes());
        p.extend_from_slice(&x.to_le_bytes());
        p.extend_from_slice(&y.to_le_bytes());
        p.push(255); // opacity
        p.extend_from_slice(&2u16.to_le_bytes()); // compressed image
        p.extend_from_slice(&0i16.to_le_bytes());
        p.extend_from_slice(&[0u8; 5]);
        p.extend_from_slice(&w.to_le_bytes());
        p.extend_from_slice(&h.to_le_bytes());
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(pixels).unwrap();
        p.extend_from_slice(&enc.finish().unwrap());
        wrap_chunk(CHUNK_CEL, &p)
    }

    fn make_linked_cel_chunk(layer_idx: u16, linked_frame: u16) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&layer_idx.to_le_bytes());
        p.extend_from_slice(&0i16.to_le_bytes());
        p.extend_from_slice(&0i16.to_le_bytes());
        p.push(255);
        p.extend_from_slice(&1u16.to_le_bytes()); // linked
        p.extend_from_slice(&0i16.to_le_bytes());
        p.extend_from_slice(&[0u8; 5]);
        p.extend_from_slice(&linked_frame.to_le_bytes());
        wrap_chunk(CHUNK_CEL, &p)
    }

    #[test]
    fn imports_layered_nested_group_linked_cel_and_tags() {
        let mut file = build_header(2, 4, 4, 32, 0);

        // Palette + Tag + Group(child_level=0) -> Child Layer(level=1, Multiply) + Top Layer(level=0)
        let mut tags = Vec::new();
        tags.extend_from_slice(&1u16.to_le_bytes());
        tags.extend_from_slice(&[0u8; 8]);
        tags.extend_from_slice(&0u16.to_le_bytes());
        tags.extend_from_slice(&1u16.to_le_bytes());
        tags.push(0); // forward
        tags.extend_from_slice(&0u16.to_le_bytes());
        tags.extend_from_slice(&[0u8; 6]);
        tags.extend_from_slice(&[255, 128, 0, 0]);
        push_str(&mut tags, "Idle");

        let f0 = wrap_frame(
            125,
            &[
                wrap_chunk(CHUNK_TAGS, &tags),
                make_layer_chunk(true, 1, 0, 0, 255, "Character"),
                make_layer_chunk(true, 0, 1, 1, 200, "Lineart"),
                make_layer_chunk(true, 0, 0, 0, 255, "FX"),
                // Frame 0: Lineart (layer 1) red pixel at (1, 1); FX (layer 2) blue at (2, 2)
                make_zlib_cel_chunk(1, 1, 1, 1, 1, &[255, 0, 0, 255]),
                make_zlib_cel_chunk(2, 2, 2, 1, 1, &[0, 0, 255, 255]),
            ],
        );

        let f1 = wrap_frame(
            125,
            &[
                // Linked Lineart cel to frame 0 + green FX pixel at (3, 3)
                make_linked_cel_chunk(1, 0),
                make_zlib_cel_chunk(2, 3, 3, 1, 1, &[0, 255, 0, 255]),
            ],
        );

        file.extend_from_slice(&f0);
        file.extend_from_slice(&f1);
        let len = (file.len() as u32).to_le_bytes();
        file[0..4].copy_from_slice(&len);

        let imported = import_aseprite(&file).unwrap();
        assert_eq!(imported.project.width, 4);
        assert_eq!(imported.project.height, 4);
        assert_eq!(imported.project.timeline.total_frames, 2);
        assert!((imported.project.timeline.fps - 8.0).abs() < 0.01);
        assert_eq!(imported.project.timeline.tags.len(), 1);
        assert_eq!(imported.project.timeline.tags[0].name, "Idle");

        let doc0 = &imported.project.frame_docs[&0];
        assert_eq!(doc0.layers.len(), 2); // Character group + FX
        let LayerKind::Group { children } = &doc0.layers[0].kind else {
            panic!("expected Character group");
        };
        assert_eq!(children[0].name, "Lineart");
        assert_eq!(children[0].blend_mode, BlendMode::Multiply);

        // Verify frame 1 inherited Lineart's red pixel from frame 0 via linked cel + green FX at (3,3).
        let flat1 = imported.project.frame_docs[&1].flatten_srgb_u8();
        // (1, 1) red blended with Multiply opacity ~0.78 over transparent backdrop
        let p_1_1 = &flat1[(4 + 1) * 4..];
        assert!(p_1_1[0] > 240 && p_1_1[3] > 0);
        let p_3_3 = &flat1[(3 * 4 + 3) * 4..];
        assert_eq!(&p_3_3[..4], &[0, 255, 0, 255]);
    }

    #[test]
    fn imports_indexed_8bpp_palette_and_rejects_corrupt_files() {
        let mut file = build_header(1, 2, 2, 8, 0);
        // Palette 0x2019: 2 colors (index 0 transparent black, index 1 cyan).
        let mut pal = Vec::new();
        pal.extend_from_slice(&2u32.to_le_bytes());
        pal.extend_from_slice(&0u32.to_le_bytes());
        pal.extend_from_slice(&1u32.to_le_bytes());
        pal.extend_from_slice(&[0u8; 8]);
        pal.extend_from_slice(&0u16.to_le_bytes());
        pal.extend_from_slice(&[0, 0, 0, 255]);
        pal.extend_from_slice(&0u16.to_le_bytes());
        pal.extend_from_slice(&[0, 220, 255, 255]);

        let cel = make_zlib_cel_chunk(0, 0, 0, 2, 2, &[0, 1, 1, 0]);
        let f0 = wrap_frame(
            100,
            &[
                wrap_chunk(CHUNK_PALETTE, &pal),
                make_layer_chunk(true, 0, 0, 0, 255, "Indexed"),
                cel,
            ],
        );
        file.extend_from_slice(&f0);
        let imported = import_aseprite(&file).unwrap();
        assert_eq!(imported.palette.len(), 2);
        let flat = imported.project.frame_docs[&0].flatten_srgb_u8();
        assert_eq!(&flat[0..4], &[0, 0, 0, 0]);
        assert_eq!(&flat[4..8], &[0, 220, 255, 255]);

        // Corrupt magic / truncated payloads return typed error without panicking.
        let mut bad = file.clone();
        bad[4] = 0x00;
        assert!(matches!(
            import_aseprite(&bad),
            Err(AnimError::AsepriteParse(_))
        ));
        assert!(matches!(
            import_aseprite(b"short"),
            Err(AnimError::AsepriteParse(_))
        ));
    }
}
