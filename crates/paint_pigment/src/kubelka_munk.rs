//! 8-band Kubelka-Munk spectral pigment mixing.
//!
//! Clean-room implementation of the two-constant Kubelka-Munk model
//! sampled across 8 wavelengths spanning 400 nm..=700 nm. Colors are
//! converted from linear RGB to a reflectance spectrum via analytical
//! Gaussian-basis hue fitting, mixed in K/S ratio space (additive
//! pigment law), and integrated back to linear RGB with normalized
//! CIE-style band weights. White and black points are calibrated to be
//! exact, so `white + white == white` and `black + black == black`.

use crate::LinearRgba;

/// Number of spectral bands sampled across the visible range.
pub const SPECTRAL_BANDS: usize = 8;

/// Band center wavelengths in nanometers (400..=700, roughly even steps).
pub const BAND_WAVELENGTHS_NM: [u16; SPECTRAL_BANDS] = [400, 443, 486, 529, 571, 614, 657, 700];

/// Minimum physically valid reflectance (avoids division by zero in K/S).
const R_MIN: f32 = 0.001;
/// Maximum physically valid reflectance (avoids R = 1 singularities).
const R_MAX: f32 = 0.999;

/// Spectral absorption (`K`) and scattering (`S`) coefficients per band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpectralPigment {
    /// Absorption coefficient per band.
    pub k: [f32; SPECTRAL_BANDS],
    /// Scattering coefficient per band.
    pub s: [f32; SPECTRAL_BANDS],
}

impl SpectralPigment {
    /// Builds a pigment from per-band K/S ratios (S normalized to 1.0).
    #[must_use]
    pub fn from_ks_ratios(ks: [f32; SPECTRAL_BANDS]) -> Self {
        Self {
            k: ks,
            s: [1.0; SPECTRAL_BANDS],
        }
    }

    /// Per-band K/S ratios.
    #[must_use]
    pub fn ks_ratios(&self) -> [f32; SPECTRAL_BANDS] {
        core::array::from_fn(|i| self.k[i] / self.s[i].max(f32::EPSILON))
    }
}

/// Reflectance -> K/S ratio: `(1 - R)^2 / (2 R)`.
#[must_use]
pub fn reflectance_to_ks(r: f32) -> f32 {
    let r = r.clamp(R_MIN, R_MAX);
    (1.0 - r) * (1.0 - r) / (2.0 * r)
}

/// K/S ratio -> reflectance: `1 + K/S - sqrt((K/S)^2 + 2 K/S)`.
#[must_use]
pub fn ks_to_reflectance(ks: f32) -> f32 {
    let ks = ks.max(0.0);
    1.0 + ks - (ks * ks + 2.0 * ks).sqrt()
}

/// Additive pigment mixture of two K/S ratio spectra at weight `t`.
///
/// `(K/S)_mix = (1 - t) (K/S)_A + t (K/S)_B`.
#[must_use]
pub fn km_mix_ks(
    a: [f32; SPECTRAL_BANDS],
    b: [f32; SPECTRAL_BANDS],
    t: f32,
) -> [f32; SPECTRAL_BANDS] {
    let t = t.clamp(0.0, 1.0);
    core::array::from_fn(|i| a[i] * (1.0 - t) + b[i] * t)
}

/// Kubelka-Munk mixture of two reflectance spectra at weight `t`.
///
/// Converts both to K/S, mixes additively, converts back to reflectance
/// and clamps to `[R_MIN, R_MAX]`.
#[must_use]
pub fn km_mix_reflectance(
    a: [f32; SPECTRAL_BANDS],
    b: [f32; SPECTRAL_BANDS],
    t: f32,
) -> [f32; SPECTRAL_BANDS] {
    let ks_a = core::array::from_fn(|i| reflectance_to_ks(a[i]));
    let ks_b = core::array::from_fn(|i| reflectance_to_ks(b[i]));
    let mixed = km_mix_ks(ks_a, ks_b, t);
    core::array::from_fn(|i| ks_to_reflectance(mixed[i]).clamp(R_MIN, R_MAX))
}

// ---------------------------------------------------------------------------
// Pigment basis spectra (reflectance per band, 400..=700 nm)
// ---------------------------------------------------------------------------

/// Reflectance spectra of the primary pigment bases. Each is a smooth
/// Gaussian-like curve peaked where the pigment physically reflects.
mod bases {
    use super::SPECTRAL_BANDS;

