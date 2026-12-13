//! Color types and pigment mixing interfaces.
//!
//! [`LinearRgba`] is the canonical pixel representation (linear-light RGBA
//! with sRGB transfer helpers), and the [`ColorMixer`] trait defines the
//! contract that both the realistic brush engine (Phase 1) and the
//! "pick in-between color" picker will build on.
//!
//! Phase 1 adds:
//! - [`kubelka_munk`]: an 8-band Kubelka-Munk spectral pigment model so
//!   `MixMode::Pigment` produces physically plausible subtractive mixes
//!   (blue + yellow -> vibrant green, not gray).
//! - [`picker`]: the interactive [`picker::BetweenColorPicker`] state.

pub mod kubelka_munk;
pub mod picker;

pub use picker::BetweenColorPicker;

/// Linear-light RGBA color, suitable for GPU uniform/storage buffers.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LinearRgba {
    /// Linear red channel in `[0.0, 1.0]`.
    pub r: f32,
    /// Linear green channel in `[0.0, 1.0]`.
    pub g: f32,
    /// Linear blue channel in `[0.0, 1.0]`.
    pub b: f32,
    /// Alpha in `[0.0, 1.0]`.
    pub a: f32,
}

impl LinearRgba {
    /// Converts 8-bit sRGB components to linear-light RGBA.
    ///
    /// Uses the exact IEC 61966-2-1 piecewise sRGB transfer curve
    /// (not a `powf(2.2)` approximation).
    #[must_use]
    pub fn from_srgb_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: srgb_to_linear(r as f32 / 255.0),
            g: srgb_to_linear(g as f32 / 255.0),
            b: srgb_to_linear(b as f32 / 255.0),
            a: a as f32 / 255.0,
        }
    }

    /// Converts to 8-bit sRGB components with round-to-nearest rounding.
    ///
    /// The inverse transfer function of [`Self::from_srgb_u8`]; alpha is
    /// stored linearly (not gamma-encoded), per convention.
    #[must_use]
    pub fn to_srgb_u8(self) -> [u8; 4] {
        [
            linear_to_srgb_u8(self.r),
            linear_to_srgb_u8(self.g),
            linear_to_srgb_u8(self.b),
            (self.a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    }
}

/// Converts a normalized sRGB component in `[0.0, 1.0]` to linear light.
#[must_use]
pub fn srgb_to_linear(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts a normalized linear-light component in `[0.0, 1.0]` to sRGB.
#[must_use]
pub fn linear_to_srgb(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

fn linear_to_srgb_u8(c: f32) -> u8 {
    (linear_to_srgb(c.clamp(0.0, 1.0)) * 255.0)
        .round()
        .min(255.0) as u8
}

/// Color interpolation space used by [`ColorMixer::mix`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixMode {
    /// Perceptually uniform Oklab interpolation (Bjorn Ottosson).
    Oklab,
    /// Subtractive pigment mixing via the 8-band Kubelka-Munk spectral
    /// model implemented in [`crate::kubelka_munk`].
    Pigment,
}

/// Contract for color mixing operations.
///
/// Implementations must be total: any finite `t` (even out of range) must
/// produce a finite [`LinearRgba`].
pub trait ColorMixer {
    /// Mixes `a` into `b` with weight `t`, clamped to `[0.0, 1.0]`.
    ///
    /// `t = 0.0` returns `a`, `t = 1.0` returns `b`.
    fn mix(&self, a: LinearRgba, b: LinearRgba, t: f32, mode: MixMode) -> LinearRgba;

    /// Convenience wrapper mixing at `t = 0.5`.
    fn midpoint(&self, a: LinearRgba, b: LinearRgba, mode: MixMode) -> LinearRgba {
        self.mix(a, b, 0.5, mode)
    }
}

/// Default mixer: Oklab for [`MixMode::Oklab`]; the Kubelka-Munk spectral
/// solver for [`MixMode::Pigment`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultColorMixer;

impl ColorMixer for DefaultColorMixer {
    fn mix(&self, a: LinearRgba, b: LinearRgba, t: f32, mode: MixMode) -> LinearRgba {
        let t = t.clamp(0.0, 1.0);
        match mode {
            MixMode::Oklab => mix_oklab(a, b, t),
            MixMode::Pigment => crate::kubelka_munk::mix_pigment(a, b, t),
        }
    }
}

fn mix_oklab(a: LinearRgba, b: LinearRgba, t: f32) -> LinearRgba {
    let la = linear_to_oklab([a.r, a.g, a.b]);
    let lb = linear_to_oklab([b.r, b.g, b.b]);
    let mixed = [
        la[0] + (lb[0] - la[0]) * t,
        la[1] + (lb[1] - la[1]) * t,
        la[2] + (lb[2] - la[2]) * t,
    ];
    let rgb = oklab_to_linear(mixed);
    LinearRgba {
        r: rgb[0].max(0.0),
        g: rgb[1].max(0.0),
        b: rgb[2].max(0.0),
        a: a.a + (b.a - a.a) * t,
    }
}

/// Linear RGB -> Oklab using Bjorn Ottosson's standard matrices.
#[allow(clippy::excessive_precision)] // Published Oklab constants; truncating would shift color accuracy.
pub(crate) fn linear_to_oklab(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    let l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b;
    let m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b;
    let s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b;

    let l_cbrt = cbrt(l);
    let m_cbrt = cbrt(m);
    let s_cbrt = cbrt(s);

    [
        0.2104542553 * l_cbrt + 0.7936177850 * m_cbrt - 0.0040720468 * s_cbrt,
        1.9779984951 * l_cbrt - 2.4285922050 * m_cbrt + 0.4505937099 * s_cbrt,
        0.0259040371 * l_cbrt + 0.7827717662 * m_cbrt - 0.8086757660 * s_cbrt,
    ]
}

/// Oklab -> linear RGB (inverse of [`linear_to_oklab`]).
#[allow(clippy::excessive_precision)] // Published Oklab constants; truncating would shift color accuracy.
pub(crate) fn oklab_to_linear(ok: [f32; 3]) -> [f32; 3] {
    let [l_o, a_o, b_o] = ok;
    let l_ = l_o + 0.3963377774 * a_o + 0.2158037573 * b_o;
    let m_ = l_o - 0.1055613458 * a_o - 0.0638541728 * b_o;
    let s_ = l_o - 0.0894841775 * a_o - 1.2914855480 * b_o;

    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;

    [
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ]
}

fn cbrt(x: f32) -> f32 {
    // `f32::cbrt` handles negatives correctly (odd root), unlike powf.
    x.cbrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn srgb_round_trip_all_u8_values() {
        for v in 0u8..=255 {
            let color = LinearRgba::from_srgb_u8(v, v, v, v);
            let back = color.to_srgb_u8();
            assert_eq!(back[0], v, "r channel failed at {v}");
            assert_eq!(back[1], v, "g channel failed at {v}");
            assert_eq!(back[2], v, "b channel failed at {v}");
            assert_eq!(back[3], v, "a channel failed at {v}");
        }
    }

    #[test]
    fn from_srgb_u8_matches_piecewise_curve() {
        // Below the knee: linear segment.
        let c = LinearRgba::from_srgb_u8(10, 0, 0, 255);
        assert!(approx_eq(c.r, (10.0 / 255.0) / 12.92, 1e-6));
        // Above the knee: power segment.
        let c = LinearRgba::from_srgb_u8(128, 255, 1, 255);
        let x: f32 = 128.0 / 255.0;
        assert!(approx_eq(c.r, ((x + 0.055) / 1.055).powf(2.4), 1e-6));
        assert!(approx_eq(c.g, 1.0, 1e-6));
    }

    #[test]
    fn mix_endpoints_and_clamping() {
        let mixer = DefaultColorMixer;
        let a = LinearRgba::from_srgb_u8(200, 30, 30, 255);
        let b = LinearRgba::from_srgb_u8(30, 30, 200, 128);

        for mode in [MixMode::Oklab, MixMode::Pigment] {
            let at_a = mixer.mix(a, b, 0.0, mode);
            let at_b = mixer.mix(a, b, 1.0, mode);
            // Endpoints match within float round-trip error; alpha is exact.
            assert!(
                approx_eq(at_a.r, a.r, 1e-5)
                    && approx_eq(at_a.g, a.g, 1e-5)
                    && approx_eq(at_a.b, a.b, 1e-5)
            );
            assert_eq!(at_a.a, a.a);
            assert!(
                approx_eq(at_b.r, b.r, 1e-5)
                    && approx_eq(at_b.g, b.g, 1e-5)
                    && approx_eq(at_b.b, b.b, 1e-5)
            );
            assert_eq!(at_b.a, b.a);
            // Out-of-range t clamps cleanly to the endpoints.
            assert_eq!(mixer.mix(a, b, -0.5, mode), at_a);
            assert_eq!(mixer.mix(a, b, 1.5, mode), at_b);
            // Midpoint stays finite and preserves alpha interpolation.
            let mid = mixer.mix(a, b, 0.5, mode);
            assert!(mid.r.is_finite() && mid.g.is_finite() && mid.b.is_finite());
            assert!(approx_eq(mid.a, (255.0 + 128.0) / 2.0 / 255.0, 1e-6));
        }
    }

    #[test]
    fn midpoint_blue_yellow_is_valid() {
        let mixer = DefaultColorMixer;
        let blue = LinearRgba::from_srgb_u8(0, 0, 255, 255);
        let yellow = LinearRgba::from_srgb_u8(255, 255, 0, 255);
        let mid = mixer.midpoint(blue, yellow, MixMode::Oklab);

        assert!(mid.r.is_finite() && mid.g.is_finite() && mid.b.is_finite() && mid.a.is_finite());
        assert_eq!(mid.a, 1.0); // alpha preserved (both opaque)
        // The midpoint must be a real chromatic color, not desaturated gray.
        let [r8, g8, b8, _] = mid.to_srgb_u8();
        assert!(r8 != g8 || g8 != b8);
    }

    #[test]
    fn linear_rgba_is_pod() {
        assert_eq!(std::mem::size_of::<LinearRgba>(), 16);
        assert_eq!(std::mem::align_of::<LinearRgba>(), 4);
    }
}
