//! PureRef-style infinite reference board model and portable `.sloppanel` codec.
//!
//! Stores multiple positioned/scalable images and editable sticky-note text items
//! on a pan/zoom 2D canvas, serializing images as embedded PNG blobs inside a
//! compact binary `.sloppanel` archive.

use std::path::Path;

use anim_timeline::encode_rgba8_png;
use paint_pigment::LinearRgba;
use thiserror::Error;

/// Binary magic header for `.sloppanel` v1 board archives.
pub const SLOPPANEL_MAGIC: &[u8; 8] = b"SLOPPNL\x01";

const MAX_BOARD_ITEMS: usize = 4_096;
const MAX_IMAGE_DIM: u32 = 8_192;
const MAX_STRING_BYTES: usize = 1_048_576;
const MAX_PNG_BYTES: usize = 64 * 1024 * 1024;
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 10.0;
const MIN_SCALE: f32 = 0.05;
const MAX_SCALE: f32 = 8.0;
const MIN_FONT_SIZE: f32 = 8.0;
const MAX_FONT_SIZE: f32 = 72.0;

/// Errors returned while encoding, decoding, saving, or loading `.sloppanel` files.
#[derive(Debug, Error)]
pub enum RefPanelError {
    #[error("invalid .sloppanel header")]
    InvalidHeader,
    #[error("corrupt .sloppanel data: {0}")]
    CorruptData(&'static str),
    #[error("failed to encode reference image as PNG: {0}")]
    ImageEncode(String),
    #[error("failed to decode reference image PNG: {0}")]
    ImageDecode(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// A single image placed on a [`ReferenceBoard`].
#[derive(Debug, Clone)]
pub struct ReferenceImageItem {
    pub id: u64,
    pub name: String,
    pub pos: [f32; 2],
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub flip_h: bool,
    pub grayscale: bool,
    pub srgb_rgba: Vec<u8>,
    pub linear_pixels: Vec<[f32; 4]>,
}

impl ReferenceImageItem {
    /// On-board world size in logical points (`width * scale`, `height * scale`).
    #[must_use]
    pub fn display_size(&self) -> [f32; 2] {
        let s = sanitize_finite(self.scale, 1.0).clamp(MIN_SCALE, MAX_SCALE);
        [
            (self.width.max(1) as f32) * s,
            (self.height.max(1) as f32) * s,
        ]
    }
}

/// An editable sticky-note text card placed on a [`ReferenceBoard`].
#[derive(Debug, Clone)]
pub struct ReferenceTextItem {
    pub id: u64,
    pub text: String,
    pub pos: [f32; 2],
    pub font_size: f32,
    pub color_srgba: [u8; 4],
    pub bg_srgba: [u8; 4],
}

/// Any item stored on a [`ReferenceBoard`].
#[derive(Debug, Clone)]
pub enum ReferenceBoardItem {
    Image(ReferenceImageItem),
    Text(ReferenceTextItem),
}

impl ReferenceBoardItem {
    #[must_use]
    pub fn id(&self) -> u64 {
        match self {
            Self::Image(img) => img.id,
            Self::Text(txt) => txt.id,
        }
    }

    #[must_use]
    pub fn pos(&self) -> [f32; 2] {
        match self {
            Self::Image(img) => img.pos,
            Self::Text(txt) => txt.pos,
        }
    }

    pub fn pos_mut(&mut self) -> &mut [f32; 2] {
        match self {
            Self::Image(img) => &mut img.pos,
            Self::Text(txt) => &mut txt.pos,
        }
    }
}

/// PureRef-style infinite zoomable/pannable reference board.
#[derive(Debug, Clone)]
pub struct ReferenceBoard {
    pub pan: [f32; 2],
    pub zoom: f32,
    pub items: Vec<ReferenceBoardItem>,
    pub selected: Option<u64>,
    pub next_id: u64,
    /// Monotonic counter bumped whenever images are added/replaced/loaded so GPU textures refresh cleanly.
    pub version: u64,
    pub board_name: String,
}

impl Default for ReferenceBoard {
    fn default() -> Self {
        Self {
            pan: [0.0, 0.0],
            zoom: 1.0,
            items: Vec::new(),
            selected: None,
            next_id: 1,
            version: 1,
            board_name: String::new(),
        }
    }
}

impl ReferenceBoard {
    #[must_use]
    pub fn world_to_screen(&self, origin: [f32; 2], world: [f32; 2]) -> [f32; 2] {
        let z = sanitize_finite(self.zoom, 1.0).clamp(MIN_ZOOM, MAX_ZOOM);
        [
            origin[0] + self.pan[0] + world[0] * z,
            origin[1] + self.pan[1] + world[1] * z,
        ]
    }

    #[must_use]
    pub fn screen_to_world(&self, origin: [f32; 2], screen: [f32; 2]) -> [f32; 2] {
        let z = sanitize_finite(self.zoom, 1.0).clamp(MIN_ZOOM, MAX_ZOOM);
        [
            (screen[0] - origin[0] - self.pan[0]) / z,
            (screen[1] - origin[1] - self.pan[1]) / z,
        ]
    }

    /// Zooms the board around `pivot_screen` so the world point under the cursor stays fixed.
    pub fn zoom_around(&mut self, origin: [f32; 2], pivot_screen: [f32; 2], factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let world = self.screen_to_world(origin, pivot_screen);
        let next_zoom = (sanitize_finite(self.zoom, 1.0) * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.zoom = next_zoom;
        self.pan = [
            pivot_screen[0] - origin[0] - world[0] * next_zoom,
            pivot_screen[1] - origin[1] - world[1] * next_zoom,
        ];
    }

    /// Fits all items centered inside `viewport_size` with comfortable padding.
    pub fn fit_all(&mut self, viewport_size: [f32; 2]) {
        if self.items.is_empty() {
            self.pan = [0.0, 0.0];
            self.zoom = 1.0;
            return;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for item in &self.items {
            let [x, y] = item.pos();
            let [w, h] = match item {
                ReferenceBoardItem::Image(img) => img.display_size(),
                ReferenceBoardItem::Text(txt) => estimated_text_world_size(txt),
            };
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + w);
            max_y = max_y.max(y + h);
        }
        let bw = (max_x - min_x).max(1.0);
        let bh = (max_y - min_y).max(1.0);
        let vw = viewport_size[0].max(32.0);
        let vh = viewport_size[1].max(32.0);
        let pad = 24.0;
        let zx = ((vw - pad * 2.0).max(16.0)) / bw;
        let zy = ((vh - pad * 2.0).max(16.0)) / bh;
        let zoom = zx.min(zy).clamp(MIN_ZOOM, MAX_ZOOM);
        let cx = (min_x + max_x) * 0.5;
        let cy = (min_y + max_y) * 0.5;
        self.zoom = zoom;
        self.pan = [vw * 0.5 - cx * zoom, vh * 0.5 - cy * zoom];
    }

    /// Appends an image item to the board, auto-scaling oversized images to ~240pt wide.
    pub fn add_image(
        &mut self,
        name: String,
        width: u32,
        height: u32,
        srgb_rgba: Vec<u8>,
        linear_pixels: Vec<[f32; 4]>,
        pos: Option<[f32; 2]>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let auto_scale = if width > 0 {
            (240.0 / width as f32).clamp(MIN_SCALE, 1.0)
        } else {
            1.0
        };
        let cascade = ((self.items.len() % 8) as f32) * 20.0;
        let final_pos = pos.unwrap_or([16.0 + cascade, 16.0 + cascade]);
        self.items
            .push(ReferenceBoardItem::Image(ReferenceImageItem {
                id,
                name,
                pos: final_pos,
                width,
                height,
                scale: auto_scale,
                flip_h: false,
                grayscale: false,
                srgb_rgba,
                linear_pixels,
            }));
        self.selected = Some(id);
        self.version = self.version.saturating_add(1);
        id
    }

    /// Appends an editable sticky-note text item to the board.
    pub fn add_text(&mut self, text: String, pos: [f32; 2]) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.items.push(ReferenceBoardItem::Text(ReferenceTextItem {
            id,
            text,
            pos,
            font_size: 16.0,
            color_srgba: [24, 24, 30, 255],
            bg_srgba: [252, 232, 131, 240],
        }));
        self.selected = Some(id);
        id
    }

    /// Moves item `id` to the end of `items` (drawn on top).
    pub fn bring_to_front(&mut self, id: u64) -> bool {
        if let Some(pos) = self.items.iter().position(|it| it.id() == id) {
            let item = self.items.remove(pos);
            self.items.push(item);
            true
        } else {
            false
        }
    }

    /// Removes item `id` from the board, returning `true` if found.
    pub fn remove_item(&mut self, id: u64) -> bool {
        if let Some(pos) = self.items.iter().position(|it| it.id() == id) {
            self.items.remove(pos);
            if self.selected == Some(id) {
                self.selected = self.items.last().map(ReferenceBoardItem::id);
            }
            self.version = self.version.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Downscales any image whose width or height exceeds `max_dim`, preserving
    /// aspect ratio and approximate on-board `display_size()`. Returns the number
    /// of resized images.
    pub fn downscale_images_to_max_dim(&mut self, max_dim: u32) -> usize {
        let cap = max_dim.max(1);
        let mut resized_count = 0usize;
        for item in &mut self.items {
            let ReferenceBoardItem::Image(img) = item else {
                continue;
            };
            if img.width <= cap && img.height <= cap {
                continue;
            }
            let Some(src_buf) = image::RgbaImage::from_raw(
                img.width,
                img.height,
                std::mem::take(&mut img.srgb_rgba),
            ) else {
                continue;
            };
            let ratio = (cap as f32 / img.width.max(img.height) as f32).min(1.0);
            let new_w = ((img.width as f32 * ratio).round() as u32).clamp(1, cap);
            let new_h = ((img.height as f32 * ratio).round() as u32).clamp(1, cap);
            let dst_buf = image::imageops::resize(
                &src_buf,
                new_w,
                new_h,
                image::imageops::FilterType::Triangle,
            );
            let old_w = img.width.max(1) as f32;
            img.width = new_w;
            img.height = new_h;
            img.scale = sanitize_finite(img.scale * (old_w / new_w as f32), 1.0)
                .clamp(MIN_SCALE, MAX_SCALE);
            let raw = dst_buf.into_raw();
            img.linear_pixels = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|px| {
                    let c = LinearRgba::from_srgb_u8(px[0], px[1], px[2], px[3]);
                    [c.r, c.g, c.b, c.a]
                })
                .collect();
            img.srgb_rgba = raw;
            resized_count += 1;
        }
        if resized_count > 0 {
            self.version = self.version.saturating_add(1);
        }
        resized_count
    }

    /// Clears all items and resets camera framing.
    pub fn clear(&mut self) {
        self.items.clear();
        self.selected = None;
        self.pan = [0.0, 0.0];
        self.zoom = 1.0;
        self.board_name.clear();
        self.version = self.version.saturating_add(1);
    }

    #[must_use]
    pub fn find_item(&self, id: u64) -> Option<&ReferenceBoardItem> {
        self.items.iter().find(|it| it.id() == id)
    }

    pub fn find_item_mut(&mut self, id: u64) -> Option<&mut ReferenceBoardItem> {
        self.items.iter_mut().find(|it| it.id() == id)
    }

    /// Returns the currently selected image, or the topmost image on the board.
    #[must_use]
    pub fn selected_or_top_image(&self) -> Option<&ReferenceImageItem> {
        if let Some(sel) = self.selected
            && let Some(ReferenceBoardItem::Image(img)) = self.find_item(sel)
        {
            return Some(img);
        }
        self.items.iter().rev().find_map(|it| match it {
            ReferenceBoardItem::Image(img) => Some(img),
            ReferenceBoardItem::Text(_) => None,
        })
    }
}

/// Estimates the world-space bounding box of a sticky-note text card.
#[must_use]
pub fn estimated_text_world_size(txt: &ReferenceTextItem) -> [f32; 2] {
    let fs = sanitize_finite(txt.font_size, 16.0).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
    let max_line_chars = txt
        .text
        .lines()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(1)
        .max(1);
    let line_count = txt.text.lines().count().max(1);
    let w = (max_line_chars as f32 * fs * 0.6 + 20.0).clamp(80.0, 420.0);
    let h = (line_count as f32 * fs * 1.32 + 16.0).max(fs * 1.8 + 16.0);
    [w, h]
}

fn sanitize_finite(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

/// Encodes a [`ReferenceBoard`] into portable `.sloppanel` binary bytes.
pub fn encode_sloppanel(board: &ReferenceBoard) -> Result<Vec<u8>, RefPanelError> {
    if board.items.len() > MAX_BOARD_ITEMS {
        return Err(RefPanelError::CorruptData("too many board items"));
    }
    let mut out = Vec::new();
    out.extend_from_slice(SLOPPANEL_MAGIC);
    out.extend_from_slice(&sanitize_finite(board.pan[0], 0.0).to_le_bytes());
    out.extend_from_slice(&sanitize_finite(board.pan[1], 0.0).to_le_bytes());
    out.extend_from_slice(
        &sanitize_finite(board.zoom, 1.0)
            .clamp(MIN_ZOOM, MAX_ZOOM)
            .to_le_bytes(),
    );
    let count = u32::try_from(board.items.len())
        .map_err(|_| RefPanelError::CorruptData("item count overflow"))?;
    out.extend_from_slice(&count.to_le_bytes());

    for item in &board.items {
        match item {
            ReferenceBoardItem::Image(img) => {
                out.push(0u8);
                write_str(&mut out, &img.name)?;
                out.extend_from_slice(&sanitize_finite(img.pos[0], 0.0).to_le_bytes());
                out.extend_from_slice(&sanitize_finite(img.pos[1], 0.0).to_le_bytes());
                out.extend_from_slice(
                    &sanitize_finite(img.scale, 1.0)
                        .clamp(MIN_SCALE, MAX_SCALE)
                        .to_le_bytes(),
                );
                let flags = u8::from(img.flip_h) | (u8::from(img.grayscale) << 1);
                out.push(flags);
                out.extend_from_slice(&img.width.to_le_bytes());
                out.extend_from_slice(&img.height.to_le_bytes());
                let png = encode_rgba8_png(img.width, img.height, &img.srgb_rgba)
                    .map_err(|e| RefPanelError::ImageEncode(e.to_string()))?;
                let png_len = u32::try_from(png.len())
                    .map_err(|_| RefPanelError::CorruptData("PNG byte length overflow"))?;
                out.extend_from_slice(&png_len.to_le_bytes());
                out.extend_from_slice(&png);
            }
            ReferenceBoardItem::Text(txt) => {
                out.push(1u8);
                write_str(&mut out, &txt.text)?;
                out.extend_from_slice(&sanitize_finite(txt.pos[0], 0.0).to_le_bytes());
                out.extend_from_slice(&sanitize_finite(txt.pos[1], 0.0).to_le_bytes());
                out.extend_from_slice(
                    &sanitize_finite(txt.font_size, 16.0)
                        .clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
                        .to_le_bytes(),
                );
                out.extend_from_slice(&txt.color_srgba);
                out.extend_from_slice(&txt.bg_srgba);
            }
        }
    }
    Ok(out)
}

/// Decodes `.sloppanel` binary bytes back into a [`ReferenceBoard`].
pub fn decode_sloppanel(bytes: &[u8]) -> Result<ReferenceBoard, RefPanelError> {
    if !bytes.starts_with(SLOPPANEL_MAGIC) {
        return Err(RefPanelError::InvalidHeader);
    }
    let mut cur = Reader {
        data: bytes,
        pos: SLOPPANEL_MAGIC.len(),
    };
    let pan_x = sanitize_finite(cur.read_f32()?, 0.0);
    let pan_y = sanitize_finite(cur.read_f32()?, 0.0);
    let zoom = sanitize_finite(cur.read_f32()?, 1.0).clamp(MIN_ZOOM, MAX_ZOOM);
    let count = cur.read_u32()? as usize;
    if count > MAX_BOARD_ITEMS {
        return Err(RefPanelError::CorruptData("item count exceeds limit"));
    }

    let mut board = ReferenceBoard {
        pan: [pan_x, pan_y],
        zoom,
        items: Vec::with_capacity(count),
        selected: None,
        next_id: 1,
        version: 1,
        board_name: String::new(),
    };

    for _ in 0..count {
        let tag = cur.read_u8()?;
        let id = board.next_id;
        board.next_id = board.next_id.saturating_add(1);
        match tag {
            0 => {
                let name = cur.read_str()?;
                let px = sanitize_finite(cur.read_f32()?, 0.0);
                let py = sanitize_finite(cur.read_f32()?, 0.0);
                let scale = sanitize_finite(cur.read_f32()?, 1.0).clamp(MIN_SCALE, MAX_SCALE);
                let flags = cur.read_u8()?;
                let flip_h = (flags & 1) != 0;
                let grayscale = (flags & 2) != 0;
                let width = cur.read_u32()?;
                let height = cur.read_u32()?;
                if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
                    return Err(RefPanelError::CorruptData("invalid image dimensions"));
                }
                let png_len = cur.read_u32()? as usize;
                if png_len == 0 || png_len > MAX_PNG_BYTES {
                    return Err(RefPanelError::CorruptData("invalid PNG payload length"));
                }
                let png_bytes = cur.read_exact(png_len)?;
                let dyn_img =
                    image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
                        .map_err(|e| RefPanelError::ImageDecode(e.to_string()))?;
                let rgba = dyn_img.to_rgba8();
                let (dw, dh) = rgba.dimensions();
                if dw != width || dh != height {
                    return Err(RefPanelError::CorruptData(
                        "decoded PNG dimensions do not match header",
                    ));
                }
                let srgb_rgba = rgba.into_raw();
                let linear_pixels = srgb_rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|px| {
                        let c = LinearRgba::from_srgb_u8(px[0], px[1], px[2], px[3]);
                        [c.r, c.g, c.b, c.a]
                    })
                    .collect();
                board
                    .items
                    .push(ReferenceBoardItem::Image(ReferenceImageItem {
                        id,
                        name,
                        pos: [px, py],
                        width,
                        height,
                        scale,
                        flip_h,
                        grayscale,
                        srgb_rgba,
                        linear_pixels,
                    }));
            }
            1 => {
                let text = cur.read_str()?;
                let px = sanitize_finite(cur.read_f32()?, 0.0);
                let py = sanitize_finite(cur.read_f32()?, 0.0);
                let font_size =
                    sanitize_finite(cur.read_f32()?, 16.0).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
                let c_slice = cur.read_exact(4)?;
                let b_slice = cur.read_exact(4)?;
                board
                    .items
                    .push(ReferenceBoardItem::Text(ReferenceTextItem {
                        id,
                        text,
                        pos: [px, py],
                        font_size,
                        color_srgba: [c_slice[0], c_slice[1], c_slice[2], c_slice[3]],
                        bg_srgba: [b_slice[0], b_slice[1], b_slice[2], b_slice[3]],
                    }));
            }
            _ => return Err(RefPanelError::CorruptData("unknown board item tag")),
        }
    }
    board.selected = board.items.last().map(ReferenceBoardItem::id);
    Ok(board)
}

/// Saves `board` to `path` as a `.sloppanel` file, creating parent directories if needed.
pub fn save_sloppanel(path: &Path, board: &ReferenceBoard) -> Result<(), RefPanelError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = encode_sloppanel(board)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Loads a [`ReferenceBoard`] from a `.sloppanel` file at `path`.
pub fn load_sloppanel(path: &Path) -> Result<ReferenceBoard, RefPanelError> {
    let bytes = std::fs::read(path)?;
    let mut board = decode_sloppanel(&bytes)?;
    if let Some(name) = path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
    {
        board.board_name = name.to_string();
    }
    Ok(board)
}

fn write_str(out: &mut Vec<u8>, s: &str) -> Result<(), RefPanelError> {
    if s.len() > MAX_STRING_BYTES {
        return Err(RefPanelError::CorruptData("string exceeds limit"));
    }
    let len = u32::try_from(s.len()).map_err(|_| RefPanelError::CorruptData("string overflow"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], RefPanelError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(RefPanelError::CorruptData("cursor overflow"))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or(RefPanelError::CorruptData("unexpected EOF"))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, RefPanelError> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32, RefPanelError> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f32(&mut self) -> Result<f32, RefPanelError> {
        let b = self.read_exact(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_str(&mut self) -> Result<String, RefPanelError> {
        let len = self.read_u32()? as usize;
        if len > MAX_STRING_BYTES {
            return Err(RefPanelError::CorruptData("string exceeds limit"));
        }
        let b = self.read_exact(len)?;
        String::from_utf8(b.to_vec()).map_err(|_| RefPanelError::CorruptData("invalid UTF-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_board() -> ReferenceBoard {
        let mut board = ReferenceBoard {
            pan: [42.5, -18.25],
            zoom: 1.75,
            ..ReferenceBoard::default()
        };
        let srgb = vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
        ];
        let linear = srgb
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| {
                let c = LinearRgba::from_srgb_u8(px[0], px[1], px[2], px[3]);
                [c.r, c.g, c.b, c.a]
            })
            .collect();
        let img_id = board.add_image(
            "Swatch.png".to_string(),
            2,
            2,
            srgb,
            linear,
            Some([10.0, 20.0]),
        );
        if let Some(ReferenceBoardItem::Image(img)) = board.find_item_mut(img_id) {
            img.scale = 2.5;
            img.flip_h = true;
            img.grayscale = true;
        }
        let txt_id = board.add_text("Check shadow shape".to_string(), [100.0, 50.0]);
        if let Some(ReferenceBoardItem::Text(txt)) = board.find_item_mut(txt_id) {
            txt.font_size = 22.0;
            txt.color_srgba = [10, 12, 16, 255];
            txt.bg_srgba = [180, 240, 255, 230];
        }
        board
    }

    #[test]
    fn sloppanel_round_trips_images_text_camera_and_flags() {
        let board = sample_board();
        let bytes = encode_sloppanel(&board).unwrap();
        assert!(bytes.starts_with(SLOPPANEL_MAGIC));

        let decoded = decode_sloppanel(&bytes).unwrap();
        assert_eq!(decoded.pan, board.pan);
        assert!((decoded.zoom - board.zoom).abs() < 1e-5);
        assert_eq!(decoded.items.len(), 2);

        match &decoded.items[0] {
            ReferenceBoardItem::Image(img) => {
                assert_eq!(img.name, "Swatch.png");
                assert_eq!(img.pos, [10.0, 20.0]);
                assert_eq!((img.width, img.height), (2, 2));
                assert!((img.scale - 2.5).abs() < 1e-5);
                assert!(img.flip_h);
                assert!(img.grayscale);
                assert_eq!(img.srgb_rgba.len(), 16);
                assert_eq!(img.linear_pixels.len(), 4);
                assert_eq!(&img.srgb_rgba[0..4], &[255, 0, 0, 255]);
            }
            _ => panic!("expected image item"),
        }
        match &decoded.items[1] {
            ReferenceBoardItem::Text(txt) => {
                assert_eq!(txt.text, "Check shadow shape");
                assert_eq!(txt.pos, [100.0, 50.0]);
                assert!((txt.font_size - 22.0).abs() < 1e-5);
                assert_eq!(txt.color_srgba, [10, 12, 16, 255]);
                assert_eq!(txt.bg_srgba, [180, 240, 255, 230]);
            }
            _ => panic!("expected text item"),
        }
    }

    #[test]
    fn sloppanel_truncation_and_bad_magic_return_errors() {
        let bytes = encode_sloppanel(&sample_board()).unwrap();
        for cut in 0..bytes.len() {
            assert!(
                decode_sloppanel(&bytes[..cut]).is_err(),
                "expected error for truncation at {cut}"
            );
        }
        let mut bad = bytes.clone();
        bad[0] ^= 0xFF;
        assert!(decode_sloppanel(&bad).is_err());
    }

    #[test]
    fn zoom_around_fit_all_bring_to_front_and_remove_work() {
        let mut board = sample_board();
        let origin = [100.0, 80.0];
        let pivot = [250.0, 190.0];
        let before = board.screen_to_world(origin, pivot);
        board.zoom_around(origin, pivot, 2.0);
        let after = board.screen_to_world(origin, pivot);
        assert!((before[0] - after[0]).abs() < 1e-3);
        assert!((before[1] - after[1]).abs() < 1e-3);

        let first_id = board.items[0].id();
        assert!(board.bring_to_front(first_id));
        assert_eq!(board.items.last().unwrap().id(), first_id);

        board.fit_all([400.0, 300.0]);
        assert!((MIN_ZOOM..=MAX_ZOOM).contains(&board.zoom));

        assert!(board.remove_item(first_id));
        assert_eq!(board.items.len(), 1);
    }

    #[test]
    fn downscale_images_to_max_dim_clamps_and_preserves_display_size() {
        let mut board = ReferenceBoard::default();
        let w = 600u32;
        let h = 300u32;
        let srgb = vec![180u8; (w * h * 4) as usize];
        let linear = vec![[0.5, 0.5, 0.5, 1.0]; (w * h) as usize];
        let id = board.add_image("Big".to_string(), w, h, srgb, linear, Some([0.0, 0.0]));
        let before_size = match board.find_item(id).unwrap() {
            ReferenceBoardItem::Image(img) => img.display_size(),
            ReferenceBoardItem::Text(_) => panic!("expected image"),
        };
        let before_ver = board.version;

        let count = board.downscale_images_to_max_dim(256);
        assert_eq!(count, 1);
        assert!(board.version > before_ver);
        let ReferenceBoardItem::Image(img) = board.find_item(id).unwrap() else {
            panic!("expected image");
        };
        assert_eq!(img.width, 256);
        assert_eq!(img.height, 128);
        assert_eq!(img.srgb_rgba.len(), 256 * 128 * 4);
        assert_eq!(img.linear_pixels.len(), 256 * 128);
        let after_size = img.display_size();
        assert!((before_size[0] - after_size[0]).abs() < 2.0);
        assert!((before_size[1] - after_size[1]).abs() < 2.0);
    }
}