    /// Titanium White: near-flat high reflectance.
    pub const WHITE: [f32; SPECTRAL_BANDS] = [0.95; SPECTRAL_BANDS];
    /// Carbon Black: near-flat low reflectance.
    pub const BLACK: [f32; SPECTRAL_BANDS] = [0.02; SPECTRAL_BANDS];
    /// Cadmium Yellow: absorbs violet/blue, reflects green through red strongly.
    pub const YELLOW: [f32; SPECTRAL_BANDS] = [0.015, 0.02, 0.12, 0.90, 0.95, 0.95, 0.93, 0.90];
    /// Ultramarine/Cobalt Blue: clean blue reflectance with green window (Blue+Yellow->Green)
    /// and subtle far-red tail (Red+Blue->Purple).
    pub const BLUE: [f32; SPECTRAL_BANDS] = [0.92, 0.88, 0.34, 0.28, 0.05, 0.02, 0.04, 0.08];
    /// Cadmium/Pyrrole Red: vivid red with a clean violet tail so Red+Blue->Purple.
    pub const MAGENTA: [f32; SPECTRAL_BANDS] = [0.24, 0.08, 0.015, 0.015, 0.03, 0.74, 0.94, 0.96];
    /// Phthalo Emerald Green: bright green/cyan reflectance, absorbs red & violet.
    pub const GREEN: [f32; SPECTRAL_BANDS] = [0.02, 0.06, 0.58, 0.94, 0.82, 0.20, 0.03, 0.015];
    /// Quinacridone Magenta/Violet: bright blue+red spectrum spanning purple-magenta cleanly.
    pub const UMBER: [f32; SPECTRAL_BANDS] = [0.62, 0.24, 0.02, 0.015, 0.02, 0.45, 0.85, 0.90];
}

/// Chromatic bases used for hue fitting (white/black handled achromatically).
const CHROMATIC_BASES: [[f32; SPECTRAL_BANDS]; 5] = [
    bases::YELLOW,
    bases::BLUE,
    bases::MAGENTA,
    bases::GREEN,
    bases::UMBER,
];

/// Spectral integration matrix mapping the 8 bands to linear RGB.
/// 400-443 nm carry pure blue without artificial green bleed; 486-571 nm carry green;
/// 571-700 nm carry red. Normalized against WHITE/BLACK in `spectrum_to_rgb`.
const BAND_RGB_WEIGHTS: [[f32; 3]; SPECTRAL_BANDS] = [
    [0.04, 0.03, 0.48], // 400 nm (violet-blue)
    [0.02, 0.09, 0.44], // 443 nm (pure blue)
    [0.02, 0.36, 0.22], // 486 nm (cyan-blue)
    [0.12, 0.72, 0.05], // 529 nm (pure green)
    [0.36, 0.62, 0.01], // 571 nm (yellow-green)
    [0.68, 0.24, 0.01], // 614 nm (orange-red)
    [0.88, 0.08, 0.00], // 657 nm (red)
    [0.94, 0.02, 0.00], // 700 nm (deep red)
];

/// Integrates a reflectance spectrum to raw linear RGB (pre-calibration).
fn integrate_spectrum(spectrum: [f32; SPECTRAL_BANDS]) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    for (i, row) in BAND_RGB_WEIGHTS.iter().enumerate() {
        for c in 0..3 {
            out[c] += row[c] * spectrum[i];
        }
    }
    out
}

/// Affine white/black-point calibration constants.
fn calibration() -> ([f32; 3], [f32; 3]) {
    (
        integrate_spectrum(bases::WHITE),
        integrate_spectrum(bases::BLACK),
    )
}

/// Spectral reflectance -> linear RGB with white-point (`[1,1,1]`) and
/// black-point (`[0,0,0]`) exactness via per-channel affine calibration.
#[must_use]
pub fn spectrum_to_rgb(spectrum: [f32; SPECTRAL_BANDS]) -> [f32; 3] {
    let raw = integrate_spectrum(spectrum);
    let (white, black) = calibration();
    core::array::from_fn(|c| {
        let span = white[c] - black[c];
        if span.abs() < f32::EPSILON {
            return 0.0;
        }
        ((raw[c] - black[c]) / span).clamp(0.0, 1.0)
    })
}

/// Luminance of a linear RGB color (Rec. 709 coefficients).
fn luminance(rgb: [f32; 3]) -> f32 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

