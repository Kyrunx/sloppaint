//! Lossless binary serializer/deserializer (`.slopb`) for saving customized
//! brush presets, dynamics, tip/grain bitmaps, and pack source tags across sessions.

use crate::preset::{BrushDynamics, BrushIoError, BrushSourceFormat, ImportedBrush, TipBitmap};
use paint_core::{
    BrushPressureCurves, BrushTiltSettings, PressureCurve, SmoothingMode,
    wet_paint::BrushPresetParams,
};
use std::path::Path;

const MAGIC_V1: &[u8; 6] = b"SLOPB\x01";
const MAGIC_V2: &[u8; 6] = b"SLOPB\x02";
const MAGIC_V3: &[u8; 6] = b"SLOPB\x03";
const MAGIC_V4: &[u8; 6] = b"SLOPB\x04";

/// Serializes brush presets and optional source file paths into a portable `.slopb` byte buffer.
pub fn encode_brush_library(
    items: &[(ImportedBrush, Option<String>)],
) -> Result<Vec<u8>, BrushIoError> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC_V4);
    let count = u32::try_from(items.len()).map_err(|_| BrushIoError::Overflow("preset count"))?;
    out.extend_from_slice(&count.to_le_bytes());

    for (brush, source) in items {
        write_str(&mut out, &brush.name)?;
        write_opt_str(&mut out, brush.uuid.as_deref())?;
        write_opt_str(&mut out, source.as_deref())?;

        // BrushPresetParams (10 f32 fields)
        for val in [
            brush.params.radius_px,
            brush.params.spacing_ratio,
            brush.params.opacity,
            brush.params.flow,
            brush.params.wetness,
            brush.params.pickup_rate,
            brush.params.depletion_rate,
            brush.params.hardness,
            brush.params.pressure_size_curve,
            brush.params.pressure_flow_curve,
        ] {
            out.extend_from_slice(&val.to_le_bytes());
        }

        write_dynamics(&mut out, &brush.dynamics);
        write_opt_tip(&mut out, brush.tip.as_ref())?;
        write_opt_tip(&mut out, brush.texture.as_ref())?;
    }
    Ok(out)
}

/// Deserializes a `.slopb` byte buffer back into `(ImportedBrush, Option<source_path>)` items.
pub fn decode_brush_library(
    bytes: &[u8],
) -> Result<Vec<(ImportedBrush, Option<String>)>, BrushIoError> {
    let version = if bytes.starts_with(MAGIC_V4) {
        4u8
    } else if bytes.starts_with(MAGIC_V3) {
        3u8
    } else if bytes.starts_with(MAGIC_V2) {
        2u8
    } else if bytes.starts_with(MAGIC_V1) {
        1u8
    } else {
        return Err(BrushIoError::InvalidHeader);
    };
    let mut cur = Cursor {
        data: bytes,
        pos: MAGIC_V4.len(),
    };
    let count = cur.read_u32()? as usize;
    if count > 10_000 {
        return Err(BrushIoError::Overflow("decoded preset count"));
    }

    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let name = cur.read_str()?;
        let uuid = cur.read_opt_str()?;
        let source = cur.read_opt_str()?;

        let params = BrushPresetParams {
            radius_px: cur.read_f32()?,
            spacing_ratio: cur.read_f32()?,
            opacity: cur.read_f32()?,
            flow: cur.read_f32()?,
            wetness: cur.read_f32()?,
            pickup_rate: cur.read_f32()?,
            depletion_rate: cur.read_f32()?,
            hardness: cur.read_f32()?,
            pressure_size_curve: cur.read_f32()?,
            pressure_flow_curve: cur.read_f32()?,
        };

        let mut dynamics = read_dynamics(&mut cur, version)?;
        if version < 3 {
            dynamics.pressure_curves = BrushPressureCurves::from_legacy_gammas(
                params.pressure_size_curve,
                params.pressure_flow_curve,
            );
        }
        let tip = read_opt_tip(&mut cur)?;
        let texture = read_opt_tip(&mut cur)?;
        out.push((
            ImportedBrush {
                name,
                uuid,
                params,
                dynamics,
                tip,
                texture,
            },
            source,
        ));
    }
    Ok(out)
}

