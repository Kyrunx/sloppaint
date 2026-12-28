//! Pure-Rust H.264 Baseline (`avc1`/`avcC`) in faststart ISO BMFF (`.mp4`) encoder.
//!
//! Uses lossless studio-range YUV420p `I_PCM` macroblocks for IDR keyframes and
//! changed macroblocks, and `P_Skip` runs for unchanged macroblocks in P-slices.
//! Zero external codec dependencies; produces broadly playable standard `.mp4` files.
//!
//! # Tradeoffs
//! Because macroblocks are stored as uncompressed `I_PCM` rather than DCT/CAVLC
//! residuals, exported files are substantially larger than DCT-compressed H.264.
//! For smaller social-media uploads or strict hardware decoders, re-encode with:
//! `ffmpeg -i in.mp4 -c:v libx264 -pix_fmt yuv420p out.mp4`.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::AnimError;

const IDR_INTERVAL: u32 = 120;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Removes a temporary file on drop unless it has already been deleted.
struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn sibling_for(target: &Path) -> PathBuf {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("timelapse");
        let tmp_name = format!(".{file_name}.{pid}.{seq}.mdat.tmp");
        match target.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
            _ => std::env::temp_dir().join(tmp_name),
        }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Encodes `frames_rgba8` (`width x height`, sRGB RGBA8) as a faststart H.264 Baseline `.mp4`.
pub fn encode_mp4_h264(
    frames_rgba8: &[Vec<u8>],
    width: u32,
    height: u32,
    fps: u32,
) -> Result<Vec<u8>, AnimError> {
    if frames_rgba8.is_empty() {
        return Err(AnimError::InvalidConfig(
            "no frames provided for MP4 export",
        ));
    }
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return Err(AnimError::InvalidConfig(
            "MP4 dimensions must be in 1..=4096",
        ));
    }
    let expected = (width as usize) * (height as usize) * 4;
    for frame in frames_rgba8 {
        if frame.len() != expected {
            return Err(AnimError::InvalidConfig(
                "frame buffer size mismatch for MP4 export",
            ));
        }
    }

    let fps = fps.clamp(1, 60);
    // H.264 4:2:0 requires even displayed dimensions; macroblocks are 16x16.
    let enc_w = (width + 1) & !1;
    let enc_h = (height + 1) & !1;
    let mb_w = enc_w.div_ceil(16);
    let mb_h = enc_h.div_ceil(16);
    let padded_w = mb_w * 16;
    let padded_h = mb_h * 16;

    let sps_rbsp = build_sps_rbsp(mb_w, mb_h, enc_w, enc_h);
    let pps_rbsp = build_pps_rbsp();
    let sps_nal = make_nal(0x67, &sps_rbsp);
    let pps_nal = make_nal(0x68, &pps_rbsp);

    let mut mdat_payload = Vec::with_capacity(frames_rgba8.len() * 1024);
    let mut sample_sizes = Vec::with_capacity(frames_rgba8.len());
    let mut sync_samples = Vec::new();
    let mut prev_mbs: Option<Vec<[u8; 384]>> = None;
    let mut idr_pic_id: u32 = 0;

    for (idx, frame_rgba) in frames_rgba8.iter().enumerate() {
        let cur_mbs = rgba8_to_yuv420p_mbs(frame_rgba, width, height, padded_w, padded_h);
        let is_idr = idx == 0 || (idx as u32).is_multiple_of(IDR_INTERVAL);
        let frame_num = (idx as u32) % IDR_INTERVAL;

        let slice_nal = if is_idr {
            let nal = encode_idr_i_slice(&cur_mbs, idr_pic_id);
            idr_pic_id = idr_pic_id.wrapping_add(1) & 0xFFFF;
            sync_samples.push((idx + 1) as u32);
            nal
        } else {
            let prev = prev_mbs.as_deref().unwrap_or(&cur_mbs);
            encode_p_slice(&cur_mbs, prev, frame_num)
        };

        let sample_len = 4u32
            .checked_add(
                u32::try_from(slice_nal.len())
                    .map_err(|_| AnimError::Overflow("MP4 sample exceeds 4 GiB"))?,
            )
            .ok_or(AnimError::Overflow("MP4 sample size overflow"))?;

        mdat_payload.extend_from_slice(&(slice_nal.len() as u32).to_be_bytes());
        mdat_payload.extend_from_slice(&slice_nal);
        sample_sizes.push(sample_len);
        prev_mbs = Some(cur_mbs);
    }

    let ftyp = build_ftyp();
    let timescale = fps * 100;
    let sample_delta = 100u32;
    let total_duration = (frames_rgba8.len() as u64) * (sample_delta as u64);

    // Build moov once with placeholder chunk offset to measure its exact size.
    let moov_placeholder = build_moov(
        enc_w,
        enc_h,
        timescale,
        total_duration,
        sample_delta,
        &sps_nal,
        &pps_nal,
        &sample_sizes,
        &sync_samples,
        0,
    );
    let mdat_data_offset = u32::try_from(ftyp.len() + moov_placeholder.len() + 8)
        .map_err(|_| AnimError::Overflow("MP4 file exceeds 4 GiB offset limit"))?;
    let moov = build_moov(
        enc_w,
        enc_h,
        timescale,
        total_duration,
        sample_delta,
        &sps_nal,
        &pps_nal,
        &sample_sizes,
        &sync_samples,
        mdat_data_offset,
    );

    let mdat_len = u32::try_from(8 + mdat_payload.len())
        .map_err(|_| AnimError::Overflow("MP4 mdat box exceeds 4 GiB"))?;

    let mut out = Vec::with_capacity(ftyp.len() + moov.len() + 8 + mdat_payload.len());
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moov);
    out.extend_from_slice(&mdat_len.to_be_bytes());
    out.extend_from_slice(b"mdat");
    out.extend_from_slice(&mdat_payload);
    Ok(out)
}

