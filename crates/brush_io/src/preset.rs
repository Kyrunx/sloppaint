//! Shared data model, tip bitmaps, comprehensive brush settings (Photoshop/CSP/Procreate),
//! and typed errors for `.abr`, `.sut`, `.brush`, and `.brushset` import.

use paint_core::wet_paint::BrushPresetParams;
use paint_core::{BrushPressureCurves, BrushTiltSettings, SmoothingMode};
use png::{ColorType, Decoder, Transformations};
use thiserror::Error;

/// Source format of an imported brush pack or preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrushSourceFormat {
    /// Adobe Photoshop `.abr` brush pack.
    Abr,
    /// Clip Studio Paint `.sut` sub-tool SQLite archive.
    Sut,
    /// Procreate `.brush` or `.brushset` ZIP archive.
    Procreate,
}

/// Errors returned while parsing `.abr`, `.sut`, `.brush`, or `.brushset` archives.
#[derive(Debug, Error)]
pub enum BrushIoError {
    /// Underlying filesystem read failure.
    #[error("I/O error reading brush file: {0}")]
    Io(#[from] std::io::Error),

    /// Input bytes did not match any supported brush format header.
    #[error("invalid brush file header")]
    InvalidHeader,

    /// Recognized container format uses an unsupported version.
    #[error("unsupported {format} brush version {version}")]
    UnsupportedVersion { format: &'static str, version: u16 },

    /// Truncated or structurally corrupt `.abr` payload.
    #[error("malformed .abr data: {0}")]
    MalformedAbr(String),

    /// Truncated or structurally corrupt SQLite 3 header or B-tree page.
    #[error("invalid SQLite container in .sut file: {0}")]
    InvalidSqlite(String),

    /// Missing or malformed Clip Studio Paint metadata inside `.sut`.
    #[error("malformed .sut brush data: {0}")]
    MalformedSut(String),

    /// Truncated or malformed Procreate `.brush` / `.brushset` archive or plist.
    #[error("malformed Procreate brush archive: {0}")]
    MalformedProcreate(String),

    /// Failed to decode embedded PNG or bitmap tip/texture mask.
    #[error("failed to decode embedded brush tip image: {0}")]
    ImageDecode(String),

    /// Integer size or allocation count exceeded safe limits.
    #[error("numeric overflow or excessive allocation: {0}")]
    Overflow(&'static str),
}

/// Normalized single-channel grayscale alpha mask (`0.0..=1.0`) for brush tips or grain textures.
#[derive(Debug, Clone, PartialEq)]
pub struct TipBitmap {
    /// Bitmap width in texels.
    pub width: u32,
    /// Bitmap height in texels.
    pub height: u32,
    /// Row-major alpha mask values in `0.0..=1.0`.
    pub alpha: Vec<f32>,
}

impl TipBitmap {
    /// Constructs a validated `TipBitmap`, rejecting empty or overflowing dimensions.
    pub fn new(width: u32, height: u32, alpha: Vec<f32>) -> Result<Self, BrushIoError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .ok_or(BrushIoError::Overflow("tip bitmap pixel count"))?;
        if width == 0 || height == 0 || alpha.len() != expected {
            return Err(BrushIoError::ImageDecode(format!(
                "tip bitmap size mismatch: {width}x{height} with {} samples",
                alpha.len()
            )));
        }
        Ok(Self {
            width,
            height,
            alpha,
        })
    }

    /// Converts 8-bit grayscale bytes (`0` = transparent, `255` = opaque) into a [`TipBitmap`].
    pub fn from_u8_grayscale(
        width: u32,
        height: u32,
        bytes: &[u8],
        invert: bool,
    ) -> Result<Self, BrushIoError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .ok_or(BrushIoError::Overflow("8-bit tip bitmap"))?;
        if bytes.len() < expected {
            return Err(BrushIoError::ImageDecode(format!(
                "expected {expected} bytes for {width}x{height} 8-bit tip, got {}",
                bytes.len()
            )));
        }
        let alpha = bytes[..expected]
            .iter()
            .map(|&v| {
                let norm = f32::from(v) / 255.0;
                if invert { 1.0 - norm } else { norm }
            })
            .collect();
        Self::new(width, height, alpha)
    }

    /// Converts big-endian 16-bit grayscale bytes into a [`TipBitmap`].
    pub fn from_u16_be_grayscale(
        width: u32,
        height: u32,
        bytes: &[u8],
        invert: bool,
    ) -> Result<Self, BrushIoError> {
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .ok_or(BrushIoError::Overflow("16-bit tip pixels"))?;
        let byte_len = pixels
            .checked_mul(2)
            .ok_or(BrushIoError::Overflow("16-bit tip byte size"))?;
        if bytes.len() < byte_len {
            return Err(BrushIoError::ImageDecode(format!(
                "expected {byte_len} bytes for {width}x{height} 16-bit tip, got {}",
                bytes.len()
            )));
        }
        let alpha = bytes[..byte_len]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                let raw = u16::from_be_bytes(*pair);
                let norm = f32::from(raw) / 65535.0;
                if invert { 1.0 - norm } else { norm }
            })
            .collect();
        Self::new(width, height, alpha)
    }

    /// Builds a [`TipBitmap`] from tightly packed 8-bit RGBA bytes, converting
    /// them to normalized `0.0..=1.0` coverage: images containing any
    /// transparency use the alpha channel, fully opaque images use Rec. 709
    /// luminance (matching [`Self::decode_png`]'s RGBA heuristic).
    ///
    /// # Errors
    ///
    /// Returns [`BrushIoError::Overflow`] when `width * height * 4` cannot be
    /// represented, or [`BrushIoError::ImageDecode`] when either dimension is
    /// zero or `rgba.len()` does not exactly equal `width * height * 4`.
    pub fn from_rgba_bytes(width: u32, height: u32, rgba: &[u8]) -> Result<Self, BrushIoError> {
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .ok_or(BrushIoError::Overflow("RGBA tip pixel count"))?;
        let expected = pixels
            .checked_mul(4)
            .ok_or(BrushIoError::Overflow("RGBA tip byte size"))?;
        if width == 0 || height == 0 {
            return Err(BrushIoError::ImageDecode(format!(
                "tip image dimensions {width}x{height} cannot be zero"
            )));
        }
        if rgba.len() != expected {
            return Err(BrushIoError::ImageDecode(format!(
                "expected {expected} RGBA bytes for {width}x{height} tip, got {}",
                rgba.len()
            )));
        }
        let chunks = rgba.as_chunks::<4>().0;
        let any_transparent = chunks.iter().any(|px| px[3] < 250);
        let alpha: Vec<f32> = if any_transparent {
            chunks.iter().map(|px| f32::from(px[3]) / 255.0).collect()
        } else {
            chunks
                .iter()
                .map(|px| {
                    let luma = (0.299 * f32::from(px[0])
                        + 0.587 * f32::from(px[1])
                        + 0.114 * f32::from(px[2]))
                        / 255.0;
                    luma.clamp(0.0, 1.0)
                })
                .collect()
        };
        Self::new(width, height, alpha)
    }

    /// Decodes any encoded image the `image` crate can auto-detect (PNG, JPEG,
    /// BMP, WebP, and friends) into a normalized [`TipBitmap`] coverage mask.
    ///
    /// # Errors
    ///
    /// Returns [`BrushIoError::ImageDecode`] when the bytes are not a
    /// recognized or decodable image, or propagates
    /// [`Self::from_rgba_bytes`] validation failures.
    pub fn from_image_bytes(encoded: &[u8]) -> Result<Self, BrushIoError> {
        let reader = image::ImageReader::new(std::io::Cursor::new(encoded))
            .with_guessed_format()
            .map_err(|err| BrushIoError::ImageDecode(err.to_string()))?;
        let dyn_img = reader
            .decode()
            .map_err(|err| BrushIoError::ImageDecode(err.to_string()))?;
        let rgba8 = dyn_img.to_rgba8();
        let (width, height) = rgba8.dimensions();
        Self::from_rgba_bytes(width, height, rgba8.as_raw())
    }

    /// Decodes an embedded PNG byte slice as a brush tip mask, inverting opaque
    /// black-ink-on-white-paper tips (common in `.sut`/scanned PNG tips) while
    /// preserving alpha-channel and black-background white-mask tips (`.brush`).
    pub fn decode_tip_png(png_bytes: &[u8]) -> Result<Self, BrushIoError> {
        let mut bmp = Self::decode_png(png_bytes)?;
        if !bmp.alpha.is_empty() && bmp.width >= 2 && bmp.height >= 2 {
            let w = bmp.width as usize;
            let h = bmp.height as usize;
            let corners = [
                bmp.alpha[0],
                bmp.alpha[w - 1],
                bmp.alpha[(h - 1) * w],
                bmp.alpha[(h - 1) * w + (w - 1)],
            ];
            let corner_avg = corners.iter().sum::<f32>() * 0.25;
            let min_val = bmp.alpha.iter().copied().fold(1.0f32, f32::min);
            if corner_avg > 0.85 && min_val < 0.45 {
                for v in &mut bmp.alpha {
                    *v = 1.0 - *v;
                }
            }
        }
        Ok(bmp)
    }

    /// Returns a copy with values optionally inverted (`1.0 - v`).
    #[must_use]
    pub fn inverted(mut self) -> Self {
        for v in &mut self.alpha {
            *v = (1.0 - *v).clamp(0.0, 1.0);
        }
        self
    }

    /// Encodes this single-channel mask as an 8-bit grayscale PNG byte vector.
    pub fn encode_grayscale_png(&self) -> Result<Vec<u8>, BrushIoError> {
        let pixels = (self.width as usize)
            .checked_mul(self.height as usize)
            .ok_or(BrushIoError::Overflow("PNG encode pixel count"))?;
        if self.width == 0 || self.height == 0 || self.alpha.len() != pixels {
            return Err(BrushIoError::ImageDecode(format!(
                "invalid tip dimensions {}x{} ({} samples) for PNG encode",
                self.width,
                self.height,
                self.alpha.len()
            )));
        }
        let gray: Vec<u8> = self
            .alpha
            .iter()
            .map(|&a| (a.clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect();
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, self.width, self.height);
            enc.set_color(ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc
                .write_header()
                .map_err(|err| BrushIoError::ImageDecode(err.to_string()))?;
            writer
                .write_image_data(&gray)
                .map_err(|err| BrushIoError::ImageDecode(err.to_string()))?;
        }
        Ok(out)
    }

    /// Decodes an embedded PNG byte slice into a normalized single-channel [`TipBitmap`].
    pub fn decode_png(png_bytes: &[u8]) -> Result<Self, BrushIoError> {
        let mut decoder = Decoder::new(std::io::Cursor::new(png_bytes));
        decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
        let mut reader = decoder
            .read_info()
            .map_err(|err| BrushIoError::ImageDecode(err.to_string()))?;
        let buf_len = reader
            .output_buffer_size()
            .ok_or(BrushIoError::Overflow("PNG output buffer size"))?;
        let mut buf = vec![0u8; buf_len];
        let info = reader
            .next_frame(&mut buf)
            .map_err(|err| BrushIoError::ImageDecode(err.to_string()))?;
        let bytes = &buf[..info.buffer_size()];
        let pixel_count = (info.width as usize)
            .checked_mul(info.height as usize)
            .ok_or(BrushIoError::Overflow("PNG pixel count"))?;

        let alpha: Vec<f32> = match info.color_type {
            ColorType::Grayscale => bytes
                .iter()
                .take(pixel_count)
                .map(|&v| f32::from(v) / 255.0)
                .collect(),
            ColorType::GrayscaleAlpha => bytes
                .as_chunks::<2>()
                .0
                .iter()
                .take(pixel_count)
                .map(|ga| (f32::from(ga[0]) / 255.0) * (f32::from(ga[1]) / 255.0))
                .collect(),
            ColorType::Rgb => bytes
                .as_chunks::<3>()
                .0
                .iter()
                .take(pixel_count)
                .map(|rgb| {
                    let luma = (0.299 * f32::from(rgb[0])
                        + 0.587 * f32::from(rgb[1])
                        + 0.114 * f32::from(rgb[2]))
                        / 255.0;
                    luma.clamp(0.0, 1.0)
                })
                .collect(),
            ColorType::Rgba => {
                let any_transparent = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .take(pixel_count)
                    .any(|px| px[3] < 250);
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .take(pixel_count)
                    .map(|rgba| {
                        let a = f32::from(rgba[3]) / 255.0;
                        if any_transparent {
                            a
                        } else {
                            let luma = (0.299 * f32::from(rgba[0])
                                + 0.587 * f32::from(rgba[1])
                                + 0.114 * f32::from(rgba[2]))
                                / 255.0;
                            luma.clamp(0.0, 1.0)
                        }
                    })
                    .collect()
            }
            ColorType::Indexed => {
                return Err(BrushIoError::ImageDecode(
                    "unexpected indexed PNG after EXPAND transformation".to_string(),
                ));
            }
        };

        Self::new(info.width, info.height, alpha)
    }

    /// Samples normalized tip opacity at UV coordinates in `0.0..=1.0` using bilinear filtering.
    #[must_use]
    pub fn sample_bilinear(&self, u: f32, v: f32) -> f32 {
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return 0.0;
        }
        let max_x = (self.width - 1) as f32;
        let max_y = (self.height - 1) as f32;
        let fx = (u * max_x).clamp(0.0, max_x);
        let fy = (v * max_y).clamp(0.0, max_y);

        let x0 = fx.floor() as u32;
        let y0 = fy.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let idx = |x: u32, y: u32| -> usize { (y as usize) * (self.width as usize) + (x as usize) };
        let v00 = self.alpha[idx(x0, y0)];
        let v10 = self.alpha[idx(x1, y0)];
        let v01 = self.alpha[idx(x0, y1)];
        let v11 = self.alpha[idx(x1, y1)];

        let top = v00 + (v10 - v00) * tx;
        let bottom = v01 + (v11 - v01) * tx;
        (top + (bottom - top) * ty).clamp(0.0, 1.0)
    }
}

