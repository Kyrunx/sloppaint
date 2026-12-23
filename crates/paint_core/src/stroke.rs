//! Stroke geometry: centripetal Catmull-Rom interpolation with arc-length
//! even dab spacing and pure CPU dab dynamics expansion.

use std::collections::VecDeque;

use glam::Vec2;

use crate::{
    TileGrid,
    brush::{BrushPressureCurves, BrushTiltSettings},
    wet_paint::{BrushDabGpu, BrushPresetParams, BrushReservoir, StylusPoint, WetSurface},
};

/// Dense samples taken per Catmull-Rom segment before arc-length
/// resampling. Higher values give smoother spacing at a small CPU cost.
const SAMPLES_PER_SEGMENT: usize = 24;

/// Minimum knot spacing used when two control points coincide, keeping the
/// centripetal Catmull-Rom parameterization from dividing by zero.
const MIN_KNOT_STEP: f32 = 1e-4;

/// Upper bound on dabs emitted per stroke to protect memory/FPS on extreme speed sweeps.
const MAX_DABS_PER_STROKE: usize = 65_536;

/// Builds the stroke's dab geometry from stylus samples.
#[derive(Debug, Clone, Default)]
pub struct StrokeEngine {
    points: Vec<StylusPoint>,
}

impl StrokeEngine {
    /// Creates an empty engine.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a finite stylus sample to the current stroke.
    pub fn push_point(&mut self, point: StylusPoint) {
        if !point.pos.is_finite() || !point.pressure.is_finite() {
            return;
        }
        self.points.push(point);
    }

    /// Drops all samples, ready for a new stroke.
    pub fn clear(&mut self) {
        self.points.clear();
    }

    /// The raw stylus samples of the current stroke.
    #[must_use]
    pub fn points(&self) -> &[StylusPoint] {
        &self.points
    }

    /// `true` when no stylus samples have been pushed yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Evaluates the stroke into evenly spaced dabs.
    ///
    /// The point cloud is interpolated with a centripetal Catmull-Rom
    /// spline, densely sampled, then resampled at a constant arc-length
    /// spacing of `radius_px * spacing_ratio`. Each dab's radius and flow
    /// follow the preset's pressure curves; `loaded_color` is stamped onto
    /// every dab (wet-pickup color shifts are applied later, per-dab, by
    /// the renderer using [`crate::wet_paint::wet_pickup`]).
    ///
    /// An empty stroke yields no dabs; a single point yields exactly one.
    #[must_use]
    pub fn dabs(&self, params: &BrushPresetParams, loaded_color: [f32; 4]) -> Vec<BrushDabGpu> {
        let spacing = params.radius_px * params.spacing_ratio;
        let samples = self.dense_samples();
        resample_evenly(&samples, spacing)
            .into_iter()
            .map(|(pos, pressure)| {
                let pressure = pressure.clamp(0.0, 1.0);
                let radius = params.radius_px * pressure.powf(params.pressure_size_curve);
                let flow =
                    (params.flow * params.opacity * pressure.powf(params.pressure_flow_curve))
                        .clamp(0.0, 1.0);
                BrushDabGpu {
                    pos: [pos.x, pos.y],
                    radius: radius.max(0.0),
                    hardness: params.hardness.clamp(0.0, 1.0),
                    color: loaded_color,
                    flow,
                    wetness: params.wetness.clamp(0.0, 1.0),
                    impasto: flow,
                    pickup_mix: params.pickup_rate.clamp(0.0, 1.0),
                }
            })
            .collect()
    }

    /// Evaluates only the newly appended Catmull-Rom segments into evenly spaced
    /// `(position, pressure)` samples in `O(new segments)` time per move event.
    fn eval_incremental_samples(
        &self,
        spacing: f32,
        state: &mut DabExpansionState,
    ) -> Vec<(Vec2, f32)> {
        let pts = &self.points;
        if pts.is_empty() {
            return Vec::new();
        }
        let safe_spacing = if spacing.is_finite() && spacing > 0.0 {
            spacing.max(0.5)
        } else {
            0.5
        };

        let mut out = Vec::new();
        if !state.initialized_start {
            state.initialized_start = true;
            state.eval_seg_idx = 0;
            state.carry_dist_px = safe_spacing;
            out.push((pts[0].pos, pts[0].pressure));
        }

        if pts.len() < 2 {
            return out;
        }

        let target_segs = pts.len() - 1;
        while state.eval_seg_idx < target_segs
            && state.dispatched_count + out.len() < MAX_DABS_PER_STROKE
        {
            let seg = state.eval_seg_idx;
            let c0 = virtual_pos(pts, seg as isize - 1);
            let (c1, p1) = (pts[seg].pos, pts[seg].pressure);
            let (c2, p2) = (pts[seg + 1].pos, pts[seg + 1].pressure);
            let c3 = virtual_pos(pts, seg as isize + 2);

            let knots = CrKnots::new(c0, c1, c2, c3);
            let seg_len = c1.distance(c2);
            let steps = if seg_len > 256.0 {
                ((seg_len / 12.0).ceil() as usize).clamp(SAMPLES_PER_SEGMENT, 96)
            } else {
                SAMPLES_PER_SEGMENT
            };

            let mut prev_pos = c1;
            let mut prev_p = p1;
            for k in 1..=steps {
                let u = knots.t1 + (knots.t2 - knots.t1) * (k as f32 / steps as f32);
                let cur_pos = cr_point(c0, c1, c2, c3, &knots, u);
                let cur_p = p1 + (p2 - p1) * ((u - knots.t1) / (knots.t2 - knots.t1));
                let chord = (cur_pos - prev_pos).length();
                if chord > 1e-5 {
                    let mut consumed = 0.0f32;
                    let mut remaining = chord;
                    while state.carry_dist_px <= remaining
                        && state.dispatched_count + out.len() < MAX_DABS_PER_STROKE
                    {
                        consumed += state.carry_dist_px;
                        remaining -= state.carry_dist_px;
                        let t = (consumed / chord).clamp(0.0, 1.0);
                        out.push((prev_pos.lerp(cur_pos, t), prev_p + (cur_p - prev_p) * t));
                        state.carry_dist_px = safe_spacing;
                    }
                    state.carry_dist_px = (state.carry_dist_px - remaining).max(1e-4);
                }
                prev_pos = cur_pos;
                prev_p = cur_p;
            }
            state.eval_seg_idx += 1;
        }
        out
    }

    /// Densely samples the centripetal Catmull-Rom spline through the
    /// stroke points, returning `(position, pressure)` pairs.
    ///
    /// The first/last segments use reflected virtual control points so the
    /// spline still passes through every sample with a straight continuation
    /// tangent at the stroke ends. A two-point stroke degenerates to an
    /// exact straight line.
    fn dense_samples(&self) -> Vec<(Vec2, f32)> {
        let pts = &self.points;
        match pts.len() {
            0 => Vec::new(),
            1 => vec![(pts[0].pos, pts[0].pressure)],
            _ => {
                let n = pts.len();
                let mut out = Vec::with_capacity((n - 1) * (SAMPLES_PER_SEGMENT + 1));
                for seg in 0..n - 1 {
                    let c0 = virtual_pos(pts, seg as isize - 1);
                    let (c1, p1) = (pts[seg].pos, pts[seg].pressure);
                    let (c2, p2) = (pts[seg + 1].pos, pts[seg + 1].pressure);
                    let c3 = virtual_pos(pts, seg as isize + 2);

                    // Centripetal knots (alpha = 0.5).
                    let knots = CrKnots::new(c0, c1, c2, c3);
                    let seg_len = c1.distance(c2);
                    let steps = if seg_len > 256.0 {
                        ((seg_len / 12.0).ceil() as usize).clamp(SAMPLES_PER_SEGMENT, 96)
                    } else {
                        SAMPLES_PER_SEGMENT
                    };

                    for k in 0..=steps {
                        let u = knots.t1 + (knots.t2 - knots.t1) * (k as f32 / steps as f32);
                        let pos = cr_point(c0, c1, c2, c3, &knots, u);
                        let pressure = p1 + (p2 - p1) * ((u - knots.t1) / (knots.t2 - knots.t1));
                        out.push((pos, pressure));
                    }
                }
                out
            }
        }
    }
}

