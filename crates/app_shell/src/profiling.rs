//! Lightweight CPU/GPU frame timer and VRAM/tile memory profiler.

use std::collections::VecDeque;

const HISTORY_CAP: usize = 60;

/// Rolling snapshot displayed inside the Profiler HUD.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ProfilerSnapshot {
    pub fps: f32,
    pub frame_ms: f32,
    pub avg_frame_ms: f32,
    pub p95_frame_ms: f32,
    pub peak_frame_ms: f32,
    pub ui_ms: f32,
    pub compose_ms: f32,
    pub dab_ms: f32,
    pub gpu_tile_count: usize,
    pub gpu_evicted_tiles: u64,
    pub approx_vram_mb: f32,
    pub undo_steps: usize,
    pub undo_bytes_mb: f32,
    pub history_ms: Vec<f32>,
}

/// Zero-allocation sliding window profiler tracking per-phase durations over 60 frames.
#[derive(Debug, Default, Clone)]
pub struct FrameProfiler {
    history_ms: VecDeque<f32>,
    last_frame_ms: f32,
    last_ui_ms: f32,
    last_compose_ms: f32,
    last_dab_ms: f32,
    gpu_tile_count: usize,
    gpu_evicted_tiles: u64,
    gpu_vram_bytes: u64,
    undo_steps: usize,
    undo_bytes: usize,
}

impl FrameProfiler {
    /// Accumulates dab dispatch duration within the current frame.
    pub fn add_dab_ms(&mut self, ms: f32) {
        self.last_dab_ms += ms.max(0.0);
    }

    /// Accumulates multi-layer tile recomposition duration within the current frame.
    pub fn add_compose_ms(&mut self, ms: f32) {
        self.last_compose_ms += ms.max(0.0);
    }

    /// Commits metrics at the end of a rendered frame and resets per-frame accumulators.
    pub fn commit_frame(&mut self, frame_ms: f32, ui_ms: f32, gpu_tile_count: usize) {
        let vram_bytes = (gpu_tile_count as u64) * 2 * 1024 * 1024;
        self.commit_frame_with_mem(frame_ms, ui_ms, gpu_tile_count, vram_bytes, 0, 0, 0);
    }

    /// Commits frame durations alongside exact GPU VRAM, tile evictions, and CPU undo memory.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_frame_with_mem(
        &mut self,
        frame_ms: f32,
        ui_ms: f32,
        gpu_tile_count: usize,
        gpu_vram_bytes: u64,
        gpu_evicted_tiles: u64,
        undo_steps: usize,
        undo_bytes: usize,
    ) {
        self.last_frame_ms = frame_ms.max(0.01);
        self.last_ui_ms = ui_ms.max(0.0);
        self.gpu_tile_count = gpu_tile_count;
        self.gpu_vram_bytes = gpu_vram_bytes;
        self.gpu_evicted_tiles = gpu_evicted_tiles;
        self.undo_steps = undo_steps;
        self.undo_bytes = undo_bytes;
        if self.history_ms.len() >= HISTORY_CAP {
            self.history_ms.pop_front();
        }
        self.history_ms.push_back(self.last_frame_ms);
    }

    /// Clears transient per-frame accumulators (`dab_ms`, `compose_ms`) at start of next frame.
    pub fn begin_frame(&mut self) {
        self.last_dab_ms = 0.0;
        self.last_compose_ms = 0.0;
    }

    /// Builds a read-only [`ProfilerSnapshot`] for UI rendering or diagnostics.
    #[must_use]
    pub fn snapshot(&self) -> ProfilerSnapshot {
        let len = self.history_ms.len().max(1) as f32;
        let sum: f32 = self.history_ms.iter().sum();
        let avg = sum / len;
        let peak = self.history_ms.iter().copied().fold(0.0f32, f32::max);
        let p95_frame_ms = if self.history_ms.is_empty() {
            0.0
        } else {
            let mut sorted: Vec<f32> = self.history_ms.iter().copied().collect();
            sorted.sort_by(f32::total_cmp);
            let idx = ((sorted.len() as f32 * 0.95).ceil() as usize)
                .saturating_sub(1)
                .min(sorted.len() - 1);
            sorted[idx]
        };
        let fps = if avg > 0.05 { 1000.0 / avg } else { 0.0 };
        let approx_vram_mb = (self.gpu_vram_bytes as f32) / (1024.0 * 1024.0);
        let undo_bytes_mb = (self.undo_bytes as f32) / (1024.0 * 1024.0);
        ProfilerSnapshot {
            fps,
            frame_ms: self.last_frame_ms,
            avg_frame_ms: avg,
            p95_frame_ms,
            peak_frame_ms: peak,
            ui_ms: self.last_ui_ms,
            compose_ms: self.last_compose_ms,
            dab_ms: self.last_dab_ms,
            gpu_tile_count: self.gpu_tile_count,
            gpu_evicted_tiles: self.gpu_evicted_tiles,
            approx_vram_mb,
            undo_steps: self.undo_steps,
            undo_bytes_mb,
            history_ms: self.history_ms.iter().copied().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiler_computes_rolling_fps_peak_and_vram() {
        let mut prof = FrameProfiler::default();
        prof.begin_frame();
        prof.add_dab_ms(1.5);
        prof.add_compose_ms(2.5);
        prof.commit_frame(8.0, 1.0, 12);
        prof.begin_frame();
        prof.commit_frame(12.0, 1.2, 16);

        let snap = prof.snapshot();
        assert!((snap.avg_frame_ms - 10.0).abs() < 1e-4);
        assert!((snap.peak_frame_ms - 12.0).abs() < 1e-4);
        assert!((snap.p95_frame_ms - 12.0).abs() < 1e-4);
        assert!((snap.fps - 100.0).abs() < 0.5);
        assert_eq!(snap.gpu_tile_count, 16);
        assert!((snap.approx_vram_mb - 32.0).abs() < 1e-4);
    }

    #[test]
    fn profiler_tracks_p95_evictions_and_undo_memory() {
        let mut prof = FrameProfiler::default();
        for i in 1..=20 {
            prof.begin_frame();
            prof.commit_frame_with_mem(
                i as f32,
                0.5,
                10,
                24 * 1024 * 1024,
                7,
                14,
                64 * 1024 * 1024,
            );
        }
        let snap = prof.snapshot();
        assert!((snap.p95_frame_ms - 19.0).abs() < 1e-4);
        assert_eq!(snap.gpu_evicted_tiles, 7);
        assert_eq!(snap.undo_steps, 14);
        assert!((snap.approx_vram_mb - 24.0).abs() < 1e-4);
        assert!((snap.undo_bytes_mb - 64.0).abs() < 1e-4);
    }
}