/// Complete cross-app brush dynamics, shape, taper, scatter, color jitter, and paper grain
/// matching Photoshop (`.abr`), Clip Studio Paint (`.sut`), and Procreate (`.brush`).
#[derive(Debug, Clone, PartialEq)]
pub struct BrushDynamics {
    /// Original file format of this preset.
    pub source_format: BrushSourceFormat,
    /// Tip rotation angle in degrees (`-180.0..=180.0`).
    pub angle_deg: f32,
    /// Align tip rotation dynamically to stroke tangent (Azimuth / Direction of line).
    pub follow_direction: bool,
    /// Tip roundness ratio in `0.02..=1.0`.
    pub roundness: f32,
    /// Minimum roundness when roundness jitter is active (`0.02..=1.0`).
    pub min_roundness: f32,
    /// Flip tip along local X axis.
    pub flip_x: bool,
    /// Flip tip along local Y axis.
    pub flip_y: bool,
    /// Randomly flip tip along X per dab.
    pub flip_x_jitter: bool,
    /// Randomly flip tip along Y per dab.
    pub flip_y_jitter: bool,
    /// Anti-aliased soft tip sampling enabled.
    pub anti_alias: bool,
    /// Stroke cursor stabilization / Procreate StreamLine (`0.0..=1.0`).
    pub stabilization: f32,
    /// Smoothing algorithm (`MovingAverage` or `PulledString`).
    pub smoothing_mode: SmoothingMode,
    /// Start-of-stroke taper length ratio (`0.0..=1.0`).
    pub taper_start: f32,
    /// End-of-stroke taper length ratio (`0.0..=1.0`).
    pub taper_end: f32,
    /// Minimum size multiplier during taper (`0.0..=1.0`).
    pub taper_size: f32,
    /// Minimum opacity multiplier during taper (`0.0..=1.0`).
    pub taper_opacity: f32,
    /// Perpendicular scatter distance normalized relative to radius (`0.0..=2.0`).
    pub scatter: f32,
    /// Scatter along both parallel and perpendicular stroke axes.
    pub scatter_both_axes: bool,
    /// Number of dabs stamped per spacing step (`1..=8`, Photoshop/CSP Count).
    pub count: u32,
    /// Random variation of dab count (`0.0..=1.0`).
    pub count_jitter: f32,
    /// Size randomness jitter ratio (`0.0..=1.0`).
    pub size_jitter: f32,
    /// Opacity randomness jitter ratio (`0.0..=1.0`).
    pub opacity_jitter: f32,
    /// Flow randomness jitter ratio (`0.0..=1.0`).
    pub flow_jitter: f32,
    /// Random rotation angle jitter spread in degrees (`0.0..=360.0`).
    pub angle_jitter_deg: f32,
    /// Random roundness jitter ratio (`0.0..=1.0`).
    pub roundness_jitter: f32,
    /// Random hue shift range (`0.0..=1.0`).
    pub hue_jitter: f32,
    /// Random saturation jitter (`0.0..=1.0`).
    pub saturation_jitter: f32,
    /// Random brightness jitter (`0.0..=1.0`).
    pub brightness_jitter: f32,
    /// Random blend between Primary and Secondary color per dab (`0.0..=1.0`, Foreground/Background jitter).
    pub secondary_color_mix: f32,
    /// Paper/grain texture strength / depth (`0.0..=1.0`).
    pub grain_depth: f32,
    /// Grain tile scale (`0.2..=4.0`).
    pub grain_scale: f32,
    /// Grain texture contrast (`0.2..=3.0`).
    pub grain_contrast: f32,
    /// `true` = Procreate "Moving" / rolling tip grain; `false` = stationary canvas paper texture.
    pub grain_moving: bool,
    /// Invert grain texture luminance values.
    pub grain_invert: bool,
    /// Watercolor edge pooling / Photoshop "Wet Edges" halo (`0.0..=1.0`).
    pub wet_edges: f32,
    /// Per-channel editable stylus pressure curves (size, opacity, flow, pickup).
    pub pressure_curves: BrushPressureCurves,
    /// Stylus tilt altitude and azimuth modulation settings.
    pub tilt: BrushTiltSettings,
}

