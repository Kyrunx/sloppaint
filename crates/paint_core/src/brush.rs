//! Brush preset parameters, paint reservoir, stylus sample, and GPU dab structs.

use bytemuck::{Pod, Zeroable};

use crate::surface::{WetSurface, wet_pickup};

/// Editable 4-point monotone cubic Hermite pressure response curve (`x` = input pressure,
/// `y` = output multiplier, both normalized to `[0.0, 1.0]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PressureCurve {
    /// Four ordered control points `[pressure, output]`, with endpoints pinned at `x = 0.0` and `x = 1.0`.
    pub points: [[f32; 2]; 4],
}

impl Default for PressureCurve {
    fn default() -> Self {
        Self::linear()
    }
}

impl PressureCurve {
    /// Linear identity response (`y = x`).
    #[must_use]
    pub fn linear() -> Self {
        Self {
            points: [
                [0.0, 0.0],
                [1.0 / 3.0, 1.0 / 3.0],
                [2.0 / 3.0, 2.0 / 3.0],
                [1.0, 1.0],
            ],
        }
    }

    /// Constant full output (`y = 1.0`) regardless of pressure.
    #[must_use]
    pub fn flat_one() -> Self {
        Self {
            points: [[0.0, 1.0], [1.0 / 3.0, 1.0], [2.0 / 3.0, 1.0], [1.0, 1.0]],
        }
    }

    /// Samples a power curve `x^gamma` at the four control-point positions.
    #[must_use]
    pub fn from_gamma(gamma: f32) -> Self {
        let g = if gamma.is_finite() {
            gamma.clamp(0.05, 4.0)
        } else {
            1.0
        };
        let x1 = 1.0 / 3.0;
        let x2 = 2.0 / 3.0;
        Self {
            points: [
                [0.0, 0.0],
                [x1, x1.powf(g).clamp(0.0, 1.0)],
                [x2, x2.powf(g).clamp(0.0, 1.0)],
                [1.0, 1.0],
            ],
        }
    }

    /// Returns a sanitized copy with finite `[0, 1]` coordinates and strictly ordered X positions.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let clamp01 = |v: f32, fallback: f32| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                fallback
            }
        };
        let x1 = clamp01(self.points[1][0], 1.0 / 3.0).clamp(0.02, 0.96);
        let x2 = clamp01(self.points[2][0], 2.0 / 3.0).clamp(x1 + 0.02, 0.98);
        Self {
            points: [
                [0.0, clamp01(self.points[0][1], 0.0)],
                [x1, clamp01(self.points[1][1], x1)],
                [x2, clamp01(self.points[2][1], x2)],
                [1.0, clamp01(self.points[3][1], 1.0)],
            ],
        }
    }

    /// Evaluates the curve at normalized `pressure` using Fritsch-Carlson monotone cubic Hermite interpolation.
    #[must_use]
    pub fn eval(&self, pressure: f32) -> f32 {
        let p = if pressure.is_finite() {
            pressure.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let pts = self.sanitized().points;
        let h = [
            (pts[1][0] - pts[0][0]).max(1e-5),
            (pts[2][0] - pts[1][0]).max(1e-5),
            (pts[3][0] - pts[2][0]).max(1e-5),
        ];
        let d = [
            (pts[1][1] - pts[0][1]) / h[0],
            (pts[2][1] - pts[1][1]) / h[1],
            (pts[3][1] - pts[2][1]) / h[2],
        ];
        let mut m = [
            d[0],
            if d[0] * d[1] <= 0.0 {
                0.0
            } else {
                0.5 * (d[0] + d[1])
            },
            if d[1] * d[2] <= 0.0 {
                0.0
            } else {
                0.5 * (d[1] + d[2])
            },
            d[2],
        ];
        // Fritsch-Carlson monotonicity limiter prevents cubic overshoot outside control points.
        for k in 0..3 {
            if d[k].abs() < 1e-6 {
                m[k] = 0.0;
                m[k + 1] = 0.0;
            } else {
                let a = m[k] / d[k];
                let b = m[k + 1] / d[k];
                let mag_sq = a * a + b * b;
                if mag_sq > 9.0 {
                    let tau = 3.0 / mag_sq.sqrt();
                    m[k] = tau * a * d[k];
                    m[k + 1] = tau * b * d[k];
                }
            }
        }
        let seg = if p < pts[1][0] {
            0
        } else if p < pts[2][0] {
            1
        } else {
            2
        };
        let t = ((p - pts[seg][0]) / h[seg]).clamp(0.0, 1.0);
        let t2 = t * t;
        let t3 = t2 * t;
        let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        let h10 = t3 - 2.0 * t2 + t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        let h11 = t3 - t2;
        let y = h00 * pts[seg][1]
            + h10 * h[seg] * m[seg]
            + h01 * pts[seg + 1][1]
            + h11 * h[seg] * m[seg + 1];
        y.clamp(0.0, 1.0)
    }
}

