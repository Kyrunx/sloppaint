//! Wet-paint simulation primitives: the per-pixel surface medium, brush
//! reservoir state, and the stylus/dab data contracts shared with the GPU
//! paint pipeline (Phase 1.3).
//!
//! Everything here is pure data plus pure math: no GPU or windowing types,
//! so the wet-paint model stays unit-testable headlessly.

use bytemuck::{Pod, Zeroable};
use paint_pigment::{ColorMixer, DefaultColorMixer, LinearRgba, MixMode};

/// Per-pixel surface state stored alongside each canvas pixel.
///
/// The layout mirrors the GPU storage buffer used by the compute paint
/// pipeline: four `f32`s, 16 bytes, [`Pod`] + [`Zeroable`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct SurfaceMedium {
    /// How wet the paint is, `[0.0, 1.0]`. Wet paint mixes with fresh dabs
    /// (see [`wet_pickup`]); drying over time is a later phase.
    pub wetness: f32,
    /// Paint thickness / texture height accumulated by dabs.
    pub impasto: f32,
    /// How much pigment is loaded into the medium (drives pickup tint).
    pub pigment_load: f32,
    /// Explicit padding so the struct is exactly 16 bytes and stable across
    /// the CPU/GPU boundary.
    pub _pad: f32,
}

impl Default for SurfaceMedium {
    fn default() -> Self {
        Self::zeroed()
    }
}

/// State of the canvas surface directly under the brush tip.
///
/// Built by the renderer from the tile medium plus the wet pixel color
/// before each pickup step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WetSurface {
    /// Wetness of the surface under the brush, `[0.0, 1.0]`.
    pub wetness: f32,
    /// Linear-RGBA pigment color currently wet on the surface.
    pub pigment: [f32; 4],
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
    ///
    /// Returns the remaining paint fraction after the step. Negative
    /// `dt_px` values are ignored (the brush cannot travel backwards in
    /// time).
    pub fn step_pickup_and_deplete(
        &mut self,
        params: &BrushPresetParams,
        dt_px: f32,
        surface: Option<WetSurface>,
    ) -> f32 {
        let dt = dt_px.max(0.0);
        self.paint_remaining = (self.paint_remaining - params.depletion_rate * dt).max(0.0);
        self.distance_traveled_px += dt;
        // A dry brush (no paint left) cannot pick anything up.
        if self.paint_remaining > 0.0
            && let Some(surface) = surface
        {
            self.loaded_color = wet_pickup(self.loaded_color, &surface, params.pickup_rate);
        }
        self.paint_remaining
    }
}

/// Mixes the wet pigment under the brush into the brush color.
///
/// Returns `brush` unchanged when the surface is dry (`wetness <= 0`) or
/// `pickup_rate` is zero; otherwise performs a Kubelka-Munk pigment mix
/// weighted by `wetness * pickup_rate`. This is what makes a blue brush
/// crossing a wet yellow stroke come out green.
pub fn wet_pickup(brush: [f32; 4], surface: &WetSurface, pickup_rate: f32) -> [f32; 4] {
    let amount = surface.wetness.clamp(0.0, 1.0) * pickup_rate.clamp(0.0, 1.0);
    if amount <= 0.0 {
        return brush;
    }
    let mixer = DefaultColorMixer;
    let mixed = mixer.mix(
        LinearRgba {
            r: brush[0],
            g: brush[1],
            b: brush[2],
            a: brush[3],
        },
        LinearRgba {
            r: surface.pigment[0],
            g: surface.pigment[1],
            b: surface.pigment[2],
            a: surface.pigment[3],
        },
        amount,
        MixMode::Pigment,
    );
    [mixed.r, mixed.g, mixed.b, mixed.a]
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
/// pipeline (Phase 1.3 shader `paint_dab.wgsl`).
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

    // The same spectra used by the proven Kubelka-Munk green-dominance test
    // in `paint_pigment`: mixing them 50/50 yields a green-dominant color.
    const BLUE: [f32; 4] = [0.02, 0.08, 0.85, 1.0];
    const YELLOW: [f32; 4] = [0.95, 0.85, 0.02, 1.0];

    fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn surface_medium_is_16_byte_pod() {
        assert_eq!(std::mem::size_of::<SurfaceMedium>(), 16);
        assert_eq!(std::mem::align_of::<SurfaceMedium>(), 4);
        let m = SurfaceMedium::default();
        assert_eq!(
            (m.wetness, m.impasto, m.pigment_load, m._pad),
            (0.0, 0.0, 0.0, 0.0)
        );
        assert_eq!(m, SurfaceMedium::zeroed());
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

        // Negative travel is ignored: no paint resurrected, no distance.
        let remaining = r.step_pickup_and_deplete(&params, -3.0, None);
        assert_eq!(remaining, 0.0);
        assert_eq!(r.distance_traveled_px, 15.0);
    }

    #[test]
    fn wet_surface_shifts_blue_toward_green() {
        let mut r = BrushReservoir::new();
        r.load(BLUE, 1.0);
        let params = BrushPresetParams {
            // Mix amount = wetness * pickup_rate = 1.0 * 0.5 = 0.5, the
            // exact midpoint proven green-dominant in `paint_pigment`
            // (1.0 would short-circuit to a full reload of the surface
            // pigment, which is the endpoint contract of `mix_pigment`).
            pickup_rate: 0.5,
            ..Default::default()
        };
        let wet = WetSurface {
            wetness: 1.0,
            pigment: YELLOW,
        };
        r.step_pickup_and_deplete(&params, 2.0, Some(wet));

        let c = r.loaded_color;
        // Green-dominant, exactly the Kubelka-Munk blue+yellow behavior.
        assert!(c[1] > c[0] && c[1] > c[2], "expected green, got {c:?}");
        // Green rose, blue dropped versus the original blue load.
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
        r.load(BLUE, 0.0); // color loaded but zero paint left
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
    fn partial_pickup_blends_partway() {
        let surface = WetSurface {
            wetness: 0.5,
            pigment: YELLOW,
        };
        let full = wet_pickup(BLUE, &surface, 1.0);
        let half = wet_pickup(BLUE, &surface, 0.5);
        // More pickup -> further from pure blue toward the green mix.
        assert!(full[1] > half[1], "more pickup should add green");
        assert!(full[2] < half[2], "more pickup should consume blue");
        // Both stay finite and in range.
        for c in [full, half] {
            assert!(c.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        }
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
}