impl BrushDynamics {
    /// Default dynamics baseline for a clean imported preset.
    #[must_use]
    pub fn for_format(source_format: BrushSourceFormat) -> Self {
        Self {
            source_format,
            angle_deg: 0.0,
            follow_direction: false,
            roundness: 1.0,
            min_roundness: 0.25,
            flip_x: false,
            flip_y: false,
            flip_x_jitter: false,
            flip_y_jitter: false,
            anti_alias: true,
            stabilization: 0.0,
            smoothing_mode: SmoothingMode::MovingAverage,
            taper_start: 0.0,
            taper_end: 0.0,
            taper_size: 0.2,
            taper_opacity: 0.5,
            scatter: 0.0,
            scatter_both_axes: false,
            count: 1,
            count_jitter: 0.0,
            size_jitter: 0.0,
            opacity_jitter: 0.0,
            flow_jitter: 0.0,
            angle_jitter_deg: 0.0,
            roundness_jitter: 0.0,
            hue_jitter: 0.0,
            saturation_jitter: 0.0,
            brightness_jitter: 0.0,
            secondary_color_mix: 0.0,
            grain_depth: 0.0,
            grain_scale: 1.0,
            grain_contrast: 1.0,
            grain_moving: false,
            grain_invert: false,
            wet_edges: 0.0,
            pressure_curves: BrushPressureCurves::default(),
            tilt: BrushTiltSettings::default(),
        }
    }
}