/// Per-channel stylus pressure response curves for a brush preset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrushPressureCurves {
    pub size: PressureCurve,
    pub opacity: PressureCurve,
    pub flow: PressureCurve,
    pub pickup: PressureCurve,
}

impl Default for BrushPressureCurves {
    fn default() -> Self {
        Self {
            size: PressureCurve::from_gamma(0.7),
            opacity: PressureCurve::flat_one(),
            flow: PressureCurve::from_gamma(0.85),
            pickup: PressureCurve::flat_one(),
        }
    }
}

impl BrushPressureCurves {
    /// Upgrades legacy size/flow gamma exponents to full 4-curve structs.
    #[must_use]
    pub fn from_legacy_gammas(size_gamma: f32, flow_gamma: f32) -> Self {
        Self {
            size: PressureCurve::from_gamma(size_gamma),
            opacity: PressureCurve::flat_one(),
            flow: PressureCurve::from_gamma(flow_gamma),
            pickup: PressureCurve::flat_one(),
        }
    }

    /// Sanitizes all four curves.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            size: self.size.sanitized(),
            opacity: self.opacity.sanitized(),
            flow: self.flow.sanitized(),
            pickup: self.pickup.sanitized(),
        }
    }
}

/// Output of evaluating [`BrushTiltSettings::eval`] for a stylus tilt vector `[tilt_x, tilt_y]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TiltEval {
    /// Normalized tilt engagement in `[0.0, 1.0]` (`0` = upright/above threshold, `1` = flat).
    pub tilt_factor: f32,
    pub size_mul: f32,
    pub opacity_mul: f32,
    pub roundness_mul: f32,
    pub hardness_delta: f32,
    /// Azimuth direction angle in radians (including offset) when azimuth follow is active.
    pub azimuth_angle_rad: Option<f32>,
}

impl Default for TiltEval {
    fn default() -> Self {
        Self {
            tilt_factor: 0.0,
            size_mul: 1.0,
            opacity_mul: 1.0,
            roundness_mul: 1.0,
            hardness_delta: 0.0,
            azimuth_angle_rad: None,
        }
    }
}

/// Brush dynamics driven by stylus **Tilt Altitude** (angle from canvas) and
/// **Tilt Azimuth** (compass orientation around vertical).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrushTiltSettings {
    /// Master enable for stylus tilt modulation.
    pub enabled: bool,
    /// Altitude angle threshold in degrees (`5..=90`); tilting below this engages modulation.
    pub altitude_angle_deg: f32,
    /// Relative radius multiplier added at full tilt (`-1.0..=2.0`).
    pub altitude_size: f32,
    /// Relative opacity multiplier added at full tilt (`-1.0..=1.0`).
    pub altitude_opacity: f32,
    /// Amount of roundness flattening at full tilt (`0.0..=1.0`).
    pub altitude_roundness: f32,
    /// Hardness offset added at full tilt (`-1.0..=1.0`).
    pub altitude_hardness: f32,
    /// Rotate brush tip to follow stylus azimuth angle.
    pub azimuth_follow: bool,
    /// Extra rotation offset in degrees applied when following azimuth (`-180..=180`).
    pub azimuth_offset_deg: f32,
    /// Blend strength for azimuth rotation (`0.0..=1.0`).
    pub azimuth_strength: f32,
}

