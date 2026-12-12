//! `.slop` v2 compact binary codec — the production project serializer.
//!
//! v2 keeps the lossless-guarantee contract of the legacy v1 `SLOP0001`
//! format (see [`crate::project::encode_slop_project_v1`]) while cutting
//! file size toward `.psd` levels via four passes:
//!
//! 1. **Sparse empty-tile elision** — tiles whose pixels are all
//!    `[0.0; 4]` and whose [`SurfaceMedium`] cells are all-zero are stored
//!    as just an 8-byte coordinate + kind flag and re-materialized as fresh
//!    default tiles on load.
//! 2. **Adaptive tile packing** — dry tiles (zero medium, all colors inside
//!    `[0.0, 1.0]`) quantize to planar `RGBA8` (256 KB raw per tile instead
//!    of 2 MB); wet/impasto or HDR tiles store planar `RGBA16F` color +
//!    medium half-float planes (~0.9 MB raw).
//! 3. **Planar channel layout + compression** — each tile is rearranged into
//!    per-channel planes (PSD-style) and raw-deflate-compressed with `flate2`,
//!    so flat fills and smooth gradients shrink to a few hundred bytes.
//! 4. **Content-addressed asset deduplication** — identical tile payloads
//!    (across layers and frames) are stored once in an asset table keyed by
//!    an FNV-1a 64-bit content hash and referenced by layers via that hash
//!    ID. A hash collision with differing content falls back to inline
//!    storage so decoding stays unambiguous.
//!
//! Pure Rust only (no `wgpu`/`winit`): runs headlessly in unit tests.

use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::io::Write as _;

use layer_psd::{Document, Layer, LayerId, LayerKind, TextAlign, TextBoxSpec};
use paint_core::wet_paint::SurfaceMedium;
use paint_core::{CanvasBackground, CanvasTile, TILE_SIZE, TileCoord, TileGrid};

use crate::project::{
    Reader, SlopProject, blend_to_u8, decode_correction, decode_exclusions, decode_timeline_meta,
    encode_correction, encode_exclusions, encode_timeline_meta, u8_to_blend, write_f32, write_i32,
    write_str, write_u32, write_u64,
};
use crate::timeline::AnimError;

/// `.slop` v2 magic: `SLOP` + version byte `0x02`.
pub(crate) const V2_MAGIC: &[u8; 5] = b"SLOP\x02";

/// Reserved header flags written after the v2 magic (bit flags for future
/// format extensions). v2.0 writes 0; readers ignore unknown bits.
pub(crate) const V2_HEADER_FLAGS: u32 = 0;

/// Header flag bit 0: per-frame documents carry a [`CanvasBackground`] field
/// (Phase C.2). Files written before this flag (flag == 0) decode with the
/// default transparent-checkerboard background, keeping older `.slop` v2 files
/// readable.
pub(crate) const V2_HEADER_HAS_BACKGROUND: u32 = 0x01;

/// Header flag bit 1: layers may carry editable text-box metadata
/// (`Layer::text_data`, Phase D) and the project carries a deduplicated font
/// asset table. Files written before this flag decode every layer with
/// `text_data: None` and an empty font table, keeping older `.slop` v2 files
/// readable.
pub(crate) const V2_HEADER_HAS_TEXT: u32 = 0x02;

const TILE_PIXELS: usize = (TILE_SIZE * TILE_SIZE) as usize;

/// Tile payload kinds (low 3 bits of the tile flag byte).
const KIND_EMPTY: u8 = 0;
const KIND_DRY8: u8 = 1;
const KIND_F16: u8 = 2;
const KIND_MASK: u8 = 0x07;

/// Tile flag bit 3: `0` = compressed asset-table reference (u64 content hash
/// follows), `1` = inline compressed payload (u32 length + bytes follow).
const FLAG_INLINE: u8 = 0x08;

/// Raw (pre-compression) planar payload byte lengths.
const DRY8_RAW_LEN: usize = 4 * TILE_PIXELS;
const F16_RAW_LEN: usize = 7 * TILE_PIXELS * 2;

/// Decoded asset map: content hash -> deflate-compressed planar tile bytes.
type AssetMap = HashMap<u64, Vec<u8>>;

// ── half-float (RGBA16F) helpers ────────────────────────────────────────────

/// Encodes `v` as IEEE 754 binary16 (half) bits, round-to-nearest-even.
pub(crate) fn f32_to_f16_bits(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let mut exponent = ((bits >> 23) & 0xFF) as i32;
    let mut mantissa = bits & 0x007F_FFFF;
    if exponent == 0xFF {
        // Inf / NaN pass through; NaN keeps its top payload bits so it
        // stays NaN after a round trip.
        if mantissa == 0 {
            return sign | 0x7C00; // ±Inf
        }
        let payload = ((mantissa >> 13) & 0x3FF) as u16;
        return sign | 0x7C00 | payload.max(1);
    }
    exponent -= 112; // Re-bias from f32 (127) to f16 (15).
    if exponent >= 31 {
        return sign | 0x7C00; // Overflow -> infinity.
    }
    if exponent >= 0 {
        // Normal f16: keep the top 10 mantissa bits, round-to-nearest-even.
        let remainder = mantissa & 0x1FFF;
        mantissa >>= 13;
        if remainder > 0x1000 || (remainder == 0x1000 && mantissa & 1 == 1) {
            mantissa += 1;
            if mantissa == 0x400 {
                mantissa = 0;
                exponent += 1;
                if exponent >= 31 {
                    return sign | 0x7C00;
                }
            }
        }
        return sign | ((exponent as u16) << 10) | mantissa as u16;
    }
    // Subnormal (or underflowing) f16.
    if exponent < -10 {
        return sign; // Too small to represent even as a subnormal.
    }
    mantissa |= 0x0080_0000; // Restore the implicit leading bit.
    let shift = (14 - exponent) as u32;
    let mut result = mantissa >> shift;
    let remainder = mantissa & ((1u32 << shift) - 1);
    let half = 1u32 << (shift - 1);
    if remainder > half || (remainder == half && result & 1 == 1) {
        result += 1; // May round up into the smallest normal — desired.
    }
    sign | result as u16
}