/// Single brush preset converted from `.abr`, `.sut`, `.brush`, or `.brushset` into engine parameters + masks.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedBrush {
    /// Human-readable brush name.
    pub name: String,
    /// Optional internal asset UUID.
    pub uuid: Option<String>,
    /// Mapped wet-paint engine brush parameters ready for `StrokeEngine`.
    pub params: BrushPresetParams,
    /// Extended shape, stabilization, taper, scatter, color jitter, and paper grain attributes.
    pub dynamics: BrushDynamics,
    /// Optional grayscale tip alpha mask (`None` implies procedural round/oval dab).
    pub tip: Option<TipBitmap>,
    /// Optional seamless paper/grain texture mask.
    pub texture: Option<TipBitmap>,
}

impl ImportedBrush {
    /// Replaces the custom brush tip mask; `None` restores the procedural
    /// round/oval dab falloff.
    pub fn set_custom_tip(&mut self, mask: Option<TipBitmap>) {
        self.tip = mask;
    }

    /// Replaces the custom paper/grain texture mask; `None` restores the
    /// procedural cold-press paper grain.
    pub fn set_custom_grain(&mut self, mask: Option<TipBitmap>) {
        self.texture = mask;
    }
}

/// Collection of imported brush presets decoded from one brush file.
#[derive(Debug, Clone, PartialEq)]
pub struct BrushPack {
    /// Pack or file name supplied by caller or container metadata.
    pub name: String,
    /// Original file format.
    pub format: BrushSourceFormat,
    /// Major container version.
    pub format_version: u16,
    /// Imported brush presets in archive order.
    pub brushes: Vec<ImportedBrush>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes a 2x2 PNG whose left column is opaque white and right column
    /// fully transparent, exercising the alpha-coverage extraction path.
    fn alpha_test_png() -> Vec<u8> {
        let mut rgba = vec![0u8; 2 * 2 * 4];
        rgba[0..4].copy_from_slice(&[255, 255, 255, 255]);
        rgba[8..12].copy_from_slice(&[255, 255, 255, 255]);
        let img = image::RgbaImage::from_raw(2, 2, rgba).unwrap();
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    }

