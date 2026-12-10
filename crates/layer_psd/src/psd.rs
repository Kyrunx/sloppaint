//! Pure-Rust Adobe Photoshop `.psd` binary importer and exporter.
//!
//! Supports 8-bit RGB (`ColorMode = 3`) PSD files with:
//! - Multiple raster layers and nested folder groups (`lsct` divider blocks)
//! - Unicode (`luni`) and Pascal layer names
//! - Blend modes (`norm`, `mul `, `scrn`, `ovly`, etc.), opacity, visibility, clipping
//! - Raw (`0`) and PackBits RLE (`1`) channel compression
//! - Merged composite preview section for external viewer compatibility

use std::io::{Cursor, Read, Write};

use paint_core::TileGrid;
use paint_pigment::LinearRgba;

use crate::blend::BlendMode;
use crate::document::{Document, Layer, LayerId, LayerKind};

const PSD_SIGNATURE: &[u8; 4] = b"8BPS";
const BIM_SIGNATURE: &[u8; 4] = b"8BIM";
const COLOR_MODE_RGB: u16 = 3;

/// Typed errors returned by `.psd` parsing and writing.
#[derive(Debug, thiserror::Error)]
pub enum PsdError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid PSD file signature (expected '8BPS')")]
    InvalidSignature,
    #[error("unsupported PSD version {0} (expected 1)")]
    UnsupportedVersion(u16),
    #[error("unsupported PSD color mode {0} (expected 3 = RGB)")]
    UnsupportedColorMode(u16),
    #[error("unsupported channel depth {0} (expected 8 bits/channel)")]
    UnsupportedDepth(u16),
    #[error("invalid PSD dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("unsupported PSD channel compression method {0}")]
    UnsupportedCompression(u16),
    #[error("malformed or truncated PSD section: {0}")]
    Malformed(&'static str),
    #[error("layer count or image buffer exceeds addressable limits")]
    Overflow,
}

/// Exports a [`Document`] into standard 8-bit RGB `.psd` binary bytes using
/// PackBits RLE compression.
///
/// # Errors
///
/// Returns [`PsdError`] if dimensions are zero or serialization fails.
pub fn export_psd(doc: &Document) -> Result<Vec<u8>, PsdError> {
    if doc.width == 0 || doc.height == 0 {
        return Err(PsdError::InvalidDimensions {
            width: doc.width,
            height: doc.height,
        });
    }

    let mut flat_records = Vec::new();
    collect_export_records(&doc.layers, &mut flat_records, doc.width, doc.height);

    let mut out = Vec::new();

    // 1. File Header (26 bytes)
    out.write_all(PSD_SIGNATURE)?;
    write_u16(&mut out, 1)?; // Version 1 (PSD)
    out.write_all(&[0u8; 6])?; // Reserved
    write_u16(&mut out, 4)?; // Channels: R, G, B, A
    write_u32(&mut out, doc.height)?;
    write_u32(&mut out, doc.width)?;
    write_u16(&mut out, 8)?; // 8 bits per channel
    write_u16(&mut out, COLOR_MODE_RGB)?;

    // 2. Color Mode Data (empty for RGB)
    write_u32(&mut out, 0)?;

    // 3. Image Resources (empty)
    write_u32(&mut out, 0)?;

    // 4. Layer & Mask Information Section
    let mut layer_mask_section = Vec::new();
    let layer_info = encode_layer_info(&flat_records)?;
    write_u32(&mut layer_mask_section, layer_info.len() as u32)?;
    layer_mask_section.extend_from_slice(&layer_info);
    // Global layer mask info length (0)
    write_u32(&mut layer_mask_section, 0)?;

    write_u32(&mut out, layer_mask_section.len() as u32)?;
    out.extend_from_slice(&layer_mask_section);

    // 5. Merged Image Data (PackBits RLE, planar R, G, B, A)
    let merged = doc.flatten_srgb_u8();
    write_u16(&mut out, 1)?; // Compression = RLE
    let pixel_count = (doc.width as usize)
        .checked_mul(doc.height as usize)
        .ok_or(PsdError::Overflow)?;
    let mut scanline_counts = Vec::with_capacity(4 * doc.height as usize);
    let mut rle_payload = Vec::new();
    for ch in 0..4usize {
        for y in 0..doc.height as usize {
            let mut row = Vec::with_capacity(doc.width as usize);
            for x in 0..doc.width as usize {
                let idx = (y * doc.width as usize + x) * 4 + ch;
                if idx < pixel_count * 4 {
                    row.push(merged[idx]);
                }
            }
            let packed = packbits_encode(&row);
            scanline_counts.push(packed.len() as u16);
            rle_payload.extend_from_slice(&packed);
        }
    }
    for cnt in scanline_counts {
        write_u16(&mut out, cnt)?;
    }
    out.extend_from_slice(&rle_payload);

    Ok(out)
}

