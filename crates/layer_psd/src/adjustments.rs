//! Value correction and color adjustment filters usable both destructively
//! on [`TileGrid`]s and non-destructively as [`crate::document::LayerKind::Adjustment`] layers.

use paint_core::TileGrid;

/// Per-pixel color & value correction operation.
#[derive(Debug, Clone, PartialEq)]
pub enum ValueCorrection {
    /// Additive brightness `[-1.0, 1.0]` and contrast scale `[-1.0, 1.0]`.
    BrightnessContrast { brightness: f32, contrast: f32 },
    /// Photoshop-style tonal Levels mapping.
    Levels {
        in_black: f32,
        gamma: f32,
        in_white: f32,
        out_black: f32,
        out_white: f32,
    },
    /// Piecewise-linear tonal curve control points sorted in `[0.0, 1.0]`.
    ToneCurve { points: Vec<[f32; 2]> },
    /// Hue shift in degrees `[-180, 180]`, saturation `[-1, 1]`, lightness `[-1, 1]`.
    HueSaturation {
        hue_deg: f32,
        saturation: f32,
        lightness: f32,
    },
    /// Three-way RGB balance offsets for shadows, midtones, highlights.
    ColorBalance {
        shadows: [f32; 3],
        midtones: [f32; 3],
        highlights: [f32; 3],
    },
    /// Rec. 709 luminance value check (converts RGB to neutral grayscale value).
    GrayscaleValueMap,
}

/// Applies a [`ValueCorrection`] to a single linear-RGBA pixel, preserving alpha.
#[must_use]
pub fn apply_correction(correction: &ValueCorrection, rgba: [f32; 4]) -> [f32; 4] {
    let a = rgba[3];
    if a <= 0.0 {
        return rgba;
    }
    let rgb = [
        rgba[0].clamp(0.0, 1.0),
        rgba[1].clamp(0.0, 1.0),
        rgba[2].clamp(0.0, 1.0),
    ];

    let out = match correction {
        ValueCorrection::BrightnessContrast {
            brightness,
            contrast,
        } => {
            let b = brightness.clamp(-1.0, 1.0);
            let c = contrast.clamp(-1.0, 1.0);
            let factor = if c >= 0.0 {
                1.0 / (1.0 - c * 0.95)
            } else {
                1.0 + c
            };
            core::array::from_fn(|i| (((rgb[i] - 0.5) * factor + 0.5) + b).clamp(0.0, 1.0))
        }
        ValueCorrection::Levels {
            in_black,
            gamma,
            in_white,
            out_black,
            out_white,
        } => {
            let ib = in_black.clamp(0.0, 0.99);
            let iw = in_white.clamp(ib + 0.01, 1.0);
            let g = gamma.clamp(0.1, 9.99);
            let ob = out_black.clamp(0.0, 1.0);
            let ow = out_white.clamp(0.0, 1.0);
            let inv_gamma = 1.0 / g;
            core::array::from_fn(|i| {
                let norm = ((rgb[i] - ib) / (iw - ib)).clamp(0.0, 1.0);
                let curved = norm.powf(inv_gamma);
                (ob + curved * (ow - ob)).clamp(0.0, 1.0)
            })
        }
        ValueCorrection::ToneCurve { points } => {
            core::array::from_fn(|i| eval_tone_curve(points, rgb[i]).clamp(0.0, 1.0))
        }
        ValueCorrection::HueSaturation {
            hue_deg,
            saturation,
            lightness,
        } => {
            let [mut h, mut s, mut l] = rgb_to_hsl(rgb);
            h = (h + hue_deg / 360.0).rem_euclid(1.0);
            let sat_delta = saturation.clamp(-1.0, 1.0);
            s = if sat_delta >= 0.0 {
                s + (1.0 - s) * sat_delta
            } else {
                s * (1.0 + sat_delta)
            };
            let light_delta = lightness.clamp(-1.0, 1.0);
            l = if light_delta >= 0.0 {
                l + (1.0 - l) * light_delta
            } else {
                l * (1.0 + light_delta)
            };
            hsl_to_rgb([h, s.clamp(0.0, 1.0), l.clamp(0.0, 1.0)])
        }
        ValueCorrection::ColorBalance {
            shadows,
            midtones,
            highlights,
        } => {
            let lum = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
            let w_shad = (1.0 - (lum / 0.5)).clamp(0.0, 1.0);
            let w_high = ((lum - 0.5) / 0.5).clamp(0.0, 1.0);
            let w_mid = (1.0 - w_shad - w_high).max(0.0);
            core::array::from_fn(|i| {
                let delta = w_shad * shadows[i] + w_mid * midtones[i] + w_high * highlights[i];
                (rgb[i] + delta).clamp(0.0, 1.0)
            })
        }
        ValueCorrection::GrayscaleValueMap => {
            let v = (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]).clamp(0.0, 1.0);
            [v, v, v]
        }
    };

    [out[0], out[1], out[2], a]
}