/// Streams decoded sRGB RGBA8 frames one at a time directly to disk as a faststart
/// H.264 Baseline `.mp4` (`ftyp` → `moov` → `mdat`).
///
/// Only one raw RGBA frame and at most two YUV420p macroblock buffers are kept in RAM.
/// Encoded NAL samples are written to a sibling temporary file guarded against leaks
/// on error, then copied after `ftyp` + `moov`.
pub fn export_mp4_from_frames<I, T>(
    frames: I,
    width: u32,
    height: u32,
    fps: u32,
    path: &Path,
) -> Result<(), AnimError>
where
    I: IntoIterator<Item = Result<T, AnimError>>,
    T: AsRef<[u8]>,
{
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return Err(AnimError::InvalidConfig(
            "MP4 dimensions must be in 1..=4096",
        ));
    }
    let expected = (width as usize) * (height as usize) * 4;
    let fps = fps.clamp(1, 60);
    let enc_w = (width + 1) & !1;
    let enc_h = (height + 1) & !1;
    let mb_w = enc_w.div_ceil(16);
    let mb_h = enc_h.div_ceil(16);
    let padded_w = mb_w * 16;
    let padded_h = mb_h * 16;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let tmp_guard = TempFileGuard {
        path: TempFileGuard::sibling_for(path),
    };
    let mut mdat_writer = BufWriter::new(File::create(&tmp_guard.path)?);
    let mut mdat_payload_len: u64 = 0;
    let mut sample_sizes = Vec::new();
    let mut sync_samples = Vec::new();
    let mut prev_mbs: Option<Vec<[u8; 384]>> = None;
    let mut idr_pic_id: u32 = 0;
    let mut frame_count: usize = 0;

    for frame_res in frames {
        let frame = frame_res?;
        let rgba = frame.as_ref();
        if rgba.len() != expected {
            return Err(AnimError::InvalidConfig(
                "frame buffer size mismatch for MP4 export",
            ));
        }

        let idx = frame_count;
        let cur_mbs = rgba8_to_yuv420p_mbs(rgba, width, height, padded_w, padded_h);
        let is_idr = idx == 0 || (idx as u32).is_multiple_of(IDR_INTERVAL);
        let frame_num = (idx as u32) % IDR_INTERVAL;

        let slice_nal = if is_idr {
            let nal = encode_idr_i_slice(&cur_mbs, idr_pic_id);
            idr_pic_id = idr_pic_id.wrapping_add(1) & 0xFFFF;
            sync_samples.push((idx + 1) as u32);
            nal
        } else {
            let prev = prev_mbs.as_deref().unwrap_or(&cur_mbs);
            encode_p_slice(&cur_mbs, prev, frame_num)
        };

        let sample_len = 4u32
            .checked_add(
                u32::try_from(slice_nal.len())
                    .map_err(|_| AnimError::Overflow("MP4 sample exceeds 4 GiB"))?,
            )
            .ok_or(AnimError::Overflow("MP4 sample size overflow"))?;

        mdat_writer.write_all(&(slice_nal.len() as u32).to_be_bytes())?;
        mdat_writer.write_all(&slice_nal)?;
        mdat_payload_len = mdat_payload_len
            .checked_add(u64::from(sample_len))
            .ok_or(AnimError::Overflow("MP4 mdat payload overflow"))?;
        sample_sizes.push(sample_len);
        prev_mbs = Some(cur_mbs);
        frame_count += 1;
    }

    if frame_count == 0 {
        return Err(AnimError::InvalidConfig(
            "no frames provided for MP4 export",
        ));
    }
    mdat_writer.flush()?;
    drop(mdat_writer);

    let sps_rbsp = build_sps_rbsp(mb_w, mb_h, enc_w, enc_h);
    let pps_rbsp = build_pps_rbsp();
    let sps_nal = make_nal(0x67, &sps_rbsp);
    let pps_nal = make_nal(0x68, &pps_rbsp);

    let ftyp = build_ftyp();
    let timescale = fps * 100;
    let sample_delta = 100u32;
    let total_duration = (frame_count as u64) * (sample_delta as u64);

    let moov_placeholder = build_moov(
        enc_w,
        enc_h,
        timescale,
        total_duration,
        sample_delta,
        &sps_nal,
        &pps_nal,
        &sample_sizes,
        &sync_samples,
        0,
    );
    let mdat_data_offset = u32::try_from(ftyp.len() + moov_placeholder.len() + 8)
        .map_err(|_| AnimError::Overflow("MP4 file exceeds 4 GiB offset limit"))?;
    let moov = build_moov(
        enc_w,
        enc_h,
        timescale,
        total_duration,
        sample_delta,
        &sps_nal,
        &pps_nal,
        &sample_sizes,
        &sync_samples,
        mdat_data_offset,
    );

    let mdat_len = u32::try_from(8 + mdat_payload_len)
        .map_err(|_| AnimError::Overflow("MP4 mdat box exceeds 4 GiB"))?;

    let mut out = BufWriter::new(File::create(path)?);
    out.write_all(&ftyp)?;
    out.write_all(&moov)?;
    out.write_all(&mdat_len.to_be_bytes())?;
    out.write_all(b"mdat")?;
    let mut mdat_reader = BufReader::new(File::open(&tmp_guard.path)?);
    io::copy(&mut mdat_reader, &mut out)?;
    out.flush()?;
    Ok(())
}