/// Decodes IEEE 754 binary16 bits back to `f32` (exact; every f16 value is
/// representable in f32).
pub(crate) fn f16_bits_to_f32(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exponent = u32::from((h >> 10) & 0x1F);
    let mantissa = u32::from(h & 0x3FF);
    let bits = if exponent == 0 {
        if mantissa == 0 {
            sign // ±0.0
        } else {
            // Subnormal: normalize into [1, 2).
            let mut exp = 113u32; // Biased f32 exponent of the smallest normal f16 (2^-14).
            let mut m = mantissa;
            while m & 0x400 == 0 {
                m <<= 1;
                exp -= 1;
            }
            sign | (exp << 23) | ((m & 0x3FF) << 13)
        }
    } else if exponent == 31 {
        sign | 0x7F80_0000 | (mantissa << 13)
    } else {
        sign | ((exponent + 112) << 23) | (mantissa << 13)
    };
    f32::from_bits(bits)
}

fn write_f16_at(buf: &mut [u8], offset: usize, v: f32) {
    buf[offset..offset + 2].copy_from_slice(&f32_to_f16_bits(v).to_le_bytes());
}

fn read_f16_at(buf: &[u8], offset: usize) -> f32 {
    f16_bits_to_f32(u16::from_le_bytes([buf[offset], buf[offset + 1]]))
}

// ── content hash ────────────────────────────────────────────────────────────

/// FNV-1a 64-bit content hash used as the asset-table dedup key.
pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

// ── compression ─────────────────────────────────────────────────────────────

fn compress_block(raw: &[u8]) -> Result<Vec<u8>, AnimError> {
    let mut out = Vec::with_capacity(raw.len() / 2 + 64);
    let mut enc = flate2::write::DeflateEncoder::new(&mut out, flate2::Compression::default());
    enc.write_all(raw)?;
    enc.finish()?;
    Ok(out)
}

fn decompress_block(compressed: &[u8], expected_len: usize) -> Result<Vec<u8>, AnimError> {
    let mut out = Vec::with_capacity(expected_len);
    let mut dec = flate2::read::DeflateDecoder::new(compressed);
    // Cap expansion one byte past the expected length so a corrupt stream
    // cannot inflate unboundedly before being rejected.
    let mut limited = dec.by_ref().take(expected_len as u64 + 1);
    limited
        .read_to_end(&mut out)
        .map_err(|_| AnimError::InvalidConfig("corrupt .slop v2 compressed tile payload"))?;
    if out.len() != expected_len {
        return Err(AnimError::InvalidConfig(
            "corrupt .slop v2 compressed tile payload",
        ));
    }
    Ok(out)
}

// ── content-addressed asset table ───────────────────────────────────────────

struct AssetEntry {
    hash: u64,
    /// Raw (uncompressed) planar payload bytes; compressed at table encode.
    data: Vec<u8>,
}

/// Result of checking a candidate tile payload against the asset table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssetDedup {
    /// No entry with this hash yet — caller should [`AssetTable::insert`].
    Absent,
    /// An entry with this hash and identical bytes exists — reuse it.
    Duplicate,
    /// Hash collides with differing content — caller must fall back to
    /// inline storage (astronomically rare for FNV-1a-64 over tile payloads).
    Collision,
}

/// Content-addressed, deduplicated blob table for `.slop` v2.
pub(crate) struct AssetTable {
    entries: Vec<AssetEntry>,
    index: HashMap<u64, usize>,
}

impl AssetTable {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }

    pub(crate) fn classify(&self, hash: u64, raw: &[u8]) -> AssetDedup {
        match self.index.get(&hash) {
            None => AssetDedup::Absent,
            Some(&i) if self.entries[i].data == raw => AssetDedup::Duplicate,
            Some(_) => AssetDedup::Collision,
        }
    }

    pub(crate) fn insert(&mut self, hash: u64, data: Vec<u8>) {
        self.index.insert(hash, self.entries.len());
        self.entries.push(AssetEntry { hash, data });
    }

    fn encode(&self, w: &mut Vec<u8>) -> Result<(), AnimError> {
        write_u32(w, self.entries.len() as u32);
        for entry in &self.entries {
            let compressed = compress_block(&entry.data)?;
            write_u64(w, entry.hash);
            write_u32(w, compressed.len() as u32);
            w.extend_from_slice(&compressed);
        }
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<AssetMap, AnimError> {
        let count = r.read_u32()? as usize;
        let mut map = HashMap::with_capacity(count.min(4096));
        for _ in 0..count {
            let hash = r.read_u64()?;
            let len = r.read_u32()? as usize;
            let data = r.read_bytes(len)?.to_vec();
            map.insert(hash, data);
        }
        Ok(map)
    }
}

// ── tile packing ────────────────────────────────────────────────────────────

/// Quantizes a linear color channel inside `[0.0, 1.0]` to RGBA8
/// (round-to-nearest; max error 0.5/255 < 1/255).
fn quantize_u8(v: f32) -> u8 {
    let scaled = (v * 255.0).round();
    if scaled <= 0.0 {
        0
    } else if scaled >= 255.0 {
        255
    } else {
        scaled as u8
    }
}