/// Reflected virtual control point for segment indices outside `[0, n)`.
fn virtual_pos(pts: &[StylusPoint], index: isize) -> Vec2 {
    let n = pts.len() as isize;
    if index < 0 {
        // Reflect the first segment backwards: 2*p0 - p1.
        2.0 * pts[0].pos - pts[1].pos
    } else if index >= n {
        // Reflect the last segment forwards: 2*p_{n-1} - p_{n-2}.
        2.0 * pts[n as usize - 1].pos - pts[n as usize - 2].pos
    } else {
        pts[index as usize].pos
    }
}

/// Centripetal (alpha = 0.5) knot spans for one Catmull-Rom segment, with a
/// minimum-step guard so coincident control points cannot divide by zero.
#[derive(Clone, Copy)]
struct CrKnots {
    t0: f32,
    t1: f32,
    t2: f32,
    t3: f32,
}

impl CrKnots {
    fn new(c0: Vec2, c1: Vec2, c2: Vec2, c3: Vec2) -> Self {
        let t0 = 0.0;
        let t1 = t0 + (c1 - c0).length().powf(0.5).max(MIN_KNOT_STEP);
        let t2 = t1 + (c2 - c1).length().powf(0.5).max(MIN_KNOT_STEP);
        let t3 = t2 + (c3 - c2).length().powf(0.5).max(MIN_KNOT_STEP);
        Self { t0, t1, t2, t3 }
    }
}

/// Evaluates the centripetal Catmull-Rom segment `c1 -> c2` at parameter
/// `u` using the Barry-Goldman pyramid (de Boor) form.
fn cr_point(c0: Vec2, c1: Vec2, c2: Vec2, c3: Vec2, knots: &CrKnots, u: f32) -> Vec2 {
    let (t0, t1, t2, t3) = (knots.t0, knots.t1, knots.t2, knots.t3);
    let a1 = c0.lerp(c1, (u - t0) / (t1 - t0));
    let a2 = c1.lerp(c2, (u - t1) / (t2 - t1));
    let a3 = c2.lerp(c3, (u - t2) / (t3 - t2));
    let b1 = a1.lerp(a2, (u - t0) / (t2 - t0));
    let b2 = a2.lerp(a3, (u - t1) / (t3 - t1));
    b1.lerp(b2, (u - t1) / (t2 - t1))
}

/// Resamples a dense `(position, pressure)` polyline at a constant
/// arc-length `spacing`, placing dabs at `0, spacing, 2*spacing, ...` up to
/// the total length.
///
/// Returns the first sample unchanged for degenerate input (empty, single
/// point, zero-length stroke, or non-positive spacing).
fn resample_evenly(samples: &[(Vec2, f32)], spacing: f32) -> Vec<(Vec2, f32)> {
    if samples.is_empty() {
        return Vec::new();
    }
    if samples.len() == 1 || spacing <= 0.0 || spacing.is_nan() {
        return vec![samples[0]];
    }

    // Cumulative chord lengths of the dense polyline.
    let mut lengths = Vec::with_capacity(samples.len());
    let mut total = 0.0;
    lengths.push(0.0);
    for window in samples.windows(2) {
        total += (window[1].0 - window[0].0).length();
        lengths.push(total);
    }
    if total <= 0.0 || total.is_nan() {
        return vec![samples[0]];
    }

    let safe_spacing = spacing.max(0.25);
    let count =
        ((total / safe_spacing).floor() as usize).min(MAX_DABS_PER_STROKE.saturating_sub(1));
    let actual_spacing = if count > 0 {
        (total / count as f32).max(safe_spacing)
    } else {
        safe_spacing
    };
    let mut out = Vec::with_capacity(count + 1);
    let mut idx = 0usize;
    for k in 0..=count {
        let target = (k as f32 * actual_spacing).min(total);
        // Advance the segment cursor until `target` falls in this segment.
        while idx + 2 < lengths.len() && lengths[idx + 1] < target {
            idx += 1;
        }
        let (a, b) = (samples[idx], samples[idx + 1]);
        let seg = lengths[idx + 1] - lengths[idx];
        let t = if seg > 0.0 {
            ((target - lengths[idx]) / seg).clamp(0.0, 1.0)
        } else {
            0.0
        };
        out.push((a.0.lerp(b.0, t), a.1 + (b.1 - a.1) * t));
    }
    out
}

/// Pure brush-dynamics parameters controlling dab scatter, taper, color jitter,
/// and shape orientation during [`expand_dabs`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DabDynamics {
    pub stabilization: f32,
    pub count: u32,
    pub count_jitter: f32,
    pub scatter: f32,
    pub scatter_both_axes: bool,
    pub size_jitter: f32,
    pub opacity_jitter: f32,
    pub flow_jitter: f32,
    pub taper_start: f32,
    pub taper_end: f32,
    pub taper_size: f32,
    pub taper_opacity: f32,
    pub angle_deg: f32,
    pub follow_direction: bool,
    pub angle_jitter_deg: f32,
    pub roundness: f32,
    pub roundness_jitter: f32,
    pub min_roundness: f32,
    pub flip_x: bool,
    pub flip_y: bool,
    pub flip_x_jitter: bool,
    pub flip_y_jitter: bool,
    pub secondary_color_mix: f32,
    pub hue_jitter: f32,
    pub saturation_jitter: f32,
    pub brightness_jitter: f32,
    pub pressure_curves: BrushPressureCurves,
    pub tilt: BrushTiltSettings,
}

impl Default for DabDynamics {
    fn default() -> Self {
        Self {
            stabilization: 0.0,
            count: 1,
            count_jitter: 0.0,
            scatter: 0.0,
            scatter_both_axes: false,
            size_jitter: 0.0,
            opacity_jitter: 0.0,
            flow_jitter: 0.0,
            taper_start: 0.0,
            taper_end: 0.0,
            taper_size: 1.0,
            taper_opacity: 1.0,
            angle_deg: 0.0,
            follow_direction: false,
            angle_jitter_deg: 0.0,
            roundness: 1.0,
            roundness_jitter: 0.0,
            min_roundness: 0.02,
            flip_x: false,
            flip_y: false,
            flip_x_jitter: false,
            flip_y_jitter: false,
            secondary_color_mix: 0.0,
            hue_jitter: 0.0,
            saturation_jitter: 0.0,
            brightness_jitter: 0.0,
            pressure_curves: BrushPressureCurves::default(),
            tilt: BrushTiltSettings::default(),
        }
    }
}

/// Output of [`expand_dabs`]: GPU dabs paired with per-dab shape vectors
/// `[angle_rad, roundness, flip_bits, 0.0]`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ExpandedDabs {
    pub dabs: Vec<BrushDabGpu>,
    pub shapes: Vec<[f32; 4]>,
}