/// Encodes `frames_rgba8` as an H.264 `.mp4` and streams it to `path`, creating parent folders.
pub fn export_mp4_file(
    frames_rgba8: &[Vec<u8>],
    width: u32,
    height: u32,
    fps: u32,
    path: &Path,
) -> Result<(), AnimError> {
    export_mp4_from_frames(frames_rgba8.iter().map(Ok), width, height, fps, path)
}

/// Converts sRGB RGBA8 pixels into BT.601 studio-range YUV420p macroblocks (256 Y + 64 U + 64 V).
fn rgba8_to_yuv420p_mbs(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    padded_w: u32,
    padded_h: u32,
) -> Vec<[u8; 384]> {
    let mb_w = (padded_w / 16) as usize;
    let mb_h = (padded_h / 16) as usize;
    let mut mbs = vec![[0u8; 384]; mb_w * mb_h];

    let sample_rgb = |x: u32, y: u32| -> (i32, i32, i32) {
        let sx = x.min(src_w - 1) as usize;
        let sy = y.min(src_h - 1) as usize;
        let off = (sy * (src_w as usize) + sx) * 4;
        (
            i32::from(rgba[off]),
            i32::from(rgba[off + 1]),
            i32::from(rgba[off + 2]),
        )
    };

    for mby in 0..mb_h {
        for mbx in 0..mb_w {
            let mb = &mut mbs[mby * mb_w + mbx];
            let base_x = (mbx * 16) as u32;
            let base_y = (mby * 16) as u32;

            // Luma (16x16)
            for ly in 0..16u32 {
                for lx in 0..16u32 {
                    let (r, g, b) = sample_rgb(base_x + lx, base_y + ly);
                    let y_val = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
                    mb[(ly * 16 + lx) as usize] = y_val.clamp(16, 235) as u8;
                }
            }

            // Chroma (8x8 subsampled 2x2)
            for cy in 0..8u32 {
                for cx in 0..8u32 {
                    let mut r_sum = 0i32;
                    let mut g_sum = 0i32;
                    let mut b_sum = 0i32;
                    for dy in 0..2u32 {
                        for dx in 0..2u32 {
                            let (r, g, b) = sample_rgb(base_x + cx * 2 + dx, base_y + cy * 2 + dy);
                            r_sum += r;
                            g_sum += g;
                            b_sum += b;
                        }
                    }
                    let r = (r_sum + 2) >> 2;
                    let g = (g_sum + 2) >> 2;
                    let b = (b_sum + 2) >> 2;
                    let u_val = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                    let v_val = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                    let c_idx = (cy * 8 + cx) as usize;
                    mb[256 + c_idx] = u_val.clamp(16, 240) as u8;
                    mb[320 + c_idx] = v_val.clamp(16, 240) as u8;
                }
            }
        }
    }
    mbs
}

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits_in_cur: u8,
}