/// Classifies `tile` and packs it into a planar raw payload.
///
/// Returns `(kind, raw)`; `KIND_EMPTY` comes with an empty payload (elided).
/// Otherwise `raw` holds the planar channel bytes for that kind, later
/// compressed and/or deduplicated into the asset table.
// Exact-zero gating drives elision / quantization decisions: any nonzero
// value must route to the f16 path, so `==` on floats is intentional here.
#[allow(clippy::float_cmp)]
fn pack_tile(tile: &CanvasTile) -> (u8, Vec<u8>) {
    let pixels = tile.pixels();
    let medium = tile.medium();
    let medium_zeroed = medium
        .iter()
        .all(|m| m.wetness == 0.0 && m.impasto == 0.0 && m.pigment_load == 0.0);

    // Pass 1: sparse empty-tile elision (all alpha zero AND all medium zero
    // AND all RGB zero — hidden-but-stored color must survive losslessly).
    if medium_zeroed && pixels.iter().all(|p| *p == [0.0; 4]) {
        return (KIND_EMPTY, Vec::new());
    }

    // Pass 2: adaptive packing. Dry tiles with in-range colors use RGBA8;
    // wet/impasto tiles or tiles with HDR/out-of-range values use RGBA16F.
    let in_unit_range = pixels
        .iter()
        .all(|p| p.iter().all(|&c| (0.0..=1.0).contains(&c)));
    if medium_zeroed && in_unit_range {
        let mut raw = vec![0u8; DRY8_RAW_LEN];
        for (i, px) in pixels.iter().enumerate() {
            raw[i] = quantize_u8(px[0]);
            raw[TILE_PIXELS + i] = quantize_u8(px[1]);
            raw[2 * TILE_PIXELS + i] = quantize_u8(px[2]);
            raw[3 * TILE_PIXELS + i] = quantize_u8(px[3]);
        }
        (KIND_DRY8, raw)
    } else {
        let mut raw = vec![0u8; F16_RAW_LEN];
        for (i, px) in pixels.iter().enumerate() {
            let o = i * 2;
            write_f16_at(&mut raw, o, px[0]);
            write_f16_at(&mut raw, TILE_PIXELS * 2 + o, px[1]);
            write_f16_at(&mut raw, 2 * TILE_PIXELS * 2 + o, px[2]);
            write_f16_at(&mut raw, 3 * TILE_PIXELS * 2 + o, px[3]);
        }
        for (i, m) in medium.iter().enumerate() {
            let o = i * 2;
            write_f16_at(&mut raw, 4 * TILE_PIXELS * 2 + o, m.wetness);
            write_f16_at(&mut raw, 5 * TILE_PIXELS * 2 + o, m.impasto);
            write_f16_at(&mut raw, 6 * TILE_PIXELS * 2 + o, m.pigment_load);
        }
        (KIND_F16, raw)
    }
}

fn expected_raw_len(kind: u8) -> Option<usize> {
    match kind {
        KIND_DRY8 => Some(DRY8_RAW_LEN),
        KIND_F16 => Some(F16_RAW_LEN),
        _ => None,
    }
}

/// Unpacks a decompressed planar payload into `tile` (pixels + medium).
fn unpack_tile(tile: &mut CanvasTile, kind: u8, raw: &[u8]) -> Result<(), AnimError> {
    match kind {
        KIND_DRY8 => {
            for (i, px) in tile.pixels_mut().iter_mut().enumerate() {
                *px = [
                    raw[i] as f32 / 255.0,
                    raw[TILE_PIXELS + i] as f32 / 255.0,
                    raw[2 * TILE_PIXELS + i] as f32 / 255.0,
                    raw[3 * TILE_PIXELS + i] as f32 / 255.0,
                ];
            }
            for m in tile.medium_mut().iter_mut() {
                *m = SurfaceMedium::default();
            }
        }
        KIND_F16 => {
            for (i, px) in tile.pixels_mut().iter_mut().enumerate() {
                let o = i * 2;
                *px = [
                    read_f16_at(raw, o),
                    read_f16_at(raw, TILE_PIXELS * 2 + o),
                    read_f16_at(raw, 2 * TILE_PIXELS * 2 + o),
                    read_f16_at(raw, 3 * TILE_PIXELS * 2 + o),
                ];
            }
            for (i, m) in tile.medium_mut().iter_mut().enumerate() {
                let o = 4 * TILE_PIXELS * 2 + i * 2;
                *m = SurfaceMedium {
                    wetness: read_f16_at(raw, o),
                    impasto: read_f16_at(raw, TILE_PIXELS * 2 + o),
                    pigment_load: read_f16_at(raw, 2 * TILE_PIXELS * 2 + o),
                    _pad: 0.0,
                };
            }
        }
        _ => {
            return Err(AnimError::InvalidConfig(
                "unknown .slop v2 tile payload kind",
            ));
        }
    }
    Ok(())
}

// ── document codec ──────────────────────────────────────────────────────────

pub(crate) fn encode_document_v2(
    w: &mut Vec<u8>,
    doc: &Document,
    assets: &mut AssetTable,
    has_text: bool,
) -> Result<(), AnimError> {
    write_u64(w, doc.active_layer.0);
    write_u64(w, doc.next_layer_id());
    w.push(u8::from(doc.value_check_overlay));
    encode_background_v2(w, &doc.background, assets)?;
    write_u32(w, doc.layers.len() as u32);
    for layer in &doc.layers {
        encode_layer_v2(w, layer, assets, has_text)?;
    }
    Ok(())
}

/// Background texture storage flag: `0` = content-hash reference into the
/// shared asset table, `1` = inline deflate-compressed RGBA (hash-collision
/// fallback, mirroring tile payloads).
const BG_TEX_ASSET: u8 = 0;
const BG_TEX_INLINE: u8 = 1;

/// Encodes a [`CanvasBackground`] (Phase C.2). Tiled-texture pixels are
/// deduplicated through the shared [`AssetTable`] exactly like tile payloads,
/// so the same texture across many frames is stored once.
fn encode_background_v2(
    w: &mut Vec<u8>,
    bg: &CanvasBackground,
    assets: &mut AssetTable,
) -> Result<(), AnimError> {
    match bg {
        CanvasBackground::TransparentCheckerboard => w.push(0),
        CanvasBackground::SolidColor { tint } => {
            w.push(1);
            for &c in tint {
                write_f32(w, c);
            }
        }
        CanvasBackground::TiledTexture {
            rgba,
            width,
            height,
            tile_scale,
            tint,
            paper_tooth,
        } => {
            w.push(2);
            write_f32(w, *tile_scale);
            write_f32(w, *paper_tooth);
            for &c in tint {
                write_f32(w, c);
            }
            write_u32(w, *width);
            write_u32(w, *height);
            let hash = fnv1a64(rgba);
            match assets.classify(hash, rgba) {
                AssetDedup::Absent => {
                    assets.insert(hash, rgba.clone());
                    w.push(BG_TEX_ASSET);
                    write_u64(w, hash);
                }
                AssetDedup::Duplicate => {
                    w.push(BG_TEX_ASSET);
                    write_u64(w, hash);
                }
                AssetDedup::Collision => {
                    let compressed = compress_block(rgba)?;
                    w.push(BG_TEX_INLINE);
                    write_u32(w, compressed.len() as u32);
                    w.extend_from_slice(&compressed);
                }
            }
        }
    }
    Ok(())
}

