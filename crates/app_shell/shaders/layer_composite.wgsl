// GPU tile compositing compute shader combining multi-layer blend modes,
// alpha/clipping preservation, value-correction adjustment layers, and
// Rec. 709 grayscale value-check overlay.

const TILE_SIZE: u32 = 256u;

struct SurfaceMedium {
    wetness: f32,
    impasto: f32,
    pigment_load: f32,
    _pad: f32,
}

// 48 bytes, Pod-aligned.
struct CompositeParams {
    blend_mode: u32,
    opacity: f32,
    // bit 0: pass mode (0 = blend src over accum, 1 = finalize value_check_overlay)
    // bit 1: preserve_alpha (clipping mask / alpha lock)
    // bit 2: is_adjustment
    // bit 3: apply onion-skin tint (`adj_p0.rgb = tint, adj_p0.a = strength`)
    flags: u32,
    adj_kind: u32,
    adj_p0: vec4<f32>,
    adj_p1: vec4<f32>,
}

@group(0) @binding(0) var<uniform> params: CompositeParams;
@group(0) @binding(1) var<storage, read_write> accum_pixels: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> src_pixels: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> src_medium: array<SurfaceMedium>;
@group(0) @binding(4) var<storage, read_write> accum_medium: array<SurfaceMedium>;

fn lum(c: vec3<f32>) -> f32 {
    return 0.299 * c.x + 0.587 * c.y + 0.114 * c.z;
}

fn sat(c: vec3<f32>) -> f32 {
    return max(c.x, max(c.y, c.z)) - min(c.x, min(c.y, c.z));
}

fn clip_color(c_in: vec3<f32>) -> vec3<f32> {
    var c = c_in;
    let l = lum(c);
    let n = min(c.x, min(c.y, c.z));
    let x = max(c.x, max(c.y, c.z));
    if n < 0.0 && abs(l - n) > 1e-6 {
        c = vec3<f32>(l) + ((c - vec3<f32>(l)) * l) / (l - n);
    }
    if x > 1.0 && abs(x - l) > 1e-6 {
        c = vec3<f32>(l) + ((c - vec3<f32>(l)) * (1.0 - l)) / (x - l);
    }
    return clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn set_lum(c: vec3<f32>, target_l: f32) -> vec3<f32> {
    let d = target_l - lum(c);
    return clip_color(c + vec3<f32>(d));
}

fn set_sat(c: vec3<f32>, target_s: f32) -> vec3<f32> {
    let mn = min(c.x, min(c.y, c.z));
    let mx = max(c.x, max(c.y, c.z));
    if mx <= mn + 1e-6 {
        return vec3<f32>(0.0);
    }
    let norm = (c - vec3<f32>(mn)) / (mx - mn);
    return norm * target_s;
}

fn hard_light_ch(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        return 2.0 * b * s;
    }
    return 1.0 - 2.0 * (1.0 - b) * (1.0 - s);
}

fn soft_light_ch(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        return b - (1.0 - 2.0 * s) * b * (1.0 - b);
    }
    var d: f32;
    if b <= 0.25 {
        d = ((16.0 * b - 12.0) * b + 4.0) * b;
    } else {
        d = sqrt(b);
    }
    return b + (2.0 * s - 1.0) * (d - b);
}

fn dodge_ch(b: f32, s: f32) -> f32 {
    if b <= 0.0 {
        return 0.0;
    }
    if s >= 1.0 {
        return 1.0;
    }
    return min(b / (1.0 - s), 1.0);
}

fn burn_ch(b: f32, s: f32) -> f32 {
    if b >= 1.0 {
        return 1.0;
    }
    if s <= 0.0 {
        return 0.0;
    }
    return 1.0 - min((1.0 - b) / s, 1.0);
}

fn blend_rgb(b: vec3<f32>, s: vec3<f32>, mode: u32) -> vec3<f32> {
    switch mode {
        case 0u: { return s; } // Normal
        case 1u: { return b * s; } // Multiply
        case 2u: { return b + s - b * s; } // Screen
        case 3u: { return vec3<f32>(hard_light_ch(s.x, b.x), hard_light_ch(s.y, b.y), hard_light_ch(s.z, b.z)); } // Overlay
        case 4u: { return min(b, s); } // Darken
        case 5u: { return max(b, s); } // Lighten
        case 6u: { return vec3<f32>(dodge_ch(b.x, s.x), dodge_ch(b.y, s.y), dodge_ch(b.z, s.z)); } // ColorDodge
        case 7u: { return vec3<f32>(burn_ch(b.x, s.x), burn_ch(b.y, s.y), burn_ch(b.z, s.z)); } // ColorBurn
        case 8u: { return min(b + s, vec3<f32>(1.0)); } // LinearDodge
        case 9u: { return max(b + s - vec3<f32>(1.0), vec3<f32>(0.0)); } // LinearBurn
        case 10u: { return vec3<f32>(soft_light_ch(b.x, s.x), soft_light_ch(b.y, s.y), soft_light_ch(b.z, s.z)); } // SoftLight
        case 11u: { return vec3<f32>(hard_light_ch(b.x, s.x), hard_light_ch(b.y, s.y), hard_light_ch(b.z, s.z)); } // HardLight
        case 12u: { return clamp(b + 2.0 * s - vec3<f32>(1.0), vec3<f32>(0.0), vec3<f32>(1.0)); } // LinearLight
        case 13u: { return abs(b - s); } // Difference
        case 14u: { return b + s - 2.0 * b * s; } // Exclusion
        case 15u: { return set_lum(set_sat(s, sat(b)), lum(b)); } // Hue
        case 16u: { return set_lum(set_sat(b, sat(s)), lum(b)); } // Saturation
        case 17u: { return set_lum(s, lum(b)); } // Color
        case 18u: { return set_lum(b, lum(s)); } // Luminosity
        default: { return s; }
    }
}

