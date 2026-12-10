//! Pure-Rust animated GIF89a encoder with adaptive 256-color median-cut palette
//! quantization and standard LZW compression.

use std::collections::HashMap;

use crate::timeline::AnimError;

/// Encodes `frames_rgba8` (`width x height`) as a looping GIF89a animation with `delay_cs`
/// hundredths-of-a-second per frame. Delays below 2cs are clamped to 2 — the GIF
/// decoder minimum — which caps playback at 50 fps.
pub fn encode_animated_gif(
    frames_rgba8: &[Vec<u8>],
    width: u32,
    height: u32,
    delay_cs: u16,
) -> Result<Vec<u8>, AnimError> {
    if frames_rgba8.is_empty() {
        return Err(AnimError::InvalidConfig(
            "no frames provided for GIF export",
        ));
    }
    let w_u16 =
        u16::try_from(width.max(1)).map_err(|_| AnimError::Overflow("GIF width > 65535"))?;
    let h_u16 =
        u16::try_from(height.max(1)).map_err(|_| AnimError::Overflow("GIF height > 65535"))?;
    let expected = (width as usize) * (height as usize) * 4;
    for f in frames_rgba8 {
        if f.len() != expected {
            return Err(AnimError::InvalidConfig(
                "frame buffer size mismatch for GIF export",
            ));
        }
    }

    let (palette, lut) = build_median_cut_palette_and_lut(frames_rgba8);
    let mut out = Vec::with_capacity(frames_rgba8.len() * (expected / 8).max(1024));

    // Header + Logical Screen Descriptor (Global Color Table 256 entries -> packed 0xF7).
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&w_u16.to_le_bytes());
    out.extend_from_slice(&h_u16.to_le_bytes());
    out.push(0xF7);
    out.push(0); // background color index
    out.push(0); // pixel aspect ratio

    for rgb in &palette {
        out.extend_from_slice(rgb);
    }

    // NETSCAPE2.0 application extension for infinite looping.
    out.extend_from_slice(&[
        0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0', 0x03,
        0x01, 0x00, 0x00, 0x00,
    ]);

    let delay = delay_cs.max(2);
    for frame in frames_rgba8 {
        // Graphic Control Extension (disposal=1, delay_cs).
        out.push(0x21);
        out.push(0xF9);
        out.push(0x04);
        out.push(0x04);
        out.extend_from_slice(&delay.to_le_bytes());
        out.push(0x00);
        out.push(0x00);

        // Image Descriptor (full screen).
        out.push(0x2C);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&w_u16.to_le_bytes());
        out.extend_from_slice(&h_u16.to_le_bytes());
        out.push(0x00);

        let indices: Vec<u8> = frame
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| {
                let key = ((usize::from(px[0] >> 3)) << 10)
                    | ((usize::from(px[1] >> 3)) << 5)
                    | usize::from(px[2] >> 3);
                lut[key]
            })
            .collect();

        out.push(8); // LZW minimum code size for 256-entry table
        let compressed = lzw_encode_8bit(&indices);
        for chunk in compressed.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0x00); // Block terminator
    }

    out.push(0x3B); // GIF Trailer
    Ok(out)
}

