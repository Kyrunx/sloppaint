//! Layer blend modes, Photoshop 4-byte blend key mapping, and linear-light
//! Porter-Duff + W3C separable/non-separable compositing math.

/// Compositing blend mode for a layer or folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    LinearDodge,
    LinearBurn,
    SoftLight,
    HardLight,
    LinearLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl BlendMode {
    /// Four-character PSD `8BIM` blend mode key.
    #[must_use]
    pub const fn to_psd_key(self) -> [u8; 4] {
        match self {
            Self::Normal => *b"norm",
            Self::Multiply => *b"mul ",
            Self::Screen => *b"scrn",
            Self::Overlay => *b"ovly",
            Self::Darken => *b"dark",
            Self::Lighten => *b"lite",
            Self::ColorDodge => *b"div ",
            Self::ColorBurn => *b"idiv",
            Self::LinearDodge => *b"lddg",
            Self::LinearBurn => *b"lbrn",
            Self::SoftLight => *b"sLit",
            Self::HardLight => *b"hLit",
            Self::LinearLight => *b"lLit",
            Self::Difference => *b"diff",
            Self::Exclusion => *b"smud",
            Self::Hue => *b"hue ",
            Self::Saturation => *b"sat ",
            Self::Color => *b"colr",
            Self::Luminosity => *b"lum ",
        }
    }

    /// Parses a PSD 4-byte blend mode key, defaulting unknown keys to [`Self::Normal`].
    #[must_use]
    pub const fn from_psd_key(key: [u8; 4]) -> Self {
        match &key {
            b"norm" => Self::Normal,
            b"mul " => Self::Multiply,
            b"scrn" => Self::Screen,
            b"ovly" => Self::Overlay,
            b"dark" => Self::Darken,
            b"lite" => Self::Lighten,
            b"div " => Self::ColorDodge,
            b"idiv" => Self::ColorBurn,
            b"lddg" => Self::LinearDodge,
            b"lbrn" => Self::LinearBurn,
            b"sLit" => Self::SoftLight,
            b"hLit" => Self::HardLight,
            b"lLit" => Self::LinearLight,
            b"diff" => Self::Difference,
            b"smud" => Self::Exclusion,
            b"hue " => Self::Hue,
            b"sat " => Self::Saturation,
            b"colr" => Self::Color,
            b"lum " => Self::Luminosity,
            _ => Self::Normal,
        }
    }
}

/// Composites straight-alpha linear `src` over straight-alpha linear `backdrop`
/// using `mode` and layer `opacity` in `[0.0, 1.0]`.
#[must_use]
pub fn blend_pixel(backdrop: [f32; 4], src: [f32; 4], mode: BlendMode, opacity: f32) -> [f32; 4] {
    let sa = (src[3] * opacity).clamp(0.0, 1.0);
    if sa <= 0.0 {
        return backdrop;
    }
    let ba = backdrop[3].clamp(0.0, 1.0);
    if ba <= 0.0 {
        return [
            src[0].clamp(0.0, 1.0),
            src[1].clamp(0.0, 1.0),
            src[2].clamp(0.0, 1.0),
            sa,
        ];
    }

    let b_rgb = [
        backdrop[0].clamp(0.0, 1.0),
        backdrop[1].clamp(0.0, 1.0),
        backdrop[2].clamp(0.0, 1.0),
    ];
    let s_rgb = [
        src[0].clamp(0.0, 1.0),
        src[1].clamp(0.0, 1.0),
        src[2].clamp(0.0, 1.0),
    ];

    let blended = apply_blend_rgb(b_rgb, s_rgb, mode);

    // W3C Compositing: Cr = (1 - ab)*Cs + (1 - as)*Cb + ab*as*B(Cb, Cs) (premultiplied),
    // then unpremultiply by out_a.
    let out_a = sa + ba * (1.0 - sa);
    if out_a <= 1e-6 {
        return [0.0; 4];
    }
    let mix_factor = ba * sa;
    let inv_ba = 1.0 - ba;
    let inv_sa = 1.0 - sa;
    let r = (sa * inv_ba * s_rgb[0] + ba * inv_sa * b_rgb[0] + mix_factor * blended[0]) / out_a;
    let g = (sa * inv_ba * s_rgb[1] + ba * inv_sa * b_rgb[1] + mix_factor * blended[1]) / out_a;
    let b = (sa * inv_ba * s_rgb[2] + ba * inv_sa * b_rgb[2] + mix_factor * blended[2]) / out_a;

    [
        r.clamp(0.0, 1.0),
        g.clamp(0.0, 1.0),
        b.clamp(0.0, 1.0),
        out_a.clamp(0.0, 1.0),
    ]
}

fn apply_blend_rgb(b: [f32; 3], s: [f32; 3], mode: BlendMode) -> [f32; 3] {
    match mode {
        BlendMode::Normal => s,
        BlendMode::Multiply => core::array::from_fn(|i| b[i] * s[i]),
        BlendMode::Screen => core::array::from_fn(|i| b[i] + s[i] - b[i] * s[i]),
        BlendMode::Overlay => core::array::from_fn(|i| hard_light_ch(s[i], b[i])),
        BlendMode::Darken => core::array::from_fn(|i| b[i].min(s[i])),
        BlendMode::Lighten => core::array::from_fn(|i| b[i].max(s[i])),
        BlendMode::ColorDodge => core::array::from_fn(|i| color_dodge_ch(b[i], s[i])),
        BlendMode::ColorBurn => core::array::from_fn(|i| color_burn_ch(b[i], s[i])),
        BlendMode::LinearDodge => core::array::from_fn(|i| (b[i] + s[i]).min(1.0)),
        BlendMode::LinearBurn => core::array::from_fn(|i| (b[i] + s[i] - 1.0).max(0.0)),
        BlendMode::SoftLight => core::array::from_fn(|i| soft_light_ch(b[i], s[i])),
        BlendMode::HardLight => core::array::from_fn(|i| hard_light_ch(b[i], s[i])),
        BlendMode::LinearLight => {
            core::array::from_fn(|i| (b[i] + 2.0 * s[i] - 1.0).clamp(0.0, 1.0))
        }
        BlendMode::Difference => core::array::from_fn(|i| (b[i] - s[i]).abs()),
        BlendMode::Exclusion => core::array::from_fn(|i| b[i] + s[i] - 2.0 * b[i] * s[i]),
        BlendMode::Hue => set_lum(set_sat(s, sat(b)), lum(b)),
        BlendMode::Saturation => set_lum(set_sat(b, sat(s)), lum(b)),
        BlendMode::Color => set_lum(s, lum(b)),
        BlendMode::Luminosity => set_lum(b, lum(s)),
    }
}

