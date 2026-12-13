//! Adobe Photoshop `.abr` brush archive parser (versions 1, 2, and 6–10).
//!
//! Supports:
//! - `.abr` v1 & v2: computed round brushes (`type = 1`) and sampled bitmap brushes (`type = 2`)
//!   with raw or PackBits RLE pixel streams.
//! - `.abr` v6+: `8BIM` tagged sections containing `samp` (tip bitmaps with raw/PackBits RLE and
//!   optional PNG/image payloads), `patt` (paper patterns), and `desc` (`ActionDescriptor` brush
//!   settings linked to `samp` entries via UUID or order).

use std::collections::HashMap;

use paint_core::wet_paint::BrushPresetParams;

use crate::preset::{
    BrushDynamics, BrushIoError, BrushPack, BrushSourceFormat, ImportedBrush, TipBitmap,
};

const MAX_DIMENSION: u32 = 8192;
const MAX_BRUSH_COUNT: usize = 4096;

/// Parses a Photoshop `.abr` byte buffer into a [`BrushPack`].
pub fn import_abr_bytes(
    pack_name: impl Into<String>,
    bytes: &[u8],
) -> Result<BrushPack, BrushIoError> {
    let name = pack_name.into();
    let mut cur = Reader::new(bytes);
    let version = cur.read_u16_be()?;

    match version {
        1 | 2 => parse_abr_v1_v2(name, version, &mut cur),
        6..=10 => parse_abr_v6_plus(name, version, &mut cur),
        other => Err(BrushIoError::UnsupportedVersion {
            format: ".abr",
            version: other,
        }),
    }
}

fn parse_abr_v1_v2(
    pack_name: String,
    version: u16,
    cur: &mut Reader<'_>,
) -> Result<BrushPack, BrushIoError> {
    let count = usize::from(cur.read_u16_be()?);
    if count > MAX_BRUSH_COUNT {
        return Err(BrushIoError::Overflow("ABR v1/v2 brush count"));
    }

    let mut brushes = Vec::with_capacity(count);
    for idx in 0..count {
        let brush_type = cur.read_u16_be()?;
        let rec_size = cur.read_u32_be()? as usize;
        let rec_bytes = cur.read_slice(rec_size)?;
        let mut rec = Reader::new(rec_bytes);

        match brush_type {
            1 => {
                // Computed brush record: misc(4), spacing(2), [name in v2], diameter(2),
                // roundness(2), angle(2), hardness(2).
                let _misc = rec.read_u32_be()?;
                let spacing_pct = rec.read_u16_be()?;
                let brush_name = if version >= 2 {
                    rec.read_utf16_mac_string()?
                } else {
                    format!("Computed Brush {}", idx + 1)
                };
                let diameter = rec.read_u16_be()? as f32;
                let roundness = (rec.read_u16_be()? as f32 / 100.0).clamp(0.01, 1.0);
                let angle_deg = rec.read_i16_be()? as f32;
                let hardness = (rec.read_u16_be()? as f32 / 100.0).clamp(0.0, 1.0);

                let params = BrushPresetParams {
                    radius_px: (diameter * 0.5).clamp(0.5, 500.0),
                    spacing_ratio: (spacing_pct as f32 / 100.0).clamp(0.02, 4.0),
                    hardness,
                    ..Default::default()
                };

                let mut dynamics = BrushDynamics::for_format(BrushSourceFormat::Abr);
                dynamics.angle_deg = angle_deg;
                dynamics.roundness = roundness;

                brushes.push(ImportedBrush {
                    name: if brush_name.is_empty() {
                        format!("Computed Brush {}", idx + 1)
                    } else {
                        brush_name
                    },
                    uuid: None,
                    params,
                    dynamics,
                    tip: None,
                    texture: None,
                });
            }
            2 => {
                // Sampled brush record.
                let _misc = rec.read_u32_be()?;
                let spacing_pct = rec.read_u16_be()?;
                let brush_name = if version >= 2 {
                    rec.read_utf16_mac_string()?
                } else {
                    format!("Sampled Brush {}", idx + 1)
                };
                let anti_alias = rec.read_u8()? != 0;
                // 4 i16 bounds followed by 4 i32 bounds.
                let _short_bounds = rec.read_slice(8)?;
                let top = rec.read_i32_be()?;
                let left = rec.read_i32_be()?;
                let bottom = rec.read_i32_be()?;
                let right = rec.read_i32_be()?;
                let depth = rec.read_u16_be()?;
                let compression = rec.read_u8()?;

                let tip = decode_abr_bitmap(
                    top,
                    left,
                    bottom,
                    right,
                    depth,
                    compression,
                    rec.remaining_slice(),
                )?;

                let params = BrushPresetParams {
                    radius_px: ((tip.width.max(tip.height) as f32) * 0.5).clamp(0.5, 500.0),
                    spacing_ratio: (spacing_pct as f32 / 100.0).clamp(0.02, 4.0),
                    ..Default::default()
                };

                let mut dynamics = BrushDynamics::for_format(BrushSourceFormat::Abr);
                dynamics.anti_alias = anti_alias;

                brushes.push(ImportedBrush {
                    name: if brush_name.is_empty() {
                        format!("Sampled Brush {}", idx + 1)
                    } else {
                        brush_name
                    },
                    uuid: None,
                    params,
                    dynamics,
                    tip: Some(tip),
                    texture: None,
                });
            }
            other => {
                return Err(BrushIoError::MalformedAbr(format!(
                    "unknown v{version} brush record type {other}"
                )));
            }
        }
    }

    Ok(BrushPack {
        name: pack_name,
        format: BrushSourceFormat::Abr,
        format_version: version,
        brushes,
    })
}