    #[test]
    fn from_rgba_bytes_uses_alpha_channel_when_transparent() {
        // Left column opaque white (alpha 255), right column transparent.
        let rgba = [
            255u8, 255, 255, 255, 0, 0, 0, 0, // row 0
            128, 128, 128, 128, 0, 0, 0, 0, // row 1
        ];
        let mask = TipBitmap::from_rgba_bytes(2, 2, &rgba).unwrap();
        assert_eq!((mask.width, mask.height), (2, 2));
        assert_eq!(mask.alpha, vec![1.0, 0.0, 128.0 / 255.0, 0.0]);
    }

    #[test]
    fn from_rgba_bytes_uses_luminance_when_fully_opaque() {
        // No transparent pixels anywhere -> Rec. 709 luminance path.
        let white = [255u8, 255, 255, 255];
        let black = [0u8, 0, 0, 255];
        let rgba = [white, black].concat();
        let mask = TipBitmap::from_rgba_bytes(1, 2, &rgba).unwrap();
        assert!((mask.alpha[0] - 1.0).abs() < 1e-6);
        assert!(mask.alpha[1].abs() < 1e-6);
    }

    #[test]
    fn from_rgba_bytes_rejects_invalid_dimensions_and_lengths() {
        assert!(matches!(
            TipBitmap::from_rgba_bytes(0, 4, &[]),
            Err(BrushIoError::ImageDecode(_))
        ));
        assert!(matches!(
            TipBitmap::from_rgba_bytes(4, 0, &[]),
            Err(BrushIoError::ImageDecode(_))
        ));
        // 2x2 needs 16 bytes; 15 and 17 must both be rejected.
        assert!(TipBitmap::from_rgba_bytes(2, 2, &[0u8; 15]).is_err());
        assert!(TipBitmap::from_rgba_bytes(2, 2, &[0u8; 17]).is_err());
        // Oversized inputs must error cleanly (never panic), whether they are
        // simply too long for the buffer or overflow the pixel-count math.
        assert!(TipBitmap::from_rgba_bytes(u32::MAX, 2, &[]).is_err());
        assert!(matches!(
            TipBitmap::from_rgba_bytes(u32::MAX, u32::MAX, &[]),
            Err(BrushIoError::Overflow(_))
        ));
    }