fn encode_layer_v2(
    w: &mut Vec<u8>,
    layer: &Layer,
    assets: &mut AssetTable,
    has_text: bool,
) -> Result<(), AnimError> {
    write_u64(w, layer.id.0);
    write_str(w, &layer.name);
    w.push(u8::from(layer.visible));
    write_f32(w, layer.opacity);
    w.push(blend_to_u8(layer.blend_mode));
    w.push(u8::from(layer.alpha_lock));
    w.push(u8::from(layer.clipping_mask));
    w.push(u8::from(layer.wetness_locked));
    if has_text {
        w.push(u8::from(layer.text_data.is_some()));
        if let Some(spec) = &layer.text_data {
            encode_text_spec_v2(w, spec);
        }
    }

    match &layer.kind {
        LayerKind::Raster(grid) => {
            w.push(0);
            let tiles = grid.tiles();
            write_u32(w, tiles.len() as u32);
            for (&coord, tile) in tiles {
                write_i32(w, coord.x);
                write_i32(w, coord.y);
                let (kind, raw) = pack_tile(tile);
                if kind == KIND_EMPTY {
                    // Elided: coordinate + kind flag only; load recreates a
                    // fresh default (transparent, zeroed-medium) tile.
                    w.push(KIND_EMPTY);
                    continue;
                }
                let hash = fnv1a64(&raw);
                match assets.classify(hash, &raw) {
                    AssetDedup::Absent => {
                        assets.insert(hash, raw);
                        w.push(kind); // Asset reference: u64 content hash.
                        write_u64(w, hash);
                    }
                    AssetDedup::Duplicate => {
                        w.push(kind);
                        write_u64(w, hash);
                    }
                    AssetDedup::Collision => {
                        // Hash collision with differing bytes: fall back to an
                        // inline compressed payload so decoding stays unambiguous.
                        let compressed = compress_block(&raw)?;
                        w.push(kind | FLAG_INLINE);
                        write_u32(w, compressed.len() as u32);
                        w.extend_from_slice(&compressed);
                    }
                }
            }
        }
        LayerKind::Group { children } => {
            w.push(1);
            write_u32(w, children.len() as u32);
            for child in children {
                encode_layer_v2(w, child, assets, has_text)?;
            }
        }
        LayerKind::Adjustment(corr) => {
            w.push(2);
            encode_correction(w, corr);
        }
    }
    Ok(())
}

/// Encodes editable text-box metadata ([`TextBoxSpec`]). Values are stored
/// losslessly (no clamping): the rasterizer sanitizes at layout time, and the
/// round trip must reproduce the spec exactly.
fn encode_text_spec_v2(w: &mut Vec<u8>, spec: &TextBoxSpec) {
    write_str(w, &spec.text);
    write_f32(w, spec.origin_px[0]);
    write_f32(w, spec.origin_px[1]);
    match spec.max_width_px {
        None => w.push(0),
        Some(width) => {
            w.push(1);
            write_f32(w, width);
        }
    }
    write_f32(w, spec.font_size_px);
    write_f32(w, spec.line_height);
    write_f32(w, spec.letter_spacing_px);
    w.push(match spec.align {
        TextAlign::Left => 0,
        TextAlign::Center => 1,
        TextAlign::Right => 2,
    });
    for &channel in &spec.color {
        write_f32(w, channel);
    }
    match spec.font_asset_id {
        None => w.push(0),
        Some(id) => {
            w.push(1);
            write_u64(w, id);
        }
    }
}

fn decode_text_spec_v2(r: &mut Reader<'_>) -> Result<TextBoxSpec, AnimError> {
    let text = r.read_str()?;
    let origin_px = [r.read_f32()?, r.read_f32()?];
    let max_width_px = if r.read_u8()? != 0 {
        Some(r.read_f32()?)
    } else {
        None
    };
    let font_size_px = r.read_f32()?;
    let line_height = r.read_f32()?;
    let letter_spacing_px = r.read_f32()?;
    let align = match r.read_u8()? {
        0 => TextAlign::Left,
        1 => TextAlign::Center,
        2 => TextAlign::Right,
        _ => {
            return Err(AnimError::InvalidConfig("unknown .slop v2 text alignment"));
        }
    };
    let color = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
    let font_asset_id = if r.read_u8()? != 0 {
        Some(r.read_u64()?)
    } else {
        None
    };
    Ok(TextBoxSpec {
        text,
        origin_px,
        max_width_px,
        font_size_px,
        line_height,
        letter_spacing_px,
        align,
        color,
        font_asset_id,
    })
}

pub(crate) fn decode_document_v2(
    r: &mut Reader<'_>,
    width: u32,
    height: u32,
    assets: &AssetMap,
    has_background: bool,
    has_text: bool,
) -> Result<Document, AnimError> {
    let mut doc = Document::new(width.max(1), height.max(1))
        .map_err(|_| AnimError::InvalidConfig("invalid frame document dimensions"))?;
    doc.layers.clear();
    let active_id = LayerId(r.read_u64()?);
    let next_id = r.read_u64()?;
    doc.value_check_overlay = r.read_u8()? != 0;
    doc.background = decode_background_v2(r, assets, has_background)?;
    let layer_count = r.read_u32()? as usize;
    for _ in 0..layer_count {
        doc.layers.push(decode_layer_v2(r, assets, has_text)?);
    }
    if doc.layers.is_empty() {
        doc.add_raster_layer("Layer 1");
    } else {
        doc.active_layer = active_id;
        doc.set_next_layer_id(next_id);
    }
    Ok(doc)
}