/// Imports a `.psd` byte slice into a [`Document`].
///
/// # Errors
///
/// Returns [`PsdError`] for invalid signatures, unsupported color modes or bit depths,
/// or truncated sections.
pub fn import_psd(bytes: &[u8]) -> Result<Document, PsdError> {
    let mut cur = Cursor::new(bytes);
    let mut sig = [0u8; 4];
    cur.read_exact(&mut sig)?;
    if &sig != PSD_SIGNATURE {
        return Err(PsdError::InvalidSignature);
    }

    let version = read_u16(&mut cur)?;
    if version != 1 {
        return Err(PsdError::UnsupportedVersion(version));
    }
    let mut reserved = [0u8; 6];
    cur.read_exact(&mut reserved)?;

    let channels = read_u16(&mut cur)?;
    let height = read_u32(&mut cur)?;
    let width = read_u32(&mut cur)?;
    let depth = read_u16(&mut cur)?;
    let color_mode = read_u16(&mut cur)?;

    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return Err(PsdError::InvalidDimensions { width, height });
    }
    if depth != 8 {
        return Err(PsdError::UnsupportedDepth(depth));
    }
    if color_mode != COLOR_MODE_RGB {
        return Err(PsdError::UnsupportedColorMode(color_mode));
    }

    // Color mode data + Image resources
    let color_len = read_u32(&mut cur)?;
    skip_bytes(&mut cur, color_len as u64)?;
    let res_len = read_u32(&mut cur)?;
    skip_bytes(&mut cur, res_len as u64)?;

    // Layer and Mask info
    let layer_mask_len = read_u32(&mut cur)?;
    if (layer_mask_len as usize) > bytes.len() {
        return Err(PsdError::Malformed(
            "PSD layer mask length exceeds file size",
        ));
    }
    let mut doc =
        Document::new(width, height).map_err(|_| PsdError::InvalidDimensions { width, height })?;

    if layer_mask_len > 0 {
        let mut lm_buf = vec![0u8; layer_mask_len as usize];
        cur.read_exact(&mut lm_buf)?;
        let parsed = parse_layer_mask_section(&lm_buf, width, height, &mut doc)?;
        if !parsed.is_empty() {
            doc.active_layer = find_first_leaf_id(&parsed).unwrap_or(LayerId(1));
            doc.layers = parsed;
            return Ok(doc);
        }
    }

    // Fallback: flat PSD with no layer records -> read merged image data into Layer 1.
    let compression = read_u16(&mut cur)?;
    let planes = decode_planar_image(&mut cur, width, height, channels.min(4), compression)?;
    if let Some(Layer {
        kind: LayerKind::Raster(grid),
        ..
    }) = doc.layers.first_mut()
    {
        populate_grid_from_planes(grid, 0, 0, width, height, &planes);
    }

    Ok(doc)
}

#[derive(Debug, Clone)]
struct ExportRecord {
    name: String,
    visible: bool,
    opacity: u8,
    blend_mode: BlendMode,
    clipping: bool,
    section_divider: Option<u32>, // Some(1)=open folder, Some(3)=bounding/divider end
    width: u32,
    height: u32,
    srgb_rgba: Vec<u8>,
}