fn build_median_cut_palette_and_lut(frames: &[Vec<u8>]) -> (Vec<[u8; 3]>, Vec<u8>) {
    // Histogram sampled into 5-bit RGB space (32x32x32) for fast adaptive median-cut.
    let mut hist = vec![0u32; 32 * 32 * 32];
    for frame in frames {
        let step = (frame.len() / (4 * 4096)).max(1);
        let mut idx = 0usize;
        let n_px = frame.len() / 4;
        while idx < n_px {
            let b = idx * 4;
            let k = ((usize::from(frame[b] >> 3)) << 10)
                | ((usize::from(frame[b + 1] >> 3)) << 5)
                | usize::from(frame[b + 2] >> 3);
            hist[k] = hist[k].saturating_add(1);
            idx += step;
        }
    }

    let mut bins: Vec<([u8; 3], u32)> = hist
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c > 0)
        .map(|(k, &c)| {
            let r = (((k >> 10) & 31) * 8 + 4).min(255) as u8;
            let g = (((k >> 5) & 31) * 8 + 4).min(255) as u8;
            let b = ((k & 31) * 8 + 4).min(255) as u8;
            ([r, g, b], c)
        })
        .collect();

    if bins.is_empty() {
        bins.push(([0, 0, 0], 1));
    }

    let mut boxes: Vec<Vec<([u8; 3], u32)>> = vec![bins];
    while boxes.len() < 256 {
        let split_idx = boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.len() > 1)
            .max_by_key(|(_, b)| {
                let (mut r0, mut r1, mut g0, mut g1, mut b0, mut b1) =
                    (255u8, 0u8, 255u8, 0u8, 255u8, 0u8);
                for &(c, _) in *b {
                    r0 = r0.min(c[0]);
                    r1 = r1.max(c[0]);
                    g0 = g0.min(c[1]);
                    g1 = g1.max(c[1]);
                    b0 = b0.min(c[2]);
                    b1 = b1.max(c[2]);
                }
                u32::from(r1.saturating_sub(r0))
                    .max(u32::from(g1.saturating_sub(g0)))
                    .max(u32::from(b1.saturating_sub(b0)))
            })
            .map(|(i, _)| i);
        let Some(idx) = split_idx else {
            break;
        };
        let mut bx = boxes.swap_remove(idx);
        let (mut r0, mut r1, mut g0, mut g1, mut b0, mut b1) = (255u8, 0u8, 255u8, 0u8, 255u8, 0u8);
        for &(c, _) in &bx {
            r0 = r0.min(c[0]);
            r1 = r1.max(c[0]);
            g0 = g0.min(c[1]);
            g1 = g1.max(c[1]);
            b0 = b0.min(c[2]);
            b1 = b1.max(c[2]);
        }
        let dr = r1 - r0;
        let dg = g1 - g0;
        let db = b1 - b0;
        let chan = if dr >= dg && dr >= db {
            0
        } else if dg >= db {
            1
        } else {
            2
        };
        bx.sort_by_key(|a| a.0[chan]);
        let mid = bx.len() / 2;
        let right = bx.split_off(mid);
        boxes.push(bx);
        boxes.push(right);
    }

    let mut palette = Vec::with_capacity(256);
    for bx in boxes.into_iter().take(256) {
        let (mut sr, mut sg, mut sb, mut tot) = (0u64, 0u64, 0u64, 0u64);
        for (c, w) in bx {
            sr += u64::from(c[0]) * u64::from(w);
            sg += u64::from(c[1]) * u64::from(w);
            sb += u64::from(c[2]) * u64::from(w);
            tot += u64::from(w);
        }
        let d = tot.max(1);
        palette.push([(sr / d) as u8, (sg / d) as u8, (sb / d) as u8]);
    }
    while palette.len() < 256 {
        palette.push([0, 0, 0]);
    }

    // Precompute exact nearest-color index in 32x32x32 LUT for O(1) mapping.
    let mut lut = vec![0u8; 32 * 32 * 32];
    for r5 in 0..32usize {
        let rc = (r5 * 8 + 4) as i32;
        for g5 in 0..32usize {
            let gc = (g5 * 8 + 4) as i32;
            for b5 in 0..32usize {
                let bc = (b5 * 8 + 4) as i32;
                let mut best_i = 0u8;
                let mut best_d = i32::MAX;
                for (pi, p) in palette.iter().enumerate() {
                    let dr = rc - i32::from(p[0]);
                    let dg = gc - i32::from(p[1]);
                    let db = bc - i32::from(p[2]);
                    let d = dr * dr + dg * dg + db * db;
                    if d < best_d {
                        best_d = d;
                        best_i = pi as u8;
                    }
                }
                lut[(r5 << 10) | (g5 << 5) | b5] = best_i;
            }
        }
    }
    (palette, lut)
}

fn lzw_encode_8bit(indices: &[u8]) -> Vec<u8> {
    const CLEAR: u16 = 256;
    const EOI: u16 = 257;

    let mut out = Vec::with_capacity(indices.len() / 2 + 16);
    let mut bit_buf: u32 = 0;
    let mut bit_cnt: u8 = 0;

    let write_bits =
        |out: &mut Vec<u8>, bit_buf: &mut u32, bit_cnt: &mut u8, code: u16, width: u8| {
            *bit_buf |= u32::from(code) << *bit_cnt;
            *bit_cnt += width;
            while *bit_cnt >= 8 {
                out.push((*bit_buf & 0xFF) as u8);
                *bit_buf >>= 8;
                *bit_cnt -= 8;
            }
        };

    let mut code_size: u8 = 9;
    let mut next_code: u16 = 258;
    let mut dict: HashMap<(u16, u8), u16> = HashMap::with_capacity(4096);

    write_bits(&mut out, &mut bit_buf, &mut bit_cnt, CLEAR, code_size);
    if let Some(&first) = indices.first() {
        let mut prefix = u16::from(first);
        for &k in &indices[1..] {
            if let Some(&existing) = dict.get(&(prefix, k)) {
                prefix = existing;
            } else {
                write_bits(&mut out, &mut bit_buf, &mut bit_cnt, prefix, code_size);
                if next_code < 4096 {
                    dict.insert((prefix, k), next_code);
                    next_code += 1;
                    if next_code > (1u16 << code_size) && code_size < 12 {
                        code_size += 1;
                    }
                } else {
                    write_bits(&mut out, &mut bit_buf, &mut bit_cnt, CLEAR, code_size);
                    dict.clear();
                    code_size = 9;
                    next_code = 258;
                }
                prefix = u16::from(k);
            }
        }
        write_bits(&mut out, &mut bit_buf, &mut bit_cnt, prefix, code_size);
    }
    write_bits(&mut out, &mut bit_buf, &mut bit_cnt, EOI, code_size);
    if bit_cnt > 0 {
        out.push((bit_buf & 0xFF) as u8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animated_gif_header_loop_and_multi_frame_lzw_encode_cleanly() {
        let f1 = [220u8, 40, 40, 255].repeat(16 * 16);
        let f2 = [40u8, 220, 80, 255].repeat(16 * 16);
        let bytes = encode_animated_gif(&[f1, f2], 16, 16, 6).unwrap();
        assert!(bytes.starts_with(b"GIF89a"));
        assert!(bytes.windows(11).any(|w| w == b"NETSCAPE2.0"));
        assert_eq!(*bytes.last().unwrap(), 0x3B);
    }
}