fn hard_light_ch(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        2.0 * b * s
    } else {
        1.0 - 2.0 * (1.0 - b) * (1.0 - s)
    }
}

fn soft_light_ch(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        b - (1.0 - 2.0 * s) * b * (1.0 - b)
    } else {
        let d = if b <= 0.25 {
            ((16.0 * b - 12.0) * b + 4.0) * b
        } else {
            b.sqrt()
        };
        b + (2.0 * s - 1.0) * (d - b)
    }
}

fn color_dodge_ch(b: f32, s: f32) -> f32 {
    if b <= 0.0 {
        0.0
    } else if s >= 1.0 {
        1.0
    } else {
        (b / (1.0 - s)).min(1.0)
    }
}

fn color_burn_ch(b: f32, s: f32) -> f32 {
    if b >= 1.0 {
        1.0
    } else if s <= 0.0 {
        0.0
    } else {
        1.0 - ((1.0 - b) / s).min(1.0)
    }
}

fn lum(c: [f32; 3]) -> f32 {
    0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1].max(c[2])) - c[0].min(c[1].min(c[2]))
}

fn clip_color(mut c: [f32; 3]) -> [f32; 3] {
    let l = lum(c);
    let n = c[0].min(c[1].min(c[2]));
    let x = c[0].max(c[1].max(c[2]));
    if n < 0.0 && (l - n).abs() > 1e-6 {
        for ch in &mut c {
            *ch = l + ((*ch - l) * l) / (l - n);
        }
    }
    if x > 1.0 && (x - l).abs() > 1e-6 {
        for ch in &mut c {
            *ch = l + ((*ch - l) * (1.0 - l)) / (x - l);
        }
    }
    [
        c[0].clamp(0.0, 1.0),
        c[1].clamp(0.0, 1.0),
        c[2].clamp(0.0, 1.0),
    ]
}

fn set_lum(c: [f32; 3], target_l: f32) -> [f32; 3] {
    let d = target_l - lum(c);
    clip_color([c[0] + d, c[1] + d, c[2] + d])
}

fn set_sat(c: [f32; 3], target_s: f32) -> [f32; 3] {
    let mut idx = [0usize, 1, 2];
    idx.sort_by(|&a, &b| c[a].total_cmp(&c[b]));
    let (i_min, i_mid, i_max) = (idx[0], idx[1], idx[2]);
    let mut out = [0.0f32; 3];
    if c[i_max] > c[i_min] {
        out[i_mid] = ((c[i_mid] - c[i_min]) * target_s) / (c[i_max] - c[i_min]);
        out[i_max] = target_s;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psd_blend_key_round_trip() {
        let all = [
            BlendMode::Normal,
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::Overlay,
            BlendMode::Darken,
            BlendMode::Lighten,
            BlendMode::ColorDodge,
            BlendMode::ColorBurn,
            BlendMode::LinearDodge,
            BlendMode::LinearBurn,
            BlendMode::SoftLight,
            BlendMode::HardLight,
            BlendMode::LinearLight,
            BlendMode::Difference,
            BlendMode::Exclusion,
            BlendMode::Hue,
            BlendMode::Saturation,
            BlendMode::Color,
            BlendMode::Luminosity,
        ];
        for mode in all {
            assert_eq!(BlendMode::from_psd_key(mode.to_psd_key()), mode);
        }
        assert_eq!(BlendMode::from_psd_key(*b"xxxx"), BlendMode::Normal);
    }

    #[test]
    fn multiply_and_screen_match_algebra() {
        let bg = [0.5, 0.4, 0.2, 1.0];
        let fg = [0.4, 0.5, 0.5, 1.0];
        let mul = blend_pixel(bg, fg, BlendMode::Multiply, 1.0);
        assert!((mul[0] - 0.2).abs() < 1e-5);
        assert!((mul[1] - 0.2).abs() < 1e-5);
        assert!((mul[2] - 0.1).abs() < 1e-5);

        let scr = blend_pixel(bg, fg, BlendMode::Screen, 1.0);
        assert!((scr[0] - 0.7).abs() < 1e-5);
        assert!((scr[1] - 0.7).abs() < 1e-5);
        assert!((scr[2] - 0.6).abs() < 1e-5);
    }

    #[test]
    fn luminosity_blend_preserves_src_luminance_and_backdrop_hue() {
        let bg = [0.8, 0.2, 0.2, 1.0];
        let fg = [0.2, 0.8, 0.2, 1.0];
        let out = blend_pixel(bg, fg, BlendMode::Luminosity, 1.0);
        // Output should have luminance close to fg while remaining reddish.
        assert!(out[0] > out[1] && out[0] > out[2]);
        assert!((lum([out[0], out[1], out[2]]) - lum([fg[0], fg[1], fg[2]])).abs() < 0.05);
    }
}