fn collect_export_records(layers: &[Layer], out: &mut Vec<ExportRecord>, doc_w: u32, doc_h: u32) {
    for layer in layers {
        match &layer.kind {
            LayerKind::Group { children } => {
                // PSD stores group end divider (`lsct` = 3) below its children in bottom-to-top order.
                out.push(ExportRecord {
                    name: "</Layer group>".to_string(),
                    visible: layer.visible,
                    opacity: 255,
                    blend_mode: BlendMode::Normal,
                    clipping: false,
                    section_divider: Some(3),
                    width: 0,
                    height: 0,
                    srgb_rgba: Vec::new(),
                });
                collect_export_records(children, out, doc_w, doc_h);
                out.push(ExportRecord {
                    name: layer.name.clone(),
                    visible: layer.visible,
                    opacity: (layer.opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
                    blend_mode: layer.blend_mode,
                    clipping: layer.clipping_mask,
                    section_divider: Some(1),
                    width: 0,
                    height: 0,
                    srgb_rgba: Vec::new(),
                });
            }
            LayerKind::Raster(grid) => {
                let mut srgb = vec![0u8; (doc_w * doc_h * 4) as usize];
                for y in 0..doc_h {
                    for x in 0..doc_w {
                        let (coord, lx, ly) = TileGrid::canvas_to_tile(x as i32, y as i32);
                        if let Some(tile) = grid.get_tile(coord)
                            && let Ok(px) = tile.get_pixel(lx, ly)
                            && px[3] > 0.0
                        {
                            let c = LinearRgba {
                                r: px[0],
                                g: px[1],
                                b: px[2],
                                a: px[3],
                            }
                            .to_srgb_u8();
                            let off = ((y * doc_w + x) * 4) as usize;
                            srgb[off..off + 4].copy_from_slice(&c);
                        }
                    }
                }
                out.push(ExportRecord {
                    name: layer.name.clone(),
                    visible: layer.visible,
                    opacity: (layer.opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
                    blend_mode: layer.blend_mode,
                    clipping: layer.clipping_mask,
                    section_divider: None,
                    width: doc_w,
                    height: doc_h,
                    srgb_rgba: srgb,
                });
            }
            LayerKind::Adjustment(_) => {
                // Non-destructive adjustments export as empty placeholder layer record.
                out.push(ExportRecord {
                    name: layer.name.clone(),
                    visible: layer.visible,
                    opacity: (layer.opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
                    blend_mode: layer.blend_mode,
                    clipping: layer.clipping_mask,
                    section_divider: None,
                    width: 0,
                    height: 0,
                    srgb_rgba: Vec::new(),
                });
            }
        }
    }
}

fn encode_layer_info(records: &[ExportRecord]) -> Result<Vec<u8>, PsdError> {
    let mut info = Vec::new();
    let count = i16::try_from(records.len()).map_err(|_| PsdError::Overflow)?;
    write_i16(&mut info, count)?;

    let mut channel_blobs = Vec::with_capacity(records.len());
    for rec in records {
        let mut encoded_channels: Vec<(i16, Vec<u8>)> = Vec::with_capacity(4);
        let ids: [i16; 4] = [-1, 0, 1, 2]; // A, R, G, B
        let ch_offsets: [usize; 4] = [3, 0, 1, 2];

        for (i, &ch_id) in ids.iter().enumerate() {
            let mut blob = Vec::new();
            if rec.width == 0 || rec.height == 0 {
                write_u16(&mut blob, 0)?; // Raw empty channel (2 bytes)
            } else {
                write_u16(&mut blob, 1)?; // RLE
                let mut counts = Vec::with_capacity(rec.height as usize);
                let mut packed_all = Vec::new();
                let c_off = ch_offsets[i];
                for y in 0..rec.height as usize {
                    let mut row = Vec::with_capacity(rec.width as usize);
                    for x in 0..rec.width as usize {
                        let px_off = (y * rec.width as usize + x) * 4 + c_off;
                        row.push(rec.srgb_rgba[px_off]);
                    }
                    let packed = packbits_encode(&row);
                    counts.push(packed.len() as u16);
                    packed_all.extend_from_slice(&packed);
                }
                for cnt in counts {
                    write_u16(&mut blob, cnt)?;
                }
                blob.extend_from_slice(&packed_all);
            }
            encoded_channels.push((ch_id, blob));
        }

        // Layer bounds (top, left, bottom, right)
        write_i32(&mut info, 0)?;
        write_i32(&mut info, 0)?;
        write_i32(&mut info, rec.height as i32)?;
        write_i32(&mut info, rec.width as i32)?;

        write_u16(&mut info, 4)?; // 4 channels
        for (ch_id, blob) in &encoded_channels {
            write_i16(&mut info, *ch_id)?;
            write_u32(&mut info, blob.len() as u32)?;
        }

        info.write_all(BIM_SIGNATURE)?;
        info.write_all(&rec.blend_mode.to_psd_key())?;
        info.push(rec.opacity);
        info.push(u8::from(rec.clipping));
        let flags = if rec.visible { 0x00 } else { 0x02 };
        info.push(flags);
        info.push(0); // Filler

        let mut extra = Vec::new();
        write_u32(&mut extra, 0)?; // Layer mask data length
        write_u32(&mut extra, 0)?; // Blending ranges length

        // Pascal string (padded to 4-byte boundary)
        let ascii_bytes: Vec<u8> = rec
            .name
            .bytes()
            .take(255)
            .map(|b| if b.is_ascii() { b } else { b'?' })
            .collect();
        extra.push(ascii_bytes.len() as u8);
        extra.extend_from_slice(&ascii_bytes);
        while !extra.len().is_multiple_of(4) {
            extra.push(0);
        }

        // Tagged block: Unicode layer name (`luni`)
        write_tagged_luni(&mut extra, &rec.name)?;

        // Tagged block: Section divider (`lsct`) for folders
        if let Some(div_type) = rec.section_divider {
            extra.write_all(BIM_SIGNATURE)?;
            extra.write_all(b"lsct")?;
            write_u32(&mut extra, 4)?;
            write_u32(&mut extra, div_type)?;
        }

        write_u32(&mut info, extra.len() as u32)?;
        info.extend_from_slice(&extra);

        channel_blobs.push(encoded_channels);
    }

    for chs in channel_blobs {
        for (_, blob) in chs {
            info.extend_from_slice(&blob);
        }
    }

    // Pad layer info section to even byte length per PSD spec.
    if !info.len().is_multiple_of(2) {
        info.push(0);
    }
    Ok(info)
}

fn extra_pad_needed(len: usize, align: usize) -> usize {
    (align - (len % align)) % align
}

fn write_tagged_luni(out: &mut Vec<u8>, name: &str) -> Result<(), PsdError> {
    let utf16: Vec<u16> = name.encode_utf16().collect();
    let mut payload = Vec::with_capacity(4 + utf16.len() * 2);
    write_u32(&mut payload, utf16.len() as u32)?;
    for unit in utf16 {
        write_u16(&mut payload, unit)?;
    }
    while !payload.len().is_multiple_of(4) {
        payload.push(0);
    }
    out.write_all(BIM_SIGNATURE)?;
    out.write_all(b"luni")?;
    write_u32(out, payload.len() as u32)?;
    out.extend_from_slice(&payload);
    Ok(())
}

struct ParsedRecord {
    name: String,
    visible: bool,
    opacity: f32,
    blend_mode: BlendMode,
    clipping: bool,
    divider: Option<u32>,
    top: i32,
    left: i32,
    bottom: i32,
    right: i32,
    channels: Vec<(i16, u32)>,
}

fn parse_layer_mask_section(
    lm_buf: &[u8],
    _doc_w: u32,
    _doc_h: u32,
    doc: &mut Document,
) -> Result<Vec<Layer>, PsdError> {
    let mut cur = Cursor::new(lm_buf);
    if lm_buf.len() < 4 {
        return Ok(Vec::new());
    }
    let layer_info_len = read_u32(&mut cur)? as usize;
    if layer_info_len == 0 || layer_info_len + 4 > lm_buf.len() {
        return Ok(Vec::new());
    }

    let raw_count = read_i16(&mut cur)?;
    let layer_count = raw_count.unsigned_abs() as usize;
    if layer_count == 0 {
        return Ok(Vec::new());
    }
    if layer_count > 4096 {
        return Err(PsdError::Malformed("excessive PSD layer count"));
    }

    let mut records = Vec::with_capacity(layer_count);
    for _ in 0..layer_count {
        let top = read_i32(&mut cur)?;
        let left = read_i32(&mut cur)?;
        let bottom = read_i32(&mut cur)?;
        let right = read_i32(&mut cur)?;
        let num_channels = read_u16(&mut cur)? as usize;
        if num_channels > 32 {
            return Err(PsdError::Malformed("excessive PSD channel count"));
        }
        let mut channels = Vec::with_capacity(num_channels);
        for _ in 0..num_channels {
            let ch_id = read_i16(&mut cur)?;
            let ch_len = read_u32(&mut cur)?;
            channels.push((ch_id, ch_len));
        }

        let mut sig = [0u8; 4];
        cur.read_exact(&mut sig)?;
        if &sig != BIM_SIGNATURE {
            return Err(PsdError::Malformed("missing 8BIM blend signature"));
        }
        let mut key = [0u8; 4];
        cur.read_exact(&mut key)?;
        let blend_mode = BlendMode::from_psd_key(key);

        let opacity_u8 = read_u8(&mut cur)?;
        let clipping = read_u8(&mut cur)? != 0;
        let flags = read_u8(&mut cur)?;
        let _filler = read_u8(&mut cur)?;

        let extra_len = read_u32(&mut cur)? as usize;
        if extra_len > lm_buf.len().saturating_sub(cur.position() as usize) {
            return Err(PsdError::Malformed("truncated PSD layer extra data"));
        }
        let mut extra_buf = vec![0u8; extra_len];
        cur.read_exact(&mut extra_buf)?;

        let (name, divider) = parse_extra_data(&extra_buf)?;
        records.push(ParsedRecord {
            name,
            visible: (flags & 0x02) == 0,
            opacity: f32::from(opacity_u8) / 255.0,
            blend_mode,
            clipping,
            divider,
            top,
            left,
            bottom,
            right,
            channels,
        });
    }

    // Reconstruct bottom-to-top hierarchy using `lsct` group open/close markers.
    let mut stack: Vec<Vec<Layer>> = vec![Vec::new()];
    for rec in records {
        let rw = rec.right.saturating_sub(rec.left).max(0) as u32;
        let rh = rec.bottom.saturating_sub(rec.top).max(0) as u32;
        if rw > 16_384 || rh > 16_384 {
            return Err(PsdError::Overflow);
        }

        // Read channel pixel planes in record order.
        let mut plane_r = None;
        let mut plane_g = None;
        let mut plane_b = None;
        let mut plane_a = None;

        for (ch_id, ch_len) in &rec.channels {
            let len_usize = *ch_len as usize;
            if len_usize > lm_buf.len().saturating_sub(cur.position() as usize) {
                return Err(PsdError::Malformed("truncated PSD channel payload"));
            }
            let mut ch_buf = vec![0u8; len_usize];
            cur.read_exact(&mut ch_buf)?;
            if rw > 0 && rh > 0 && ch_buf.len() >= 2 {
                let mut ch_cur = Cursor::new(&ch_buf);
                let comp = read_u16(&mut ch_cur)?;
                let decoded = decode_single_channel(&mut ch_cur, rw, rh, comp)?;
                match *ch_id {
                    0 => plane_r = Some(decoded),
                    1 => plane_g = Some(decoded),
                    2 => plane_b = Some(decoded),
                    -1 => plane_a = Some(decoded),
                    _ => {}
                }
            }
        }

        match rec.divider {
            Some(3) => {
                // Group bottom boundary marker -> open new child bucket.
                stack.push(Vec::new());
            }
            Some(1) | Some(2) => {
                // Group header -> pop child bucket into Group layer.
                let children = if stack.len() > 1 {
                    stack.pop().unwrap_or_default()
                } else {
                    Vec::new()
                };
                let id = doc.alloc_id();
                let mut grp = Layer::new_group(id, rec.name, children);
                grp.visible = rec.visible;
                grp.opacity = rec.opacity;
                grp.blend_mode = rec.blend_mode;
                grp.clipping_mask = rec.clipping;
                if let Some(top_list) = stack.last_mut() {
                    top_list.push(grp);
                }
            }
            _ => {
                let id = doc.alloc_id();
                let mut layer = Layer::new_raster(id, rec.name);
                layer.visible = rec.visible;
                layer.opacity = rec.opacity;
                layer.blend_mode = rec.blend_mode;
                layer.clipping_mask = rec.clipping;
                if rw > 0
                    && rh > 0
                    && let LayerKind::Raster(grid) = &mut layer.kind
                {
                    let len = (rw * rh) as usize;
                    let r = plane_r.unwrap_or_else(|| vec![0u8; len]);
                    let g = plane_g.unwrap_or_else(|| vec![0u8; len]);
                    let b = plane_b.unwrap_or_else(|| vec![0u8; len]);
                    let a = plane_a.unwrap_or_else(|| vec![255u8; len]);
                    populate_grid_from_planes(grid, rec.left, rec.top, rw, rh, &[r, g, b, a]);
                }
                if let Some(top_list) = stack.last_mut() {
                    top_list.push(layer);
                }
            }
        }
    }

    // Flatten any unclosed stack frames safely.
    while stack.len() > 1 {
        let orphan = stack.pop().unwrap_or_default();
        if let Some(parent) = stack.last_mut() {
            parent.extend(orphan);
        }
    }
    Ok(stack.pop().unwrap_or_default())
}

fn parse_extra_data(extra: &[u8]) -> Result<(String, Option<u32>), PsdError> {
    let mut cur = Cursor::new(extra);
    if extra.len() < 8 {
        return Ok(("Layer".to_string(), None));
    }
    let mask_len = read_u32(&mut cur)?;
    skip_bytes(&mut cur, mask_len as u64)?;
    let ranges_len = read_u32(&mut cur)?;
    skip_bytes(&mut cur, ranges_len as u64)?;

    // Pascal string (4-byte padded)
    let name_len = read_u8(&mut cur)? as usize;
    let mut name_bytes = vec![0u8; name_len];
    cur.read_exact(&mut name_bytes)?;
    let mut name = String::from_utf8_lossy(&name_bytes).into_owned();
    let pad = extra_pad_needed(1 + name_len, 4);
    skip_bytes(&mut cur, pad as u64)?;

    let mut divider = None;
    while (cur.position() as usize) + 12 <= extra.len() {
        let mut sig = [0u8; 4];
        cur.read_exact(&mut sig)?;
        if &sig != BIM_SIGNATURE {
            break;
        }
        let mut key = [0u8; 4];
        cur.read_exact(&mut key)?;
        let len = read_u32(&mut cur)? as usize;
        let padded_len = if !len.is_multiple_of(2) { len + 1 } else { len };
        if (cur.position() as usize) + padded_len > extra.len() {
            break;
        }
        let mut block = vec![0u8; len];
        cur.read_exact(&mut block)?;
        if padded_len > len {
            skip_bytes(&mut cur, 1)?;
        }

        if &key == b"luni" && block.len() >= 4 {
            let char_count = u32::from_be_bytes([block[0], block[1], block[2], block[3]]) as usize;
            if 4 + char_count * 2 <= block.len() {
                let units: Vec<u16> = (0..char_count)
                    .map(|i| u16::from_be_bytes([block[4 + i * 2], block[4 + i * 2 + 1]]))
                    .collect();
                name = String::from_utf16_lossy(&units);
            }
        } else if &key == b"lsct" && block.len() >= 4 {
            divider = Some(u32::from_be_bytes([block[0], block[1], block[2], block[3]]));
        }
    }

    Ok((name, divider))
}

fn find_first_leaf_id(layers: &[Layer]) -> Option<LayerId> {
    for l in layers {
        match &l.kind {
            LayerKind::Raster(_) => return Some(l.id),
            LayerKind::Group { children } => {
                if let Some(id) = find_first_leaf_id(children) {
                    return Some(id);
                }
            }
            LayerKind::Adjustment(_) => {}
        }
    }
    layers.first().map(|l| l.id)
}

fn populate_grid_from_planes(
    grid: &mut TileGrid,
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    planes: &[Vec<u8>],
) {
    if planes.len() < 3 {
        return;
    }
    let has_alpha = planes.len() >= 4;
    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) as usize;
            let a = if has_alpha { planes[3][idx] } else { 255 };
            if a == 0 {
                continue;
            }
            let lin = LinearRgba::from_srgb_u8(planes[0][idx], planes[1][idx], planes[2][idx], a);
            grid.set_pixel(
                left + x as i32,
                top + y as i32,
                [lin.r, lin.g, lin.b, lin.a],
            );
        }
    }
}