fn adj_hue_to_rgb(p: f32, q: f32, t_in: f32) -> f32 {
    let t = t_in - floor(t_in);
    if t < (1.0 / 6.0) {
        return p + (q - p) * 6.0 * t;
    }
    if t < 0.5 {
        return q;
    }
    if t < (2.0 / 3.0) {
        return p + (q - p) * ((2.0 / 3.0) - t) * 6.0;
    }
    return p;
}

fn adj_hue_saturation(rgb: vec3<f32>, p0: vec4<f32>) -> vec3<f32> {
    let r = rgb.x;
    let g = rgb.y;
    let b = rgb.z;
    let max_c = max(r, max(g, b));
    let min_c = min(r, min(g, b));
    var l = (max_c + min_c) * 0.5;
    var h = 0.0;
    var s = 0.0;
    let d = max_c - min_c;
    if abs(d) >= 1e-6 {
        s = select(d / (max_c + min_c), d / (2.0 - max_c - min_c), l > 0.5);
        if abs(max_c - r) < 1e-6 {
            h = ((g - b) / d + select(0.0, 6.0, g < b)) / 6.0;
        } else if abs(max_c - g) < 1e-6 {
            h = ((b - r) / d + 2.0) / 6.0;
        } else {
            h = ((r - g) / d + 4.0) / 6.0;
        }
    }
    let h_raw = h + p0.x / 360.0;
    h = h_raw - floor(h_raw);
    let sat_delta = clamp(p0.y, -1.0, 1.0);
    s = clamp(select(s * (1.0 + sat_delta), s + (1.0 - s) * sat_delta, sat_delta >= 0.0), 0.0, 1.0);
    let light_delta = clamp(p0.z, -1.0, 1.0);
    l = clamp(select(l * (1.0 + light_delta), l + (1.0 - l) * light_delta, light_delta >= 0.0), 0.0, 1.0);
    if s <= 1e-6 {
        return vec3<f32>(l, l, l);
    }
    let q = select(l + s - l * s, l * (1.0 + s), l < 0.5);
    let p = 2.0 * l - q;
    return vec3<f32>(
        adj_hue_to_rgb(p, q, h + (1.0 / 3.0)),
        adj_hue_to_rgb(p, q, h),
        adj_hue_to_rgb(p, q, h - (1.0 / 3.0)),
    );
}

fn eval_tone_curve_4(x: f32, p0: vec4<f32>, p1: vec4<f32>) -> f32 {
    let xc = clamp(x, 0.0, 1.0);
    let x0 = p0.x;
    let y0 = p0.y;
    let x1 = p0.z;
    let y1 = p0.w;
    let x2 = p1.x;
    let y2 = p1.y;
    let x3 = p1.z;
    let y3 = p1.w;
    if xc <= x0 {
        return y0;
    }
    if xc <= x1 {
        let t = clamp((xc - x0) / max(x1 - x0, 1e-6), 0.0, 1.0);
        let s = t * t * (3.0 - 2.0 * t);
        return mix(y0, y1, s);
    }
    if xc <= x2 {
        let t = clamp((xc - x1) / max(x2 - x1, 1e-6), 0.0, 1.0);
        let s = t * t * (3.0 - 2.0 * t);
        return mix(y1, y2, s);
    }
    if xc <= x3 {
        let t = clamp((xc - x2) / max(x3 - x2, 1e-6), 0.0, 1.0);
        let s = t * t * (3.0 - 2.0 * t);
        return mix(y2, y3, s);
    }
    return y3;
}