fn parse_abr_v6_plus(
    pack_name: String,
    version: u16,
    cur: &mut Reader<'_>,
) -> Result<BrushPack, BrushIoError> {
    let subversion = cur.read_u16_be()?;
    if subversion != 1 && subversion != 2 {
        return Err(BrushIoError::UnsupportedVersion {
            format: ".abr subversion",
            version: subversion,
        });
    }

    let mut samples: HashMap<String, TipBitmap> = HashMap::new();
    let mut ordered_samples: Vec<(String, TipBitmap)> = Vec::new();
    let mut patterns: Vec<AbrPattern> = Vec::new();
    let mut descriptors: Vec<AbrDescriptor> = Vec::new();

    while cur.remaining() >= 12 {
        let sig = cur.read_slice(4)?;
        if sig != b"8BIM" {
            return Err(BrushIoError::MalformedAbr(format!(
                "expected 8BIM section signature, got {:?}",
                String::from_utf8_lossy(sig)
            )));
        }
        let tag = cur.read_slice(4)?;
        let len = cur.read_u32_be()? as usize;
        let body = cur.read_slice(len)?;

        match tag {
            b"samp" => {
                parse_samp_section(
                    body,
                    version,
                    subversion,
                    &mut samples,
                    &mut ordered_samples,
                )?;
            }
            b"patt" => {
                let _ = parse_patt_section(body, &mut patterns);
            }
            b"desc" => {
                // Non-fatal fallback: keep extracted `samp` tips even if a newer Photoshop
                // ActionDescriptor variant contains custom plugin metadata.
                let _ = parse_desc_section(body, &mut descriptors);
            }
            _ => {
                // Other Photoshop resource sections (e.g. `phry`) are safely skipped.
            }
        }

        // Photoshop v6+ sections may be padded to 4-byte boundary.
        let pad = (4 - (len % 4)) % 4;
        if pad > 0 && cur.remaining() >= pad {
            let next_is_8bim = cur.peek_slice(4) == Some(b"8BIM");
            if !next_is_8bim {
                let _ = cur.read_slice(pad)?;
            }
        }
    }

    let normalize_uuid = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase()
    };

    let mut norm_samples: HashMap<String, TipBitmap> = HashMap::with_capacity(samples.len());
    for (u, t) in &samples {
        norm_samples.insert(normalize_uuid(u), t.clone());
    }
    let mut pat_by_uuid: HashMap<String, TipBitmap> = HashMap::with_capacity(patterns.len());
    let mut pat_by_name: HashMap<String, TipBitmap> = HashMap::with_capacity(patterns.len());
    for pat in &patterns {
        if !pat.uuid.is_empty() {
            pat_by_uuid.insert(normalize_uuid(&pat.uuid), pat.bitmap.clone());
        }
        if !pat.name.is_empty() {
            pat_by_name.insert(pat.name.to_ascii_lowercase(), pat.bitmap.clone());
        }
    }

    let mut brushes = Vec::new();
    if descriptors.is_empty() {
        for (idx, (uuid, tip)) in ordered_samples.into_iter().enumerate() {
            let params = BrushPresetParams {
                radius_px: ((tip.width.max(tip.height) as f32) * 0.5).clamp(2.0, 500.0),
                ..Default::default()
            };
            let mut dynamics = BrushDynamics::for_format(BrushSourceFormat::Abr);
            let texture = if patterns.len() == 1 {
                patterns.first().map(|p| p.bitmap.clone())
            } else {
                None
            };
            if texture.is_some() {
                dynamics.grain_depth = 0.0;
            }
            brushes.push(ImportedBrush {
                name: format!("Sampled Tip {}", idx + 1),
                uuid: Some(uuid),
                params,
                dynamics,
                tip: Some(tip),
                texture,
            });
        }
    } else {
        let mut used_norm_uuids = Vec::new();
        for (idx, desc) in descriptors.into_iter().enumerate() {
            let desc_norm = desc.sampled_uuid.as_deref().map(normalize_uuid);
            let tip = desc
                .sampled_uuid
                .as_ref()
                .and_then(|u| samples.get(u).cloned())
                .or_else(|| {
                    desc_norm
                        .as_ref()
                        .and_then(|n| norm_samples.get(n).cloned())
                })
                .or_else(|| ordered_samples.get(idx).map(|(_, t)| t.clone()));

            if let Some(n) = desc_norm {
                used_norm_uuids.push(n);
            }

            let mut params = BrushPresetParams::default();
            if let Some(dmtr) = desc.diameter.filter(|&d| d > 0.5) {
                params.radius_px = (dmtr * 0.5).clamp(1.0, 500.0);
            } else if let Some(ref tip_bmp) = tip {
                params.radius_px =
                    ((tip_bmp.width.max(tip_bmp.height) as f32) * 0.5).clamp(2.0, 500.0);
            }
            if let Some(hrdn) = desc.hardness {
                params.hardness = (hrdn / 100.0).clamp(0.0, 1.0);
            }
            if let Some(spcn) = desc.spacing.filter(|&s| s > 0.5) {
                params.spacing_ratio = (spcn / 100.0).clamp(0.02, 4.0);
            }
            if let Some(opacity) = desc.opacity.filter(|&o| o > 1.0) {
                params.opacity = (opacity / 100.0).clamp(0.05, 1.0);
            }
            if let Some(flow) = desc.flow.filter(|&f| f > 1.0) {
                params.flow = (flow / 100.0).clamp(0.05, 1.0);
            }
            if let Some(wet) = desc.wetness {
                params.wetness = wet.clamp(0.0, 1.0);
            }
            if let Some(sz_curve) = desc.size_jitter {
                params.pressure_size_curve = (1.0 - sz_curve * 0.3).clamp(0.0, 1.0);
            }

            let mut dynamics = BrushDynamics::for_format(BrushSourceFormat::Abr);
            if let Some(a) = desc.angle {
                dynamics.angle_deg = a;
            }
            if let Some(r) = desc.roundness {
                dynamics.roundness = (r / 100.0).clamp(0.02, 1.0);
            }
            if let Some(s) = desc.scatter {
                dynamics.scatter = (s / 100.0).clamp(0.0, 2.0);
            }
            dynamics.count = desc.count.unwrap_or(1).clamp(1, 8);
            dynamics.angle_jitter_deg = desc.angle_jitter.unwrap_or(0.0).clamp(0.0, 360.0);
            dynamics.roundness_jitter = desc.roundness_jitter.unwrap_or(0.0).clamp(0.0, 1.0);
            dynamics.hue_jitter = desc.hue_jitter.unwrap_or(0.0).clamp(0.0, 1.0);
            dynamics.saturation_jitter = desc.saturation_jitter.unwrap_or(0.0).clamp(0.0, 1.0);
            dynamics.brightness_jitter = desc.brightness_jitter.unwrap_or(0.0).clamp(0.0, 1.0);
            dynamics.size_jitter = desc.size_jitter.unwrap_or(0.0).clamp(0.0, 1.0);
            dynamics.opacity_jitter = desc.opacity_jitter.unwrap_or(0.0).clamp(0.0, 1.0);
            dynamics.flow_jitter = desc.flow_jitter.unwrap_or(0.0).clamp(0.0, 1.0);
            dynamics.flip_x = desc.flip_x;
            dynamics.flip_y = desc.flip_y;
            dynamics.grain_invert = desc.grain_invert;
            dynamics.grain_moving = desc.texture_each_tip;

            let matched_texture = desc
                .texture_uuid
                .as_deref()
                .and_then(|u| pat_by_uuid.get(&normalize_uuid(u)).cloned())
                .or_else(|| {
                    desc.texture_name
                        .as_deref()
                        .and_then(|n| pat_by_name.get(&n.to_ascii_lowercase()).cloned())
                });
            let texture_requested = desc.use_texture.unwrap_or_else(|| {
                matched_texture.is_some()
                    || desc.texture_uuid.is_some()
                    || desc.grain_depth.is_some_and(|d| d > 0.0)
            });
            let texture = if texture_requested {
                matched_texture.or_else(|| patterns.first().map(|p| p.bitmap.clone()))
            } else {
                None
            };

            if texture_requested && texture.is_some() {
                if let Some(depth) = desc.grain_depth {
                    dynamics.grain_depth = (depth / 100.0).clamp(0.0, 1.0);
                } else {
                    dynamics.grain_depth = 0.5;
                }
            } else {
                dynamics.grain_depth = 0.0;
            }
            if let Some(scale) = desc.grain_scale {
                dynamics.grain_scale = (scale / 100.0).clamp(0.2, 4.0);
            }
            if let Some(contrast) = desc.grain_contrast {
                dynamics.grain_contrast = ((contrast + 100.0) / 100.0).clamp(0.2, 3.0);
            }

            brushes.push(ImportedBrush {
                name: desc
                    .name
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("ABR Brush {}", idx + 1)),
                uuid: desc.sampled_uuid,
                params,
                dynamics,
                tip,
                texture,
            });
        }
        // Emit any sampled tips in `samp` that were not linked by a `desc` entry.
        for (idx, (uuid, tip)) in ordered_samples.into_iter().enumerate() {
            let norm = normalize_uuid(&uuid);
            if used_norm_uuids.iter().any(|u| u == &norm) {
                continue;
            }
            let params = BrushPresetParams {
                radius_px: ((tip.width.max(tip.height) as f32) * 0.5).clamp(2.0, 500.0),
                ..Default::default()
            };
            brushes.push(ImportedBrush {
                name: format!("Sampled Tip {}", idx + 1),
                uuid: Some(uuid),
                params,
                dynamics: BrushDynamics::for_format(BrushSourceFormat::Abr),
                tip: Some(tip),
                texture: None,
            });
        }
    }

    Ok(BrushPack {
        name: pack_name,
        format: BrushSourceFormat::Abr,
        format_version: version,
        brushes,
    })
}

fn parse_samp_section(
    body: &[u8],
    version: u16,
    subversion: u16,
    by_uuid: &mut HashMap<String, TipBitmap>,
    ordered: &mut Vec<(String, TipBitmap)>,
) -> Result<(), BrushIoError> {
    let mut cur = Reader::new(body);
    while cur.remaining() >= 4 {
        let entry_len = cur.read_u32_be()? as usize;
        if entry_len == 0 {
            break;
        }
        let padded_len = (entry_len + 3) & !3;
        let slice_len = entry_len.min(cur.remaining());
        let entry_bytes = cur.read_slice(slice_len)?;
        let extra_pad = padded_len.saturating_sub(slice_len).min(cur.remaining());
        if extra_pad > 0 {
            let _ = cur.read_slice(extra_pad)?;
        }

        let mut rec = Reader::new(entry_bytes);
        let uuid = rec.read_pascal_string()?;

        // ABR v6.1 uses 4 header bytes; v6.2..v10 use 47/263/264/301 bytes depending on
        // Photoshop build. Probe known offsets first, then validate candidate bounds & payload.
        let hdr_offset = find_samp_header_offset(rec.remaining_slice(), version, subversion)
            .ok_or_else(|| {
                BrushIoError::MalformedAbr(
                    "truncated or unrecognized samp bitmap header".to_string(),
                )
            })?;
        let _ = rec.read_slice(hdr_offset)?;

        let top = rec.read_i32_be()?;
        let left = rec.read_i32_be()?;
        let bottom = rec.read_i32_be()?;
        let right = rec.read_i32_be()?;
        let depth = rec.read_u16_be()?;
        let compression = rec.read_u8()?;

        let tip = decode_abr_bitmap(
            top,
            left,
            bottom,
            right,
            depth,
            compression,
            rec.remaining_slice(),
        )?;
        ordered.push((uuid.clone(), tip.clone()));
        by_uuid.insert(uuid, tip);
    }
    Ok(())
}