impl Default for BrushTiltSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            altitude_angle_deg: 60.0,
            altitude_size: 0.0,
            altitude_opacity: 0.0,
            altitude_roundness: 0.0,
            altitude_hardness: 0.0,
            azimuth_follow: false,
            azimuth_offset_deg: 0.0,
            azimuth_strength: 1.0,
        }
    }
}

impl BrushTiltSettings {
    /// Clamps all tilt parameters to finite, valid ranges.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let finite_clamp = |v: f32, lo: f32, hi: f32, fb: f32| {
            if v.is_finite() { v.clamp(lo, hi) } else { fb }
        };
        Self {
            enabled: self.enabled,
            altitude_angle_deg: finite_clamp(self.altitude_angle_deg, 5.0, 90.0, 60.0),
            altitude_size: finite_clamp(self.altitude_size, -1.0, 2.0, 0.0),
            altitude_opacity: finite_clamp(self.altitude_opacity, -1.0, 1.0, 0.0),
            altitude_roundness: finite_clamp(self.altitude_roundness, 0.0, 1.0, 0.0),
            altitude_hardness: finite_clamp(self.altitude_hardness, -1.0, 1.0, 0.0),
            azimuth_follow: self.azimuth_follow,
            azimuth_offset_deg: finite_clamp(self.azimuth_offset_deg, -180.0, 180.0, 0.0),
            azimuth_strength: finite_clamp(self.azimuth_strength, 0.0, 1.0, 1.0),
        }
    }

    /// Evaluates altitude and azimuth modulation for normalized stylus tilt `[tilt_x, tilt_y]`.
    #[must_use]
    pub fn eval(&self, tilt: [f32; 2]) -> TiltEval {
        let s = self.sanitized();
        if !s.enabled {
            return TiltEval::default();
        }
        let tx = if tilt[0].is_finite() { tilt[0] } else { 0.0 };
        let ty = if tilt[1].is_finite() { tilt[1] } else { 0.0 };
        let mag = (tx * tx + ty * ty).sqrt().clamp(0.0, 1.0);
        let altitude_deg = mag.acos().to_degrees();
        let threshold = s.altitude_angle_deg.clamp(5.0, 90.0);
        let tilt_factor = ((threshold - altitude_deg) / threshold).clamp(0.0, 1.0);
        let azimuth_angle_rad = if s.azimuth_follow && mag > 0.03 {
            Some(ty.atan2(tx) + s.azimuth_offset_deg.to_radians())
        } else {
            None
        };
        TiltEval {
            tilt_factor,
            size_mul: (1.0 + s.altitude_size * tilt_factor).clamp(0.1, 3.0),
            opacity_mul: (1.0 + s.altitude_opacity * tilt_factor).clamp(0.05, 1.0),
            roundness_mul: (1.0 - s.altitude_roundness * tilt_factor).clamp(0.05, 1.0),
            hardness_delta: s.altitude_hardness * tilt_factor,
            azimuth_angle_rad,
        }
    }
}

/// Tunable parameters of a brush preset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrushPresetParams {
    /// Base dab radius in canvas pixels at full pressure.
    pub radius_px: f32,
    /// Dab spacing as a fraction of [`Self::radius_px`].
    pub spacing_ratio: f32,
    /// Maximum per-dab opacity, `[0.0, 1.0]`.
    pub opacity: f32,
    /// Paint deposited per dab, `[0.0, 1.0]`.
    pub flow: f32,
    /// How wet the brush lays paint down, `[0.0, 1.0]`.
    pub wetness: f32,
    /// How fast the reservoir picks up wet surface pigment, `[0.0, 1.0]`.
    pub pickup_rate: f32,
    /// Paint consumed per pixel traveled by the brush tip.
    pub depletion_rate: f32,
    /// Dab edge hardness, `[0.0, 1.0]` (0 = soft airbrush, 1 = hard edge).
    pub hardness: f32,
    /// Exponent mapping stylus pressure -> dab radius.
    pub pressure_size_curve: f32,
    /// Exponent mapping stylus pressure -> dab flow.
    pub pressure_flow_curve: f32,
}