impl BitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
            cur: 0,
            bits_in_cur: 0,
        }
    }

    fn write_bit(&mut self, bit: u8) {
        self.cur = (self.cur << 1) | (bit & 1);
        self.bits_in_cur += 1;
        if self.bits_in_cur == 8 {
            self.bytes.push(self.cur);
            self.cur = 0;
            self.bits_in_cur = 0;
        }
    }

    fn write_bits(&mut self, val: u32, count: u8) {
        for i in (0..count).rev() {
            self.write_bit(((val >> i) & 1) as u8);
        }
    }

    fn write_ue(&mut self, val: u32) {
        let code_num = val + 1;
        let len = 32 - code_num.leading_zeros();
        let leading_zeros = len - 1;
        for _ in 0..leading_zeros {
            self.write_bit(0);
        }
        self.write_bits(code_num, len as u8);
    }

    fn write_se(&mut self, val: i32) {
        let code_num = if val <= 0 {
            (-val * 2) as u32
        } else {
            (val * 2 - 1) as u32
        };
        self.write_ue(code_num);
    }

    fn pcm_align_zero(&mut self) {
        if self.bits_in_cur != 0 {
            self.cur <<= 8 - self.bits_in_cur;
            self.bytes.push(self.cur);
            self.cur = 0;
            self.bits_in_cur = 0;
        }
    }

    fn write_bytes_aligned(&mut self, data: &[u8]) {
        self.bytes.extend_from_slice(data);
    }

    fn finish_rbsp(mut self) -> Vec<u8> {
        self.write_bit(1);
        if self.bits_in_cur != 0 {
            self.cur <<= 8 - self.bits_in_cur;
            self.bytes.push(self.cur);
        }
        self.bytes
    }
}

fn make_nal(header: u8, rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + rbsp.len() + rbsp.len() / 64);
    out.push(header);
    let mut zero_run = 0u8;
    for &b in rbsp {
        if zero_run >= 2 && b <= 0x03 {
            out.push(0x03);
            zero_run = 0;
        }
        out.push(b);
        if b == 0 {
            zero_run = zero_run.saturating_add(1);
        } else {
            zero_run = 0;
        }
    }
    out
}

fn build_sps_rbsp(mb_w: u32, mb_h: u32, enc_w: u32, enc_h: u32) -> Vec<u8> {
    let mut bw = BitWriter::new(32);
    bw.write_bits(66, 8); // profile_idc: Baseline
    bw.write_bits(0xC0, 8); // constraint_set0_flag=1, constraint_set1_flag=1
    bw.write_bits(40, 8); // level_idc: 4.0
    bw.write_ue(0); // seq_parameter_set_id
    bw.write_ue(4); // log2_max_frame_num_minus4 (8-bit frame_num)
    bw.write_ue(2); // pic_order_cnt_type = 2
    bw.write_ue(1); // max_num_ref_frames = 1
    bw.write_bit(0); // gaps_in_frame_num_value_allowed_flag
    bw.write_ue(mb_w - 1); // pic_width_in_mbs_minus1
    bw.write_ue(mb_h - 1); // pic_height_in_map_units_minus1
    bw.write_bit(1); // frame_mbs_only_flag
    bw.write_bit(1); // direct_8x8_inference_flag

    let crop_right = (mb_w * 16 - enc_w) / 2;
    let crop_bottom = (mb_h * 16 - enc_h) / 2;
    if crop_right > 0 || crop_bottom > 0 {
        bw.write_bit(1); // frame_cropping_flag
        bw.write_ue(0); // frame_crop_left_offset
        bw.write_ue(crop_right);
        bw.write_ue(0); // frame_crop_top_offset
        bw.write_ue(crop_bottom);
    } else {
        bw.write_bit(0);
    }
    bw.write_bit(0); // vui_parameters_present_flag
    bw.finish_rbsp()
}

fn build_pps_rbsp() -> Vec<u8> {
    let mut bw = BitWriter::new(16);
    bw.write_ue(0); // pic_parameter_set_id
    bw.write_ue(0); // seq_parameter_set_id
    bw.write_bit(0); // entropy_coding_mode_flag (CAVLC)
    bw.write_bit(0); // bottom_field_pic_order_in_frame_present_flag
    bw.write_ue(0); // num_slice_groups_minus1
    bw.write_ue(0); // num_ref_idx_l0_default_active_minus1
    bw.write_ue(0); // num_ref_idx_l1_default_active_minus1
    bw.write_bit(0); // weighted_pred_flag
    bw.write_bits(0, 2); // weighted_bipred_idc
    bw.write_se(0); // pic_init_qp_minus26
    bw.write_se(0); // pic_init_qs_minus26
    bw.write_se(0); // chroma_qp_index_offset
    bw.write_bit(1); // deblocking_filter_control_present_flag
    bw.write_bit(0); // constrained_intra_pred_flag
    bw.write_bit(0); // redundant_pic_cnt_present_flag
    bw.finish_rbsp()
}

