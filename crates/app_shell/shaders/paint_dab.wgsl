// Phase 1.3 GPU wet-paint compute shader.
//
// Operates on a single 256x256 tile (`TILE_SIZE = 256`).
// Struct layouts MUST remain byte-compatible with `paint_core::wet_paint`:
// - `BrushDab` <-> `BrushDabGpu` (48 bytes)
// - `SurfaceMedium` <-> `SurfaceMedium` (16 bytes)

const TILE_SIZE: u32 = 256u;
const R_MIN: f32 = 0.001;
const R_MAX: f32 = 0.999;

struct DabBatchParams {
    tile_origin_x: i32,
    tile_origin_y: i32,
    dab_count: u32,
    // bit 0: alpha_lock, bit 1: grain_moving, bit 2: grain_invert, bit 3: nearest_aa
    flags: u32,
    tip_width: u32,
    tip_height: u32,
    grain_width: u32,
    grain_height: u32,
    grain_scale: f32,
    grain_depth: f32,
    grain_contrast: f32,
    wet_edges: f32,
}

struct BrushDab {
    pos: vec2<f32>,
    radius: f32,
    hardness: f32,
    color: vec4<f32>,
    flow: f32,
    wetness: f32,
    impasto: f32,
    pickup_mix: f32,
}

struct SurfaceMedium {
    wetness: f32,
    impasto: f32,
    pigment_load: f32,
    _pad: f32,
}

@group(0) @binding(0) var<uniform> params: DabBatchParams;
@group(0) @binding(1) var<storage, read> dabs: array<BrushDab>;
@group(0) @binding(2) var<storage, read_write> pixels: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> medium: array<SurfaceMedium>;
@group(0) @binding(4) var<storage, read> tip_mask: array<f32>;
@group(0) @binding(5) var<storage, read> grain_mask: array<f32>;
// Per-dab shape extension: .x = angle_rad, .y = roundness, .z = flip_flags, .w = unused.
@group(0) @binding(6) var<storage, read> dab_shapes: array<vec4<f32>>;

fn reflectance_to_ks(r_in: f32) -> f32 {
    let r = clamp(r_in, R_MIN, R_MAX);
    return (1.0 - r) * (1.0 - r) / (2.0 * r);
}

fn ks_to_reflectance(ks_in: f32) -> f32 {
    let ks = max(ks_in, 0.0);
    return 1.0 + ks - sqrt(ks * ks + 2.0 * ks);
}

fn luminance(rgb: vec3<f32>) -> f32 {
    return 0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z;
}