fn decode_planar_image<R: Read>(
    reader: &mut R,
    width: u32,
    height: u32,
    channels: u16,
    compression: u16,
) -> Result<Vec<Vec<u8>>, PsdError> {
    let ch_count = channels as usize;
    let row_count = height as usize;
    if ch_count > 32 || width > 16_384 || height > 16_384 {
        return Err(PsdError::Overflow);
    }
    let plane_len = (width as usize)
        .checked_mul(row_count)
        .ok_or(PsdError::Overflow)?;

    match compression {
        0 => {
            let mut planes = Vec::with_capacity(ch_count);
            for _ in 0..ch_count {
                let mut buf = vec![0u8; plane_len];
                reader.read_exact(&mut buf)?;
                planes.push(buf);
            }
            Ok(planes)
        }
        1 => {
            let total_rows = ch_count.checked_mul(row_count).ok_or(PsdError::Overflow)?;
            let mut counts = Vec::with_capacity(total_rows);
            for _ in 0..total_rows {
                counts.push(read_u16(reader)? as usize);
            }
            let max_packed_row = (width as usize).saturating_mul(2).saturating_add(256);
            let mut planes = Vec::with_capacity(ch_count);
            for c in 0..ch_count {
                let mut plane = Vec::with_capacity(plane_len);
                for r in 0..row_count {
                    let cnt = counts[c * row_count + r];
                    if cnt > max_packed_row {
                        return Err(PsdError::Malformed(
                            "excessive PackBits scanline byte count",
                        ));
                    }
                    let mut packed = vec![0u8; cnt];
                    reader.read_exact(&mut packed)?;
                    let row = packbits_decode(&packed, width as usize)?;
                    plane.extend_from_slice(&row);
                }
                planes.push(plane);
            }
            Ok(planes)
        }
        other => Err(PsdError::UnsupportedCompression(other)),
    }
}