impl Default for BrushPresetParams {
    fn default() -> Self {
        Self {
            radius_px: 12.0,
            spacing_ratio: 0.25,
            opacity: 0.9,
            flow: 0.6,
            wetness: 0.3,
            pickup_rate: 0.5,
            depletion_rate: 0.02,
            hardness: 0.8,
            pressure_size_curve: 0.7,
            pressure_flow_curve: 0.5,
        }
    }
}

/// The paint loaded on the brush and how much of it is left.
#[derive(Debug, Clone, PartialEq)]
pub struct BrushReservoir {
    /// Linear-RGBA color currently on the brush.
    pub loaded_color: [f32; 4],
    /// Remaining paint, `[0.0, 1.0]`.
    pub paint_remaining: f32,
    /// Total distance traveled by the brush tip, in pixels.
    pub distance_traveled_px: f32,
}

impl Default for BrushReservoir {
    fn default() -> Self {
        Self::new()
    }
}

impl BrushReservoir {
    /// Creates an empty (transparent-black, dry) reservoir.
    #[must_use]
    pub fn new() -> Self {
        Self {
            loaded_color: [0.0; 4],
            paint_remaining: 0.0,
            distance_traveled_px: 0.0,
        }
    }

    /// Loads `color` onto the brush with `amount` paint remaining, clamped
    /// to `[0.0, 1.0]`.
    pub fn load(&mut self, color: [f32; 4], amount: f32) {
        self.loaded_color = color;
        self.paint_remaining = amount.clamp(0.0, 1.0);
    }

    /// Advances the brush by `dt_px` pixels of travel.
    ///
    /// Depletes [`Self::paint_remaining`] by `depletion_rate * dt_px`
    /// (never below zero), accumulates [`Self::distance_traveled_px`], and
    /// — while paint remains — mixes the wet surface pigment into
    /// [`Self::loaded_color`] via [`wet_pickup`].
    pub fn step_pickup_and_deplete(
        &mut self,
        params: &BrushPresetParams,
        dt_px: f32,
        surface: Option<WetSurface>,
    ) -> f32 {
        let dt = dt_px.max(0.0);
        self.paint_remaining = (self.paint_remaining - params.depletion_rate * dt).max(0.0);
        self.distance_traveled_px += dt;
        if self.paint_remaining > 0.0
            && let Some(surface) = surface
        {
            self.loaded_color = wet_pickup(self.loaded_color, &surface, params.pickup_rate);
        }
        self.paint_remaining
    }
}

/// A single stylus/touch sample along a stroke.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StylusPoint {
    /// Canvas-pixel position.
    pub pos: glam::Vec2,
    /// Normalized stylus pressure, `[0.0, 1.0]`.
    pub pressure: f32,
    /// Pen tilt as reported by the OS (x/y tilt axes).
    pub tilt: glam::Vec2,
    /// Sample timestamp in milliseconds.
    pub timestamp_ms: u64,
}

impl StylusPoint {
    /// Convenience constructor with zero tilt and an explicit timestamp.
    #[must_use]
    pub fn new(pos: glam::Vec2, pressure: f32, timestamp_ms: u64) -> Self {
        Self {
            pos,
            pressure,
            tilt: glam::Vec2::ZERO,
            timestamp_ms,
        }
    }
}

