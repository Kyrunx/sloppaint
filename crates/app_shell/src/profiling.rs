//! Lightweight CPU/GPU frame timer and VRAM/tile memory profiler.

use std::collections::VecDeque;

const HISTORY_CAP: usize = 60;

/// Rolling snapshot displayed inside the Profiler HUD.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ProfilerSnapshot {
    pub fps: f32,
    pub frame_ms: f32,
    pub avg_frame_ms: f32,
    pub peak_frame_ms: f32,
    pub ui_ms: f32,
    pub compose_ms: f32,
    pub dab_ms: f32,
    pub gpu_tile_count: usize,
    pub approx_vram_mb: f32,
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
        self.last_frame_ms = frame_ms.max(0.01);
        self.last_ui_ms = ui_ms.max(0.0);
        self.gpu_tile_count = gpu_tile_count;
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
        let fps = if avg > 0.05 { 1000.0 / avg } else { 0.0 };
        // Each 256x256 GPU tile uses pixel (1 MB) + medium (1 MB) RGBA32F buffers = 2.0 MB.
        let approx_vram_mb = (self.gpu_tile_count as f32) * 2.0;
        ProfilerSnapshot {
            fps,
            frame_ms: self.last_frame_ms,
            avg_frame_ms: avg,
            peak_frame_ms: peak,
            ui_ms: self.last_ui_ms,
            compose_ms: self.last_compose_ms,
            dab_ms: self.last_dab_ms,
            gpu_tile_count: self.gpu_tile_count,
            approx_vram_mb,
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
        assert!((snap.fps - 100.0).abs() < 0.5);
        assert_eq!(snap.gpu_tile_count, 16);
        assert!((snap.approx_vram_mb - 32.0).abs() < 1e-4);
    }
}