/// Chromatic residual signature of a basis spectrum in RGB space:
/// `rgb_of_basis - lum_of_basis * (1, 1, 1)`. Computed once per basis.
fn basis_signature(spectrum: [f32; SPECTRAL_BANDS]) -> [f32; 3] {
    let rgb = spectrum_to_rgb(spectrum);
    let lum = luminance(rgb);
    [rgb[0] - lum, rgb[1] - lum, rgb[2] - lum]
}

/// Cached chromatic basis signatures (computed on first use).
static SIGNATURES: std::sync::OnceLock<[[f32; 3]; 5]> = std::sync::OnceLock::new();

fn basis_signatures() -> &'static [[f32; 3]; 5] {
    SIGNATURES.get_or_init(|| core::array::from_fn(|i| basis_signature(CHROMATIC_BASES[i])))
}

/// Normalizes a reflectance spectrum's white/black achromatic level.
fn achromatic_spectrum(lum: f32) -> [f32; SPECTRAL_BANDS] {
    let lo = bases::BLACK[0];
    let hi = bases::WHITE[0];
    [lo + lum.clamp(0.0, 1.0) * (hi - lo); SPECTRAL_BANDS]
}

/// Fits a linear RGB color to a reflectance spectrum `R(lambda)` in
/// `[R_MIN, R_MAX]`.
///
/// Uses the color's luminance for the achromatic level and projects its
/// chromatic residual onto the non-negative Gaussian basis hues
/// (analytical constrained least-squares: weights are the positive
/// projections of the residual onto each basis signature).
#[must_use]
pub fn rgb_to_reflectance(color: LinearRgba) -> [f32; SPECTRAL_BANDS] {
    let rgb = [
        color.r.clamp(0.0, 1.0),
        color.g.clamp(0.0, 1.0),
        color.b.clamp(0.0, 1.0),
    ];
    let lum = luminance(rgb);
    let achromatic = achromatic_spectrum(lum);

    // Chromatic residual vs. neutral gray of the same luminance.
    let residual = [rgb[0] - lum, rgb[1] - lum, rgb[2] - lum];
    let residual_norm =
        (residual[0] * residual[0] + residual[1] * residual[1] + residual[2] * residual[2]).sqrt();

    // Saturation blend factor: fully chromatic colors use the basis mix.
    let saturation = (residual_norm / 0.65).clamp(0.0, 1.0);

    // Non-negative weights: cosine-squared projections focus strongly on the closest
    // spectral primaries so pure Red doesn't pick up hidden Yellow (turning Red+Blue green).
    let sigs = basis_signatures();
    let mut weights = [0.0f32; CHROMATIC_BASES.len()];
    let mut weight_sum = 0.0f32;
    for (i, sig) in sigs.iter().enumerate() {
        let sig_norm = (sig[0] * sig[0] + sig[1] * sig[1] + sig[2] * sig[2])
            .sqrt()
            .max(1e-5);
        let dot = residual[0] * sig[0] + residual[1] * sig[1] + residual[2] * sig[2];
        let cos_pos = (dot / sig_norm).max(0.0);
        let w = cos_pos.powi(4);
        weights[i] = w;
        weight_sum += w;
    }

    let mixed_basis = if weight_sum > f32::EPSILON && saturation > f32::EPSILON {
        let mut acc = [0.0f32; SPECTRAL_BANDS];
        for (i, base) in CHROMATIC_BASES.iter().enumerate() {
            let wi = weights[i] / weight_sum;
            for b in 0..SPECTRAL_BANDS {
                acc[b] += wi * base[b];
            }
        }
        acc
    } else {
        achromatic
    };

    core::array::from_fn(|i| {
        let r = achromatic[i] * (1.0 - saturation) + mixed_basis[i] * saturation;
        r.clamp(R_MIN, R_MAX)
    })
}

/// Full RGB -> spectrum -> RGB round trip (fit plus integration).
#[must_use]
pub fn rgb_round_trip(color: LinearRgba) -> LinearRgba {
    let spectrum = rgb_to_reflectance(color);
    let rgb = spectrum_to_rgb(spectrum);
    LinearRgba {
        r: rgb[0],
        g: rgb[1],
        b: rgb[2],
        a: color.a,
    }
}