/// Decodes a [`CanvasBackground`] written by [`encode_background_v2`]. When
/// the project header lacked the `V2_HEADER_HAS_BACKGROUND` flag (older v2
/// files), returns the default transparent-checkerboard background.
fn decode_background_v2(
    r: &mut Reader<'_>,
    assets: &AssetMap,
    has_background: bool,
) -> Result<CanvasBackground, AnimError> {
    if !has_background {
        return Ok(CanvasBackground::default());
    }
    let mode = r.read_u8()?;
    match mode {
        0 => Ok(CanvasBackground::TransparentCheckerboard),
        1 => {
            let tint = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
            Ok(CanvasBackground::SolidColor { tint })
        }
        2 => {
            let tile_scale = r.read_f32()?;
            let paper_tooth = r.read_f32()?;
            let tint = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
            let width = r.read_u32()?;
            let height = r.read_u32()?;
            let expected_len = (width as usize)
                .checked_mul(height as usize)
                .and_then(|p| p.checked_mul(4))
                .filter(|&len| len > 0)
                .ok_or(AnimError::InvalidConfig(
                    "invalid .slop v2 background texture dimensions",
                ))?;
            let compressed = match r.read_u8()? {
                BG_TEX_ASSET => {
                    let hash = r.read_u64()?;
                    assets.get(&hash).cloned().ok_or(AnimError::InvalidConfig(
                        ".slop v2 background references a missing asset hash",
                    ))?
                }
                BG_TEX_INLINE => {
                    let len = r.read_u32()? as usize;
                    r.read_bytes(len)?.to_vec()
                }
                _ => {
                    return Err(AnimError::InvalidConfig(
                        "unknown .slop v2 background texture flag",
                    ));
                }
            };
            let rgba = decompress_block(&compressed, expected_len)?;
            Ok(CanvasBackground::TiledTexture {
                rgba,
                width,
                height,
                tile_scale,
                tint,
                paper_tooth,
            })
        }
        _ => Err(AnimError::InvalidConfig("unknown .slop v2 background mode")),
    }
}

fn decode_layer_v2(
    r: &mut Reader<'_>,
    assets: &AssetMap,
    has_text: bool,
) -> Result<Layer, AnimError> {
    let id = LayerId(r.read_u64()?);
    let name = r.read_str()?;
    let visible = r.read_u8()? != 0;
    let opacity = r.read_f32()?.clamp(0.0, 1.0);
    let blend_mode = u8_to_blend(r.read_u8()?);
    let alpha_lock = r.read_u8()? != 0;
    let clipping_mask = r.read_u8()? != 0;
    let wetness_locked = r.read_u8()? != 0;
    let text_data = if has_text && r.read_u8()? != 0 {
        Some(decode_text_spec_v2(r)?)
    } else {
        None
    };
    let kind_tag = r.read_u8()?;

    let kind = match kind_tag {
        0 => {
            let mut grid = TileGrid::new();
            let tile_count = r.read_u32()? as usize;
            for _ in 0..tile_count {
                let tx = r.read_i32()?;
                let ty = r.read_i32()?;
                let flag = r.read_u8()?;
                let tile_kind = flag & KIND_MASK;
                let coord = TileCoord { x: tx, y: ty };
                let tile = grid.get_or_create_tile(coord);
                if tile_kind == KIND_EMPTY {
                    // Elided tile: the fresh default tile is already in place.
                    continue;
                }
                let Some(expected_len) = expected_raw_len(tile_kind) else {
                    return Err(AnimError::InvalidConfig(
                        "unknown .slop v2 tile payload kind",
                    ));
                };
                let compressed = if flag & FLAG_INLINE != 0 {
                    let len = r.read_u32()? as usize;
                    r.read_bytes(len)?.to_vec()
                } else {
                    let hash = r.read_u64()?;
                    assets.get(&hash).cloned().ok_or(AnimError::InvalidConfig(
                        ".slop v2 tile references a missing asset hash",
                    ))?
                };
                let raw = decompress_block(&compressed, expected_len)?;
                unpack_tile(tile, tile_kind, &raw)?;
            }
            LayerKind::Raster(grid)
        }
        1 => {
            let child_count = r.read_u32()? as usize;
            let mut children = Vec::with_capacity(child_count.min(256));
            for _ in 0..child_count {
                children.push(decode_layer_v2(r, assets, has_text)?);
            }
            LayerKind::Group { children }
        }
        2 => LayerKind::Adjustment(decode_correction(r)?),
        _ => {
            return Err(AnimError::InvalidConfig(
                "unknown layer kind tag in .slop v2",
            ));
        }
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
        text_data,
        kind,
    })
}

/// Collects every `font_asset_id` referenced by text layers (recursing into
/// groups) across a layer stack.
fn collect_text_font_ids(layers: &[Layer], out: &mut Vec<u64>) {
    for layer in layers {
        if let Some(id) = layer.text_data.as_ref().and_then(|spec| spec.font_asset_id) {
            out.push(id);
        }
        if let LayerKind::Group { children } = &layer.kind {
            collect_text_font_ids(children, out);
        }
    }
}

// ── project codec ───────────────────────────────────────────────────────────

/// Serializes `project` into a compact `.slop` v2 buffer (magic `SLOP\x02`).
pub(crate) fn encode_slop_project_v2(project: &SlopProject) -> Result<Vec<u8>, AnimError> {
    encode_slop_project_v2_with_text(project, true)
}

