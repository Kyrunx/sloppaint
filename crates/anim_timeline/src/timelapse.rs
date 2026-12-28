//! Bounded-memory timelapse recorder with pure-Rust MP4 and animated GIF export.

use std::io::{Read, Write};
use std::path::Path;

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use layer_psd::Document;
use paint_core::CanvasBackground;
use paint_pigment::linear_to_srgb;

use crate::binio::write_file_ensuring_parent;
use crate::error::AnimError;
use crate::gif::encode_animated_gif;
use crate::mp4::export_mp4_from_frames;

/// Runtime configuration for [`TimelapseRecorder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelapseConfig {
    pub enabled: bool,
    pub max_dim: u32,
    pub fps: u32,
    pub max_frames: usize,
}

impl Default for TimelapseConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_dim: 720,
            fps: 12,
            max_frames: 600,
        }
    }
}

/// Captures deduplicated, deflate-compressed snapshots of a painting session in RAM.
#[derive(Debug, Clone, Default)]
pub struct TimelapseRecorder {
    pub config: TimelapseConfig,
    width: u32,
    height: u32,
    compressed_frames: Vec<Vec<u8>>,
    last_hash: Option<u64>,
}

impl TimelapseRecorder {
    #[must_use]
    pub fn new(config: TimelapseConfig) -> Self {
        Self {
            config,
            width: 0,
            height: 0,
            compressed_frames: Vec::new(),
            last_hash: None,
        }
    }

    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.compressed_frames.len()
    }

    #[must_use]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.compressed_frames.iter().map(Vec::len).sum()
    }

    pub fn clear(&mut self) {
        self.width = 0;
        self.height = 0;
        self.compressed_frames.clear();
        self.last_hash = None;
    }

    /// Captures the flattened document if it changed since the last recorded frame.
    /// Returns `true` when a new frame was appended.
    pub fn capture_document(&mut self, doc: &Document) -> bool {
        let max_dim = self.config.max_dim.clamp(64, 1920);
        let src_w = doc.width.max(1);
        let src_h = doc.height.max(1);
        let scale = (max_dim as f32 / src_w.max(src_h) as f32).min(1.0);
        let dst_w = (((src_w as f32 * scale).round() as u32).clamp(2, max_dim) + 1) & !1;
        let dst_h = (((src_h as f32 * scale).round() as u32).clamp(2, max_dim) + 1) & !1;

        let rgba = rasterize_document_rgba8(doc, dst_w, dst_h);
        let hash = fnv1a_64(&rgba);
        if self.width == dst_w && self.height == dst_h && self.last_hash == Some(hash) {
            return false;
        }
        if self.width != dst_w || self.height != dst_h {
            self.compressed_frames.clear();
            self.width = dst_w;
            self.height = dst_h;
        }

        let Ok(deflated) = deflate_bytes(&rgba) else {
            return false;
        };
        self.compressed_frames.push(deflated);
        self.last_hash = Some(hash);

        let limit = self.config.max_frames.max(4);
        if self.compressed_frames.len() > limit {
            self.thin_frames();
        }
        true
    }

    /// Drops odd-indexed interior frames while keeping the first and latest frames intact.
    fn thin_frames(&mut self) {
        if self.compressed_frames.len() <= 4 {
            return;
        }
        let last_idx = self.compressed_frames.len() - 1;
        let mut kept = Vec::with_capacity(self.compressed_frames.len() / 2 + 2);
        for (i, frame) in self.compressed_frames.drain(..).enumerate() {
            if i == 0 || i == last_idx || i % 2 == 0 {
                kept.push(frame);
            }
        }
        self.compressed_frames = kept;
    }

    pub fn decode_all_frames(&self) -> Result<Vec<Vec<u8>>, AnimError> {
        if self.compressed_frames.is_empty() {
            return Err(AnimError::InvalidConfig("no timelapse frames recorded"));
        }
        let expected = (self.width as usize) * (self.height as usize) * 4;
        let mut out = Vec::with_capacity(self.compressed_frames.len());
        for deflated in &self.compressed_frames {
            out.push(inflate_bytes(deflated, expected)?);
        }
        Ok(out)
    }

    pub fn export_mp4(&self, path: &Path) -> Result<(), AnimError> {
        if self.compressed_frames.is_empty() {
            return Err(AnimError::InvalidConfig("no timelapse frames recorded"));
        }
        let expected = (self.width as usize) * (self.height as usize) * 4;
        let frames = self
            .compressed_frames
            .iter()
            .map(|deflated| inflate_bytes(deflated, expected));
        export_mp4_from_frames(frames, self.width, self.height, self.config.fps, path)
    }

    pub fn export_gif(&self, path: &Path) -> Result<(), AnimError> {
        let frames = self.decode_all_frames()?;
        let fps = self.config.fps.clamp(1, 50);
        let delay_cs = (100 / fps).max(2) as u16;
        let bytes = encode_animated_gif(&frames, self.width, self.height, delay_cs)?;
        write_file_ensuring_parent(path, &bytes)
    }
}