struct AbrPattern {
    uuid: String,
    name: String,
    bitmap: TipBitmap,
}

fn parse_patt_section(body: &[u8], patterns: &mut Vec<AbrPattern>) -> Result<(), BrushIoError> {
    let mut cur = Reader::new(body);
    while cur.remaining() >= 4 {
        let len = cur.read_u32_be()? as usize;
        if len == 0 {
            break;
        }
        let slice_len = len.min(cur.remaining());
        let pat_bytes = cur.read_slice(slice_len)?;
        let padded = (len + 3) & !3;
        let skip = padded.saturating_sub(slice_len).min(cur.remaining());
        if skip > 0 {
            let _ = cur.read_slice(skip)?;
        }

        if let Some(parsed) = parse_single_pattern_record(pat_bytes) {
            patterns.push(parsed);
        }
    }
    Ok(())
}

fn parse_single_pattern_record(pat_bytes: &[u8]) -> Option<AbrPattern> {
    let mut p = Reader::new(pat_bytes);
    if p.remaining() < 12 {
        return None;
    }
    let _ver = p.read_u32_be().ok()?;
    let image_mode = p.read_u32_be().ok()?;
    let height = u32::from(p.read_u16_be().ok()?);
    let width = u32::from(p.read_u16_be().ok()?);
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return None;
    }

    let name = p.read_utf16_desc_string().unwrap_or_default();
    let uuid = p.read_pascal_string().unwrap_or_default();

    // Indexed color patterns carry a 256-entry RGB table (768 bytes) before VMAL.
    let mut palette: Option<&[u8]> = None;
    if image_mode == 2 && p.remaining() >= 768 {
        palette = p.read_slice(768).ok();
    }

    if let Some(bmp) = decode_vmal_pattern(&mut p, image_mode, width, height, palette) {
        return Some(AbrPattern {
            uuid,
            name,
            bitmap: bmp,
        });
    }

    // Raw uncompressed fallback only when no VMAL header matched.
    let need = (width as usize).saturating_mul(height as usize);
    if pat_bytes.len() >= need {
        let tail = &pat_bytes[pat_bytes.len() - need..];
        if let Ok(bmp) = TipBitmap::from_u8_grayscale(width, height, tail, false) {
            return Some(AbrPattern {
                uuid,
                name,
                bitmap: bmp,
            });
        }
    }
    None
}

fn decode_vmal_pattern(
    p: &mut Reader<'_>,
    image_mode: u32,
    width: u32,
    height: u32,
    palette: Option<&[u8]>,
) -> Option<TipBitmap> {
    // VMAL header: version(u32), total_len(u32), rect(top,left,bottom,right: 4*i32), num_channels(u32).
    let _vmal_ver = p.read_u32_be().ok()?;
    let _vmal_len = p.read_u32_be().ok()?;
    let _vtop = p.read_i32_be().ok()?;
    let _vleft = p.read_i32_be().ok()?;
    let _vbottom = p.read_i32_be().ok()?;
    let _vright = p.read_i32_be().ok()?;
    let num_channels = p.read_u32_be().ok()?.min(32);

    let want_channels = match image_mode {
        3 => 3usize, // RGB
        4 => 4usize, // CMYK
        _ => 1usize, // Grayscale / Indexed / Bitmap
    };

    let mut channels: Vec<TipBitmap> = Vec::with_capacity(want_channels);
    for _ in 0..num_channels {
        if p.remaining() < 4 {
            break;
        }
        let written = p.read_u32_be().ok()?;
        if written == 0 {
            continue;
        }
        let chan_len = p.read_u32_be().ok()? as usize;
        if chan_len < 23 || p.remaining() < chan_len {
            break;
        }
        let chan_bytes = p.read_slice(chan_len).ok()?;
        let mut ch = Reader::new(chan_bytes);
        let _chan_depth = ch.read_u32_be().ok()?;
        let top = ch.read_i32_be().ok()?;
        let left = ch.read_i32_be().ok()?;
        let bottom = ch.read_i32_be().ok()?;
        let right = ch.read_i32_be().ok()?;
        let depth2 = ch.read_u16_be().ok()?;
        let compression = ch.read_u8().ok()?;

        if channels.len() < want_channels
            && let Ok(bmp) = decode_abr_bitmap(
                top,
                left,
                bottom,
                right,
                depth2,
                compression,
                ch.remaining_slice(),
            )
            && bmp.width == width
            && bmp.height == height
        {
            channels.push(bmp);
        }
    }

    if channels.is_empty() {
        return None;
    }

    if image_mode == 2
        && let Some(pal) = palette
    {
        let alpha: Vec<f32> = channels[0]
            .alpha
            .iter()
            .map(|&v| {
                let idx = (v * 255.0).round().clamp(0.0, 255.0) as usize;
                let base = idx * 3;
                if base + 2 < pal.len() {
                    ((0.299 * f32::from(pal[base])
                        + 0.587 * f32::from(pal[base + 1])
                        + 0.114 * f32::from(pal[base + 2]))
                        / 255.0)
                        .clamp(0.0, 1.0)
                } else {
                    v
                }
            })
            .collect();
        return TipBitmap::new(width, height, alpha).ok();
    }

    if channels.len() >= 3 && image_mode == 3 {
        let len = (width as usize) * (height as usize);
        let mut luma = Vec::with_capacity(len);
        for i in 0..len {
            let y = 0.299 * channels[0].alpha[i]
                + 0.587 * channels[1].alpha[i]
                + 0.114 * channels[2].alpha[i];
            luma.push(y.clamp(0.0, 1.0));
        }
        return TipBitmap::new(width, height, luma).ok();
    }

    Some(channels.swap_remove(0))
}

fn decode_abr_bitmap(
    top: i32,
    left: i32,
    bottom: i32,
    right: i32,
    depth: u16,
    compression: u8,
    payload: &[u8],
) -> Result<TipBitmap, BrushIoError> {
    if bottom <= top || right <= left {
        return Err(BrushIoError::MalformedAbr(format!(
            "invalid bitmap bounds ({top}, {left}, {bottom}, {right})"
        )));
    }
    let width = u32::try_from(right - left).map_err(|_| BrushIoError::Overflow("abr width"))?;
    let height = u32::try_from(bottom - top).map_err(|_| BrushIoError::Overflow("abr height"))?;
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(BrushIoError::Overflow("abr tip dimensions exceed 8192px"));
    }

    let row_bytes = match depth {
        1 => (width as usize).div_ceil(8),
        8 => width as usize,
        16 => (width as usize)
            .checked_mul(2)
            .ok_or(BrushIoError::Overflow("abr 16-bit row bytes"))?,
        other => {
            return Err(BrushIoError::MalformedAbr(format!(
                "unsupported bitmap depth {other}"
            )));
        }
    };
    let total_bytes = row_bytes
        .checked_mul(height as usize)
        .ok_or(BrushIoError::Overflow("abr pixel buffer"))?;

    let raw = match compression {
        0 => {
            if payload.len() < total_bytes {
                return Err(BrushIoError::MalformedAbr(format!(
                    "expected {total_bytes} raw bitmap bytes, got {}",
                    payload.len()
                )));
            }
            payload[..total_bytes].to_vec()
        }
        1 => {
            let mut cur = Reader::new(payload);
            let mut row_counts = Vec::with_capacity(height as usize);
            for _ in 0..height {
                row_counts.push(usize::from(cur.read_u16_be()?));
            }
            let mut decoded = Vec::with_capacity(total_bytes);
            for count in row_counts {
                let row_packed = cur.read_slice(count)?;
                packbits_decode_into(row_packed, row_bytes, &mut decoded)?;
            }
            decoded
        }
        other => {
            return Err(BrushIoError::MalformedAbr(format!(
                "unknown bitmap compression flag {other}"
            )));
        }
    };

    match depth {
        1 => {
            let mut alpha = Vec::with_capacity((width as usize) * (height as usize));
            for y in 0..height as usize {
                let row = &raw[y * row_bytes..(y + 1) * row_bytes];
                for x in 0..width as usize {
                    let bit = (row[x / 8] >> (7 - (x % 8))) & 1;
                    alpha.push(if bit != 0 { 1.0 } else { 0.0 });
                }
            }
            TipBitmap::new(width, height, alpha)
        }
        8 => TipBitmap::from_u8_grayscale(width, height, &raw, false),
        16 => TipBitmap::from_u16_be_grayscale(width, height, &raw, false),
        other => Err(BrushIoError::MalformedAbr(format!(
            "unsupported ABR bitmap depth {other}"
        ))),
    }
}