/// Mutable progression state carried across incremental stroke flushes.
#[derive(Debug, Clone)]
pub struct DabExpansionState {
    pub dispatched_count: usize,
    pub last_dab_pos: Option<Vec2>,
    pub stroke_seed: u32,
    pub step_counter: u32,
    pub tilt: [f32; 2],
    /// Cumulative arc length traveled from stroke start (monotonic start taper).
    pub distance_traveled_px: f32,
    /// Last non-zero stroke direction (used for end-taper release tail).
    pub last_tangent: Vec2,
    /// Next Catmull-Rom segment index not yet evaluated incrementally.
    pub eval_seg_idx: usize,
    /// Remaining arc length until the next emitted dab.
    pub carry_dist_px: f32,
    /// Whether the initial dab at `points[0]` has been emitted.
    pub initialized_start: bool,
}

impl DabExpansionState {
    /// Creates a fresh incremental expansion state seeded with `stroke_seed`.
    #[must_use]
    pub fn new(stroke_seed: u32) -> Self {
        Self {
            dispatched_count: 0,
            last_dab_pos: None,
            stroke_seed,
            step_counter: 0,
            tilt: [0.0, 0.0],
            distance_traveled_px: 0.0,
            last_tangent: Vec2::ZERO,
            eval_seg_idx: 0,
            carry_dist_px: 0.0,
            initialized_start: false,
        }
    }
}

/// Samples wet pigment from `grid` at integer canvas coordinates `(px, py)`.
#[must_use]
pub fn sample_wet_surface(grid: &TileGrid, px: i32, py: i32) -> Option<WetSurface> {
    let (coord, lx, ly) = TileGrid::canvas_to_tile(px, py);
    let tile = grid.get_tile(coord)?;
    let medium = tile.get_medium(lx, ly).ok()?;
    let pixel = tile.get_pixel(lx, ly).ok()?;
    if medium.wetness <= 0.0 || pixel[3] <= 0.05 {
        return None;
    }
    Some(WetSurface {
        wetness: medium.wetness * pixel[3].clamp(0.0, 1.0),
        pigment: pixel,
    })
}

/// Brush cursor smoothing strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SmoothingMode {
    /// Distance-normalized weighted moving average over recent samples.
    #[default]
    MovingAverage,
    /// Deadzone tether that keeps the brush stationary until pulled beyond string radius.
    PulledString,
}

/// Maximum pulled-string tether length in screen-equivalent pixels at `stabilization = 1.0`.
const MAX_PULLED_STRING_PX: f32 = 96.0;

/// Stateful brush stabilizer supporting Moving Average and Pulled String modes.
#[derive(Debug, Clone)]
pub struct StrokeStabilizer {
    mode: SmoothingMode,
    amount: f32,
    canvas_per_screen_px: f32,
    anchor: Vec2,
    last_raw: Vec2,
    samples: VecDeque<Vec2>,
}