    #[test]
    fn from_image_bytes_round_trips_encoded_png() {
        let png = alpha_test_png();
        let mask = TipBitmap::from_image_bytes(&png).unwrap();
        assert_eq!((mask.width, mask.height), (2, 2));
        assert!((mask.alpha[0] - 1.0).abs() < 1e-6);
        assert!(mask.alpha[1].abs() < 1e-6);
        assert!((mask.alpha[2] - 1.0).abs() < 1e-6);
        assert!(mask.alpha[3].abs() < 1e-6);
    }

    #[test]
    fn from_image_bytes_rejects_corrupt_headers() {
        assert!(TipBitmap::from_image_bytes(&[]).is_err());
        assert!(TipBitmap::from_image_bytes(b"not an image at all").is_err());
        // Truncated PNG magic + garbage must error, never panic.
        let mut truncated = alpha_test_png();
        truncated.truncate(truncated.len() / 2);
        assert!(TipBitmap::from_image_bytes(&truncated).is_err());
    }

    #[test]
    fn unified_preset_custom_tip_and_grain_setters() {
        let tip = TipBitmap::new(2, 2, vec![1.0, 0.5, 0.5, 0.0]).unwrap();
        let grain = TipBitmap::new(2, 2, vec![0.0, 1.0, 1.0, 0.0]).unwrap();
        let mut preset = ImportedBrush {
            name: "Test".to_string(),
            uuid: None,
            params: BrushPresetParams::default(),
            dynamics: BrushDynamics::for_format(BrushSourceFormat::Abr),
            tip: None,
            texture: None,
        };
        assert!(preset.tip.is_none() && preset.texture.is_none());
        preset.set_custom_tip(Some(tip.clone()));
        preset.set_custom_grain(Some(grain.clone()));
        assert_eq!(preset.tip.as_ref(), Some(&tip));
        assert_eq!(preset.texture.as_ref(), Some(&grain));
        // Resetting back to procedural defaults clears both masks.
        preset.set_custom_tip(None);
        preset.set_custom_grain(None);
        assert!(preset.tip.is_none() && preset.texture.is_none());
    }
}
