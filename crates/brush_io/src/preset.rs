//! Shared data model, tip bitmaps, comprehensive brush settings (Photoshop/CSP/Procreate),
//! and typed errors for `.abr`, `.sut`, `.brush`, and `.brushset` import.

use paint_core::wet_paint::BrushPresetParams;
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