fn encode_idr_i_slice(mbs: &[[u8; 384]], idr_pic_id: u32) -> Vec<u8> {
    let mut bw = BitWriter::new(mbs.len() * 388 + 16);
    bw.write_ue(0); // first_mb_in_slice
    bw.write_ue(7); // slice_type = I (all I)
    bw.write_ue(0); // pic_parameter_set_id
    bw.write_bits(0, 8); // frame_num = 0
    bw.write_ue(idr_pic_id);
    // dec_ref_pic_marking for IDR
    bw.write_bit(0); // no_output_of_prior_pics_flag
    bw.write_bit(0); // long_term_reference_flag
    bw.write_se(0); // slice_qp_delta
    bw.write_ue(1); // disable_deblocking_filter_idc = 1 (disabled)

    for mb in mbs {
        bw.write_ue(25); // I_PCM in I-slice
        bw.pcm_align_zero();
        bw.write_bytes_aligned(mb);
    }
    make_nal(0x65, &bw.finish_rbsp())
}

fn encode_p_slice(cur_mbs: &[[u8; 384]], prev_mbs: &[[u8; 384]], frame_num: u32) -> Vec<u8> {
    let mut bw = BitWriter::new(cur_mbs.len() * 32 + 16);
    bw.write_ue(0); // first_mb_in_slice
    bw.write_ue(5); // slice_type = P (all P)
    bw.write_ue(0); // pic_parameter_set_id
    bw.write_bits(frame_num & 0xFF, 8); // frame_num
    bw.write_bit(0); // num_ref_idx_active_override_flag
    bw.write_bit(0); // ref_pic_list_modification_flag_l0
    bw.write_bit(0); // adaptive_ref_pic_marking_mode_flag
    bw.write_se(0); // slice_qp_delta
    bw.write_ue(1); // disable_deblocking_filter_idc = 1 (disabled)

    let mut skip_run = 0u32;
    for (cur, prev) in cur_mbs.iter().zip(prev_mbs.iter()) {
        if cur == prev {
            skip_run += 1;
        } else {
            bw.write_ue(skip_run);
            skip_run = 0;
            bw.write_ue(30); // I_PCM in P-slice (25 + 5)
            bw.pcm_align_zero();
            bw.write_bytes_aligned(cur);
        }
    }
    if skip_run > 0 {
        bw.write_ue(skip_run);
    }
    make_nal(0x41, &bw.finish_rbsp())
}

fn make_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = (8 + payload.len()) as u32;
    let mut b = Vec::with_capacity(8 + payload.len());
    b.extend_from_slice(&total.to_be_bytes());
    b.extend_from_slice(fourcc);
    b.extend_from_slice(payload);
    b
}

fn make_full_box(fourcc: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(4 + payload.len());
    p.push(version);
    p.push(((flags >> 16) & 0xFF) as u8);
    p.push(((flags >> 8) & 0xFF) as u8);
    p.push((flags & 0xFF) as u8);
    p.extend_from_slice(payload);
    make_box(fourcc, &p)
}

fn build_ftyp() -> Vec<u8> {
    let mut p = Vec::with_capacity(24);
    p.extend_from_slice(b"isom");
    p.extend_from_slice(&0x0000_0200u32.to_be_bytes());
    p.extend_from_slice(b"isom");
    p.extend_from_slice(b"iso2");
    p.extend_from_slice(b"avc1");
    p.extend_from_slice(b"mp41");
    make_box(b"ftyp", &p)
}

const IDENTITY_MATRIX: [u8; 36] = [
    0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0x00, 0x00, 0x00,
];