fn rasterize_document_rgba8(doc: &Document, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let src_w = doc.width.max(1);
    let src_h = doc.height.max(1);
    let composed = doc.flatten_rgba();
    let bg_solid = match doc.background {
        CanvasBackground::SolidColor { tint } => Some([tint[0], tint[1], tint[2]]),
        _ => None,
    };

    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    for y in 0..dst_h {
        let sy0 = ((y * src_h) / dst_h).min(src_h - 1);
        let sy1 = (((y + 1) * src_h) / dst_h).clamp(sy0 + 1, src_h);
        for x in 0..dst_w {
            let sx0 = ((x * src_w) / dst_w).min(src_w - 1);
            let sx1 = (((x + 1) * src_w) / dst_w).clamp(sx0 + 1, src_w);
            let step_y = ((sy1 - sy0) / 3).max(1);
            let step_x = ((sx1 - sx0) / 3).max(1);
            let mut acc = [0.0f32; 4];
            let mut n = 0.0f32;
            let mut sy = sy0;
            while sy < sy1 {
                let mut sx = sx0;
                while sx < sx1 {
                    let px = composed[(sy * src_w + sx) as usize];
                    acc[0] += px[0] * px[3];
                    acc[1] += px[1] * px[3];
                    acc[2] += px[2] * px[3];
                    acc[3] += px[3];
                    n += 1.0;
                    sx += step_x;
                }
                sy += step_y;
            }
            let inv_n = 1.0 / n.max(1.0);
            let a = (acc[3] * inv_n).clamp(0.0, 1.0);
            let bg = bg_solid.unwrap_or_else(|| {
                let checker = ((x / 16) + (y / 16)) % 2 == 0;
                if checker {
                    [0.92, 0.91, 0.89]
                } else {
                    [0.84, 0.83, 0.81]
                }
            });
            let out_lin = [
                (acc[0] * inv_n + bg[0] * (1.0 - a)).clamp(0.0, 1.0),
                (acc[1] * inv_n + bg[1] * (1.0 - a)).clamp(0.0, 1.0),
                (acc[2] * inv_n + bg[2] * (1.0 - a)).clamp(0.0, 1.0),
            ];
            let idx = ((y * dst_w + x) * 4) as usize;
            out[idx] = (linear_to_srgb(out_lin[0]) * 255.0).round() as u8;
            out[idx + 1] = (linear_to_srgb(out_lin[1]) * 255.0).round() as u8;
            out[idx + 2] = (linear_to_srgb(out_lin[2]) * 255.0).round() as u8;
            out[idx + 3] = 255;
        }
    }
    out
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3u64);
    }
    hash
}

fn deflate_bytes(raw: &[u8]) -> Result<Vec<u8>, AnimError> {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(raw)
        .map_err(|_| AnimError::InvalidConfig("timelapse deflate write failed"))?;
    enc.finish()
        .map_err(|_| AnimError::InvalidConfig("timelapse deflate finish failed"))
}

fn inflate_bytes(deflated: &[u8], expected_len: usize) -> Result<Vec<u8>, AnimError> {
    let mut dec = DeflateDecoder::new(deflated).take(expected_len as u64 + 1);
    let mut out = Vec::with_capacity(expected_len);
    dec.read_to_end(&mut out)
        .map_err(|_| AnimError::CorruptData {
            section: "timelapse frame",
            reason: "deflate inflate failed",
        })?;
    if out.len() != expected_len {
        return Err(AnimError::CorruptData {
            section: "timelapse frame",
            reason: "inflated frame size mismatch",
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use layer_psd::LayerKind;

    #[test]
    fn captures_dedups_thins_and_exports_mp4_and_gif() {
        let mut rec = TimelapseRecorder::new(TimelapseConfig {
            enabled: true,
            max_dim: 96,
            fps: 10,
            max_frames: 6,
        });
        let mut doc = Document::new(96, 72).unwrap();
        assert!(rec.capture_document(&doc));
        assert_eq!(rec.frame_count(), 1);
        // Duplicate unchanged state must be skipped.
        assert!(!rec.capture_document(&doc));
        assert_eq!(rec.frame_count(), 1);

        let active = doc.active_layer;
        for step in 0..8i32 {
            if let Some(LayerKind::Raster(grid)) = doc.find_layer_mut(active).map(|l| &mut l.kind) {
                for y in 0..16 {
                    for x in (step * 8)..(step * 8 + 8) {
                        grid.set_pixel(x, y, [0.9, 0.2 + step as f32 * 0.08, 0.1, 1.0]);
                    }
                }
            }
            assert!(rec.capture_document(&doc));
        }
        assert!(rec.frame_count() <= 6);
        assert!(rec.frame_count() >= 3);

        let dir = std::env::temp_dir().join(format!("sloppaint_tl_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mp4_path = dir.join("out.mp4");
        let gif_path = dir.join("out.gif");
        rec.export_mp4(&mp4_path).unwrap();
        rec.export_gif(&gif_path).unwrap();

        let mp4_bytes = std::fs::read(&mp4_path).unwrap();
        assert!(mp4_bytes.windows(4).any(|s| s == b"ftyp"));
        assert!(mp4_bytes.windows(4).any(|s| s == b"moov"));
        assert!(mp4_bytes.windows(4).any(|s| s == b"mdat"));

        let gif_bytes = std::fs::read(&gif_path).unwrap();
        assert!(gif_bytes.starts_with(b"GIF89a"));
        assert_eq!(gif_bytes.last().copied(), Some(0x3B));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