fn decode_single_channel<R: Read>(
    reader: &mut R,
    width: u32,
    height: u32,
    compression: u16,
) -> Result<Vec<u8>, PsdError> {
    let mut planes = decode_planar_image(reader, width, height, 1, compression)?;
    Ok(planes.pop().unwrap_or_default())
}

/// Apple/Adobe PackBits RLE encoder.
#[must_use]
pub fn packbits_encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < input.len() {
        // Count run of identical bytes (max 128).
        let mut run = 1;
        while i + run < input.len() && run < 128 && input[i + run] == input[i] {
            run += 1;
        }
        if run >= 2 {
            out.push(((1 - run as i16) as i8) as u8);
            out.push(input[i]);
            i += run;
        } else {
            // Count literal sequence until a run of >= 2 or max 128.
            let start = i;
            i += 1;
            while i < input.len() && (i - start) < 128 {
                if i + 1 < input.len() && input[i] == input[i + 1] {
                    break;
                }
                i += 1;
            }
            let lit_len = i - start;
            out.push((lit_len - 1) as u8);
            out.extend_from_slice(&input[start..i]);
        }
    }
    out
}

/// Apple/Adobe PackBits RLE decoder for one scanline of `expected_len` bytes.
///
/// # Errors
///
/// Returns [`PsdError::Malformed`] if compressed data overruns or underfills `expected_len`.
pub fn packbits_decode(input: &[u8], expected_len: usize) -> Result<Vec<u8>, PsdError> {
    let mut out = Vec::with_capacity(expected_len);
    let mut i = 0;
    while i < input.len() && out.len() < expected_len {
        let header = input[i] as i8;
        i += 1;
        if header >= 0 {
            let count = (header as usize) + 1;
            if i + count > input.len() || out.len() + count > expected_len {
                return Err(PsdError::Malformed("PackBits literal overrun"));
            }
            out.extend_from_slice(&input[i..i + count]);
            i += count;
        } else if header != -128 {
            let count = (1 - i16::from(header)) as usize;
            if i >= input.len() || out.len() + count > expected_len {
                return Err(PsdError::Malformed("PackBits run overrun"));
            }
            let val = input[i];
            i += 1;
            out.resize(out.len() + count, val);
        }
    }
    if out.len() != expected_len {
        return Err(PsdError::Malformed("PackBits scanline length mismatch"));
    }
    Ok(out)
}