/// One evaluated brush dab, laid out for direct upload to the GPU compute
/// pipeline (shader `paint_dab.wgsl`).
///
/// Twelve `f32`s, 48 bytes, [`Pod`] + [`Zeroable`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct BrushDabGpu {
    /// Dab center in canvas pixels.
    pub pos: [f32; 2],
    /// Dab radius in canvas pixels (already pressure-scaled).
    pub radius: f32,
    /// Edge hardness, `[0.0, 1.0]`.
    pub hardness: f32,
    /// Linear-RGBA dab color (after wet pickup).
    pub color: [f32; 4],
    /// Per-dab paint deposit, `[0.0, 1.0]`.
    pub flow: f32,
    /// Wetness laid down by this dab, `[0.0, 1.0]`.
    pub wetness: f32,
    /// Impasto (texture height) deposited by this dab.
    pub impasto: f32,
    /// How strongly this dab mixes with wet canvas pigment, `[0.0, 1.0]`.
    pub pickup_mix: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLUE: [f32; 4] = [0.02, 0.08, 0.85, 1.0];
    const YELLOW: [f32; 4] = [0.95, 0.85, 0.02, 1.0];

    fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn dab_gpu_layout_is_48_bytes() {
        assert_eq!(std::mem::size_of::<BrushDabGpu>(), 48);
        assert_eq!(std::mem::align_of::<BrushDabGpu>(), 4);
        let d = BrushDabGpu::zeroed();
        assert_eq!(d.pos, [0.0; 2]);
        assert_eq!(d.color, [0.0; 4]);
    }

    #[test]
    fn reservoir_load_sets_color_and_clamps_amount() {
        let mut r = BrushReservoir::new();
        assert_eq!(r.loaded_color, [0.0; 4]);
        assert_eq!(r.paint_remaining, 0.0);
        assert_eq!(r.distance_traveled_px, 0.0);

        r.load(BLUE, 1.5);
        assert_eq!(r.loaded_color, BLUE);
        assert_eq!(r.paint_remaining, 1.0);

        r.load(YELLOW, -2.0);
        assert_eq!(r.loaded_color, YELLOW);
        assert_eq!(r.paint_remaining, 0.0);
    }

    #[test]
    fn depletion_scales_with_distance_and_clamps_at_zero() {
        let mut r = BrushReservoir::new();
        r.load(BLUE, 1.0);
        let params = BrushPresetParams {
            depletion_rate: 0.1,
            ..Default::default()
        };

        let remaining = r.step_pickup_and_deplete(&params, 5.0, None);
        assert_eq!(remaining, 0.5);
        assert_eq!(r.distance_traveled_px, 5.0);

        let remaining = r.step_pickup_and_deplete(&params, 10.0, None);
        assert_eq!(remaining, 0.0);
        assert_eq!(r.distance_traveled_px, 15.0);

        let remaining = r.step_pickup_and_deplete(&params, -3.0, None);
        assert_eq!(remaining, 0.0);
        assert_eq!(r.distance_traveled_px, 15.0);
    }

    #[test]
    fn wet_surface_shifts_blue_toward_green() {
        let mut r = BrushReservoir::new();
        r.load(BLUE, 1.0);
        let params = BrushPresetParams {
            pickup_rate: 0.5,
            ..Default::default()
        };
        let wet = WetSurface {
            wetness: 1.0,
            pigment: YELLOW,
        };
        r.step_pickup_and_deplete(&params, 2.0, Some(wet));

        let c = r.loaded_color;
        assert!(c[1] > c[0] && c[1] > c[2], "expected green, got {c:?}");
        assert!(c[1] > BLUE[1], "green should increase, got {c:?}");
        assert!(c[2] < BLUE[2], "blue should decrease, got {c:?}");
    }

    #[test]
    fn dry_surface_keeps_loaded_color_unchanged() {
        let mut r = BrushReservoir::new();
        r.load(BLUE, 1.0);
        let params = BrushPresetParams {
            pickup_rate: 1.0,
            ..Default::default()
        };
        let dry = WetSurface {
            wetness: 0.0,
            pigment: YELLOW,
        };
        r.step_pickup_and_deplete(&params, 2.0, Some(dry));
        assert_eq!(r.loaded_color, BLUE);
    }

    #[test]
    fn zero_pickup_rate_keeps_loaded_color_unchanged() {
        let mut r = BrushReservoir::new();
        r.load(BLUE, 1.0);
        let params = BrushPresetParams {
            pickup_rate: 0.0,
            ..Default::default()
        };
        let wet = WetSurface {
            wetness: 1.0,
            pigment: YELLOW,
        };
        r.step_pickup_and_deplete(&params, 2.0, Some(wet));
        assert_eq!(r.loaded_color, BLUE);
    }

    #[test]
    fn empty_reservoir_does_not_pick_up() {
        let mut r = BrushReservoir::new();
        r.load(BLUE, 0.0);
        let params = BrushPresetParams {
            pickup_rate: 1.0,
            ..Default::default()
        };
        let wet = WetSurface {
            wetness: 1.0,
            pigment: YELLOW,
        };
        r.step_pickup_and_deplete(&params, 2.0, Some(wet));
        assert_eq!(r.loaded_color, BLUE);
    }

    #[test]
    fn stylus_point_constructor_defaults_tilt() {
        let p = StylusPoint::new(glam::Vec2::new(3.0, 4.0), 0.7, 123);
        assert_eq!(p.pos, glam::Vec2::new(3.0, 4.0));
        assert_eq!(p.pressure, 0.7);
        assert_eq!(p.tilt, glam::Vec2::ZERO);
        assert_eq!(p.timestamp_ms, 123);
        assert!(approx_eq(p.pressure, 0.7, 1e-6));
    }

    #[test]
    fn pressure_curve_monotone_eval_and_sanitize() {
        let lin = PressureCurve::linear();
        for p in [0.0, 0.25, 0.5, 0.75, 1.0] {
            assert!(approx_eq(lin.eval(p), p, 1e-4));
        }

        let flat = PressureCurve::flat_one();
        assert!(approx_eq(flat.eval(0.1), 1.0, 1e-5));
        assert!(approx_eq(flat.eval(0.9), 1.0, 1e-5));

        let bad = PressureCurve {
            points: [[0.5, -2.0], [0.9, 0.2], [0.1, 1.5], [0.2, f32::NAN]],
        }
        .sanitized();
        assert_eq!(bad.points[0][0], 0.0);
        assert_eq!(bad.points[3][0], 1.0);
        assert!(bad.points[1][0] < bad.points[2][0]);
        assert!(bad.points[0][1] >= 0.0 && bad.points[0][1] <= 1.0);
        assert!(bad.points[2][1] >= 0.0 && bad.points[2][1] <= 1.0);

        // Steep step stays bounded in [0, 1] without overshoot.
        let step = PressureCurve {
            points: [[0.0, 0.0], [0.45, 0.0], [0.55, 1.0], [1.0, 1.0]],
        };
        for i in 0..=50 {
            let y = step.eval(i as f32 / 50.0);
            assert!((0.0..=1.0).contains(&y), "overshoot {y} at step {i}");
        }
    }

    #[test]
    fn tilt_settings_eval_altitude_and_azimuth() {
        let disabled = BrushTiltSettings::default();
        assert_eq!(disabled.eval([0.8, 0.2]), TiltEval::default());

        let cfg = BrushTiltSettings {
            enabled: true,
            altitude_angle_deg: 60.0,
            altitude_size: 1.0,
            altitude_opacity: -0.5,
            altitude_roundness: 0.6,
            altitude_hardness: -0.4,
            azimuth_follow: true,
            azimuth_offset_deg: 90.0,
            azimuth_strength: 1.0,
        };
        // Upright pen (mag = 0) -> no altitude engagement, no azimuth.
        let up = cfg.eval([0.0, 0.0]);
        assert!(approx_eq(up.tilt_factor, 0.0, 1e-5));
        assert!(up.azimuth_angle_rad.is_none());

        // Flat pen pointing +X -> full tilt engagement, azimuth = 0 + 90 deg = PI/2.
        let flat = cfg.eval([1.0, 0.0]);
        assert!(approx_eq(flat.tilt_factor, 1.0, 1e-4));
        assert!(approx_eq(flat.size_mul, 2.0, 1e-4));
        assert!(approx_eq(flat.opacity_mul, 0.5, 1e-4));
        assert!(approx_eq(flat.roundness_mul, 0.4, 1e-4));
        assert!(approx_eq(flat.hardness_delta, -0.4, 1e-4));
        let az = flat.azimuth_angle_rad.unwrap();
        assert!(approx_eq(az, std::f32::consts::FRAC_PI_2, 1e-4));
    }
}