// 8-band Kubelka-Munk spectra packed into two vec4<f32> per basis.
fn rgb_to_spectrum(rgb_in: vec3<f32>) -> array<vec4<f32>, 2> {
    let rgb = clamp(rgb_in, vec3<f32>(0.0), vec3<f32>(1.0));
    let lum = luminance(rgb);
    let achro = 0.02 + clamp(lum, 0.0, 1.0) * (0.95 - 0.02);
    let achro_lo = vec4<f32>(achro);
    let achro_hi = vec4<f32>(achro);

    let res = rgb - vec3<f32>(lum);
    let res_norm = length(res);
    let sat = clamp(res_norm / 0.65, 0.0, 1.0);

    // Chromatic basis spectra matching `paint_pigment::kubelka_munk::bases`
    let y_lo = vec4<f32>(0.015, 0.02, 0.12, 0.90);
    let y_hi = vec4<f32>(0.95, 0.95, 0.93, 0.90);
    let b_lo = vec4<f32>(0.92, 0.88, 0.34, 0.28);
    let b_hi = vec4<f32>(0.05, 0.02, 0.04, 0.08);
    let m_lo = vec4<f32>(0.24, 0.08, 0.015, 0.015);
    let m_hi = vec4<f32>(0.03, 0.74, 0.94, 0.96);
    let g_lo = vec4<f32>(0.02, 0.06, 0.58, 0.94);
    let g_hi = vec4<f32>(0.82, 0.20, 0.03, 0.015);
    let u_lo = vec4<f32>(0.62, 0.24, 0.02, 0.015);
    let u_hi = vec4<f32>(0.02, 0.45, 0.85, 0.90);

    // Precomputed chromatic residual signatures (basis_rgb - lum)
    let sig_y = vec3<f32>(0.187217, 0.013945, -0.689416);
    let sig_b = vec3<f32>(-0.161233, -0.009776, 0.571606);
    let sig_m = vec3<f32>(0.499697, -0.133470, -0.149272);
    let sig_g = vec3<f32>(-0.365177, 0.146826, -0.379132);
    let sig_u = vec3<f32>(0.415791, -0.133844, 0.101494);

    let cy = max(dot(res, sig_y) / max(length(sig_y), 1e-5), 0.0);
    let cb = max(dot(res, sig_b) / max(length(sig_b), 1e-5), 0.0);
    let cm = max(dot(res, sig_m) / max(length(sig_m), 1e-5), 0.0);
    let cg = max(dot(res, sig_g) / max(length(sig_g), 1e-5), 0.0);
    let cu = max(dot(res, sig_u) / max(length(sig_u), 1e-5), 0.0);
    let wy = (cy * cy) * (cy * cy);
    let wb = (cb * cb) * (cb * cb);
    let wm = (cm * cm) * (cm * cm);
    let wg = (cg * cg) * (cg * cg);
    let wu = (cu * cu) * (cu * cu);
    let wsum = wy + wb + wm + wg + wu;

    var basis_lo = achro_lo;
    var basis_hi = achro_hi;
    if wsum > 1e-6 && sat > 1e-6 {
        let inv = 1.0 / wsum;
        basis_lo = (y_lo * wy + b_lo * wb + m_lo * wm + g_lo * wg + u_lo * wu) * inv;
        basis_hi = (y_hi * wy + b_hi * wb + m_hi * wm + g_hi * wg + u_hi * wu) * inv;
    }

    var out: array<vec4<f32>, 2>;
    out[0] = clamp(mix(achro_lo, basis_lo, sat), vec4<f32>(R_MIN), vec4<f32>(R_MAX));
    out[1] = clamp(mix(achro_hi, basis_hi, sat), vec4<f32>(R_MIN), vec4<f32>(R_MAX));
    return out;
}