fn read_u8<R: Read>(r: &mut R) -> Result<u8, PsdError> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}
fn read_u16<R: Read>(r: &mut R) -> Result<u16, PsdError> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_be_bytes(b))
}
fn read_i16<R: Read>(r: &mut R) -> Result<i16, PsdError> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(i16::from_be_bytes(b))
}
fn read_u32<R: Read>(r: &mut R) -> Result<u32, PsdError> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}
fn read_i32<R: Read>(r: &mut R) -> Result<i32, PsdError> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(i32::from_be_bytes(b))
}
fn write_u16<W: Write>(w: &mut W, v: u16) -> Result<(), PsdError> {
    w.write_all(&v.to_be_bytes())?;
    Ok(())
}
fn write_i16<W: Write>(w: &mut W, v: i16) -> Result<(), PsdError> {
    w.write_all(&v.to_be_bytes())?;
    Ok(())
}
fn write_u32<W: Write>(w: &mut W, v: u32) -> Result<(), PsdError> {
    w.write_all(&v.to_be_bytes())?;
    Ok(())
}
fn write_i32<W: Write>(w: &mut W, v: i32) -> Result<(), PsdError> {
    w.write_all(&v.to_be_bytes())?;
    Ok(())
}
fn skip_bytes<R: Read>(r: &mut R, n: u64) -> Result<(), PsdError> {
    let mut limited = r.take(n);
    let copied = std::io::copy(&mut limited, &mut std::io::sink())?;
    if copied != n {
        return Err(PsdError::Malformed("unexpected EOF skipping section"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packbits_round_trip_mixed_runs_and_literals() {
        let src = b"AAAAABBBCDEXYYYYYYYYYZ12345";
        let packed = packbits_encode(src);
        let unpacked = packbits_decode(&packed, src.len()).unwrap();
        assert_eq!(unpacked.as_slice(), src);
    }

    #[test]
    fn psd_round_trip_preserves_layers_groups_blend_modes_and_pixels() {
        let mut doc = Document::new(8, 6).unwrap();
        let bg_id = doc.active_layer;
        if let Some(layer) = doc.find_layer_mut(bg_id) {
            layer.name = "Base Ink".to_string();
            if let LayerKind::Raster(grid) = &mut layer.kind {
                let c = LinearRgba::from_srgb_u8(200, 100, 50, 255);
                grid.set_pixel(1, 2, [c.r, c.g, c.b, c.a]);
            }
        }

        let mut child = Layer::new_raster(doc.alloc_id(), "Glaze ✨");
        child.blend_mode = BlendMode::Multiply;
        child.opacity = 0.5;
        child.clipping_mask = true;
        if let LayerKind::Raster(grid) = &mut child.kind {
            let c = LinearRgba::from_srgb_u8(50, 150, 220, 255);
            grid.set_pixel(1, 2, [c.r, c.g, c.b, c.a]);
        }
        doc.add_group("Lighting Folder", vec![child]);

        let psd_bytes = export_psd(&doc).unwrap();
        assert_eq!(&psd_bytes[0..4], b"8BPS");

        let imported = import_psd(&psd_bytes).unwrap();
        assert_eq!(imported.width, 8);
        assert_eq!(imported.height, 6);
        assert_eq!(imported.layers.len(), 2);
        assert_eq!(imported.layers[0].name, "Base Ink");
        assert_eq!(imported.layers[1].name, "Lighting Folder");

        let LayerKind::Group { children } = &imported.layers[1].kind else {
            panic!("expected Group layer");
        };
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].name, "Glaze ✨");
        assert_eq!(children[0].blend_mode, BlendMode::Multiply);
        assert!((children[0].opacity - 0.5).abs() < 0.01);
        assert!(children[0].clipping_mask);

        let LayerKind::Raster(imp_grid) = &children[0].kind else {
            panic!("expected child Raster");
        };
        let (coord, lx, ly) = TileGrid::canvas_to_tile(1, 2);
        let px = imp_grid.get_tile(coord).unwrap().get_pixel(lx, ly).unwrap();
        let srgb = LinearRgba {
            r: px[0],
            g: px[1],
            b: px[2],
            a: px[3],
        }
        .to_srgb_u8();
        assert_eq!(srgb, [50, 150, 220, 255]);
    }

    #[test]
    fn malformed_psd_returns_typed_errors_without_panicking() {
        assert!(matches!(
            import_psd(b"NOTP"),
            Err(PsdError::InvalidSignature)
        ));
        assert!(import_psd(b"8BPS\x00\x02").is_err());

        // Header claiming giant layer mask length larger than file size must reject cleanly without OOM.
        let mut fake_mask = Vec::new();
        fake_mask.extend_from_slice(b"8BPS");
        fake_mask.extend_from_slice(&1u16.to_be_bytes());
        fake_mask.extend_from_slice(&[0u8; 6]);
        fake_mask.extend_from_slice(&4u16.to_be_bytes());
        fake_mask.extend_from_slice(&32u32.to_be_bytes());
        fake_mask.extend_from_slice(&32u32.to_be_bytes());
        fake_mask.extend_from_slice(&8u16.to_be_bytes());
        fake_mask.extend_from_slice(&3u16.to_be_bytes());
        fake_mask.extend_from_slice(&0u32.to_be_bytes());
        fake_mask.extend_from_slice(&0u32.to_be_bytes());
        fake_mask.extend_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
        assert!(import_psd(&fake_mask).is_err());
    }

    #[test]
    fn packbits_long_constant_runs_do_not_overflow() {
        for len in [127usize, 128, 129, 256, 512, 1024] {
            let src = vec![0xAAu8; len];
            let enc = packbits_encode(&src);
            let dec = packbits_decode(&enc, len).unwrap();
            assert_eq!(dec, src);
        }
    }
}