#[allow(clippy::too_many_arguments)]
fn build_moov(
    enc_w: u32,
    enc_h: u32,
    timescale: u32,
    duration: u64,
    sample_delta: u32,
    sps_nal: &[u8],
    pps_nal: &[u8],
    sample_sizes: &[u32],
    sync_samples: &[u32],
    chunk_offset: u32,
) -> Vec<u8> {
    let dur32 = duration.min(u64::from(u32::MAX)) as u32;

    // mvhd (version 0)
    let mut mvhd_p = Vec::with_capacity(96);
    mvhd_p.extend_from_slice(&0u32.to_be_bytes()); // creation_time
    mvhd_p.extend_from_slice(&0u32.to_be_bytes()); // modification_time
    mvhd_p.extend_from_slice(&timescale.to_be_bytes());
    mvhd_p.extend_from_slice(&dur32.to_be_bytes());
    mvhd_p.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
    mvhd_p.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    mvhd_p.extend_from_slice(&[0u8; 10]); // reserved
    mvhd_p.extend_from_slice(&IDENTITY_MATRIX);
    mvhd_p.extend_from_slice(&[0u8; 24]); // pre_defined
    mvhd_p.extend_from_slice(&2u32.to_be_bytes()); // next_track_ID
    let mvhd = make_full_box(b"mvhd", 0, 0, &mvhd_p);

    // tkhd (version 0, flags=3 enabled+in_movie)
    let mut tkhd_p = Vec::with_capacity(80);
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // creation_time
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // modification_time
    tkhd_p.extend_from_slice(&1u32.to_be_bytes()); // track_ID
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // reserved
    tkhd_p.extend_from_slice(&dur32.to_be_bytes());
    tkhd_p.extend_from_slice(&[0u8; 8]); // reserved
    tkhd_p.extend_from_slice(&0u16.to_be_bytes()); // layer
    tkhd_p.extend_from_slice(&0u16.to_be_bytes()); // alternate_group
    tkhd_p.extend_from_slice(&0u16.to_be_bytes()); // volume
    tkhd_p.extend_from_slice(&0u16.to_be_bytes()); // reserved
    tkhd_p.extend_from_slice(&IDENTITY_MATRIX);
    tkhd_p.extend_from_slice(&(enc_w << 16).to_be_bytes()); // width 16.16
    tkhd_p.extend_from_slice(&(enc_h << 16).to_be_bytes()); // height 16.16
    let tkhd = make_full_box(b"tkhd", 0, 3, &tkhd_p);

    // mdhd (version 0)
    let mut mdhd_p = Vec::with_capacity(20);
    mdhd_p.extend_from_slice(&0u32.to_be_bytes());
    mdhd_p.extend_from_slice(&0u32.to_be_bytes());
    mdhd_p.extend_from_slice(&timescale.to_be_bytes());
    mdhd_p.extend_from_slice(&dur32.to_be_bytes());
    mdhd_p.extend_from_slice(&0x55C4u16.to_be_bytes()); // 'und'
    mdhd_p.extend_from_slice(&0u16.to_be_bytes());
    let mdhd = make_full_box(b"mdhd", 0, 0, &mdhd_p);

    // hdlr
    let mut hdlr_p = Vec::with_capacity(34);
    hdlr_p.extend_from_slice(&0u32.to_be_bytes()); // pre_defined
    hdlr_p.extend_from_slice(b"vide");
    hdlr_p.extend_from_slice(&[0u8; 12]); // reserved
    hdlr_p.extend_from_slice(b"VideoHandler\0");
    let hdlr = make_full_box(b"hdlr", 0, 0, &hdlr_p);

    // vmhd
    let vmhd = make_full_box(b"vmhd", 0, 1, &[0u8; 8]);

    // dinf / dref / url
    let url = make_full_box(b"url ", 0, 1, &[]);
    let mut dref_p = Vec::with_capacity(4 + url.len());
    dref_p.extend_from_slice(&1u32.to_be_bytes());
    dref_p.extend_from_slice(&url);
    let dref = make_full_box(b"dref", 0, 0, &dref_p);
    let dinf = make_box(b"dinf", &dref);

    // avcC
    let mut avcc_p = Vec::with_capacity(11 + sps_nal.len() + pps_nal.len());
    avcc_p.push(1); // configurationVersion
    avcc_p.push(sps_nal.get(1).copied().unwrap_or(66));
    avcc_p.push(sps_nal.get(2).copied().unwrap_or(0xC0));
    avcc_p.push(sps_nal.get(3).copied().unwrap_or(40));
    avcc_p.push(0xFF); // 4-byte NALU length prefix (3 | 0xFC)
    avcc_p.push(0xE1); // 1 SPS (1 | 0xE0)
    avcc_p.extend_from_slice(&(sps_nal.len() as u16).to_be_bytes());
    avcc_p.extend_from_slice(sps_nal);
    avcc_p.push(1); // 1 PPS
    avcc_p.extend_from_slice(&(pps_nal.len() as u16).to_be_bytes());
    avcc_p.extend_from_slice(pps_nal);
    let avcc = make_box(b"avcC", &avcc_p);

    // avc1 visual sample entry
    let mut avc1_p = Vec::with_capacity(78 + avcc.len());
    avc1_p.extend_from_slice(&[0u8; 6]); // reserved
    avc1_p.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    avc1_p.extend_from_slice(&[0u8; 16]); // pre_defined + reserved
    avc1_p.extend_from_slice(&(enc_w as u16).to_be_bytes());
    avc1_p.extend_from_slice(&(enc_h as u16).to_be_bytes());
    avc1_p.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // horiz 72 dpi
    avc1_p.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // vert 72 dpi
    avc1_p.extend_from_slice(&0u32.to_be_bytes()); // reserved
    avc1_p.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    avc1_p.extend_from_slice(&[0u8; 32]); // compressorname
    avc1_p.extend_from_slice(&0x0018u16.to_be_bytes()); // depth 24
    avc1_p.extend_from_slice(&0xFFFFu16.to_be_bytes()); // pre_defined = -1
    avc1_p.extend_from_slice(&avcc);
    let avc1 = make_box(b"avc1", &avc1_p);

    // stsd
    let mut stsd_p = Vec::with_capacity(4 + avc1.len());
    stsd_p.extend_from_slice(&1u32.to_be_bytes());
    stsd_p.extend_from_slice(&avc1);
    let stsd = make_full_box(b"stsd", 0, 0, &stsd_p);

    // stts
    let mut stts_p = Vec::with_capacity(12);
    stts_p.extend_from_slice(&1u32.to_be_bytes());
    stts_p.extend_from_slice(&(sample_sizes.len() as u32).to_be_bytes());
    stts_p.extend_from_slice(&sample_delta.to_be_bytes());
    let stts = make_full_box(b"stts", 0, 0, &stts_p);

    // stss (sync samples / IDR frames)
    let mut stss_p = Vec::with_capacity(4 + sync_samples.len() * 4);
    stss_p.extend_from_slice(&(sync_samples.len() as u32).to_be_bytes());
    for &s in sync_samples {
        stss_p.extend_from_slice(&s.to_be_bytes());
    }
    let stss = make_full_box(b"stss", 0, 0, &stss_p);

    // stsc (all samples in one chunk)
    let mut stsc_p = Vec::with_capacity(16);
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    stsc_p.extend_from_slice(&1u32.to_be_bytes()); // first_chunk
    stsc_p.extend_from_slice(&(sample_sizes.len() as u32).to_be_bytes()); // samples_per_chunk
    stsc_p.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index
    let stsc = make_full_box(b"stsc", 0, 0, &stsc_p);

    // stsz
    let mut stsz_p = Vec::with_capacity(8 + sample_sizes.len() * 4);
    stsz_p.extend_from_slice(&0u32.to_be_bytes()); // variable sample size
    stsz_p.extend_from_slice(&(sample_sizes.len() as u32).to_be_bytes());
    for &sz in sample_sizes {
        stsz_p.extend_from_slice(&sz.to_be_bytes());
    }
    let stsz = make_full_box(b"stsz", 0, 0, &stsz_p);

    // stco (single chunk offset)
    let mut stco_p = Vec::with_capacity(8);
    stco_p.extend_from_slice(&1u32.to_be_bytes());
    stco_p.extend_from_slice(&chunk_offset.to_be_bytes());
    let stco = make_full_box(b"stco", 0, 0, &stco_p);

    let mut stbl_p = Vec::new();
    for b in [&stsd, &stts, &stss, &stsc, &stsz, &stco] {
        stbl_p.extend_from_slice(b);
    }
    let stbl = make_box(b"stbl", &stbl_p);

    let mut minf_p = Vec::new();
    for b in [&vmhd, &dinf, &stbl] {
        minf_p.extend_from_slice(b);
    }
    let minf = make_box(b"minf", &minf_p);

    let mut mdia_p = Vec::new();
    for b in [&mdhd, &hdlr, &minf] {
        mdia_p.extend_from_slice(b);
    }
    let mdia = make_box(b"mdia", &mdia_p);

    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&tkhd);
    trak_p.extend_from_slice(&mdia);
    let trak = make_box(b"trak", &trak_p);

    let mut moov_p = Vec::new();
    moov_p.extend_from_slice(&mvhd);
    moov_p.extend_from_slice(&trak);
    make_box(b"moov", &moov_p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_frame(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            out.extend_from_slice(&rgba);
        }
        out
    }

    #[test]
    fn mp4_encodes_valid_faststart_structure_and_skips_static_frames() {
        let (w, h) = (100u32, 66u32); // non-multiple of 16 to exercise cropping
        let f0 = make_solid_frame(w, h, [230, 80, 60, 255]);
        let f1 = f0.clone();
        let mut f2 = f0.clone();
        for y in 8..24u32 {
            for x in 8..24u32 {
                let off = ((y * w + x) * 4) as usize;
                f2[off..off + 4].copy_from_slice(&[30, 140, 220, 255]);
            }
        }
        let bytes = encode_mp4_h264(&[f0, f1, f2], w, h, 12).unwrap();
        assert!(bytes.windows(4).any(|s| s == b"ftyp"));
        assert!(bytes.windows(4).any(|s| s == b"moov"));
        assert!(bytes.windows(4).any(|s| s == b"avc1"));
        assert!(bytes.windows(4).any(|s| s == b"avcC"));
        assert!(bytes.windows(4).any(|s| s == b"mdat"));

        // moov must appear before mdat (faststart).
        let moov_pos = bytes.windows(4).position(|s| s == b"moov").unwrap();
        let mdat_pos = bytes.windows(4).position(|s| s == b"mdat").unwrap();
        assert!(moov_pos < mdat_pos);

        // Parse mdat sample sizes: second identical frame must be tiny compared to IDR frame.
        let p0 = mdat_pos + 4;
        let s0_len = u32::from_be_bytes([bytes[p0], bytes[p0 + 1], bytes[p0 + 2], bytes[p0 + 3]]);
        let p1 = p0 + 4 + s0_len as usize;
        let s1_len = u32::from_be_bytes([bytes[p1], bytes[p1 + 1], bytes[p1 + 2], bytes[p1 + 3]]);
        assert!(
            s1_len * 5 < s0_len,
            "P_Skip frame should be >5x smaller than IDR: s0={s0_len}, s1={s1_len}"
        );
    }

    #[test]
    fn mp4_rejects_empty_and_mismatched_inputs() {
        assert!(encode_mp4_h264(&[], 64, 64, 12).is_err());
        assert!(encode_mp4_h264(&[vec![0u8; 10]], 64, 64, 12).is_err());
        assert!(encode_mp4_h264(&[vec![0u8; 4]], 0, 1, 12).is_err());
    }

    #[test]
    fn mp4_decodes_cleanly_with_ffmpeg_when_available() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let (w, h) = (100u32, 66u32);
        let f0 = make_solid_frame(w, h, [230, 80, 60, 255]);
        let f1 = f0.clone();
        let mut f2 = f0.clone();
        for y in 8..40u32 {
            for x in 12..56u32 {
                let off = ((y * w + x) * 4) as usize;
                f2[off..off + 4].copy_from_slice(&[20, 160, 240, 255]);
            }
        }
        let f3 = f2.clone();
        let bytes = encode_mp4_h264(&[f0, f1, f2, f3], w, h, 12).unwrap();
        let path = std::env::temp_dir().join(format!(
            "sloppaint_mp4_ffmpeg_check_{}.mp4",
            std::process::id()
        ));
        std::fs::write(&path, bytes).unwrap();

        let probe = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=codec_name,width,height,nb_frames",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            probe.status.success(),
            "ffprobe failed: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let probe_out = String::from_utf8_lossy(&probe.stdout);
        assert!(probe_out.contains("codec_name=h264"), "probe: {probe_out}");
        assert!(probe_out.contains("width=100"), "probe: {probe_out}");
        assert!(probe_out.contains("height=66"), "probe: {probe_out}");
        assert!(probe_out.contains("nb_frames=4"), "probe: {probe_out}");

        let decode = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&path)
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(
            decode.status.success() && decode.stderr.is_empty(),
            "ffmpeg decode error: {}",
            String::from_utf8_lossy(&decode.stderr)
        );
    }

    #[test]
    fn streaming_mp4_export_matches_in_memory_encoder_byte_for_byte_and_cleans_temp_files() {
        let (w, h) = (100u32, 66u32);
        let f0 = make_solid_frame(w, h, [230, 80, 60, 255]);
        let f1 = f0.clone();
        let mut f2 = f0.clone();
        for y in 8..24u32 {
            for x in 8..24u32 {
                let off = ((y * w + x) * 4) as usize;
                f2[off..off + 4].copy_from_slice(&[30, 140, 220, 255]);
            }
        }
        let frames = vec![f0, f1, f2];
        let expected = encode_mp4_h264(&frames, w, h, 12).unwrap();

        let dir = std::env::temp_dir().join(format!("sloppaint_mp4_stream_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("export.mp4");
        export_mp4_file(&frames, w, h, 12, &file_path).unwrap();
        let from_file = fs::read(&file_path).unwrap();
        assert_eq!(from_file, expected);

        let iter_path = dir.join("iter.mp4");
        export_mp4_from_frames(
            frames.iter().map(|f| Ok::<&[u8], AnimError>(f.as_slice())),
            w,
            h,
            12,
            &iter_path,
        )
        .unwrap();
        assert_eq!(fs::read(&iter_path).unwrap(), expected);

        // Mid-stream error must not leave any `.mdat.tmp` sibling file behind.
        let err_path = dir.join("failed.mp4");
        let err_iter = vec![
            Ok(frames[0].clone()),
            Err(AnimError::InvalidConfig("simulated read error")),
        ];
        assert!(export_mp4_from_frames(err_iter, w, h, 12, &err_path).is_err());
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".mdat.tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "expected no temp leftovers, found {leftovers:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