impl StrokeStabilizer {
    /// Initializes a stabilizer anchored at `initial_pos`.
    #[must_use]
    pub fn new(
        initial_pos: Vec2,
        mode: SmoothingMode,
        amount: f32,
        canvas_per_screen_px: f32,
    ) -> Self {
        let safe_pos = if initial_pos.is_finite() {
            initial_pos
        } else {
            Vec2::ZERO
        };
        let safe_amount = if amount.is_finite() {
            amount.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let safe_scale = if canvas_per_screen_px.is_finite() && canvas_per_screen_px > 0.0 {
            canvas_per_screen_px.clamp(0.01, 100.0)
        } else {
            1.0
        };
        let mut samples = VecDeque::with_capacity(24);
        samples.push_back(safe_pos);
        Self {
            mode,
            amount: safe_amount,
            canvas_per_screen_px: safe_scale,
            anchor: safe_pos,
            last_raw: safe_pos,
            samples,
        }
    }

    /// Current stabilized brush position in canvas space.
    #[must_use]
    pub fn anchor(&self) -> Vec2 {
        self.anchor
    }

    /// Active smoothing mode.
    #[must_use]
    pub fn mode(&self) -> SmoothingMode {
        self.mode
    }

    /// Pulled-string deadzone radius in canvas pixels (`0.0` when disabled or Moving Average).
    #[must_use]
    pub fn string_radius_canvas(&self) -> f32 {
        if self.mode == SmoothingMode::PulledString && self.amount > 0.001 {
            self.amount * MAX_PULLED_STRING_PX * self.canvas_per_screen_px
        } else {
            0.0
        }
    }

    /// Returns `(brush_anchor, raw_cursor, string_radius_canvas)` when Pulled String is active.
    #[must_use]
    pub fn tether(&self) -> Option<(Vec2, Vec2, f32)> {
        let r = self.string_radius_canvas();
        if r > 0.001 {
            Some((self.anchor, self.last_raw, r))
        } else {
            None
        }
    }

    fn moving_average_window(&self) -> usize {
        1 + (self.amount * 31.0).round() as usize
    }

    /// Feeds a raw pointer position and returns zero or more stabilized stroke points to emit.
    pub fn update(&mut self, raw: Vec2) -> Vec<Vec2> {
        if !raw.is_finite() {
            return Vec::new();
        }
        if self.amount <= 0.001 {
            self.last_raw = raw;
            self.anchor = raw;
            return vec![raw];
        }
        match self.mode {
            SmoothingMode::PulledString => {
                self.last_raw = raw;
                let radius = self.string_radius_canvas();
                let delta = raw - self.anchor;
                let dist = delta.length();
                if dist <= radius {
                    return Vec::new();
                }
                let next = raw - (delta / dist) * radius;
                self.anchor = next;
                vec![next]
            }
            SmoothingMode::MovingAverage => {
                let step = (2.0 * self.canvas_per_screen_px).max(0.25);
                let delta = raw - self.last_raw;
                let dist = delta.length();
                if dist < step * 0.2 {
                    return Vec::new();
                }
                let sub_steps = ((dist / step).ceil() as usize).clamp(1, 64);
                let win_len = self.moving_average_window();
                let emit_thresh = (0.6 * self.canvas_per_screen_px).max(0.15);
                let mut emitted = Vec::new();
                for i in 1..=sub_steps {
                    let pt = self.last_raw.lerp(raw, i as f32 / sub_steps as f32);
                    self.samples.push_back(pt);
                    while self.samples.len() > win_len {
                        self.samples.pop_front();
                    }
                    let avg = uniform_sample_average(&self.samples);
                    if avg.distance(self.anchor) >= emit_thresh {
                        self.anchor = avg;
                        emitted.push(avg);
                    }
                }
                self.last_raw = raw;
                emitted
            }
        }
    }

    /// Flushes remaining buffered curve lag at stroke lift (Moving Average only).
    pub fn finish(&mut self) -> Vec<Vec2> {
        if self.amount <= 0.001 || self.mode != SmoothingMode::MovingAverage {
            return Vec::new();
        }
        let emit_thresh = (0.6 * self.canvas_per_screen_px).max(0.15);
        let mut emitted = Vec::new();
        while self.samples.len() > 1 {
            self.samples.pop_front();
            let avg = uniform_sample_average(&self.samples);
            if avg.distance(self.anchor) >= emit_thresh || self.samples.len() == 1 {
                self.anchor = avg;
                emitted.push(avg);
            }
        }
        if self.anchor.distance(self.last_raw) >= emit_thresh {
            self.anchor = self.last_raw;
            emitted.push(self.last_raw);
        }
        emitted
    }
}

fn uniform_sample_average(samples: &VecDeque<Vec2>) -> Vec2 {
    if samples.is_empty() {
        return Vec2::ZERO;
    }
    let mut sum = Vec2::ZERO;
    for &p in samples {
        sum += p;
    }
    sum / (samples.len() as f32)
}

/// Blends stroke input smoothly toward `raw` according to `stabilization` (`0..=1`).
#[must_use]
pub fn stabilize_point(prev: Vec2, raw: Vec2, stabilization: f32) -> Vec2 {
    let s = stabilization.clamp(0.0, 1.0);
    if s <= 0.001 {
        return raw;
    }
    let alpha = 1.0 - s * 0.88;
    prev.lerp(raw, alpha)
}

/// Computes `(size_scale, opacity_scale)` for start/end stroke taper at normalized `progress`.
#[must_use]
pub fn stroke_taper_factors(
    progress: f32,
    taper_start: f32,
    taper_end: f32,
    min_size: f32,
    min_opacity: f32,
) -> (f32, f32) {
    let mut t = 1.0f32;
    if taper_start > 0.001 && progress < taper_start {
        t = t.min((progress / taper_start).clamp(0.0, 1.0));
    }
    if taper_end > 0.001 && (1.0 - progress) < taper_end {
        t = t.min(((1.0 - progress) / taper_end).clamp(0.0, 1.0));
    }
    let size_mul = min_size + (1.0 - min_size) * t;
    let opac_mul = min_opacity + (1.0 - min_opacity) * t;
    (size_mul.clamp(0.05, 1.0), opac_mul.clamp(0.0, 1.0))
}

/// Applies deterministic HSB jitter (`dh`, `ds`, `dv`) to linear-RGB `rgb`.
#[must_use]
pub fn apply_hsb_jitter(rgb: [f32; 3], dh: f32, ds: f32, dv: f32) -> [f32; 3] {
    let r = rgb[0].clamp(0.0, 1.0);
    let g = rgb[1].clamp(0.0, 1.0);
    let b = rgb[2].clamp(0.0, 1.0);
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let delta = max_c - min_c;

    let mut h = if delta <= 1e-6 {
        0.0
    } else if (max_c - r).abs() <= 1e-6 {
        ((g - b) / delta).rem_euclid(6.0) / 6.0
    } else if (max_c - g).abs() <= 1e-6 {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };
    let mut s = if max_c <= 1e-6 { 0.0 } else { delta / max_c };
    let mut v = max_c;

    h = (h + dh * 0.5).rem_euclid(1.0);
    s = (s + ds).clamp(0.0, 1.0);
    v = (v + dv * 0.5).clamp(0.0, 1.0);

    let i = (h * 6.0).floor() as i32;
    let f = h * 6.0 - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match i.rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

fn shape_pickup_curve(raw: f32) -> f32 {
    let u = raw.clamp(0.0, 1.0);
    u * u * 0.12 + u * 0.12
}

fn dab_hash_u32(seed: u32, step: u32, channel: u32) -> u32 {
    let mut x = seed ^ step.wrapping_mul(0x9E37_79B9) ^ channel.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^ (x >> 16)
}

fn dab_hash_unipolar(seed: u32, step: u32, channel: u32) -> f32 {
    (dab_hash_u32(seed, step, channel) & 0x00FF_FFFF) as f32 / 16_777_215.0
}

fn dab_hash_bipolar(seed: u32, step: u32, channel: u32) -> f32 {
    dab_hash_unipolar(seed, step, channel) * 2.0 - 1.0
}

/// Expands pending stroke dabs from `engine` with brush dynamics, per-channel
/// pressure curves, wet-paint reservoir pickup/depletion, HSB/secondary mixing,
/// non-repeating monotonic start/end taper, and symmetry duplication.
///
/// Pass `is_stroke_end = false` during live incremental flushes so only the
/// monotonic start taper ramps once from stroke origin; pass `is_stroke_end = true`
/// at stroke lift (or for single-shot preview strokes) to apply the end taper.
#[allow(clippy::too_many_arguments)]
pub fn expand_dabs<S>(
    engine: &StrokeEngine,
    params: &BrushPresetParams,
    dyn_cfg: &DabDynamics,
    reservoir: &mut BrushReservoir,
    secondary_rgb: [f32; 3],
    grid: Option<&TileGrid>,
    is_stroke_end: bool,
    state: &mut DabExpansionState,
    mut symmetry_points: S,
) -> ExpandedDabs
where
    S: FnMut(Vec2) -> Vec<Vec2>,
{
    let was_empty = state.dispatched_count == 0;
    let spacing = (params.radius_px * params.spacing_ratio).max(0.5);
    let curves = dyn_cfg.pressure_curves.sanitized();
    let tilt_eval = dyn_cfg.tilt.eval(state.tilt);

    let mut samples = engine.eval_incremental_samples(spacing, state);
    let single_shot_full = was_empty && is_stroke_end && samples.len() >= 2;

    // On live stroke lift with end taper enabled, synthesize a short tapered release
    // tail along the last stroke direction when fewer than 4 tail dabs arrived on lift.
    let mut is_tail_flags: Vec<bool> = vec![false; samples.len()];
    if !was_empty
        && is_stroke_end
        && dyn_cfg.taper_end > 0.001
        && samples.len() < 4
        && state.last_tangent.length_squared() > 1e-4
    {
        let dir = state.last_tangent.normalize();
        let origin = samples
            .last()
            .map(|(p, _)| *p)
            .or(state.last_dab_pos)
            .unwrap_or(Vec2::ZERO);
        let tail_pressure = samples.last().map_or(1.0, |(_, pr)| *pr);
        let tail_len = dyn_cfg.taper_end * (params.radius_px * 2.5).max(12.0);
        let tail_steps = ((tail_len / spacing.max(1.0)).ceil() as usize).clamp(2, 16);
        for k in 1..=tail_steps {
            let f = k as f32 / tail_steps as f32;
            samples.push((origin + dir * (tail_len * f), tail_pressure));
            is_tail_flags.push(true);
        }
    }

    if samples.is_empty() {
        return ExpandedDabs::default();
    }

    let dabs_per_step = dyn_cfg.count.clamp(1, 8) as usize;
    let mut out = ExpandedDabs {
        dabs: Vec::with_capacity(samples.len() * dabs_per_step),
        shapes: Vec::with_capacity(samples.len() * dabs_per_step),
    };

    let sample_count = samples.len();
    let start_taper_len = (dyn_cfg.taper_start * (params.radius_px * 8.0).max(40.0)).max(0.0);
    let live_end_taper_len = if !single_shot_full && is_stroke_end && dyn_cfg.taper_end > 0.001 {
        sample_count.max(1)
    } else {
        0
    };

    for (rel_idx, &(dab_pos, raw_pressure)) in samples.iter().enumerate() {
        let prev_pos = state.last_dab_pos.unwrap_or(dab_pos);
        let dt_px = state
            .last_dab_pos
            .map_or(0.0, |prev| (dab_pos - prev).length());
        let tangent = if rel_idx > 0 {
            dab_pos - samples[rel_idx - 1].0
        } else if rel_idx + 1 < sample_count {
            samples[rel_idx + 1].0 - dab_pos
        } else {
            dab_pos - prev_pos
        };
        if tangent.length_squared() > 1e-4 {
            state.last_tangent = tangent.normalize();
        }
        state.last_dab_pos = Some(dab_pos);
        state.distance_traveled_px += dt_px;

        let tangent_angle = if tangent.length_squared() > 1e-4 {
            tangent.y.atan2(tangent.x)
        } else if state.last_tangent.length_squared() > 1e-4 {
            state.last_tangent.y.atan2(state.last_tangent.x)
        } else {
            0.0
        };
        let perp = if tangent.length_squared() > 1e-4 {
            let n = tangent.normalize();
            Vec2::new(-n.y, n.x)
        } else if state.last_tangent.length_squared() > 1e-4 {
            Vec2::new(-state.last_tangent.y, state.last_tangent.x)
        } else {
            Vec2::Y
        };
        let fwd = Vec2::new(-perp.y, perp.x);

        let p = raw_pressure.clamp(0.0, 1.0);
        let size_curve_mul = curves.size.eval(p);
        let opac_curve_mul = curves.opacity.eval(p);
        let flow_curve_mul = curves.flow.eval(p);
        let pickup_curve_mul = curves.pickup.eval(p);
        let eff_pickup = (params.pickup_rate * pickup_curve_mul).clamp(0.0, 1.0);

        let surface = grid.and_then(|g| {
            sample_wet_surface(g, dab_pos.x.round() as i32, dab_pos.y.round() as i32)
        });
        let mut reservoir_params = *params;
        reservoir_params.pickup_rate = shape_pickup_curve(eff_pickup);
        let remaining = reservoir.step_pickup_and_deplete(&reservoir_params, dt_px, surface);

        let (taper_r, taper_a) = if single_shot_full {
            let prog = rel_idx as f32 / (sample_count.saturating_sub(1).max(1) as f32);
            stroke_taper_factors(
                prog,
                dyn_cfg.taper_start,
                dyn_cfg.taper_end,
                dyn_cfg.taper_size,
                dyn_cfg.taper_opacity,
            )
        } else {
            // Live incremental stroke: start taper ramps monotonically once from origin
            // and stays at 1.0 for the rest of the stroke (never repeats mid-stroke).
            let mut t = 1.0f32;
            if start_taper_len > 0.001 && state.distance_traveled_px < start_taper_len {
                t = t.min((state.distance_traveled_px / start_taper_len).clamp(0.0, 1.0));
            }
            if live_end_taper_len > 0 {
                let tail_t = if is_tail_flags[rel_idx] {
                    let rem = sample_count.saturating_sub(1).saturating_sub(rel_idx) as f32;
                    let total_tail = is_tail_flags.iter().filter(|&&f| f).count().max(1) as f32;
                    (rem / total_tail).clamp(0.0, 1.0)
                } else {
                    let rem = sample_count.saturating_sub(1).saturating_sub(rel_idx) as f32;
                    (rem / live_end_taper_len as f32).clamp(0.0, 1.0)
                };
                t = t.min(tail_t);
            }
            let size_mul = dyn_cfg.taper_size + (1.0 - dyn_cfg.taper_size) * t;
            let opac_mul = dyn_cfg.taper_opacity + (1.0 - dyn_cfg.taper_opacity) * t;
            (size_mul.clamp(0.05, 1.0), opac_mul.clamp(0.0, 1.0))
        };

        let base_radius = (params.radius_px * size_curve_mul).max(0.0);
        let base_flow = (params.flow * flow_curve_mul).clamp(0.0, 1.0);
        let base_opacity = (params.opacity * opac_curve_mul).clamp(0.0, 1.0);

        let c_rand = dab_hash_unipolar(state.stroke_seed, state.step_counter, 0);
        let effective_count = if dyn_cfg.count_jitter > 0.0 {
            let drop_f = 1.0 - dyn_cfg.count_jitter * c_rand;
            ((dyn_cfg.count as f32 * drop_f).round() as usize).clamp(1, 8)
        } else {
            dabs_per_step
        };

        for sub in 0..effective_count {
            let sub_salt = state.step_counter.wrapping_mul(17) ^ (sub as u32).wrapping_mul(97);
            let r_scat1 = dab_hash_bipolar(state.stroke_seed, sub_salt, 1);
            let r_scat2 = dab_hash_bipolar(state.stroke_seed, sub_salt, 2);
            let r_size = dab_hash_unipolar(state.stroke_seed, sub_salt, 3);
            let r_opac = dab_hash_unipolar(state.stroke_seed, sub_salt, 4);
            let r_flow = dab_hash_unipolar(state.stroke_seed, sub_salt, 5);
            let r_ang = dab_hash_bipolar(state.stroke_seed, sub_salt, 6);
            let r_rnd = dab_hash_unipolar(state.stroke_seed, sub_salt, 7);
            let r_fx = dab_hash_unipolar(state.stroke_seed, sub_salt, 8);
            let r_fy = dab_hash_unipolar(state.stroke_seed, sub_salt, 9);
            let r_sec = dab_hash_unipolar(state.stroke_seed, sub_salt, 10);
            let r_h = dab_hash_bipolar(state.stroke_seed, sub_salt, 11);
            let r_s = dab_hash_bipolar(state.stroke_seed, sub_salt, 12);
            let r_v = dab_hash_bipolar(state.stroke_seed, sub_salt, 13);

            let scatter_dist = dyn_cfg.scatter * base_radius * 2.0;
            let mut pos = dab_pos + perp * (r_scat1 * scatter_dist);
            if dyn_cfg.scatter_both_axes {
                pos += fwd * (r_scat2 * scatter_dist);
            }

            let size_scale = (1.0 - dyn_cfg.size_jitter * r_size).clamp(0.05, 1.0)
                * taper_r
                * tilt_eval.size_mul;
            let opac_scale = (1.0 - dyn_cfg.opacity_jitter * r_opac).clamp(0.0, 1.0)
                * taper_a
                * base_opacity
                * tilt_eval.opacity_mul;
            let flow_scale = (1.0 - dyn_cfg.flow_jitter * r_flow).clamp(0.0, 1.0);

            let mut rgb = [
                reservoir.loaded_color[0],
                reservoir.loaded_color[1],
                reservoir.loaded_color[2],
            ];
            if dyn_cfg.secondary_color_mix > 0.0 {
                let t = (dyn_cfg.secondary_color_mix * r_sec).clamp(0.0, 1.0);
                rgb = [
                    rgb[0] + (secondary_rgb[0] - rgb[0]) * t,
                    rgb[1] + (secondary_rgb[1] - rgb[1]) * t,
                    rgb[2] + (secondary_rgb[2] - rgb[2]) * t,
                ];
            }
            if dyn_cfg.hue_jitter > 0.0
                || dyn_cfg.saturation_jitter > 0.0
                || dyn_cfg.brightness_jitter > 0.0
            {
                rgb = apply_hsb_jitter(
                    rgb,
                    r_h * dyn_cfg.hue_jitter,
                    r_s * dyn_cfg.saturation_jitter,
                    r_v * dyn_cfg.brightness_jitter,
                );
            }

            let flow_out = (base_flow * (0.15 + 0.85 * remaining) * flow_scale).clamp(0.0, 1.0);
            let dab = BrushDabGpu {
                pos: [pos.x, pos.y],
                radius: (base_radius * size_scale).max(0.5),
                hardness: (params.hardness + tilt_eval.hardness_delta).clamp(0.0, 1.0),
                color: [rgb[0], rgb[1], rgb[2], opac_scale],
                flow: flow_out,
                wetness: params.wetness.clamp(0.0, 1.0),
                impasto: flow_out,
                pickup_mix: eff_pickup,
            };

            let azimuth_rot = tilt_eval
                .azimuth_angle_rad
                .map_or(0.0, |az| az * dyn_cfg.tilt.azimuth_strength.clamp(0.0, 1.0));
            let base_angle = dyn_cfg.angle_deg.to_radians()
                + azimuth_rot
                + if dyn_cfg.follow_direction {
                    tangent_angle
                } else {
                    0.0
                }
                + (r_ang * 0.5 * dyn_cfg.angle_jitter_deg.to_radians());

            let rnd = (dyn_cfg.roundness
                * (1.0 - dyn_cfg.roundness_jitter * r_rnd)
                * tilt_eval.roundness_mul)
                .max(dyn_cfg.min_roundness.min(dyn_cfg.roundness))
                .clamp(0.02, 1.0);

            let fx = dyn_cfg.flip_x ^ (dyn_cfg.flip_x_jitter && r_fx > 0.5);
            let fy = dyn_cfg.flip_y ^ (dyn_cfg.flip_y_jitter && r_fy > 0.5);
            let flip_bits = (u32::from(fx) | (u32::from(fy) << 1)) as f32;

            for sym_pos in symmetry_points(pos) {
                let mut sym_dab = dab;
                sym_dab.pos = [sym_pos.x, sym_pos.y];
                out.dabs.push(sym_dab);
                out.shapes.push([base_angle, rnd, flip_bits, 0.0]);
            }
        }
        state.step_counter = state.step_counter.wrapping_add(1);
    }

    state.dispatched_count += samples.len();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wet_paint::BrushPresetParams;

    const BLUE: [f32; 4] = [0.02, 0.08, 0.85, 1.0];

    fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    fn point(x: f32, y: f32, pressure: f32) -> StylusPoint {
        StylusPoint::new(Vec2::new(x, y), pressure, 0)
    }

    fn test_params() -> BrushPresetParams {
        BrushPresetParams {
            radius_px: 10.0,
            spacing_ratio: 0.5, // -> 5.0 px spacing
            ..Default::default()
        }
    }

    #[test]
    fn dabs_are_evenly_spaced_on_curved_four_point_stroke() {
        let mut engine = StrokeEngine::new();
        engine.push_point(point(0.0, 0.0, 1.0));
        engine.push_point(point(120.0, 80.0, 0.8));
        engine.push_point(point(260.0, 20.0, 0.6));
        engine.push_point(point(400.0, 120.0, 1.0));

        let params = test_params();
        let dabs = engine.dabs(&params, BLUE);
        assert!(
            dabs.len() >= 20,
            "expected a dense dab train, got {}",
            dabs.len()
        );

        // First dab sits exactly on the first point.
        assert_eq!(dabs[0].pos, [0.0, 0.0]);

        // Every consecutive pair is one spacing apart (within the
        // dense-sampling/resampling tolerance).
        for pair in dabs.windows(2) {
            let a = Vec2::new(pair[0].pos[0], pair[0].pos[1]);
            let b = Vec2::new(pair[1].pos[0], pair[1].pos[1]);
            let dist = (b - a).length();
            assert!(
                (dist - 5.0).abs() <= 0.05,
                "spacing {dist} drifted from 5.0"
            );
        }

        // The last dab lands within one spacing of the final point.
        let last = Vec2::new(dabs[dabs.len() - 1].pos[0], dabs[dabs.len() - 1].pos[1]);
        let end = Vec2::new(400.0, 120.0);
        assert!((end - last).length() <= 5.0 + 1e-3);
    }

    #[test]
    fn pressure_taper_scales_radius() {
        // Straight stroke: arc length == chord == 200.0, so dab positions
        // and pressures are exactly predictable.
        let mut engine = StrokeEngine::new();
        engine.push_point(point(0.0, 0.0, 1.0));
        engine.push_point(point(200.0, 0.0, 0.1));

        let params = test_params(); // spacing 5.0, size curve default 0.7
        let dabs = engine.dabs(&params, BLUE);

        // Dabs at 0, 5, ..., 200 -> 41 dabs.
        let count = (200.0f32 / 5.0).floor() as usize;
        assert_eq!(dabs.len(), count + 1);

        // Full pressure -> full radius.
        assert!(approx_eq(dabs[0].radius, 10.0, 1e-5));

        // Last dab at arc 200.0 carries the endpoint pressure 0.1.
        let last = dabs[count];
        assert!(approx_eq(last.pos[0], 200.0, 1e-3));
        assert!(approx_eq(last.pos[1], 0.0, 1e-3));
        assert!(approx_eq(last.radius, 10.0 * 0.1f32.powf(0.7), 1e-4));

        // Radius tapers monotonically along the stroke.
        for pair in dabs.windows(2) {
            assert!(pair[1].radius <= pair[0].radius + 1e-6);
        }
    }

    #[test]
    fn pressure_curve_exponent_changes_taper() {
        // Same stroke, size curve 2.0: radius at pressure p is r * p^2.
        let mut engine = StrokeEngine::new();
        engine.push_point(point(0.0, 0.0, 0.5));
        engine.push_point(point(100.0, 0.0, 0.5));
        let params = BrushPresetParams {
            pressure_size_curve: 2.0,
            ..test_params()
        };
        let dabs = engine.dabs(&params, BLUE);
        for dab in &dabs {
            assert!(approx_eq(dab.radius, 10.0 * 0.5 * 0.5, 1e-5));
        }
    }

    #[test]
    fn touched_tiles_covers_boundaries_negative_coords_and_skips_zero_radius() {
        use crate::TileCoord;

        let make_dab = |x: f32, y: f32, r: f32| BrushDabGpu {
            pos: [x, y],
            radius: r,
            hardness: 0.8,
            color: BLUE,
            flow: 1.0,
            wetness: 0.5,
            impasto: 0.5,
            pickup_mix: 0.5,
        };

        // Origin dab spans all 4 surrounding tiles.
        let mut origin_tiles = TileGrid::touched_tiles(&[make_dab(0.0, 0.0, 10.0)]);
        origin_tiles.sort_by_key(|c| (c.x, c.y));
        assert_eq!(
            origin_tiles,
            vec![
                TileCoord { x: -1, y: -1 },
                TileCoord { x: -1, y: 0 },
                TileCoord { x: 0, y: -1 },
                TileCoord { x: 0, y: 0 },
            ]
        );

        // Exact boundary dab with max_x in (256.0, 257.0] includes tile column 1 (`ceil()`).
        let mut boundary = TileGrid::touched_tiles(&[make_dab(255.8, 10.0, 0.5)]);
        boundary.sort_by_key(|c| (c.x, c.y));
        assert_eq!(
            boundary,
            vec![TileCoord { x: 0, y: 0 }, TileCoord { x: 1, y: 0 }]
        );

        // Zero, negative, and non-finite radii/coords touch nothing.
        assert!(
            TileGrid::touched_tiles(&[
                make_dab(10.0, 10.0, 0.0),
                make_dab(10.0, 10.0, -3.0),
                make_dab(f32::NAN, 10.0, 5.0),
            ])
            .is_empty()
        );

        // Single interior dab stays inside tile (1, 1).
        assert_eq!(
            TileGrid::touched_tiles(&[make_dab(300.0, 300.0, 3.0)]),
            vec![TileCoord { x: 1, y: 1 }]
        );
    }

    #[test]
    fn clear_resets_points() {
        let mut engine = StrokeEngine::new();
        engine.push_point(point(300.0, 300.0, 1.0));
        engine.push_point(point(310.0, 310.0, 1.0));
        let params = test_params();
        assert!(!engine.dabs(&params, BLUE).is_empty());
        assert!(!engine.is_empty());

        engine.clear();
        assert!(engine.is_empty());
        assert!(engine.points().is_empty());
        assert!(engine.dabs(&params, BLUE).is_empty());
    }

    #[test]
    fn sample_wet_surface_taper_and_hsb_jitter_work() {
        let mut grid = TileGrid::new();
        assert!(sample_wet_surface(&grid, 10, 10).is_none());

        grid.set_pixel(10, 10, [0.9, 0.8, 0.1, 1.0]);
        let (coord, lx, ly) = TileGrid::canvas_to_tile(10, 10);
        let tile = grid.get_or_create_tile(coord);
        let mut m = tile.get_medium(lx, ly).unwrap();
        m.wetness = 0.75;
        tile.set_medium(lx, ly, m).unwrap();

        let wet = sample_wet_surface(&grid, 10, 10).unwrap();
        assert!((wet.wetness - 0.75).abs() < 1e-6);
        assert_eq!(wet.pigment, [0.9, 0.8, 0.1, 1.0]);

        let p = stabilize_point(Vec2::ZERO, Vec2::new(100.0, 0.0), 0.5);
        assert!(p.x > 50.0 && p.x < 100.0);

        let (sz, op) = stroke_taper_factors(0.0, 0.4, 0.4, 0.1, 0.25);
        assert!((sz - 0.1).abs() < 1e-5 && (op - 0.25).abs() < 1e-5);
        let (sz_mid, op_mid) = stroke_taper_factors(0.5, 0.4, 0.4, 0.1, 0.25);
        assert!((sz_mid - 1.0).abs() < 1e-5 && (op_mid - 1.0).abs() < 1e-5);

        let shifted = apply_hsb_jitter([1.0, 0.0, 0.0], 0.6667, 0.0, 0.0);
        assert!(shifted[1] > 0.5 && shifted[0] < 0.2);
    }

    #[test]
    fn expand_dabs_is_deterministic_applies_taper_scatter_and_symmetry() {
        let mut engine = StrokeEngine::new();
        engine.push_point(point(100.0, 100.0, 1.0));
        engine.push_point(point(200.0, 100.0, 1.0));
        let params = test_params();
        let dyn_cfg = DabDynamics {
            scatter: 0.8,
            scatter_both_axes: true,
            taper_start: 0.25,
            taper_end: 0.25,
            taper_size: 0.2,
            taper_opacity: 0.3,
            ..Default::default()
        };

        let run = |seed: u32, mirror: bool| {
            let mut res = BrushReservoir::new();
            res.load(BLUE, 1.0);
            let mut st = DabExpansionState::new(seed);
            expand_dabs(
                &engine,
                &params,
                &dyn_cfg,
                &mut res,
                [1.0, 0.0, 0.0],
                None,
                true,
                &mut st,
                |p| {
                    if mirror {
                        vec![p, Vec2::new(500.0 - p.x, p.y)]
                    } else {
                        vec![p]
                    }
                },
            )
        };

        let a1 = run(42, false);
        let a2 = run(42, false);
        let b = run(99, false);
        let sym = run(42, true);

        // Seed determinism: identical inputs yield bit-identical dabs and shapes.
        assert_eq!(a1, a2);
        assert_ne!(a1.dabs[1].pos, b.dabs[1].pos);
        // Start & end taper reduces edge opacity/radius relative to the stroke midpoint.
        let mid = a1.dabs.len() / 2;
        assert!(a1.dabs[0].radius < a1.dabs[mid].radius);
        assert!(a1.dabs[0].color[3] < a1.dabs[mid].color[3]);
        // Symmetry duplicates every dab and mirrors X coordinate cleanly.
        assert_eq!(sym.dabs.len(), a1.dabs.len() * 2);
        assert_eq!(sym.shapes.len(), sym.dabs.len());
        assert!((sym.dabs[1].pos[0] - (500.0 - a1.dabs[0].pos[0])).abs() < 1e-4);
    }

    #[test]
    fn degenerate_strokes_produce_no_or_single_dab() {
        let params = test_params();
        let engine = StrokeEngine::new();
        assert!(engine.dabs(&params, BLUE).is_empty());

        let mut engine = StrokeEngine::new();
        engine.push_point(point(42.0, 7.0, 0.5));
        let dabs = engine.dabs(&params, BLUE);
        assert_eq!(dabs.len(), 1);
        assert_eq!(dabs[0].pos, [42.0, 7.0]);
        assert_eq!(dabs[0].color, BLUE);
        // Single-point dab still carries wetness/impasto/pickup metadata.
        assert!(approx_eq(dabs[0].wetness, params.wetness, 1e-6));
        assert!(approx_eq(dabs[0].impasto, dabs[0].flow, 1e-6));
        assert!(approx_eq(dabs[0].pickup_mix, params.pickup_rate, 1e-6));
    }

    #[test]
    fn resample_handles_zero_spacing_and_zero_length() {
        let samples = vec![(Vec2::ZERO, 1.0), (Vec2::new(10.0, 0.0), 0.5)];
        // Non-positive spacing -> single dab at the start.
        assert_eq!(resample_evenly(&samples, 0.0).len(), 1);
        assert_eq!(resample_evenly(&samples, -1.0).len(), 1);
        // Zero-length stroke -> single dab.
        let flat = vec![(Vec2::new(3.0, 3.0), 1.0); 4];
        assert_eq!(resample_evenly(&flat, 1.0).len(), 1);
        // Empty input -> empty output.
        assert!(resample_evenly(&[], 1.0).is_empty());
    }

    #[test]
    fn high_speed_and_non_finite_stroke_points_stay_bounded_and_safe() {
        let mut engine = StrokeEngine::new();
        engine.push_point(point(f32::NAN, 10.0, 1.0));
        engine.push_point(point(0.0, 0.0, 1.0));
        engine.push_point(point(4500.0, 1200.0, 0.9));
        engine.push_point(point(9000.0, 100.0, 0.8));

        let params = BrushPresetParams {
            radius_px: 2.0,
            spacing_ratio: 0.05,
            ..Default::default()
        };
        let dabs = engine.dabs(&params, BLUE);
        assert!(!dabs.is_empty());
        assert!(dabs.len() <= MAX_DABS_PER_STROKE);
        assert!(
            dabs.iter()
                .all(|d| d.pos[0].is_finite() && d.pos[1].is_finite())
        );
    }

    #[test]
    fn moving_average_stabilizer_smooths_jitter_and_finishes_to_end() {
        let mut stab =
            StrokeStabilizer::new(Vec2::new(0.0, 0.0), SmoothingMode::MovingAverage, 0.85, 1.0);
        let mut during = vec![stab.anchor()];
        for i in 1..=20 {
            let y_jitter = if i % 2 == 0 { 8.0 } else { -8.0 };
            during.extend(stab.update(Vec2::new(i as f32 * 5.0, y_jitter)));
        }
        let tail = stab.finish();
        assert!(!tail.is_empty());

        // Smoothed y-deviation stays strictly inside raw +-8.0 oscillation.
        let max_abs_y = during.iter().map(|p| p.y.abs()).fold(0.0f32, f32::max);
        assert!(
            max_abs_y < 4.5,
            "expected moving average to damp +-8 jitter, got {max_abs_y}"
        );
        let last = tail.last().copied().unwrap();
        assert!(
            last.distance(Vec2::new(100.0, 8.0)) < 1.0,
            "expected finish() to converge cleanly to final raw point, got {last:?}"
        );
    }

    #[test]
    fn pulled_string_stabilizer_holds_deadzone_then_pulls_taut() {
        let mut stab = StrokeStabilizer::new(Vec2::ZERO, SmoothingMode::PulledString, 0.5, 1.0);
        let r = stab.string_radius_canvas();
        assert!((r - 48.0).abs() < 1e-4);

        // Inside deadzone radius -> stationary, no emitted points, tether exposed.
        assert!(stab.update(Vec2::new(20.0, 0.0)).is_empty());
        assert!(stab.update(Vec2::new(0.0, -30.0)).is_empty());
        assert_eq!(stab.anchor(), Vec2::ZERO);
        let (a, raw, tr) = stab.tether().unwrap();
        assert_eq!(a, Vec2::ZERO);
        assert_eq!(raw, Vec2::new(0.0, -30.0));
        assert!((tr - 48.0).abs() < 1e-4);

        // Pull beyond radius along +X -> brush follows taut at dist == radius behind cursor.
        let pts = stab.update(Vec2::new(100.0, 0.0));
        assert_eq!(pts.len(), 1);
        assert!((pts[0].x - (100.0 - r)).abs() < 1e-4);
        assert!(pts[0].y.abs() < 1e-4);

        // Lifting pen in PulledString stops where the taut string rested (no corner snap).
        assert!(stab.finish().is_empty());
    }

    #[test]
    fn incremental_taper_ramps_once_at_start_and_never_repeats_mid_stroke() {
        let params = BrushPresetParams {
            radius_px: 10.0,
            spacing_ratio: 0.25,
            opacity: 1.0,
            flow: 1.0,
            depletion_rate: 0.0,
            ..Default::default()
        };
        let dyn_cfg = DabDynamics {
            taper_start: 0.5,
            taper_end: 0.5,
            taper_size: 0.2,
            taper_opacity: 0.2,
            pressure_curves: BrushPressureCurves {
                size: crate::brush::PressureCurve::flat_one(),
                opacity: crate::brush::PressureCurve::flat_one(),
                flow: crate::brush::PressureCurve::flat_one(),
                pickup: crate::brush::PressureCurve::flat_one(),
            },
            ..Default::default()
        };

        let mut engine = StrokeEngine::new();
        let mut res = BrushReservoir::new();
        res.load(BLUE, 1.0);
        let mut st = DabExpansionState::new(7);

        let mut mid_radii = Vec::new();
        for i in 0..=15 {
            engine.push_point(point(i as f32 * 20.0, 50.0, 1.0));
            let batch = expand_dabs(
                &engine,
                &params,
                &dyn_cfg,
                &mut res,
                [0.0; 3],
                None,
                false,
                &mut st,
                |p| vec![p],
            );
            for d in batch.dabs {
                mid_radii.push(d.radius);
            }
        }
        assert!(mid_radii.len() > 40);
        // Start dab is tapered down.
        assert!(mid_radii[0] < 3.0);
        // Once past the start taper length (40 px), every mid-stroke dab stays full radius!
        for (idx, &r) in mid_radii.iter().enumerate().skip(25) {
            assert!(
                (r - 10.0).abs() < 0.05,
                "mid-stroke dab {idx} unexpectedly tapered to {r}"
            );
        }

        // Lift emits a tapered end tail.
        let tail = expand_dabs(
            &engine,
            &params,
            &dyn_cfg,
            &mut res,
            [0.0; 3],
            None,
            true,
            &mut st,
            |p| vec![p],
        );
        assert!(!tail.dabs.is_empty());
        assert!(tail.dabs.last().unwrap().radius < 3.0);
    }

    #[test]
    fn pressure_curves_modulate_size_opacity_flow_and_pickup_independently() {
        let params = BrushPresetParams {
            radius_px: 20.0,
            opacity: 1.0,
            flow: 1.0,
            pickup_rate: 0.8,
            depletion_rate: 0.0,
            ..Default::default()
        };
        let dyn_cfg = DabDynamics {
            pressure_curves: BrushPressureCurves {
                size: crate::brush::PressureCurve::from_gamma(2.0), // 0.5 -> 0.25
                opacity: crate::brush::PressureCurve::linear(),     // 0.5 -> 0.5
                flow: crate::brush::PressureCurve::from_gamma(0.5), // 0.5 -> 0.707
                pickup: crate::brush::PressureCurve::from_gamma(3.0), // 0.5 -> 0.125
            },
            ..Default::default()
        };
        let mut engine = StrokeEngine::new();
        engine.push_point(point(10.0, 10.0, 0.5));
        let mut res = BrushReservoir::new();
        res.load(BLUE, 1.0);
        let mut st = DabExpansionState::new(1);
        let out = expand_dabs(
            &engine,
            &params,
            &dyn_cfg,
            &mut res,
            [0.0; 3],
            None,
            false,
            &mut st,
            |p| vec![p],
        );
        assert_eq!(out.dabs.len(), 1);
        let d = out.dabs[0];
        assert!(approx_eq(d.radius, 20.0 * 0.25, 0.15));
        assert!(approx_eq(d.color[3], 0.5, 0.03));
        assert!(approx_eq(d.flow, 0.5_f32.sqrt(), 0.05));
        assert!(approx_eq(d.pickup_mix, 0.8 * 0.125, 0.03));
    }

    #[test]
    fn expand_dabs_applies_tilt_altitude_and_azimuth_settings() {
        let params = BrushPresetParams {
            radius_px: 10.0,
            opacity: 1.0,
            flow: 1.0,
            hardness: 0.8,
            depletion_rate: 0.0,
            ..Default::default()
        };
        let dyn_cfg = DabDynamics {
            pressure_curves: BrushPressureCurves {
                size: crate::brush::PressureCurve::flat_one(),
                opacity: crate::brush::PressureCurve::flat_one(),
                flow: crate::brush::PressureCurve::flat_one(),
                pickup: crate::brush::PressureCurve::flat_one(),
            },
            tilt: BrushTiltSettings {
                enabled: true,
                altitude_angle_deg: 60.0,
                altitude_size: 1.0,
                altitude_opacity: -0.5,
                altitude_roundness: 0.6,
                altitude_hardness: -0.3,
                azimuth_follow: true,
                azimuth_offset_deg: 0.0,
                azimuth_strength: 1.0,
            },
            ..Default::default()
        };
        let mut engine = StrokeEngine::new();
        engine.push_point(point(10.0, 10.0, 1.0));
        let mut res = BrushReservoir::new();
        res.load(BLUE, 1.0);
        let mut st = DabExpansionState::new(3);
        st.tilt = [0.0, 1.0]; // flat, pointing +Y (PI/2)
        let out = expand_dabs(
            &engine,
            &params,
            &dyn_cfg,
            &mut res,
            [0.0; 3],
            None,
            false,
            &mut st,
            |p| vec![p],
        );
        assert_eq!(out.dabs.len(), 1);
        let d = out.dabs[0];
        let s = out.shapes[0];
        assert!(approx_eq(d.radius, 20.0, 0.1));
        assert!(approx_eq(d.color[3], 0.5, 0.05));
        assert!(approx_eq(d.hardness, 0.5, 0.05));
        assert!(approx_eq(s[0], std::f32::consts::FRAC_PI_2, 0.02));
        assert!(approx_eq(s[1], 0.4, 0.05));
    }
}