fn find_samp_header_offset(data: &[u8], version: u16, subversion: u16) -> Option<usize> {
    let preferred: &[usize] = if version == 6 && subversion == 1 {
        &[4, 0, 263, 264, 301]
    } else {
        &[263, 264, 301, 47, 4, 0]
    };
    for &off in preferred {
        if is_valid_samp_header_at(data, off) {
            return Some(off);
        }
    }
    let max_scan = data.len().saturating_sub(19).min(360);
    (0..=max_scan).find(|&off| is_valid_samp_header_at(data, off))
}

fn is_valid_samp_header_at(data: &[u8], off: usize) -> bool {
    if off + 19 > data.len() {
        return false;
    }
    let h = &data[off..];
    let top = i32::from_be_bytes([h[0], h[1], h[2], h[3]]);
    let left = i32::from_be_bytes([h[4], h[5], h[6], h[7]]);
    let bottom = i32::from_be_bytes([h[8], h[9], h[10], h[11]]);
    let right = i32::from_be_bytes([h[12], h[13], h[14], h[15]]);
    let depth = u16::from_be_bytes([h[16], h[17]]);
    let comp = h[18];

    if bottom <= top || right <= left {
        return false;
    }
    let width = (right - left) as u32;
    let height = (bottom - top) as u32;
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return false;
    }
    let row_bytes = match depth {
        1 => (width as usize).div_ceil(8),
        8 => width as usize,
        16 => width as usize * 2,
        _ => return false,
    };
    let rem = &h[19..];
    match comp {
        0 => rem.len() >= row_bytes.saturating_mul(height as usize),
        1 => {
            let hdr_bytes = (height as usize).saturating_mul(2);
            if rem.len() < hdr_bytes {
                return false;
            }
            let mut packed_total = 0usize;
            for r in 0..height as usize {
                packed_total = packed_total.saturating_add(usize::from(u16::from_be_bytes([
                    rem[r * 2],
                    rem[r * 2 + 1],
                ])));
            }
            packed_total > 0 && hdr_bytes.saturating_add(packed_total) <= rem.len()
        }
        _ => false,
    }
}

fn packbits_decode_into(
    src: &[u8],
    expected_row_bytes: usize,
    out: &mut Vec<u8>,
) -> Result<(), BrushIoError> {
    let start_len = out.len();
    let mut i = 0usize;
    while i < src.len() {
        let header = src[i] as i8;
        i += 1;
        if header >= 0 {
            let count = (header as usize) + 1;
            if i + count > src.len() {
                return Err(BrushIoError::MalformedAbr(
                    "PackBits literal run exceeds scanline".to_string(),
                ));
            }
            out.extend_from_slice(&src[i..i + count]);
            i += count;
        } else if header != -128 {
            let count = (1 - i32::from(header)) as usize;
            if i >= src.len() {
                return Err(BrushIoError::MalformedAbr(
                    "PackBits repeat run missing byte".to_string(),
                ));
            }
            let val = src[i];
            i += 1;
            out.resize(out.len() + count, val);
        }
    }

    let decoded_row = out.len() - start_len;
    if decoded_row < expected_row_bytes {
        out.resize(start_len + expected_row_bytes, 0);
    } else if decoded_row > expected_row_bytes {
        out.truncate(start_len + expected_row_bytes);
    }
    Ok(())
}

#[derive(Debug, Default)]
struct AbrDescriptor {
    name: Option<String>,
    sampled_uuid: Option<String>,
    diameter: Option<f32>,
    hardness: Option<f32>,
    spacing: Option<f32>,
    angle: Option<f32>,
    roundness: Option<f32>,
    opacity: Option<f32>,
    flow: Option<f32>,
    wetness: Option<f32>,
    scatter: Option<f32>,
    size_jitter: Option<f32>,
    opacity_jitter: Option<f32>,
    flow_jitter: Option<f32>,
    angle_jitter: Option<f32>,
    roundness_jitter: Option<f32>,
    count: Option<u32>,
    hue_jitter: Option<f32>,
    saturation_jitter: Option<f32>,
    brightness_jitter: Option<f32>,
    grain_depth: Option<f32>,
    grain_scale: Option<f32>,
    grain_contrast: Option<f32>,
    use_texture: Option<bool>,
    grain_invert: bool,
    texture_each_tip: bool,
    texture_uuid: Option<String>,
    texture_name: Option<String>,
    flip_x: bool,
    flip_y: bool,
}

fn parse_desc_section(body: &[u8], out: &mut Vec<AbrDescriptor>) -> Result<(), BrushIoError> {
    if body.len() < 4 {
        return Ok(());
    }
    let mut cur = Reader::new(body);
    // Photoshop descriptors inside `desc` start at version `0x00000010` (16), optionally preceded by 4 bytes.
    let first = cur.peek_u32_be();
    if first != Some(16) {
        if body.len() >= 8 && u32::from_be_bytes([body[4], body[5], body[6], body[7]]) == 16 {
            let _ = cur.read_u32_be()?;
        } else {
            return Ok(());
        }
    }

    let root = parse_descriptor_object(&mut cur)?;
    collect_brush_descriptors(&root, out);
    Ok(())
}

#[derive(Debug, Clone)]
enum DescVal {
    Object(Vec<(String, DescVal)>),
    List(Vec<DescVal>),
    Double(f64),
    UnitFloat { _unit: String, value: f64 },
    Int(i32),
    Bool(bool),
    Text(String),
    Other,
}

fn parse_descriptor_object(cur: &mut Reader<'_>) -> Result<DescVal, BrushIoError> {
    let _version = cur.read_u32_be()?;
    let _class_name = cur.read_utf16_desc_string()?;
    let _class_id = cur.read_key_or_id()?;
    let item_count = cur.read_u32_be()? as usize;
    let mut fields = Vec::with_capacity(item_count.min(256));
    for _ in 0..item_count {
        let key = cur.read_key_or_id()?;
        let val = parse_descriptor_value(cur)?;
        fields.push((key, val));
    }
    Ok(DescVal::Object(fields))
}

fn parse_descriptor_object_body(cur: &mut Reader<'_>) -> Result<DescVal, BrushIoError> {
    let _class_name = cur.read_utf16_desc_string()?;
    let _class_id = cur.read_key_or_id()?;
    let item_count = cur.read_u32_be()? as usize;
    let mut fields = Vec::with_capacity(item_count.min(256));
    for _ in 0..item_count {
        let key = cur.read_key_or_id()?;
        let val = parse_descriptor_value(cur)?;
        fields.push((key, val));
    }
    Ok(DescVal::Object(fields))
}