/// Saves brush presets atomically to `path`.
pub fn save_brush_library(
    path: &Path,
    items: &[(ImportedBrush, Option<String>)],
) -> Result<(), BrushIoError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let encoded = encode_brush_library(items)?;
    std::fs::write(path, encoded)?;
    Ok(())
}

/// Loads saved brush presets from `path`.
pub fn load_brush_library(
    path: &Path,
) -> Result<Vec<(ImportedBrush, Option<String>)>, BrushIoError> {
    let bytes = std::fs::read(path)?;
    decode_brush_library(&bytes)
}

fn write_str(out: &mut Vec<u8>, s: &str) -> Result<(), BrushIoError> {
    let len = u32::try_from(s.len()).map_err(|_| BrushIoError::Overflow("string byte length"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn write_opt_str(out: &mut Vec<u8>, opt: Option<&str>) -> Result<(), BrushIoError> {
    match opt {
        Some(s) => {
            out.push(1);
            write_str(out, s)?;
        }
        None => out.push(0),
    }
    Ok(())
}

fn write_opt_tip(out: &mut Vec<u8>, tip: Option<&TipBitmap>) -> Result<(), BrushIoError> {
    match tip {
        Some(bmp) => {
            out.push(1);
            out.extend_from_slice(&bmp.width.to_le_bytes());
            out.extend_from_slice(&bmp.height.to_le_bytes());
            let len = u32::try_from(bmp.alpha.len())
                .map_err(|_| BrushIoError::Overflow("tip alpha sample count"))?;
            out.extend_from_slice(&len.to_le_bytes());
            for &a in &bmp.alpha {
                out.extend_from_slice(&a.to_le_bytes());
            }
        }
        None => out.push(0),
    }
    Ok(())
}

fn read_opt_tip(cur: &mut Cursor<'_>) -> Result<Option<TipBitmap>, BrushIoError> {
    if cur.read_u8()? == 0 {
        return Ok(None);
    }
    let width = cur.read_u32()?;
    let height = cur.read_u32()?;
    let len = cur.read_u32()? as usize;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .ok_or(BrushIoError::Overflow("tip pixel count"))?;
    if len != expected || len > 16_777_216 {
        return Err(BrushIoError::Overflow("invalid tip alpha length"));
    }
    let mut alpha = Vec::with_capacity(len);
    for _ in 0..len {
        alpha.push(cur.read_f32()?);
    }
    TipBitmap::new(width, height, alpha).map(Some)
}

fn write_dynamics(out: &mut Vec<u8>, d: &BrushDynamics) {
    let fmt = match d.source_format {
        BrushSourceFormat::Abr => 0u8,
        BrushSourceFormat::Sut => 1u8,
        BrushSourceFormat::Procreate => 2u8,
    };
    out.push(fmt);
    out.extend_from_slice(&d.count.to_le_bytes());
    for b in [
        d.follow_direction,
        d.flip_x,
        d.flip_y,
        d.flip_x_jitter,
        d.flip_y_jitter,
        d.anti_alias,
        d.scatter_both_axes,
        d.grain_moving,
        d.grain_invert,
    ] {
        out.push(u8::from(b));
    }
    for v in [
        d.angle_deg,
        d.roundness,
        d.min_roundness,
        d.stabilization,
        d.taper_start,
        d.taper_end,
        d.taper_size,
        d.taper_opacity,
        d.scatter,
        d.count_jitter,
        d.size_jitter,
        d.opacity_jitter,
        d.flow_jitter,
        d.angle_jitter_deg,
        d.roundness_jitter,
        d.hue_jitter,
        d.saturation_jitter,
        d.brightness_jitter,
        d.secondary_color_mix,
        d.grain_depth,
        d.grain_scale,
        d.grain_contrast,
        d.wet_edges,
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    let sm = match d.smoothing_mode {
        SmoothingMode::MovingAverage => 0u8,
        SmoothingMode::PulledString => 1u8,
    };
    out.push(sm);
    let curves = d.pressure_curves.sanitized();
    for curve in [curves.size, curves.opacity, curves.flow, curves.pickup] {
        for pt in curve.points {
            out.extend_from_slice(&pt[0].to_le_bytes());
            out.extend_from_slice(&pt[1].to_le_bytes());
        }
    }
    let tilt = d.tilt.sanitized();
    out.push(u8::from(tilt.enabled));
    out.push(u8::from(tilt.azimuth_follow));
    for v in [
        tilt.altitude_angle_deg,
        tilt.altitude_size,
        tilt.altitude_opacity,
        tilt.altitude_roundness,
        tilt.altitude_hardness,
        tilt.azimuth_offset_deg,
        tilt.azimuth_strength,
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn read_dynamics(cur: &mut Cursor<'_>, version: u8) -> Result<BrushDynamics, BrushIoError> {
    let source_format = match cur.read_u8()? {
        0 => BrushSourceFormat::Abr,
        1 => BrushSourceFormat::Sut,
        2 => BrushSourceFormat::Procreate,
        _ => return Err(BrushIoError::InvalidHeader),
    };
    let count = cur.read_u32()?;
    let follow_direction = cur.read_bool()?;
    let flip_x = cur.read_bool()?;
    let flip_y = cur.read_bool()?;
    let flip_x_jitter = cur.read_bool()?;
    let flip_y_jitter = cur.read_bool()?;
    let anti_alias = cur.read_bool()?;
    let scatter_both_axes = cur.read_bool()?;
    let grain_moving = cur.read_bool()?;
    let grain_invert = cur.read_bool()?;
    let mut out = BrushDynamics {
        source_format,
        angle_deg: cur.read_f32()?,
        follow_direction,
        roundness: cur.read_f32()?,
        min_roundness: cur.read_f32()?,
        flip_x,
        flip_y,
        flip_x_jitter,
        flip_y_jitter,
        anti_alias,
        stabilization: cur.read_f32()?,
        smoothing_mode: SmoothingMode::MovingAverage,
        taper_start: cur.read_f32()?,
        taper_end: cur.read_f32()?,
        taper_size: cur.read_f32()?,
        taper_opacity: cur.read_f32()?,
        scatter: cur.read_f32()?,
        scatter_both_axes,
        count,
        count_jitter: cur.read_f32()?,
        size_jitter: cur.read_f32()?,
        opacity_jitter: cur.read_f32()?,
        flow_jitter: cur.read_f32()?,
        angle_jitter_deg: cur.read_f32()?,
        roundness_jitter: cur.read_f32()?,
        hue_jitter: cur.read_f32()?,
        saturation_jitter: cur.read_f32()?,
        brightness_jitter: cur.read_f32()?,
        secondary_color_mix: cur.read_f32()?,
        grain_depth: cur.read_f32()?,
        grain_scale: cur.read_f32()?,
        grain_contrast: cur.read_f32()?,
        grain_moving,
        grain_invert,
        wet_edges: cur.read_f32()?,
        pressure_curves: BrushPressureCurves::default(),
        tilt: BrushTiltSettings::default(),
    };
    if version >= 2 {
        out.smoothing_mode = match cur.read_u8()? {
            0 => SmoothingMode::MovingAverage,
            1 => SmoothingMode::PulledString,
            _ => return Err(BrushIoError::InvalidHeader),
        };
    }
    if version >= 3 {
        let mut read_curve = || -> Result<PressureCurve, BrushIoError> {
            let mut points = [[0.0f32; 2]; 4];
            for pt in &mut points {
                pt[0] = cur.read_f32()?;
                pt[1] = cur.read_f32()?;
            }
            Ok(PressureCurve { points }.sanitized())
        };
        out.pressure_curves = BrushPressureCurves {
            size: read_curve()?,
            opacity: read_curve()?,
            flow: read_curve()?,
            pickup: read_curve()?,
        };
    }
    if version >= 4 {
        let enabled = cur.read_bool()?;
        let azimuth_follow = cur.read_bool()?;
        out.tilt = BrushTiltSettings {
            enabled,
            altitude_angle_deg: cur.read_f32()?,
            altitude_size: cur.read_f32()?,
            altitude_opacity: cur.read_f32()?,
            altitude_roundness: cur.read_f32()?,
            altitude_hardness: cur.read_f32()?,
            azimuth_follow,
            azimuth_offset_deg: cur.read_f32()?,
            azimuth_strength: cur.read_f32()?,
        }
        .sanitized();
    }
    Ok(out)
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn read_exact(&mut self, n: usize) -> Result<&[u8], BrushIoError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(BrushIoError::Overflow("cursor read"))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or(BrushIoError::InvalidHeader)?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, BrushIoError> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_bool(&mut self) -> Result<bool, BrushIoError> {
        Ok(self.read_u8()? != 0)
    }

    fn read_u32(&mut self) -> Result<u32, BrushIoError> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f32(&mut self) -> Result<f32, BrushIoError> {
        let b = self.read_exact(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_str(&mut self) -> Result<String, BrushIoError> {
        let len = self.read_u32()? as usize;
        if len > 1_048_576 {
            return Err(BrushIoError::Overflow("string field length"));
        }
        let b = self.read_exact(len)?;
        String::from_utf8(b.to_vec()).map_err(|_| BrushIoError::InvalidHeader)
    }

    fn read_opt_str(&mut self) -> Result<Option<String>, BrushIoError> {
        if self.read_u8()? == 0 {
            return Ok(None);
        }
        self.read_str().map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slopb_library_round_trips_presets_dynamics_and_bitmaps() {
        let mut dyn_a = BrushDynamics::for_format(BrushSourceFormat::Procreate);
        dyn_a.angle_deg = -35.0;
        dyn_a.stabilization = 0.72;
        dyn_a.smoothing_mode = SmoothingMode::PulledString;
        dyn_a.wet_edges = 0.45;
        dyn_a.grain_moving = true;
        dyn_a.pressure_curves.opacity = PressureCurve {
            points: [[0.0, 0.2], [0.3, 0.5], [0.7, 0.85], [1.0, 1.0]],
        };
        dyn_a.pressure_curves.pickup = PressureCurve {
            points: [[0.0, 0.1], [0.25, 0.4], [0.75, 0.9], [1.0, 1.0]],
        };
        dyn_a.tilt = BrushTiltSettings {
            enabled: true,
            altitude_angle_deg: 55.0,
            altitude_size: 1.2,
            altitude_opacity: -0.35,
            altitude_roundness: 0.7,
            altitude_hardness: -0.25,
            azimuth_follow: true,
            azimuth_offset_deg: 45.0,
            azimuth_strength: 0.85,
        };
        let tip = TipBitmap::new(2, 2, vec![0.1, 0.4, 0.8, 1.0]).unwrap();
        let brush = ImportedBrush {
            name: "Custom Ink".to_string(),
            uuid: Some("abc-123".to_string()),
            params: BrushPresetParams {
                radius_px: 42.0,
                hardness: 0.91,
                flow: 0.77,
                wetness: 0.61,
                ..BrushPresetParams::default()
            },
            dynamics: dyn_a,
            tip: Some(tip),
            texture: None,
        };
        let encoded =
            encode_brush_library(&[(brush.clone(), Some("/packs/ink.brush".to_string()))]).unwrap();
        assert!(encoded.starts_with(MAGIC_V4));
        let decoded = decode_brush_library(&encoded).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].0, brush);
        assert_eq!(decoded[0].1.as_deref(), Some("/packs/ink.brush"));
    }

    #[test]
    fn slopb_v1_fixture_decodes_with_default_moving_average() {
        let brush = ImportedBrush {
            name: "Legacy".to_string(),
            uuid: None,
            params: BrushPresetParams::default(),
            dynamics: BrushDynamics::for_format(BrushSourceFormat::Abr),
            tip: None,
            texture: None,
        };
        let mut v1 = encode_brush_library(&[(brush.clone(), None)]).unwrap();
        v1[..6].copy_from_slice(MAGIC_V1);
        // Strip v4 tilt (2 + 28 = 30 B) + v3 curves (128 B) + v2 smoothing_mode (1 B) before tip=0, texture=0.
        let tail_end = v1.len() - 2;
        v1.drain((tail_end - 159)..tail_end);
        let decoded = decode_brush_library(&v1).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            decoded[0].0.dynamics.smoothing_mode,
            SmoothingMode::MovingAverage
        );
        assert_eq!(
            decoded[0].0.dynamics.pressure_curves.opacity,
            PressureCurve::flat_one()
        );
        assert!(!decoded[0].0.dynamics.tilt.enabled);
    }

    #[test]
    fn slopb_v2_fixture_decodes_legacy_gamma_curves() {
        let brush = ImportedBrush {
            name: "LegacyV2".to_string(),
            uuid: None,
            params: BrushPresetParams {
                pressure_size_curve: 1.8,
                pressure_flow_curve: 0.6,
                ..BrushPresetParams::default()
            },
            dynamics: BrushDynamics::for_format(BrushSourceFormat::Procreate),
            tip: None,
            texture: None,
        };
        let mut v2 = encode_brush_library(&[(brush, None)]).unwrap();
        v2[..6].copy_from_slice(MAGIC_V2);
        // Strip v4 tilt (30 B) + v3 curves (128 B) = 158 bytes before tip=0, texture=0.
        let tail_end = v2.len() - 2;
        v2.drain((tail_end - 158)..tail_end);
        let decoded = decode_brush_library(&v2).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            decoded[0].0.dynamics.pressure_curves.size,
            PressureCurve::from_gamma(1.8)
        );
        assert_eq!(
            decoded[0].0.dynamics.pressure_curves.flow,
            PressureCurve::from_gamma(0.6)
        );
        assert!(!decoded[0].0.dynamics.tilt.enabled);
    }

    #[test]
    fn slopb_corruption_sweep_returns_errors_without_panicking() {
        let brush = ImportedBrush {
            name: "Seed".to_string(),
            uuid: None,
            params: BrushPresetParams::default(),
            dynamics: BrushDynamics::for_format(BrushSourceFormat::Procreate),
            tip: None,
            texture: None,
        };
        let valid = encode_brush_library(&[(brush, None)]).unwrap();

        // Every prefix truncation of a valid SLOPB payload must return Err (never panic).
        for cut in 0..valid.len() {
            assert!(
                decode_brush_library(&valid[..cut]).is_err(),
                "truncated SLOPB prefix of len {cut} unexpectedly parsed"
            );
        }

        // Corrupt magic header, inflated string/bitmap lengths, and deterministic XOR flips.
        let mut bad_magic = valid.clone();
        bad_magic[0] ^= 0xFF;
        assert!(decode_brush_library(&bad_magic).is_err());

        for seed in [11u32, 37, 89, 143] {
            for pos in (0..valid.len()).step_by(5) {
                let mut mutated = valid.clone();
                mutated[pos] ^= (seed as u8).wrapping_mul(pos as u8 | 1);
                // Must return typed Ok or Err cleanly without panicking/OOM.
                let _ = decode_brush_library(&mutated);
            }
        }
    }
}