fn apply_adjustment_rgb(rgb: vec3<f32>, kind: u32, p0: vec4<f32>, p1: vec4<f32>) -> vec3<f32> {
    switch kind {
        // 0: BrightnessContrast (p0.x = brightness, p0.y = contrast)
        case 0u: {
            let b = clamp(p0.x, -1.0, 1.0);
            let c = clamp(p0.y, -1.0, 1.0);
            let factor = select(1.0 + c, 1.0 / (1.0 - c * 0.95), c >= 0.0);
            return clamp((rgb - vec3<f32>(0.5)) * factor + vec3<f32>(0.5 + b), vec3<f32>(0.0), vec3<f32>(1.0));
        }
        // 1: Levels (p0 = [in_black, gamma, in_white, out_black], p1.x = out_white)
        case 1u: {
            let ib = clamp(p0.x, 0.0, 0.99);
            let iw = clamp(p0.z, ib + 0.01, 1.0);
            let inv_g = 1.0 / clamp(p0.y, 0.1, 9.99);
            let ob = clamp(p0.w, 0.0, 1.0);
            let ow = clamp(p1.x, 0.0, 1.0);
            let norm = clamp((rgb - vec3<f32>(ib)) / (iw - ib), vec3<f32>(0.0), vec3<f32>(1.0));
            let curved = pow(norm, vec3<f32>(inv_g));
            return clamp(vec3<f32>(ob) + curved * (ow - ob), vec3<f32>(0.0), vec3<f32>(1.0));
        }
        // 2: GrayscaleValueMap
        case 2u: {
            let v = clamp(0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z, 0.0, 1.0);
            return vec3<f32>(v, v, v);
        }
        // 3: HueSaturation (p0 = [hue_deg, saturation, lightness, 0])
        case 3u: {
            return adj_hue_saturation(rgb, p0);
        }
        // 4: ToneCurve (4 sorted control points packed as [x0, y0, x1, y1], [x2, y2, x3, y3])
        case 4u: {
            return clamp(
                vec3<f32>(
                    eval_tone_curve_4(rgb.x, p0, p1),
                    eval_tone_curve_4(rgb.y, p0, p1),
                    eval_tone_curve_4(rgb.z, p0, p1),
                ),
                vec3<f32>(0.0),
                vec3<f32>(1.0),
            );
        }
        default: { return rgb; }
    }
}

@compute @workgroup_size(8, 8, 1)
fn cs_composite_layer(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= TILE_SIZE || gid.y >= TILE_SIZE {
        return;
    }
    let idx = gid.y * TILE_SIZE + gid.x;
    let dst = accum_pixels[idx];

    // Value-check overlay finalization pass (Rec. 709 luminance)
    if (params.flags & 1u) != 0u {
        if dst.a > 0.0 {
            let v = clamp(0.2126 * dst.x + 0.7152 * dst.y + 0.0722 * dst.z, 0.0, 1.0);
            accum_pixels[idx] = vec4<f32>(v, v, v, dst.a);
        }
        return;
    }

    // Adjustment layer pass
    if (params.flags & 4u) != 0u {
        if dst.a > 0.0 {
            let adj = apply_adjustment_rgb(clamp(dst.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), params.adj_kind, params.adj_p0, params.adj_p1);
            let op = clamp(params.opacity, 0.0, 1.0);
            accum_pixels[idx] = vec4<f32>(mix(dst.rgb, adj, op), dst.a);
        }
        return;
    }

    let src = src_pixels[idx];
    let sa = clamp(src.a * params.opacity, 0.0, 1.0);
    if sa <= 0.0 {
        return;
    }

    var tinted_src_rgb = clamp(src.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    if (params.flags & 8u) != 0u {
        tinted_src_rgb = mix(tinted_src_rgb, clamp(params.adj_p0.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(params.adj_p0.a, 0.0, 1.0));
    }

    let preserve_alpha = (params.flags & 2u) != 0u;
    let ba = clamp(dst.a, 0.0, 1.0);
    if preserve_alpha && ba <= 0.0 {
        return;
    }

    if ba <= 0.0 {
        accum_pixels[idx] = vec4<f32>(tinted_src_rgb, sa);
        accum_medium[idx] = src_medium[idx];
        return;
    }

    let b_rgb = clamp(dst.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let s_rgb = tinted_src_rgb;
    let blended = blend_rgb(b_rgb, s_rgb, params.blend_mode);

    let out_a = select(sa + ba * (1.0 - sa), ba, preserve_alpha);
    if out_a <= 1e-6 {
        accum_pixels[idx] = vec4<f32>(0.0);
        return;
    }

    var out_rgb: vec3<f32>;
    if preserve_alpha {
        out_rgb = mix(b_rgb, blended, sa);
    } else {
        let mix_f = ba * sa;
        out_rgb = (sa * (1.0 - ba) * s_rgb + ba * (1.0 - sa) * b_rgb + mix_f * blended) / out_a;
    }

    accum_pixels[idx] = vec4<f32>(clamp(out_rgb, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(out_a, 0.0, 1.0));

    let sm = src_medium[idx];
    var am = accum_medium[idx];
    am.impasto = am.impasto + sm.impasto * sa;
    am.wetness = max(am.wetness, sm.wetness * sa);
    accum_medium[idx] = am;
}