fn parse_descriptor_value(cur: &mut Reader<'_>) -> Result<DescVal, BrushIoError> {
    let ostype = cur.read_slice(4)?;
    match ostype {
        b"Objc" | b"GlbO" => parse_descriptor_object_body(cur),
        b"VlLs" => {
            let count = cur.read_u32_be()? as usize;
            let mut items = Vec::with_capacity(count.min(MAX_BRUSH_COUNT));
            for _ in 0..count {
                items.push(parse_descriptor_value(cur)?);
            }
            Ok(DescVal::List(items))
        }
        b"doub" => Ok(DescVal::Double(cur.read_f64_be()?)),
        b"UntF" => {
            let unit = String::from_utf8_lossy(cur.read_slice(4)?).into_owned();
            let value = cur.read_f64_be()?;
            Ok(DescVal::UnitFloat { _unit: unit, value })
        }
        b"long" | b"Idnt" => Ok(DescVal::Int(cur.read_i32_be()?)),
        b"shor" => Ok(DescVal::Int(i32::from(cur.read_i16_be()?))),
        b"comp" => {
            let b = cur.read_slice(8)?;
            let v = i64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            Ok(DescVal::Int(
                v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            ))
        }
        b"bool" => Ok(DescVal::Bool(cur.read_u8()? != 0)),
        b"TEXT" => Ok(DescVal::Text(cur.read_utf16_desc_string()?)),
        b"enum" => {
            let _type_id = cur.read_key_or_id()?;
            let enum_val = cur.read_key_or_id()?;
            Ok(DescVal::Text(enum_val))
        }
        b"tdta" | b"raw " | b"alis" | b"Pth " => {
            let len = cur.read_u32_be()? as usize;
            let _ = cur.read_slice(len)?;
            Ok(DescVal::Other)
        }
        b"type" | b"GlbC" | b"Clss" => {
            let _name = cur.read_utf16_desc_string()?;
            let _id = cur.read_key_or_id()?;
            Ok(DescVal::Other)
        }
        b"prop" | b"Enmr" | b"rele" => {
            let _name = cur.read_utf16_desc_string()?;
            let _class_id = cur.read_key_or_id()?;
            match ostype {
                b"prop" => {
                    let _key_id = cur.read_key_or_id()?;
                }
                b"Enmr" => {
                    let _type_id = cur.read_key_or_id()?;
                    let enum_val = cur.read_key_or_id()?;
                    return Ok(DescVal::Text(enum_val));
                }
                _ => {
                    let _offset = cur.read_i32_be()?;
                }
            }
            Ok(DescVal::Other)
        }
        b"indx" => {
            let _name = cur.read_utf16_desc_string()?;
            let _class_id = cur.read_key_or_id()?;
            let idx = cur.read_i32_be()?;
            Ok(DescVal::Int(idx))
        }
        b"name" => {
            let name = cur.read_utf16_desc_string()?;
            let _class_id = cur.read_key_or_id()?;
            let _str_name = cur.read_utf16_desc_string()?;
            Ok(DescVal::Text(name))
        }
        b"ObAr" => {
            let _item_count = cur.read_u32_be()?;
            let _class_name = cur.read_utf16_desc_string()?;
            let _class_id = cur.read_key_or_id()?;
            let prop_count = cur.read_u32_be()? as usize;
            for _ in 0..prop_count {
                let _key = cur.read_key_or_id()?;
                let _ = parse_descriptor_value(cur)?;
            }
            Ok(DescVal::Other)
        }
        other => Err(BrushIoError::MalformedAbr(format!(
            "unsupported ActionDescriptor OSType {:?}",
            String::from_utf8_lossy(other)
        ))),
    }
}

fn collect_brush_descriptors(val: &DescVal, out: &mut Vec<AbrDescriptor>) {
    let DescVal::Object(fields) = val else {
        return;
    };

    // Photoshop ABR v6+ root has `Brsh` list of brush preset descriptors.
    if let Some((_, DescVal::List(items))) = fields.iter().find(|(k, _)| k == "Brsh") {
        for item in items {
            if let Some(desc) = extract_preset_descriptor(item) {
                out.push(desc);
            }
        }
        return;
    }

    // Or a single brush preset descriptor directly at root.
    if fields
        .iter()
        .any(|(k, _)| k == "Brsh" || k == "Dmtr" || k == "Nm  ")
        && let Some(desc) = extract_preset_descriptor(val)
    {
        out.push(desc);
    }
}

fn extract_preset_descriptor(val: &DescVal) -> Option<AbrDescriptor> {
    let DescVal::Object(fields) = val else {
        return None;
    };
    let mut out = AbrDescriptor::default();

    for (k, v) in fields {
        match k.as_str() {
            "Nm  " => out.name = v.as_text(),
            "Brsh" => {
                if let DescVal::Object(brsh_fields) = v {
                    apply_brsh_fields(brsh_fields, &mut out);
                }
            }
            "Opct" => out.opacity = v.as_f32(),
            "flow" => out.flow = v.as_f32(),
            "Wtpn" | "Wtns" => out.wetness = v.as_f32().map(|x| x / 100.0),
            "Sctr" => out.scatter = v.as_f32(),
            "Cnt " => out.count = v.as_f32().map(|x| x.round().max(1.0) as u32),
            "Dpth" | "textureDepth" => out.grain_depth = v.as_f32(),
            "Scl " | "textureScale" => out.grain_scale = v.as_f32(),
            "Cntr" | "textureContrast" => out.grain_contrast = v.as_f32(),
            "useTexture" => out.use_texture = v.as_bool(),
            "InvT" => out.grain_invert = v.as_bool().unwrap_or(out.grain_invert),
            "TxtC" => out.texture_each_tip = v.as_bool().unwrap_or(out.texture_each_tip),
            "Txtr" => {
                if let DescVal::Object(tx_fields) = v {
                    for (tk, tv) in tx_fields {
                        match tk.as_str() {
                            "Idnt" => out.texture_uuid = tv.as_text().or(out.texture_uuid),
                            "Nm  " => out.texture_name = tv.as_text().or(out.texture_name),
                            _ => {}
                        }
                    }
                }
            }
            "H   " => out.hue_jitter = v.as_f32().map(|x| x / 100.0),
            "Strt" => out.saturation_jitter = v.as_f32().map(|x| x / 100.0),
            "Brgh" => out.brightness_jitter = v.as_f32().map(|x| x / 100.0),
            "angleDynamics" => {
                if let Some(j) = v.jitter_ratio() {
                    out.angle_jitter = Some(j * 360.0);
                }
            }
            "roundnessDynamics" => {
                if let Some(j) = v.jitter_ratio() {
                    out.roundness_jitter = Some(j);
                }
            }
            "szVr" => {
                if let Some(j) = v.jitter_ratio() {
                    out.size_jitter = Some(j);
                }
            }
            "opVr" => {
                if let Some(j) = v.jitter_ratio() {
                    out.opacity_jitter = Some(j);
                }
            }
            "flVr" => {
                if let Some(j) = v.jitter_ratio() {
                    out.flow_jitter = Some(j);
                }
            }
            _ => {}
        }
    }

    // Also inspect top-level `Dmtr`/`Spcn` if descriptor omitted nested `Brsh` wrapper.
    apply_brsh_fields(fields, &mut out);

    Some(out)
}

fn apply_brsh_fields(fields: &[(String, DescVal)], out: &mut AbrDescriptor) {
    for (k, v) in fields {
        match k.as_str() {
            "Dmtr" => out.diameter = out.diameter.or_else(|| v.as_f32()),
            "Hrdn" => out.hardness = out.hardness.or_else(|| v.as_f32()),
            "Spcn" => out.spacing = out.spacing.or_else(|| v.as_f32()),
            "Angl" => out.angle = out.angle.or_else(|| v.as_f32()),
            "Rndn" => out.roundness = out.roundness.or_else(|| v.as_f32()),
            "flipX" => out.flip_x = v.as_bool().unwrap_or(out.flip_x),
            "flipY" => out.flip_y = v.as_bool().unwrap_or(out.flip_y),
            "sampledData" => out.sampled_uuid = v.as_text().or_else(|| out.sampled_uuid.take()),
            _ => {}
        }
    }
}

impl DescVal {
    fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Double(v) | Self::UnitFloat { value: v, .. } => Some(*v as f32),
            Self::Int(v) => Some(*v as f32),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_text(&self) -> Option<String> {
        match self {
            Self::Text(s) => Some(s.clone()),
            _ => None,
        }
    }