/// Shared v2 encoder body. `has_text` controls the [`V2_HEADER_HAS_TEXT`]
/// header bit and whether layers carry editable text metadata; production
/// saves always pass `true`, while the `false` path reproduces pre-Phase-D
/// v2 byte streams for backward-compatibility tests.
fn encode_slop_project_v2_with_text(
    project: &SlopProject,
    has_text: bool,
) -> Result<Vec<u8>, AnimError> {
    // Validate every text layer's font reference up front and collect the
    // referenced font blobs (deduplicated by content hash) into a dedicated
    // font-table section emitted after the tile asset table.
    let mut font_ids = Vec::new();
    if has_text {
        for doc in project.frame_docs.values() {
            collect_text_font_ids(&doc.layers, &mut font_ids);
        }
        font_ids.sort_unstable();
        font_ids.dedup();
    }
    let mut font_entries: Vec<(u64, &[u8])> = Vec::with_capacity(font_ids.len());
    for &id in &font_ids {
        let bytes = project.fonts.get(&id).ok_or(AnimError::InvalidConfig(
            "text layer references a font asset missing from the project font table",
        ))?;
        if fnv1a64(bytes) != id {
            return Err(AnimError::InvalidConfig(
                "project font table entry does not match its content hash",
            ));
        }
        font_entries.push((id, bytes));
    }

    // Encode frame documents while collecting deduplicated tile assets,
    // then emit header + timeline + asset table + font table + documents.
    let mut assets = AssetTable::new();
    let mut docs_buf: Vec<u8> = Vec::new();
    write_u32(&mut docs_buf, project.frame_docs.len() as u32);
    for (&frame_idx, doc) in &project.frame_docs {
        write_u32(&mut docs_buf, frame_idx);
        encode_document_v2(&mut docs_buf, doc, &mut assets, has_text)?;
    }

    let text_bit = if has_text { V2_HEADER_HAS_TEXT } else { 0 };
    let mut w = Vec::with_capacity(64 * 1024);
    w.extend_from_slice(V2_MAGIC);
    write_u32(
        &mut w,
        V2_HEADER_FLAGS | V2_HEADER_HAS_BACKGROUND | text_bit,
    );
    write_u32(&mut w, project.width);
    write_u32(&mut w, project.height);
    encode_timeline_meta(&mut w, &project.timeline);
    encode_exclusions(&mut w, &project.export_excluded);
    assets.encode(&mut w)?;
    if has_text {
        write_u32(&mut w, font_entries.len() as u32);
        for &(hash, bytes) in &font_entries {
            let compressed = compress_block(bytes)?;
            write_u64(&mut w, hash);
            write_u32(&mut w, bytes.len() as u32);
            write_u32(&mut w, compressed.len() as u32);
            w.extend_from_slice(&compressed);
        }
    }
    w.extend_from_slice(&docs_buf);
    Ok(w)
}