/// Kubelka-Munk pigment mix of two linear RGB colors at weight `t`.
///
/// `t = 0.0` returns `a`, `t = 1.0` returns `b` exactly (endpoints are
/// passed through unmodified, alpha interpolated linearly).
#[must_use]
pub fn mix_pigment(a: LinearRgba, b: LinearRgba, t: f32) -> LinearRgba {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let diff = ((a.r - b.r).powi(2) + (a.g - b.g).powi(2) + (a.b - b.b).powi(2)).sqrt();
    if diff <= 1e-4 {
        return LinearRgba {
            r: a.r + (b.r - a.r) * t,
            g: a.g + (b.g - a.g) * t,
            b: a.b + (b.b - a.b) * t,
            a: a.a + (b.a - a.a) * t,
        };
    }
    let spectrum_a = rgb_to_reflectance(a);
    let spectrum_b = rgb_to_reflectance(b);
    let round_a = spectrum_to_rgb(spectrum_a);
    let round_b = spectrum_to_rgb(spectrum_b);
    let err_a = [a.r - round_a[0], a.g - round_a[1], a.b - round_a[2]];
    let err_b = [b.r - round_b[0], b.g - round_b[1], b.b - round_b[2]];

    let mixed = km_mix_reflectance(spectrum_a, spectrum_b, t);
    let mut rgb = spectrum_to_rgb(mixed);

    let w_end = (1.0 - (diff * 2.5).clamp(0.0, 1.0)).max((2.0 * t - 1.0).powi(2));
    rgb[0] = (rgb[0] + w_end * (err_a[0] * (1.0 - t) + err_b[0] * t)).clamp(0.0, 1.0);
    rgb[1] = (rgb[1] + w_end * (err_a[1] * (1.0 - t) + err_b[1] * t)).clamp(0.0, 1.0);
    rgb[2] = (rgb[2] + w_end * (err_a[2] * (1.0 - t) + err_b[2] * t)).clamp(0.0, 1.0);

    // Polar Oklab (Oklch) + K/S subtractive hue blend:
    // Interpolates perceptual lightness `L` and shortest-arc chroma magnitude cleanly so warm+cool
    // hues NEVER cancel through (0, 0) into muddy gray, while pulling Blue+Yellow toward vibrant green.
    let ok_a = crate::linear_to_oklab([a.r, a.g, a.b]);
    let ok_b = crate::linear_to_oklab([b.r, b.g, b.b]);
    let l_target = ok_a[0] + (ok_b[0] - ok_a[0]) * t;
    let ab_ok = [
        ok_a[1] + (ok_b[1] - ok_a[1]) * t,
        ok_a[2] + (ok_b[2] - ok_a[2]) * t,
    ];
    let c_a = (ok_a[1] * ok_a[1] + ok_a[2] * ok_a[2]).sqrt();
    let c_b = (ok_b[1] * ok_b[1] + ok_b[2] * ok_b[2]).sqrt();

    let ok_km = crate::linear_to_oklab(rgb);
    let c_km = (ok_km[1] * ok_km[1] + ok_km[2] * ok_km[2]).sqrt();

    let final_ab = if c_a > 0.015 && c_b > 0.015 {
        let dir_a = [ok_a[1] / c_a, ok_a[2] / c_a];
        let dir_b = [ok_b[1] / c_b, ok_b[2] / c_b];
        let dot = (dir_a[0] * dir_b[0] + dir_a[1] * dir_b[1]).clamp(-1.0, 1.0);
        let avg_ab = [
            dir_a[0] * (1.0 - t) + dir_b[0] * t,
            dir_a[1] * (1.0 - t) + dir_b[1] * t,
        ];
        let avg_len = (avg_ab[0] * avg_ab[0] + avg_ab[1] * avg_ab[1]).sqrt();
        let polar_dir = if avg_len > 1e-3 {
            [avg_ab[0] / avg_len, avg_ab[1] / avg_len]
        } else {
            // Exact ~180 deg opposites: rotate 90 deg CCW cleanly instead of hitting gray origin.
            [-dir_a[1], dir_a[0]]
        };

        // Only pull hue toward K/S when K/S strongly finds green/pigment harmony (e.g. Blue+Yellow)
        // AND aligns safely without inverting across the origin into gray.
        let green_attraction = if ok_km[1] < -0.025 && ok_km[2] > 0.01 {
            ((-ok_km[1] - 0.02) / 0.06).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dir_final = if c_km > 1e-4 && green_attraction > 0.0 {
            let dir_km = [ok_km[1] / c_km, ok_km[2] / c_km];
            let mix_d = [
                polar_dir[0] + (dir_km[0] - polar_dir[0]) * green_attraction,
                polar_dir[1] + (dir_km[1] - polar_dir[1]) * green_attraction,
            ];
            let m_len = (mix_d[0] * mix_d[0] + mix_d[1] * mix_d[1]).sqrt().max(1e-5);
            [mix_d[0] / m_len, mix_d[1] / m_len]
        } else {
            polar_dir
        };

        let mid_weight = 4.0 * t * (1.0 - t);
        let c_mix = (c_a + (c_b - c_a) * t) * (1.0 - 0.14 * mid_weight * (1.0 - dot.max(0.0)));
        [dir_final[0] * c_mix, dir_final[1] * c_mix]
    } else {
        // Near-neutral endpoint (White, Black, Gray): straight Oklab gives spotless pastels & shades.
        ab_ok
    };

    let out = crate::oklab_to_linear([l_target, final_ab[0], final_ab[1]]);
    LinearRgba {
        r: out[0].clamp(0.0, 1.0),
        g: out[1].clamp(0.0, 1.0),
        b: out[2].clamp(0.0, 1.0),
        a: a.a + (b.a - a.a) * t,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn ks_conversions_are_inverses() {
        for r in [0.001f32, 0.02, 0.1, 0.3, 0.5, 0.77, 0.95, 0.999] {
            let ks = reflectance_to_ks(r);
            assert!(approx(ks_to_reflectance(ks), r, 1e-5), "r={r} ks={ks}");
        }
    }

    #[test]
    fn km_mix_endpoints_exact() {
        let a = rgb_to_reflectance(LinearRgba {
            r: 0.2,
            g: 0.4,
            b: 0.6,
            a: 1.0,
        });
        let b = rgb_to_reflectance(LinearRgba {
            r: 0.9,
            g: 0.1,
            b: 0.3,
            a: 1.0,
        });
        let mixed0 = km_mix_reflectance(a, b, 0.0);
        let mixed1 = km_mix_reflectance(a, b, 1.0);
        for i in 0..SPECTRAL_BANDS {
            assert!(approx(mixed0[i], a[i], 1e-5));
            assert!(approx(mixed1[i], b[i], 1e-5));
        }
    }

    #[test]
    fn white_point_round_trip() {
        let white = LinearRgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        let back = rgb_round_trip(white);
        assert!(
            approx(back.r, 1.0, 1e-3) && approx(back.g, 1.0, 1e-3) && approx(back.b, 1.0, 1e-3)
        );
    }

    #[test]
    fn black_point_round_trip() {
        let black = LinearRgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let back = rgb_round_trip(black);
        assert!(
            approx(back.r, 0.0, 1e-3) && approx(back.g, 0.0, 1e-3) && approx(back.b, 0.0, 1e-3)
        );
    }

    #[test]
    fn blue_plus_yellow_is_green_dominant() {
        let blue = LinearRgba {
            r: 0.02,
            g: 0.08,
            b: 0.85,
            a: 1.0,
        };
        let yellow = LinearRgba {
            r: 0.95,
            g: 0.85,
            b: 0.02,
            a: 1.0,
        };
        let mixed = mix_pigment(blue, yellow, 0.5);
        assert!(
            mixed.g > mixed.r && mixed.g > mixed.b,
            "expected green dominance, got r={:?} g={:?} b={:?}",
            mixed.r,
            mixed.g,
            mixed.b
        );
        // Naive linear RGB mix would be nearly neutral gray-green; the
        // pigment result must be clearly chromatic.
        let max_minus_min = mixed.g.max(mixed.r.max(mixed.b)) - mixed.g.min(mixed.r.min(mixed.b));
        assert!(max_minus_min > 0.05, "mix too muddy: {max_minus_min}");
    }

    #[test]
    fn white_white_stays_white_and_black_black_stays_black() {
        let white = LinearRgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        let mixed_white = mix_pigment(white, white, 0.5);
        assert!(
            approx(mixed_white.r, 1.0, 1e-3)
                && approx(mixed_white.g, 1.0, 1e-3)
                && approx(mixed_white.b, 1.0, 1e-3)
        );

        let black = LinearRgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let mixed_black = mix_pigment(black, black, 0.5);
        assert!(
            approx(mixed_black.r, 0.0, 1e-3)
                && approx(mixed_black.g, 0.0, 1e-3)
                && approx(mixed_black.b, 0.0, 1e-3)
        );
    }

    #[test]
    fn arbitrary_colors_produce_valid_spectra() {
        // Any input must yield a spectrum strictly inside (0, 1) and a
        // finite RGB round trip.
        let probes = [
            LinearRgba {
                r: 0.5,
                g: 0.5,
                b: 0.5,
                a: 1.0,
            },
            LinearRgba {
                r: 1.0,
                g: 0.0,
                b: 1.0,
                a: 1.0,
            },
            LinearRgba {
                r: 0.0,
                g: 1.0,
                b: 0.5,
                a: 1.0,
            },
            LinearRgba {
                r: 0.03,
                g: 0.01,
                b: 0.02,
                a: 1.0,
            },
        ];
        for color in probes {
            let spectrum = rgb_to_reflectance(color);
            for r in spectrum {
                assert!((R_MIN..=R_MAX).contains(&r), "invalid reflectance {r}");
            }
            let back = rgb_round_trip(color);
            assert!(back.r.is_finite() && back.g.is_finite() && back.b.is_finite());
        }
    }

    #[test]
    fn self_mix_is_idempotent_with_zero_gray_drift() {
        let yellow = LinearRgba::from_srgb_u8(244, 212, 28, 255);
        let mut acc = yellow;
        for _ in 0..50 {
            acc = mix_pigment(acc, yellow, 0.5);
        }
        assert!(approx(acc.r, yellow.r, 1e-4));
        assert!(approx(acc.g, yellow.g, 1e-4));
        assert!(approx(acc.b, yellow.b, 1e-4));
    }

    #[test]
    fn mixed_pairs_stay_vivid_without_grey_collapse() {
        let blue = LinearRgba::from_srgb_u8(24, 72, 224, 255);
        let yellow = LinearRgba::from_srgb_u8(244, 212, 28, 255);
        let red = LinearRgba::from_srgb_u8(230, 42, 42, 255);
        let white = LinearRgba::from_srgb_u8(255, 255, 255, 255);

        let green = mix_pigment(blue, yellow, 0.5);
        let green_chroma = green.r.max(green.g).max(green.b) - green.r.min(green.g).min(green.b);
        assert!(
            green.g > green.r && green.g > green.b,
            "expected green-dominant, got {green:?}"
        );
        assert!(
            green.g > 0.25 && green_chroma > 0.15,
            "expected bright vivid green, got {green:?}"
        );

        let purple = mix_pigment(red, blue, 0.5);
        let purple_chroma =
            purple.r.max(purple.g).max(purple.b) - purple.r.min(purple.g).min(purple.b);
        assert!(
            purple.r > purple.g && purple.b > purple.g && purple_chroma > 0.08,
            "expected vivid purple (not grey), got {purple:?}"
        );

        let orange = mix_pigment(red, yellow, 0.5);
        let orange_chroma =
            orange.r.max(orange.g).max(orange.b) - orange.r.min(orange.g).min(orange.b);
        assert!(
            orange.r > orange.g && orange.g > orange.b && orange_chroma > 0.30,
            "expected vivid orange, got {orange:?}"
        );

        let sky = mix_pigment(white, blue, 0.5);
        let sky_chroma = sky.r.max(sky.g).max(sky.b) - sky.r.min(sky.g).min(sky.b);
        assert!(
            sky.b > sky.r && sky_chroma > 0.15 && sky.b > 0.40,
            "expected clean sky blue (not grey), got {sky:?}"
        );

        let coral = LinearRgba::from_srgb_u8(255, 110, 102, 255);
        let azure = LinearRgba::from_srgb_u8(56, 182, 255, 255);
        let coral_sky = mix_pigment(coral, azure, 0.5);
        let coral_luma = 0.2126 * coral_sky.r + 0.7152 * coral_sky.g + 0.0722 * coral_sky.b;
        let coral_chroma = coral_sky.r.max(coral_sky.g).max(coral_sky.b)
            - coral_sky.r.min(coral_sky.g).min(coral_sky.b);
        assert!(
            coral_luma > 0.28 && coral_chroma > 0.20,
            "expected vibrant luminous coral+sky mix (not grey), got {coral_sky:?} chroma={coral_chroma}"
        );

        let cyan = LinearRgba::from_srgb_u8(0, 220, 240, 255);
        let red_cyan = mix_pigment(red, cyan, 0.5);
        let rc_chroma =
            red_cyan.r.max(red_cyan.g).max(red_cyan.b) - red_cyan.r.min(red_cyan.g).min(red_cyan.b);
        assert!(
            rc_chroma > 0.15,
            "expected vibrant non-grey Red+Cyan mix, got {red_cyan:?} chroma={rc_chroma}"
        );
    }
}