    fn jitter_ratio(&self) -> Option<f32> {
        let Self::Object(fields) = self else {
            return None;
        };
        fields
            .iter()
            .find(|(k, _)| k == "jitter")
            .and_then(|(_, v)| v.as_f32())
            .map(|pct| (pct / 100.0).clamp(0.0, 1.0))
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn remaining_slice(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    fn peek_slice(&self, n: usize) -> Option<&'a [u8]> {
        self.data.get(self.pos..self.pos.checked_add(n)?)
    }

    fn peek_u32_be(&self) -> Option<u32> {
        let b = self.peek_slice(4)?;
        Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_slice(&mut self, n: usize) -> Result<&'a [u8], BrushIoError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(BrushIoError::Overflow("ABR cursor advance"))?;
        if end > self.data.len() {
            return Err(BrushIoError::MalformedAbr(format!(
                "unexpected EOF at offset {} reading {n} bytes",
                self.pos
            )));
        }
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn read_u8(&mut self) -> Result<u8, BrushIoError> {
        Ok(self.read_slice(1)?[0])
    }

    fn read_u16_be(&mut self) -> Result<u16, BrushIoError> {
        let b = self.read_slice(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn read_i16_be(&mut self) -> Result<i16, BrushIoError> {
        let b = self.read_slice(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    fn read_u32_be(&mut self) -> Result<u32, BrushIoError> {
        let b = self.read_slice(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32_be(&mut self) -> Result<i32, BrushIoError> {
        let b = self.read_slice(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f64_be(&mut self) -> Result<f64, BrushIoError> {
        let b = self.read_slice(8)?;
        Ok(f64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_pascal_string(&mut self) -> Result<String, BrushIoError> {
        let len = usize::from(self.read_u8()?);
        let raw = self.read_slice(len)?;
        Ok(String::from_utf8_lossy(raw)
            .trim_end_matches('\0')
            .to_string())
    }

    fn read_utf16_mac_string(&mut self) -> Result<String, BrushIoError> {
        let len = usize::from(self.read_u8()?);
        let raw = self.read_slice(len)?;
        Ok(String::from_utf8_lossy(raw)
            .trim_end_matches('\0')
            .to_string())
    }

    fn read_utf16_desc_string(&mut self) -> Result<String, BrushIoError> {
        let char_count = self.read_u32_be()? as usize;
        let byte_len = char_count
            .checked_mul(2)
            .ok_or(BrushIoError::Overflow("UTF-16 string length"))?;
        let raw = self.read_slice(byte_len)?;
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        let s = String::from_utf16_lossy(&units);
        Ok(s.trim_end_matches('\0').to_string())
    }

    fn read_key_or_id(&mut self) -> Result<String, BrushIoError> {
        let len = self.read_u32_be()? as usize;
        let raw = if len == 0 {
            self.read_slice(4)?
        } else {
            self.read_slice(len)?
        };
        Ok(String::from_utf8_lossy(raw).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_desc_key(buf: &mut Vec<u8>, key: &str) {
        if key.len() == 4 {
            buf.extend_from_slice(&0u32.to_be_bytes());
            buf.extend_from_slice(key.as_bytes());
        } else {
            buf.extend_from_slice(&(key.len() as u32).to_be_bytes());
            buf.extend_from_slice(key.as_bytes());
        }
    }

    fn push_utf16_desc(buf: &mut Vec<u8>, s: &str) {
        let mut units: Vec<u16> = s.encode_utf16().collect();
        units.push(0);
        buf.extend_from_slice(&(units.len() as u32).to_be_bytes());
        for u in units {
            buf.extend_from_slice(&u.to_be_bytes());
        }
    }

    #[test]
    fn parses_abr_v2_computed_and_packbits_sampled_brushes() {
        let mut bytes = Vec::new();
        // Version 2, 2 brushes.
        bytes.extend_from_slice(&2u16.to_be_bytes());
        bytes.extend_from_slice(&2u16.to_be_bytes());

        // Brush 1: Computed round brush.
        let mut rec1 = Vec::new();
        rec1.extend_from_slice(&0u32.to_be_bytes()); // misc
        rec1.extend_from_slice(&15u16.to_be_bytes()); // spacing 15%
        let name1 = b"Soft Round";
        rec1.push(name1.len() as u8);
        rec1.extend_from_slice(name1);
        rec1.extend_from_slice(&40u16.to_be_bytes()); // diameter 40px -> radius 20
        rec1.extend_from_slice(&75u16.to_be_bytes()); // roundness 75%
        rec1.extend_from_slice(&(-30i16).to_be_bytes()); // angle -30
        rec1.extend_from_slice(&60u16.to_be_bytes()); // hardness 60%

        bytes.extend_from_slice(&1u16.to_be_bytes());
        bytes.extend_from_slice(&(rec1.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&rec1);

        // Brush 2: Sampled 4x2 brush with PackBits RLE (compression = 1).
        let mut rec2 = Vec::new();
        rec2.extend_from_slice(&0u32.to_be_bytes()); // misc
        rec2.extend_from_slice(&50u16.to_be_bytes()); // spacing 50%
        let name2 = b"Bristle";
        rec2.push(name2.len() as u8);
        rec2.extend_from_slice(name2);
        rec2.push(1); // anti_alias
        rec2.extend_from_slice(&[0u8; 8]); // short bounds
        rec2.extend_from_slice(&0i32.to_be_bytes()); // top
        rec2.extend_from_slice(&0i32.to_be_bytes()); // left
        rec2.extend_from_slice(&2i32.to_be_bytes()); // bottom (height = 2)
        rec2.extend_from_slice(&4i32.to_be_bytes()); // right (width = 4)
        rec2.extend_from_slice(&8u16.to_be_bytes()); // depth 8
        rec2.push(1); // PackBits compression

        // Row 0: repeat 255 x4 -> header (-3 = 253u8), val 255 (2 bytes).
        // Row 1: literal [10, 20, 30, 40] -> header 3, 10, 20, 30, 40 (5 bytes).
        rec2.extend_from_slice(&2u16.to_be_bytes());
        rec2.extend_from_slice(&5u16.to_be_bytes());
        rec2.extend_from_slice(&[253, 255]);
        rec2.extend_from_slice(&[3, 10, 20, 30, 40]);

        bytes.extend_from_slice(&2u16.to_be_bytes());
        bytes.extend_from_slice(&(rec2.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&rec2);

        let pack = import_abr_bytes("TestPack", &bytes).expect("valid v2 abr");
        assert_eq!(pack.format_version, 2);
        assert_eq!(pack.brushes.len(), 2);

        let b0 = &pack.brushes[0];
        assert_eq!(b0.name, "Soft Round");
        assert!((b0.params.radius_px - 20.0).abs() < 1e-5);
        assert!((b0.params.spacing_ratio - 0.15).abs() < 1e-5);
        assert!((b0.params.hardness - 0.6).abs() < 1e-5);
        assert!((b0.dynamics.roundness - 0.75).abs() < 1e-5);
        assert!((b0.dynamics.angle_deg - (-30.0)).abs() < 1e-5);
        assert!(b0.tip.is_none());

        let b1 = &pack.brushes[1];
        assert_eq!(b1.name, "Bristle");
        let tip = b1.tip.as_ref().expect("sampled tip");
        assert_eq!((tip.width, tip.height), (4, 2));
        assert!((tip.alpha[0] - 1.0).abs() < 1e-5);
        assert!((tip.alpha[4] - 10.0 / 255.0).abs() < 1e-5);
        assert!((tip.alpha[7] - 40.0 / 255.0).abs() < 1e-5);
    }

    #[test]
    fn parses_abr_v6_samp_and_desc_with_uuid_linking() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&6u16.to_be_bytes()); // v6
        bytes.extend_from_slice(&1u16.to_be_bytes()); // subversion 1

        // Section 1: `samp` with 1 uncompressed 2x2 sampled tip UUID "uuid-123".
        let mut samp_entry = Vec::new();
        let uuid = b"uuid-123";
        samp_entry.push(uuid.len() as u8);
        samp_entry.extend_from_slice(uuid);
        samp_entry.extend_from_slice(&[0u8; 4]); // v6.1 header bytes
        samp_entry.extend_from_slice(&0i32.to_be_bytes());
        samp_entry.extend_from_slice(&0i32.to_be_bytes());
        samp_entry.extend_from_slice(&2i32.to_be_bytes());
        samp_entry.extend_from_slice(&2i32.to_be_bytes());
        samp_entry.extend_from_slice(&8u16.to_be_bytes());
        samp_entry.push(0); // raw
        samp_entry.extend_from_slice(&[255, 128, 64, 0]);

        let mut samp_body = Vec::new();
        samp_body.extend_from_slice(&(samp_entry.len() as u32).to_be_bytes());
        samp_body.extend_from_slice(&samp_entry);
        while samp_body.len() % 4 != 0 {
            samp_body.push(0);
        }

        bytes.extend_from_slice(b"8BIMsamp");
        bytes.extend_from_slice(&(samp_body.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&samp_body);

        // Section 2: `desc` ActionDescriptor defining `Brsh` list with 1 preset pointing to `uuid-123`.
        let mut inner_brsh = Vec::new();
        push_utf16_desc(&mut inner_brsh, "");
        push_desc_key(&mut inner_brsh, "sampledBrush");
        inner_brsh.extend_from_slice(&4u32.to_be_bytes()); // 4 fields
        push_desc_key(&mut inner_brsh, "Dmtr");
        inner_brsh.extend_from_slice(b"UntF#Pxl");
        inner_brsh.extend_from_slice(&32.0f64.to_be_bytes());
        push_desc_key(&mut inner_brsh, "Spcn");
        inner_brsh.extend_from_slice(b"UntF#Prc");
        inner_brsh.extend_from_slice(&12.0f64.to_be_bytes());
        push_desc_key(&mut inner_brsh, "Hrdn");
        inner_brsh.extend_from_slice(b"UntF#Prc");
        inner_brsh.extend_from_slice(&85.0f64.to_be_bytes());
        push_desc_key(&mut inner_brsh, "sampledData");
        inner_brsh.extend_from_slice(b"TEXT");
        push_utf16_desc(&mut inner_brsh, "uuid-123");

        let mut preset_obj = Vec::new();
        push_utf16_desc(&mut preset_obj, "");
        push_desc_key(&mut preset_obj, "brushPreset");
        preset_obj.extend_from_slice(&3u32.to_be_bytes());
        push_desc_key(&mut preset_obj, "Nm  ");
        preset_obj.extend_from_slice(b"TEXT");
        push_utf16_desc(&mut preset_obj, "Oil Rake");
        push_desc_key(&mut preset_obj, "Opct");
        preset_obj.extend_from_slice(b"UntF#Prc");
        preset_obj.extend_from_slice(&90.0f64.to_be_bytes());
        push_desc_key(&mut preset_obj, "Brsh");
        preset_obj.extend_from_slice(b"Objc");
        preset_obj.extend_from_slice(&inner_brsh);

        let mut desc_body = Vec::new();
        desc_body.extend_from_slice(&16u32.to_be_bytes()); // ActionDescriptor version
        push_utf16_desc(&mut desc_body, "");
        push_desc_key(&mut desc_body, "null");
        desc_body.extend_from_slice(&1u32.to_be_bytes()); // 1 item: Brsh list
        push_desc_key(&mut desc_body, "Brsh");
        desc_body.extend_from_slice(b"VlLs");
        desc_body.extend_from_slice(&1u32.to_be_bytes());
        desc_body.extend_from_slice(b"Objc");
        desc_body.extend_from_slice(&preset_obj);

        bytes.extend_from_slice(b"8BIMdesc");
        bytes.extend_from_slice(&(desc_body.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&desc_body);

        let pack = import_abr_bytes("Oils", &bytes).expect("valid v6 abr");
        assert_eq!(pack.brushes.len(), 1);
        let brush = &pack.brushes[0];
        assert_eq!(brush.name, "Oil Rake");
        assert_eq!(brush.uuid.as_deref(), Some("uuid-123"));
        assert!((brush.params.radius_px - 16.0).abs() < 1e-5);
        assert!((brush.params.spacing_ratio - 0.12).abs() < 1e-5);
        assert!((brush.params.hardness - 0.85).abs() < 1e-5);
        assert!((brush.params.opacity - 0.9).abs() < 1e-5);
        let tip = brush.tip.as_ref().expect("linked samp bitmap");
        assert_eq!((tip.width, tip.height), (2, 2));
        assert!((tip.alpha[0] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn rejects_corrupt_or_unsupported_abr() {
        let bad_ver = [0u8, 99u8, 0, 1];
        assert!(matches!(
            import_abr_bytes("bad", &bad_ver),
            Err(BrushIoError::UnsupportedVersion { .. })
        ));

        let truncated = [0u8, 2u8];
        assert!(matches!(
            import_abr_bytes("trunc", &truncated),
            Err(BrushIoError::MalformedAbr(_))
        ));
    }

    #[test]
    fn parses_abr_v6_sub2_264byte_header_1bit_tip_and_extended_ostypes() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&6u16.to_be_bytes());
        bytes.extend_from_slice(&2u16.to_be_bytes()); // subversion 2

        // `samp` entry using 264-byte unknown header + 1-bit depth + UUID linking with dashes ignored.
        let uuid = b"AABBCCDD-1122";
        let mut entry = Vec::new();
        entry.push(uuid.len() as u8);
        entry.extend_from_slice(uuid);
        entry.extend_from_slice(&[0u8; 264]);
        entry.extend_from_slice(&0i32.to_be_bytes()); // top
        entry.extend_from_slice(&0i32.to_be_bytes()); // left
        entry.extend_from_slice(&2i32.to_be_bytes()); // bottom
        entry.extend_from_slice(&2i32.to_be_bytes()); // right
        entry.extend_from_slice(&1u16.to_be_bytes()); // depth = 1 bit
        entry.push(0); // raw
        // Row 0: 1, 0 -> 0b1000_0000; Row 1: 0, 1 -> 0b0100_0000
        entry.extend_from_slice(&[0x80, 0x40]);

        let mut samp_body = Vec::new();
        samp_body.extend_from_slice(&(entry.len() as u32).to_be_bytes());
        samp_body.extend_from_slice(&entry);
        let pad = (4 - (entry.len() % 4)) % 4;
        samp_body.resize(samp_body.len() + pad, 0);

        bytes.extend_from_slice(b"8BIMsamp");
        bytes.extend_from_slice(&(samp_body.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&samp_body);

        // `desc` containing `shor`, `Enmr`, `Idnt` alongside linked sampledData.
        let mut inner_brsh = Vec::new();
        push_utf16_desc(&mut inner_brsh, "");
        push_desc_key(&mut inner_brsh, "sampledBrush");
        inner_brsh.extend_from_slice(&2u32.to_be_bytes());
        push_desc_key(&mut inner_brsh, "Dmtr");
        inner_brsh.extend_from_slice(b"UntF#Pxl");
        inner_brsh.extend_from_slice(&40.0f64.to_be_bytes());
        push_desc_key(&mut inner_brsh, "sampledData");
        inner_brsh.extend_from_slice(b"TEXT");
        push_utf16_desc(&mut inner_brsh, "aabbccdd1122");

        let mut preset_obj = Vec::new();
        push_utf16_desc(&mut preset_obj, "");
        push_desc_key(&mut preset_obj, "brushPreset");
        preset_obj.extend_from_slice(&4u32.to_be_bytes());
        push_desc_key(&mut preset_obj, "Nm  ");
        preset_obj.extend_from_slice(b"TEXT");
        push_utf16_desc(&mut preset_obj, "1Bit Stamp");
        push_desc_key(&mut preset_obj, "Cnt ");
        preset_obj.extend_from_slice(b"shor");
        preset_obj.extend_from_slice(&2i16.to_be_bytes());
        push_desc_key(&mut preset_obj, "Idnt");
        preset_obj.extend_from_slice(b"Idnt");
        preset_obj.extend_from_slice(&9i32.to_be_bytes());
        push_desc_key(&mut preset_obj, "Brsh");
        preset_obj.extend_from_slice(b"Objc");
        preset_obj.extend_from_slice(&inner_brsh);

        let mut desc_body = Vec::new();
        desc_body.extend_from_slice(&16u32.to_be_bytes());
        push_utf16_desc(&mut desc_body, "");
        push_desc_key(&mut desc_body, "null");
        desc_body.extend_from_slice(&1u32.to_be_bytes());
        push_desc_key(&mut desc_body, "Brsh");
        desc_body.extend_from_slice(b"VlLs");
        desc_body.extend_from_slice(&1u32.to_be_bytes());
        desc_body.extend_from_slice(b"Objc");
        desc_body.extend_from_slice(&preset_obj);

        bytes.extend_from_slice(b"8BIMdesc");
        bytes.extend_from_slice(&(desc_body.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&desc_body);

        let pack =
            import_abr_bytes("V6Sub2", &bytes).expect("must decode 264B v6.2 + 1-bit + shor");
        assert_eq!(pack.brushes.len(), 1);
        let b = &pack.brushes[0];
        assert_eq!(b.name, "1Bit Stamp");
        assert_eq!(b.dynamics.count, 2);
        let tip = b.tip.as_ref().expect("1-bit decoded tip");
        assert_eq!(tip.alpha, vec![1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn parses_abr_vmal_packbits_pattern_and_links_by_txtr_uuid() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&6u16.to_be_bytes());
        bytes.extend_from_slice(&2u16.to_be_bytes());

        // Minimal 1-entry `8BIMpatt` using VMAL + PackBits compression (compression=1).
        let pat_uuid = b"PAT-UUID-99";
        let mut pat = Vec::new();
        pat.extend_from_slice(&1u32.to_be_bytes()); // version
        pat.extend_from_slice(&1u32.to_be_bytes()); // image_mode = Grayscale
        pat.extend_from_slice(&2u16.to_be_bytes()); // height = 2
        pat.extend_from_slice(&2u16.to_be_bytes()); // width = 2
        push_utf16_desc(&mut pat, "ColdPressPaper");
        pat.push(pat_uuid.len() as u8);
        pat.extend_from_slice(pat_uuid);

        // VMAL header + 1 written channel (channel 0: 2x2 PackBits).
        let mut chan = Vec::new();
        chan.extend_from_slice(&8u32.to_be_bytes()); // chan_depth
        chan.extend_from_slice(&0i32.to_be_bytes()); // top
        chan.extend_from_slice(&0i32.to_be_bytes()); // left
        chan.extend_from_slice(&2i32.to_be_bytes()); // bottom
        chan.extend_from_slice(&2i32.to_be_bytes()); // right
        chan.extend_from_slice(&8u16.to_be_bytes()); // depth2
        chan.push(1); // compression = PackBits RLE
        // Row byte counts: 3 bytes for row 0, 3 bytes for row 1
        chan.extend_from_slice(&3u16.to_be_bytes());
        chan.extend_from_slice(&3u16.to_be_bytes());
        // Row 0: literal 2 bytes [200, 100] -> header 1, 200, 100
        chan.extend_from_slice(&[1, 200, 100]);
        // Row 1: literal 2 bytes [50, 255] -> header 1, 50, 255
        chan.extend_from_slice(&[1, 50, 255]);

        let mut vmal = Vec::new();
        vmal.extend_from_slice(&3u32.to_be_bytes()); // vmal_ver
        vmal.extend_from_slice(&0u32.to_be_bytes()); // vmal_len
        vmal.extend_from_slice(&0i32.to_be_bytes());
        vmal.extend_from_slice(&0i32.to_be_bytes());
        vmal.extend_from_slice(&2i32.to_be_bytes());
        vmal.extend_from_slice(&2i32.to_be_bytes());
        vmal.extend_from_slice(&1u32.to_be_bytes()); // num_channels = 1
        vmal.extend_from_slice(&1u32.to_be_bytes()); // written = 1
        vmal.extend_from_slice(&(chan.len() as u32).to_be_bytes());
        vmal.extend_from_slice(&chan);
        pat.extend_from_slice(&vmal);

        let mut patt_body = Vec::new();
        patt_body.extend_from_slice(&(pat.len() as u32).to_be_bytes());
        patt_body.extend_from_slice(&pat);
        let pad = (4 - (pat.len() % 4)) % 4;
        patt_body.resize(patt_body.len() + pad, 0);

        bytes.extend_from_slice(b"8BIMpatt");
        bytes.extend_from_slice(&(patt_body.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&patt_body);

        // `desc` with Txtr -> Idnt + useTexture=true + InvT=true + Dpth=80.
        let mut txtr_obj = Vec::new();
        push_utf16_desc(&mut txtr_obj, "");
        push_desc_key(&mut txtr_obj, "pattern");
        txtr_obj.extend_from_slice(&2u32.to_be_bytes());
        push_desc_key(&mut txtr_obj, "Nm  ");
        txtr_obj.extend_from_slice(b"TEXT");
        push_utf16_desc(&mut txtr_obj, "ColdPressPaper");
        push_desc_key(&mut txtr_obj, "Idnt");
        txtr_obj.extend_from_slice(b"TEXT");
        push_utf16_desc(&mut txtr_obj, "patuuid99");

        let mut preset_obj = Vec::new();
        push_utf16_desc(&mut preset_obj, "");
        push_desc_key(&mut preset_obj, "brushPreset");
        preset_obj.extend_from_slice(&5u32.to_be_bytes());
        push_desc_key(&mut preset_obj, "Nm  ");
        preset_obj.extend_from_slice(b"TEXT");
        push_utf16_desc(&mut preset_obj, "Textured Pencil");
        push_desc_key(&mut preset_obj, "useTexture");
        preset_obj.extend_from_slice(b"bool");
        preset_obj.push(1);
        push_desc_key(&mut preset_obj, "InvT");
        preset_obj.extend_from_slice(b"bool");
        preset_obj.push(1);
        push_desc_key(&mut preset_obj, "textureDepth");
        preset_obj.extend_from_slice(b"UntF#Prc");
        preset_obj.extend_from_slice(&80.0f64.to_be_bytes());
        push_desc_key(&mut preset_obj, "Txtr");
        preset_obj.extend_from_slice(b"Objc");
        preset_obj.extend_from_slice(&txtr_obj);

        let mut desc_body = Vec::new();
        desc_body.extend_from_slice(&16u32.to_be_bytes());
        push_utf16_desc(&mut desc_body, "");
        push_desc_key(&mut desc_body, "null");
        desc_body.extend_from_slice(&1u32.to_be_bytes());
        push_desc_key(&mut desc_body, "Brsh");
        desc_body.extend_from_slice(b"VlLs");
        desc_body.extend_from_slice(&1u32.to_be_bytes());
        desc_body.extend_from_slice(b"Objc");
        desc_body.extend_from_slice(&preset_obj);

        bytes.extend_from_slice(b"8BIMdesc");
        bytes.extend_from_slice(&(desc_body.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&desc_body);

        let pack = import_abr_bytes("TexPack", &bytes).expect("must decode VMAL PackBits pattern");
        let b = &pack.brushes[0];
        assert!(b.dynamics.grain_invert);
        assert!((b.dynamics.grain_depth - 0.8).abs() < 1e-5);
        let tex = b.texture.as_ref().expect("linked VMAL texture");
        assert_eq!((tex.width, tex.height), (2, 2));
        assert!((tex.alpha[0] - (200.0 / 255.0)).abs() < 1e-3);
        assert!((tex.alpha[3] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn abr_corruption_and_truncation_sweep_never_panics() {
        let mut valid_v6 = Vec::new();
        valid_v6.extend_from_slice(&6u16.to_be_bytes());
        valid_v6.extend_from_slice(&1u16.to_be_bytes());
        valid_v6.extend_from_slice(b"8BIMsamp");
        valid_v6.extend_from_slice(&8u32.to_be_bytes());
        valid_v6.extend_from_slice(&[0u8; 8]);
        valid_v6.extend_from_slice(b"8BIMdesc");
        valid_v6.extend_from_slice(&16u32.to_be_bytes());
        valid_v6.extend_from_slice(&[0u8; 16]);

        for cut in 0..valid_v6.len() {
            let _ = import_abr_bytes("trunc", &valid_v6[..cut]);
        }
        for pos in 0..valid_v6.len() {
            let mut m = valid_v6.clone();
            m[pos] = 0xFF;
            let _ = import_abr_bytes("corrupt", &m);
        }

        // Huge claimed section length must fail cleanly with Err instead of OOM/panic.
        let mut oom_len = Vec::new();
        oom_len.extend_from_slice(&6u16.to_be_bytes());
        oom_len.extend_from_slice(&2u16.to_be_bytes());
        oom_len.extend_from_slice(b"8BIMsamp");
        oom_len.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(import_abr_bytes("oom", &oom_len).is_err());
    }
}