/// Applies a [`ValueCorrection`] destructively across all pixels in `grid`.
pub fn apply_correction_to_grid(correction: &ValueCorrection, grid: &mut TileGrid) {
    grid.for_each_tile_mut(|_, tile| {
        for px in tile.pixels_mut() {
            if px[3] > 0.0 {
                *px = apply_correction(correction, *px);
            }
        }
    });
}

fn eval_tone_curve(points: &[[f32; 2]], x: f32) -> f32 {
    if points.is_empty() {
        return x;
    }
    if points.len() == 1 {
        return points[0][1];
    }
    let x = x.clamp(0.0, 1.0);
    if x <= points[0][0] {
        return points[0][1];
    }
    for win in points.windows(2) {
        let (p0, p1) = (win[0], win[1]);
        if x <= p1[0] {
            let span = (p1[0] - p0[0]).max(1e-6);
            let t = ((x - p0[0]) / span).clamp(0.0, 1.0);
            // Smoothstep easing for natural S-curve transitions.
            let smooth = t * t * (3.0 - 2.0 * t);
            return p0[1] + (p1[1] - p0[1]) * smooth;
        }
    }
    points[points.len() - 1][1]
}

fn rgb_to_hsl(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    let max = r.max(g.max(b));
    let min = r.min(g.min(b));
    let l = (max + min) * 0.5;
    if (max - min).abs() < 1e-6 {
        return [0.0, 0.0, l];
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - r).abs() < 1e-6 {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) / 6.0
    } else if (max - g).abs() < 1e-6 {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    [h, s, l]
}

fn hsl_to_rgb(hsl: [f32; 3]) -> [f32; 3] {
    let [h, s, l] = hsl;
    if s <= 1e-6 {
        return [l, l, l];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue_to_rgb = |t: f32| -> f32 {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [
        hue_to_rgb(h + 1.0 / 3.0),
        hue_to_rgb(h),
        hue_to_rgb(h - 1.0 / 3.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_clamps_and_applies_gamma() {
        let lvl = ValueCorrection::Levels {
            in_black: 0.2,
            gamma: 2.0,
            in_white: 0.8,
            out_black: 0.0,
            out_white: 1.0,
        };
        let dark = apply_correction(&lvl, [0.1, 0.2, 0.5, 1.0]);
        assert_eq!(dark[0], 0.0);
        assert_eq!(dark[1], 0.0);
        // 0.5 maps to midpoint 0.5 -> 0.5^0.5 = 0.7071
        assert!((dark[2] - 0.5f32.sqrt()).abs() < 1e-4);
    }

    #[test]
    fn grayscale_value_map_uses_rec709_luminance() {
        let green = [0.0, 1.0, 0.0, 0.8];
        let out = apply_correction(&ValueCorrection::GrayscaleValueMap, green);
        assert!((out[0] - 0.7152).abs() < 1e-5);
        assert_eq!(out[0], out[1]);
        assert_eq!(out[1], out[2]);
        assert_eq!(out[3], 0.8);
    }

    #[test]
    fn hue_saturation_rotates_red_to_green() {
        let red = [1.0, 0.0, 0.0, 1.0];
        let shifted = apply_correction(
            &ValueCorrection::HueSaturation {
                hue_deg: 120.0,
                saturation: 0.0,
                lightness: 0.0,
            },
            red,
        );
        assert!(shifted[1] > 0.99 && shifted[0] < 0.01 && shifted[2] < 0.01);
    }

    #[test]
    fn tone_curve_s_curve_lifts_highlights_and_deepens_shadows() {
        let curve = ValueCorrection::ToneCurve {
            points: vec![[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]],
        };
        let out = apply_correction(&curve, [0.25, 0.75, 0.5, 1.0]);
        assert!((out[0] - 0.15).abs() < 1e-5);
        assert!((out[1] - 0.85).abs() < 1e-5);
    }

    #[test]
    fn apply_correction_to_grid_transforms_all_populated_tiles() {
        let mut grid = TileGrid::new();
        grid.set_pixel(10, 10, [0.0, 1.0, 0.0, 1.0]);
        grid.set_pixel(-10, -10, [0.4, 0.6, 0.2, 0.8]);
        apply_correction_to_grid(&ValueCorrection::GrayscaleValueMap, &mut grid);
        let (c0, x0, y0) = TileGrid::canvas_to_tile(10, 10);
        let (c1, x1, y1) = TileGrid::canvas_to_tile(-10, -10);
        let p0 = grid.get_tile(c0).unwrap().get_pixel(x0, y0).unwrap();
        let p1 = grid.get_tile(c1).unwrap().get_pixel(x1, y1).unwrap();
        assert!((p0[0] - 0.7152).abs() < 1e-4 && (p0[1] - p0[2]).abs() < 1e-6);
        assert!((p1[0] - p1[1]).abs() < 1e-6 && (p1[3] - 0.8).abs() < 1e-6);
    }
}