fn spectrum_to_rgb(spec: array<vec4<f32>, 2>) -> vec3<f32> {
    let lo = spec[0];
    let hi = spec[1];

    let raw_r = 0.04 * lo.x + 0.02 * lo.y + 0.02 * lo.z + 0.12 * lo.w
        + 0.36 * hi.x + 0.68 * hi.y + 0.88 * hi.z + 0.94 * hi.w;
    let raw_g = 0.03 * lo.x + 0.09 * lo.y + 0.36 * lo.z + 0.72 * lo.w
        + 0.62 * hi.x + 0.24 * hi.y + 0.08 * hi.z + 0.02 * hi.w;
    let raw_b = 0.48 * lo.x + 0.44 * lo.y + 0.22 * lo.z + 0.05 * lo.w
        + 0.01 * hi.x + 0.01 * hi.y + 0.00 * hi.z + 0.00 * hi.w;

    // Exact white (0.95) and black (0.02) affine calibration sums
    let white_sum = vec3<f32>(3.06, 2.16, 1.21) * 0.95;
    let black_sum = vec3<f32>(3.06, 2.16, 1.21) * 0.02;
    let span = white_sum - black_sum;
    return clamp((vec3<f32>(raw_r, raw_g, raw_b) - black_sum) / span, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn mix_pigment_km(a: vec3<f32>, b: vec3<f32>, t_in: f32) -> vec3<f32> {
    let t = clamp(t_in, 0.0, 1.0);
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let raw_diff = length(a - b);
    if raw_diff <= 1e-4 {
        return mix(a, b, t);
    }
    let sa = rgb_to_spectrum(a);
    let sb = rgb_to_spectrum(b);
    let err_a = a - spectrum_to_rgb(sa);
    let err_b = b - spectrum_to_rgb(sb);

    var mixed: array<vec4<f32>, 2>;
    for (var k = 0u; k < 2u; k = k + 1u) {
        let va = sa[k];
        let vb = sb[k];
        let ks0 = mix(reflectance_to_ks(va.x), reflectance_to_ks(vb.x), t);
        let ks1 = mix(reflectance_to_ks(va.y), reflectance_to_ks(vb.y), t);
        let ks2 = mix(reflectance_to_ks(va.z), reflectance_to_ks(vb.z), t);
        let ks3 = mix(reflectance_to_ks(va.w), reflectance_to_ks(vb.w), t);
        mixed[k] = clamp(
            vec4<f32>(
                ks_to_reflectance(ks0),
                ks_to_reflectance(ks1),
                ks_to_reflectance(ks2),
                ks_to_reflectance(ks3)
            ),
            vec4<f32>(R_MIN),
            vec4<f32>(R_MAX)
        );
    }
    var rgb = spectrum_to_rgb(mixed);
    let diff = clamp(raw_diff * 2.5, 0.0, 1.0);
    let center = abs(2.0 * t - 1.0);
    let w_end = max(1.0 - diff, center * center);
    rgb = clamp(rgb + w_end * mix(err_a, err_b, t), vec3<f32>(0.0), vec3<f32>(1.0));

    // Polar Oklab (Oklch) + K/S subtractive hue blend:
    // Interpolates perceptual lightness `L` and shortest-arc chroma magnitude cleanly so warm+cool
    // hues NEVER cancel through (0, 0) into muddy gray, while pulling Blue+Yellow toward vibrant green.
    let ok_a = linear_to_oklab(a);
    let ok_b = linear_to_oklab(b);
    let l_target = mix(ok_a.x, ok_b.x, t);
    let ab_ok = mix(ok_a.yz, ok_b.yz, t);
    let c_a = length(ok_a.yz);
    let c_b = length(ok_b.yz);

    let ok_km = linear_to_oklab(rgb);
    let c_km = length(ok_km.yz);

    var final_ab = ab_ok;
    if c_a > 0.015 && c_b > 0.015 {
        let dir_a = ok_a.yz / c_a;
        let dir_b = ok_b.yz / c_b;
        let d = clamp(dot(dir_a, dir_b), -1.0, 1.0);
        let avg_ab = mix(dir_a, dir_b, t);
        let avg_len = length(avg_ab);
        var polar_dir = vec2<f32>(-dir_a.y, dir_a.x);
        if avg_len > 1e-3 {
            polar_dir = avg_ab / avg_len;
        }

        var green_attraction = 0.0;
        if ok_km.y < -0.025 && ok_km.z > 0.01 {
            green_attraction = clamp((-ok_km.y - 0.02) / 0.06, 0.0, 1.0);
        }
        var dir_final = polar_dir;
        if c_km > 1e-4 && green_attraction > 0.0 {
            let dir_km = ok_km.yz / c_km;
            let mix_d = mix(polar_dir, dir_km, green_attraction);
            dir_final = mix_d / max(length(mix_d), 1e-5);
        }

        let mid_weight = 4.0 * t * (1.0 - t);
        let c_mix = mix(c_a, c_b, t) * (1.0 - 0.14 * mid_weight * (1.0 - max(d, 0.0)));
        final_ab = dir_final * c_mix;
    }
    return clamp(oklab_to_linear(vec3<f32>(l_target, final_ab.x, final_ab.y)), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn cbrt_safe(x: f32) -> f32 {
    if abs(x) <= 1e-6 {
        return 0.0;
    }
    return sign(x) * pow(abs(x), 1.0 / 3.0);
}

fn linear_to_oklab(rgb: vec3<f32>) -> vec3<f32> {
    let l = 0.4122214708 * rgb.x + 0.5363325363 * rgb.y + 0.0514459929 * rgb.z;
    let m = 0.2119034982 * rgb.x + 0.6806995451 * rgb.y + 0.1073969566 * rgb.z;
    let s = 0.0883024619 * rgb.x + 0.2817188376 * rgb.y + 0.6299787005 * rgb.z;
    let lc = cbrt_safe(l);
    let mc = cbrt_safe(m);
    let sc = cbrt_safe(s);
    return vec3<f32>(
        0.2104542553 * lc + 0.7936177850 * mc - 0.0040720468 * sc,
        1.9779984951 * lc - 2.4285922050 * mc + 0.4505937099 * sc,
        0.0259040371 * lc + 0.7827717662 * mc - 0.8086757660 * sc
    );
}

fn oklab_to_linear(ok: vec3<f32>) -> vec3<f32> {
    let l_ = ok.x + 0.3963377774 * ok.y + 0.2158037573 * ok.z;
    let m_ = ok.x - 0.1055613458 * ok.y - 0.0638541728 * ok.z;
    let s_ = ok.x - 0.0894841775 * ok.y - 1.2914855480 * ok.z;
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    return vec3<f32>(
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s
    );
}

fn dab_falloff(dist: f32, radius: f32, hardness: f32) -> f32 {
    if radius <= 0.0 || dist >= radius {
        return 0.0;
    }
    let norm = dist / radius;
    let core = clamp(hardness, 0.0, 0.999);
    if norm <= core {
        return 1.0;
    }
    let edge_t = (norm - core) / max(1.0 - core, 1e-4);
    // Smooth cosine-squared feathering
    let s = 1.0 - smoothstep(0.0, 1.0, edge_t);
    return s * s;
}

fn sample_tip_bitmap(uv: vec2<f32>) -> f32 {
    if uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 {
        return 0.0;
    }
    let w = params.tip_width;
    let h = params.tip_height;
    let max_x = f32(w - 1u);
    let max_y = f32(h - 1u);
    let fx = clamp(uv.x * max_x, 0.0, max_x);
    let fy = clamp(uv.y * max_y, 0.0, max_y);

    if (params.flags & 8u) != 0u {
        let nx = u32(round(fx));
        let ny = u32(round(fy));
        return clamp(tip_mask[ny * w + nx], 0.0, 1.0);
    }

    let x0 = u32(floor(fx));
    let y0 = u32(floor(fy));
    let x1 = min(x0 + 1u, w - 1u);
    let y1 = min(y0 + 1u, h - 1u);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);

    let v00 = tip_mask[y0 * w + x0];
    let v10 = tip_mask[y0 * w + x1];
    let v01 = tip_mask[y1 * w + x0];
    let v11 = tip_mask[y1 * w + x1];

    let top = mix(v00, v10, tx);
    let bottom = mix(v01, v11, tx);
    return clamp(mix(top, bottom, ty), 0.0, 1.0);
}

fn sample_grain(canvas_pos: vec2<f32>, rot_delta: vec2<f32>, radius: f32) -> f32 {
    if params.grain_depth <= 0.001 || params.grain_width == 0u || params.grain_height == 0u {
        return 1.0;
    }
    let w = params.grain_width;
    let h = params.grain_height;
    let moving = (params.flags & 2u) != 0u;
    let invert = (params.flags & 4u) != 0u;
    let scale = max(params.grain_scale, 0.1);
    let coords = select(
        canvas_pos / (vec2<f32>(f32(w), f32(h)) * scale),
        (rot_delta / max(2.0 * radius * scale, 1.0)) + vec2<f32>(0.5, 0.5),
        moving
    );
    let gu = fract(coords.x) * f32(w) - 0.5;
    let gv = fract(coords.y) * f32(h) - 0.5;
    let ix0 = ((i32(floor(gu)) % i32(w)) + i32(w)) % i32(w);
    let iy0 = ((i32(floor(gv)) % i32(h)) + i32(h)) % i32(h);
    let x0 = u32(ix0);
    let y0 = u32(iy0);
    let x1 = (x0 + 1u) % w;
    let y1 = (y0 + 1u) % h;
    let tx = fract(gu);
    let ty = fract(gv);

    let g00 = grain_mask[y0 * w + x0];
    let g10 = grain_mask[y0 * w + x1];
    let g01 = grain_mask[y1 * w + x0];
    let g11 = grain_mask[y1 * w + x1];
    var g = mix(mix(g00, g10, tx), mix(g01, g11, tx), ty);
    if invert {
        g = 1.0 - g;
    }
    g = clamp((g - 0.5) * params.grain_contrast + 0.5, 0.0, 1.0);
    return mix(1.0, g, clamp(params.grain_depth, 0.0, 1.0));
}

fn sample_dab_mask(
    canvas_pos: vec2<f32>,
    delta: vec2<f32>,
    radius: f32,
    hardness: f32,
    shape: vec4<f32>
) -> f32 {
    if radius <= 0.0 {
        return 0.0;
    }
    let c = cos(-shape.x);
    let s = sin(-shape.x);
    let roundness = clamp(shape.y, 0.02, 1.0);
    let rot = vec2<f32>(
        delta.x * c - delta.y * s,
        (delta.x * s + delta.y * c) / roundness
    );

    let dist = length(rot);
    var base_mask = 0.0;
    if params.tip_width > 0u && params.tip_height > 0u {
        var uv = rot / (2.0 * radius) + vec2<f32>(0.5, 0.5);
        let flip_flags = u32(shape.z);
        if (flip_flags & 1u) != 0u {
            uv.x = 1.0 - uv.x;
        }
        if (flip_flags & 2u) != 0u {
            uv.y = 1.0 - uv.y;
        }
        let tip_val = sample_tip_bitmap(uv);
        let soft_edge = dab_falloff(dist, radius, clamp(hardness, 0.0, 0.99));
        base_mask = select(tip_val * mix(1.0, soft_edge, 1.0 - hardness), tip_val, hardness >= 0.98);
    } else {
        base_mask = dab_falloff(dist, radius, hardness);
    }

    if base_mask <= 0.0 {
        return 0.0;
    }

    // Apply watercolor wet-edge halo (boosts edge vs slight center thinning).
    if params.wet_edges > 0.001 {
        let rim = smoothstep(0.45, 0.98, clamp(dist / radius, 0.0, 1.0));
        let edge_factor = mix(1.0 - params.wet_edges * 0.45, 1.0 + params.wet_edges * 0.65, rim);
        base_mask = clamp(base_mask * edge_factor, 0.0, 1.0);
    }

    return base_mask * sample_grain(canvas_pos, rot, radius);
}

@compute @workgroup_size(8, 8, 1)
fn cs_paint_dab(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= TILE_SIZE || gid.y >= TILE_SIZE {
        return;
    }

    let idx = gid.y * TILE_SIZE + gid.x;
    let canvas_pos = vec2<f32>(
        f32(params.tile_origin_x) + f32(gid.x) + 0.5,
        f32(params.tile_origin_y) + f32(gid.y) + 0.5
    );

    var dst = pixels[idx];
    var med = medium[idx];

    for (var i = 0u; i < params.dab_count; i = i + 1u) {
        let dab = dabs[i];
        let delta = canvas_pos - dab.pos;
        let r = dab.radius;
        let has_tip = params.tip_width > 0u && params.tip_height > 0u;
        let bound = select(r, r * 1.4142136, has_tip);
        if abs(delta.x) > bound || abs(delta.y) > bound || dot(delta, delta) > bound * bound {
            continue;
        }
        let shape = dab_shapes[i];
        let mask = sample_dab_mask(canvas_pos, delta, r, dab.hardness, shape);
        if mask <= 0.0 {
            continue;
        }

        let alpha = clamp(dab.flow * mask * dab.color.a, 0.0, 1.0);
        if alpha <= 0.0 {
            continue;
        }

        let alpha_lock = (params.flags & 1u) != 0u;
        if alpha_lock && dst.a <= 0.0001 {
            continue;
        }

        // Wet pickup mixes existing wet surface pigment with incoming dab pigment.
        // Overlapping dabs compound per pixel (~8 hits per stroke pass), so shape
        // the curve cubically to keep 10%-80% smooth and controllable.
        let wet_u = clamp(med.wetness * dab.pickup_mix, 0.0, 1.0);
        let wet_mix = wet_u * wet_u * 0.12 + wet_u * 0.12;
        var deposited_rgb = dab.color.rgb;
        if dst.a > 0.01 && wet_mix > 0.0 {
            deposited_rgb = mix_pigment_km(dab.color.rgb, dst.rgb, wet_mix);
        }

        // Blend onto existing canvas pixel using Kubelka-Munk when opaque pigment exists,
        // bypassing background RGB when dst is transparent so (0,0,0,0) never darkens fringes.
        let out_a = select(alpha + dst.a * (1.0 - alpha), dst.a, alpha_lock);
        if out_a > 1e-5 {
            if dst.a <= 0.01 && !alpha_lock {
                dst = vec4<f32>(deposited_rgb, out_a);
            } else {
                let blend_t = select(alpha / out_a, alpha, alpha_lock);
                let blended = mix_pigment_km(dst.rgb, deposited_rgb, blend_t);
                dst = vec4<f32>(blended, out_a);
            }
        }

        med.wetness = clamp(max(med.wetness, dab.wetness * mask), 0.0, 1.0);
        med.impasto = max(med.impasto, dab.impasto * mask * 0.85) + dab.impasto * mask * 0.04;
        med.pigment_load = clamp(med.pigment_load + alpha * 0.5, 0.0, 1.0);
    }

    pixels[idx] = dst;
    medium[idx] = med;
}