/// Deserializes a `.slop` v2 buffer with explicit bounds checking.
pub(crate) fn decode_slop_project_v2(bytes: &[u8]) -> Result<SlopProject, AnimError> {
    let mut r = Reader::new(bytes);
    let magic = r.read_bytes(V2_MAGIC.len())?;
    if magic != V2_MAGIC {
        return Err(AnimError::InvalidConfig(
            "invalid .slop project header magic",
        ));
    }
    let flags = r.read_u32()?;
    let has_background = flags & V2_HEADER_HAS_BACKGROUND != 0;
    let has_text = flags & V2_HEADER_HAS_TEXT != 0;
    let width = r.read_u32()?;
    let height = r.read_u32()?;
    let timeline = decode_timeline_meta(&mut r)?;
    let export_excluded = decode_exclusions(&mut r)?;
    let assets = AssetTable::decode(&mut r)?;

    // Font-table section (gated by V2_HEADER_HAS_TEXT): content-hashed,
    // deflate-compressed font blobs referenced by text layers. The original
    // length is stored per entry so `decompress_block` can bound expansion,
    // and the content hash is re-verified after decompression.
    let mut fonts = BTreeMap::new();
    if has_text {
        let font_count = r.read_u32()? as usize;
        for _ in 0..font_count {
            let hash = r.read_u64()?;
            let original_len = r.read_u32()? as usize;
            let compressed_len = r.read_u32()? as usize;
            let compressed = r.read_bytes(compressed_len)?.to_vec();
            let raw = decompress_block(&compressed, original_len)?;
            if fnv1a64(&raw) != hash {
                return Err(AnimError::InvalidConfig(
                    ".slop v2 font table entry does not match its content hash",
                ));
            }
            fonts.insert(hash, raw);
        }
    }

    let doc_count = r.read_u32()? as usize;
    let mut frame_docs = BTreeMap::new();
    for _ in 0..doc_count {
        let frame_idx = r.read_u32()?;
        let doc = decode_document_v2(&mut r, width, height, &assets, has_background, has_text)?;
        frame_docs.insert(frame_idx, doc);
    }

    Ok(SlopProject {
        width,
        height,
        timeline,
        frame_docs,
        export_excluded,
        fonts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_round_trips_known_values_and_edge_cases() {
        assert_eq!(f32_to_f16_bits(1.0), 0x3C00);
        assert_eq!(f32_to_f16_bits(2.0), 0x4000);
        assert_eq!(f32_to_f16_bits(0.5), 0x3800);
        assert_eq!(f32_to_f16_bits(-2.0), 0xC000);
        assert_eq!(f32_to_f16_bits(0.0), 0x0000);
        assert_eq!(f32_to_f16_bits(-0.0), 0x8000);
        assert_eq!(f32_to_f16_bits(65504.0), 0x7BFF); // Largest finite f16.
        assert_eq!(f32_to_f16_bits(2f32.powi(-24)), 0x0001); // Smallest subnormal.
        assert_eq!(f32_to_f16_bits(2f32.powi(-14)), 0x0400); // Smallest normal.
        assert_eq!(f32_to_f16_bits(f32::INFINITY), 0x7C00);
        assert_eq!(f32_to_f16_bits(f32::NEG_INFINITY), 0xFC00);
        assert_eq!(f32_to_f16_bits(f32::NAN) & 0x7FFF, 0x7C00 | 0x0200);

        for v in [
            0.0f32, 1e-4, 0.001, 0.3, 0.5, 0.7, 1.0, 1.2, 1.5, 2.0, 10.0, 1000.0, 65504.0, -0.3,
            -1.5, -1000.0,
        ] {
            let back = f16_bits_to_f32(f32_to_f16_bits(v));
            let scale = v.abs().max(1.0);
            assert!(
                (back - v).abs() <= 1e-3 * scale,
                "f16 round trip {v} -> {back}"
            );
        }
        assert!(f16_bits_to_f32(0x7C01).is_nan());
        assert_eq!(f16_bits_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(f16_bits_to_f32(0x03FF), 1023.0f32 * 2f32.powi(-24));
    }

    #[test]
    fn fnv1a64_is_deterministic_and_distinguishes_content() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"foobar"), fnv1a64(b"foobar"));
        assert_ne!(fnv1a64(b"foobar"), fnv1a64(b"foobaz"));
    }

    #[test]
    fn asset_table_dedups_by_content_hash() {
        let mut table = AssetTable::new();
        let hash = fnv1a64(b"payload-a");
        assert_eq!(table.classify(hash, b"payload-a"), AssetDedup::Absent);
        table.insert(hash, b"payload-a".to_vec());
        assert_eq!(table.classify(hash, b"payload-a"), AssetDedup::Duplicate);
        assert_eq!(
            table.classify(fnv1a64(b"payload-b"), b"payload-b"),
            AssetDedup::Absent
        );
        // Same hash with different bytes -> collision (inline fallback trigger).
        assert_eq!(
            table.classify(hash, b"payload-different"),
            AssetDedup::Collision
        );
    }

    #[test]
    fn compression_round_trips_and_rejects_corruption() {
        let raw = vec![7u8; 4096];
        let compressed = compress_block(&raw).unwrap();
        assert_eq!(decompress_block(&compressed, 4096).unwrap(), raw);

        // Flat content must compress to almost nothing.
        let flat = vec![0u8; 65536];
        assert!(compress_block(&flat).unwrap().len() < 200);

        // Truncated / garbage / wrong-length payloads all error, never panic.
        assert!(decompress_block(&compressed[..compressed.len() / 2], 4096).is_err());
        assert!(decompress_block(&[0xFF, 0xFE, 0xFD, 0xFC, 0xFB, 0xFD], 4096).is_err());
        assert!(decompress_block(&compressed, 4095).is_err());
    }

    #[test]
    fn pack_tile_elides_empty_and_splits_dry_vs_wet() {
        let tile = CanvasTile::new();
        let (kind, raw) = pack_tile(&tile);
        assert_eq!(kind, KIND_EMPTY);
        assert!(raw.is_empty());

        // alpha == 0 with nonzero RGB is NOT elided (hidden color must
        // survive losslessly) and takes the RGBA8 path.
        let mut tile = CanvasTile::new();
        tile.set_pixel(10, 10, [0.5, 0.2, 0.1, 0.0]).unwrap();
        let (kind, raw) = pack_tile(&tile);
        assert_eq!(kind, KIND_DRY8);
        assert_eq!(raw.len(), DRY8_RAW_LEN);
        assert!(raw[3 * TILE_PIXELS..].iter().all(|&a| a == 0));

        // Any nonzero medium routes to the f16 path even with in-range colors.
        let mut tile = CanvasTile::new();
        tile.set_pixel(0, 0, [0.5, 0.5, 0.5, 1.0]).unwrap();
        tile.set_medium(
            0,
            0,
            SurfaceMedium {
                wetness: 0.1,
                impasto: 0.0,
                pigment_load: 0.0,
                _pad: 0.0,
            },
        )
        .unwrap();
        let (kind, raw) = pack_tile(&tile);
        assert_eq!(kind, KIND_F16);
        assert_eq!(raw.len(), F16_RAW_LEN);

        // HDR (> 1.0) dry tiles also route to f16.
        let mut tile = CanvasTile::new();
        tile.set_pixel(0, 0, [2.0, 0.5, 0.5, 1.0]).unwrap();
        let (kind, _) = pack_tile(&tile);
        assert_eq!(kind, KIND_F16);

        // pack/unpack round trip within RGBA8 tolerance.
        let mut tile = CanvasTile::new();
        tile.set_pixel(5, 6, [0.25, 0.5, 0.75, 1.0]).unwrap();
        let (kind, raw) = pack_tile(&tile);
        let mut restored = CanvasTile::new();
        unpack_tile(&mut restored, kind, &raw).unwrap();
        let px = restored.get_pixel(5, 6).unwrap();
        assert!((px[0] - 0.25).abs() < 1.0 / 255.0);
        assert!((px[1] - 0.5).abs() < 1.0 / 255.0);
        assert!((px[2] - 0.75).abs() < 1.0 / 255.0);
        assert!((px[3] - 1.0).abs() < 1.0 / 255.0);
        assert!(restored.medium()[5 * TILE_SIZE as usize + 6].wetness.abs() < f32::EPSILON);
    }

    #[test]
    fn unpack_tile_rejects_unknown_kind() {
        let mut tile = CanvasTile::new();
        let err = unpack_tile(&mut tile, 9, &[]).unwrap_err();
        assert!(matches!(err, AnimError::InvalidConfig(_)));
    }

    // ── Phase D: text-layer metadata + font asset table ─────────────────────

    use std::collections::HashSet;

    use crate::project::{
        SlopProject, decode_slop_project, encode_slop_project, encode_slop_project_v1,
        slop_font_asset_id,
    };
    use crate::timeline::Timeline;
    use layer_psd::Document;

    const TEST_FONT_BYTES: &[u8] = b"test-font-bytes-for-the-slop-v2-round-trip";

    /// Builds a project with two text layers sharing one font plus a painted
    /// raster pixel, returning `(project, first_spec, font_id)`. The base
    /// layer is always [`LayerId(1)`] (`Document::new`'s fixed first layer);
    /// note that `add_raster_layer` moves `active_layer` to the new caption
    /// layer, so tests must address the base layer by ID.
    fn text_project() -> (SlopProject, TextBoxSpec, u64) {
        let font_id = slop_font_asset_id(TEST_FONT_BYTES);
        let mut doc = Document::new(64, 64).unwrap();
        let base_layer = doc.active_layer;
        let LayerKind::Raster(grid) = &mut doc.find_layer_mut(base_layer).unwrap().kind else {
            panic!("base layer must stay raster");
        };
        grid.set_pixel(5, 6, [0.25, 0.5, 0.75, 1.0]);
        let spec = TextBoxSpec {
            text: "Hello\nWorld".to_string(),
            origin_px: [10.5, 20.25],
            max_width_px: Some(200.0),
            font_size_px: 48.5,
            line_height: 1.35,
            letter_spacing_px: 1.25,
            align: TextAlign::Center,
            color: [0.1, 0.2, 0.3, 0.9],
            font_asset_id: Some(font_id),
        };
        doc.find_layer_mut(base_layer).unwrap().text_data = Some(spec.clone());

        let second = doc.add_raster_layer("Caption");
        doc.find_layer_mut(second).unwrap().text_data = Some(TextBoxSpec {
            text: "Same font, no wrap".to_string(),
            font_asset_id: Some(font_id),
            ..Default::default()
        });

        let mut project = SlopProject {
            width: 64,
            height: 64,
            timeline: Timeline::new(1, 24.0).unwrap(),
            frame_docs: BTreeMap::new(),
            export_excluded: HashSet::new(),
            fonts: BTreeMap::new(),
        };
        project.fonts.insert(font_id, TEST_FONT_BYTES.to_vec());
        project.frame_docs.insert(0, doc);
        (project, spec, font_id)
    }

    #[test]
    fn slop_v2_round_trip_preserves_text_metadata_and_deduplicated_fonts() {
        let (project, spec, font_id) = text_project();
        let bytes = encode_slop_project(&project).unwrap();
        let loaded = decode_slop_project(&bytes).unwrap();

        let ldoc = &loaded.frame_docs[&0];
        let base_layer = LayerId(1);
        // Editable text metadata survived losslessly alongside the tiles.
        assert_eq!(ldoc.find_layer(base_layer).unwrap().text_data, Some(spec));
        let caption = ldoc.find_layer(LayerId(2)).unwrap();
        assert_eq!(
            caption.text_data,
            Some(TextBoxSpec {
                text: "Same font, no wrap".to_string(),
                font_asset_id: Some(font_id),
                ..Default::default()
            })
        );

        // Rasterized tile pixels survived next to the metadata (RGBA8 path).
        let LayerKind::Raster(grid) = &ldoc.find_layer(base_layer).unwrap().kind else {
            panic!("base layer must stay raster");
        };
        let (coord, lx, ly) = TileGrid::canvas_to_tile(5, 6);
        let pixel = grid.get_tile(coord).unwrap().get_pixel(lx, ly).unwrap();
        assert!((pixel[0] - 0.25).abs() < 1.0 / 255.0);
        assert!((pixel[1] - 0.5).abs() < 1.0 / 255.0);

        // Font bytes round-tripped exactly, deduplicated to a single entry.
        assert_eq!(loaded.fonts.get(&font_id), Some(&TEST_FONT_BYTES.to_vec()));
        assert_eq!(loaded.fonts.len(), 1);
    }

    #[test]
    fn text_layer_with_missing_or_mismatched_font_fails_save_typed() {
        // Reference to a font that was never loaded into the project table.
        let (mut project, spec, _) = text_project();
        let mut broken = spec.clone();
        broken.font_asset_id = Some(0x1234_5678);
        let base_id = project.frame_docs[&0].active_layer;
        project
            .frame_docs
            .get_mut(&0)
            .unwrap()
            .find_layer_mut(base_id)
            .unwrap()
            .text_data = Some(broken);
        let err = encode_slop_project(&project).unwrap_err();
        assert!(matches!(err, AnimError::InvalidConfig(_)));

        // Font bytes stored under the wrong content hash.
        let (mut project, _, font_id) = text_project();
        project.fonts.insert(font_id, b"different bytes".to_vec());
        let err = encode_slop_project(&project).unwrap_err();
        assert!(matches!(err, AnimError::InvalidConfig(_)));
    }

    #[test]
    fn v1_projects_load_with_no_text_metadata_and_v1_writer_drops_it() {
        let (project, _, _) = text_project();
        // The v1 writer predates text layers: it must not corrupt the file.
        let bytes = encode_slop_project_v1(&project).unwrap();
        let loaded = decode_slop_project(&bytes).unwrap();
        assert!(loaded.fonts.is_empty());
        for doc in loaded.frame_docs.values() {
            for layer in &doc.layers {
                assert!(layer.text_data.is_none());
            }
        }
        // Pixels still round-trip through v1 (on the base layer, not the
        // active caption layer `add_raster_layer` selected).
        let doc = &loaded.frame_docs[&0];
        let LayerKind::Raster(grid) = &doc.find_layer(LayerId(1)).unwrap().kind else {
            panic!("base layer must stay raster");
        };
        let (coord, lx, ly) = TileGrid::canvas_to_tile(5, 6);
        assert_eq!(
            grid.get_tile(coord).unwrap().get_pixel(lx, ly).unwrap(),
            [0.25, 0.5, 0.75, 1.0]
        );
    }

    #[test]
    fn flagless_v2_files_decode_without_text_metadata() {
        // Emulate a pre-Phase-D v2 file: encode with the text path disabled
        // (no HAS_TEXT header bit, no per-layer text flags, no font-table
        // section). Tiles and backgrounds are unaffected.
        let (project, _, _) = text_project();
        let bytes = encode_slop_project_v2_with_text(&project, false).unwrap();
        let flags = u32::from_le_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]);
        assert_eq!(flags & V2_HEADER_HAS_TEXT, 0);
        assert_ne!(flags & V2_HEADER_HAS_BACKGROUND, 0);

        let loaded = decode_slop_project(&bytes).unwrap();
        assert!(loaded.fonts.is_empty());
        for doc in loaded.frame_docs.values() {
            for layer in &doc.layers {
                assert!(layer.text_data.is_none());
            }
        }
        // Tiles and backgrounds from the same file still decode.
        let doc = &loaded.frame_docs[&0];
        let LayerKind::Raster(grid) = &doc.find_layer(LayerId(1)).unwrap().kind else {
            panic!("base layer must stay raster");
        };
        let (coord, lx, ly) = TileGrid::canvas_to_tile(5, 6);
        let pixel = grid.get_tile(coord).unwrap().get_pixel(lx, ly).unwrap();
        assert!((pixel[0] - 0.25).abs() < 1.0 / 255.0);
    }
}
