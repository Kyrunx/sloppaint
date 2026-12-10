//! Stroke geometry: centripetal Catmull-Rom interpolation with arc-length
//! even dab spacing, plus tile dispatch for the GPU pipeline.
//!
//! The engine turns a stream of [`StylusPoint`]s into evenly spaced
//! [`BrushDabGpu`]s and records every [`TileCoord`] the dabs touch, so the
//! renderer knows which tiles to synchronize with the GPU.

use std::collections::HashSet;

use glam::Vec2;

use crate::{
    TileCoord, TileGrid,
    wet_paint::{BrushDabGpu, BrushPresetParams, StylusPoint},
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
    /// Every tile touched by dispatched dabs. Accumulates across strokes
    /// until [`Self::clear`] is called.
    pub affected_tiles: HashSet<TileCoord>,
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

    /// Drops all samples and tile records, ready for a new stroke.
    pub fn clear(&mut self) {
        self.points.clear();
        self.affected_tiles.clear();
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

    /// Same as [`Self::dabs`], but also records every tile each dab covers
    /// into [`Self::affected_tiles`].
    pub fn dispatch(
        &mut self,
        params: &BrushPresetParams,
        loaded_color: [f32; 4],
    ) -> Vec<BrushDabGpu> {
        let dabs = self.dabs(params, loaded_color);
        for dab in &dabs {
            let center = Vec2::new(dab.pos[0], dab.pos[1]);
            let min_x = (center.x - dab.radius).floor() as i32;
            let max_x = (center.x + dab.radius).floor() as i32;
            let min_y = (center.y - dab.radius).floor() as i32;
            let max_y = (center.y + dab.radius).floor() as i32;
            for py in min_y..=max_y {
                for px in min_x..=max_x {
                    let (coord, _, _) = TileGrid::canvas_to_tile(px, py);
                    self.affected_tiles.insert(coord);
                }
            }
        }
        dabs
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
    fn dispatch_covers_tiles_at_boundaries_and_negative_coords() {
        let mut engine = StrokeEngine::new();
        // Stroke centered on the origin: its dabs (radius 15) reach into
        // all four tiles around (0, 0).
        engine.push_point(point(-5.0, -5.0, 1.0));
        engine.push_point(point(5.0, 5.0, 1.0));
        let params = BrushPresetParams {
            radius_px: 15.0,
            spacing_ratio: 0.5,
            ..Default::default()
        };
        let dabs = engine.dispatch(&params, BLUE);
        assert!(!dabs.is_empty());

        let mut expected = vec![
            TileCoord { x: -1, y: -1 },
            TileCoord { x: 0, y: -1 },
            TileCoord { x: -1, y: 0 },
            TileCoord { x: 0, y: 0 },
        ];
        expected.sort_by_key(|c| (c.x, c.y));
        let mut actual: Vec<TileCoord> = engine.affected_tiles.iter().copied().collect();
        actual.sort_by_key(|c| (c.x, c.y));
        assert_eq!(actual, expected);
    }

    #[test]
    fn dispatch_stays_in_single_interior_tile() {
        let mut engine = StrokeEngine::new();
        engine.push_point(point(300.0, 300.0, 1.0));
        engine.push_point(point(310.0, 310.0, 1.0));
        let params = BrushPresetParams {
            radius_px: 3.0,
            spacing_ratio: 0.5,
            ..Default::default()
        };
        engine.dispatch(&params, BLUE);
        assert_eq!(engine.affected_tiles.len(), 1);
        assert!(engine.affected_tiles.contains(&TileCoord { x: 1, y: 1 }));
    }

    #[test]
    fn clear_resets_points_and_tiles() {
        let mut engine = StrokeEngine::new();
        engine.push_point(point(300.0, 300.0, 1.0));
        engine.push_point(point(310.0, 310.0, 1.0));
        let params = test_params();
        engine.dispatch(&params, BLUE);
        assert!(!engine.is_empty());
        assert!(!engine.affected_tiles.is_empty());

        engine.clear();
        assert!(engine.is_empty());
        assert!(engine.points().is_empty());
        assert!(engine.affected_tiles.is_empty());
        assert!(engine.dabs(&params, BLUE).is_empty());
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
}
