// 3D studio clay + real-time painted UV texture shader for mannequin and .obj/.fbx models.

struct RefUniform {
    mvp: mat4x4<f32>,
    light_dir_opacity: vec4<f32>,
    // xyz = albedo color, w = ao_strength (0..1)
    base_color: vec4<f32>,
    // x = has_painted_tex (0/1), y = tex_w, z = tex_h, w = is_srgb_surface (0/1)
    tex_params: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> uni: RefUniform;
@group(0) @binding(1)
var paint_tex: texture_2d<f32>;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) norm: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) ao: f32,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_norm: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) ao: f32,
};

@vertex
fn vs_main(v: VsIn) -> VsOut {
    var out: VsOut;
    out.clip_pos = uni.mvp * vec4<f32>(v.pos, 1.0);
    out.world_norm = v.norm;
    out.uv = v.uv;
    out.ao = v.ao;
    return out;
}

fn sample_painted_bilinear(uv: vec2<f32>, w: f32, h: f32) -> vec4<f32> {
    let max_x = i32(max(w, 1.0)) - 1;
    let max_y = i32(max(h, 1.0)) - 1;
    let u = fract(uv.x);
    let v = 1.0 - fract(uv.y);
    let px = clamp(u * w - 0.5, 0.0, max(w - 1.0, 0.0));
    let py = clamp(v * h - 0.5, 0.0, max(h - 1.0, 0.0));
    let x0 = clamp(i32(floor(px)), 0, max_x);
    let y0 = clamp(i32(floor(py)), 0, max_y);
    let x1 = min(x0 + 1, max_x);
    let y1 = min(y0 + 1, max_y);
    let tx = px - f32(x0);
    let ty = py - f32(y0);
    let c00 = textureLoad(paint_tex, vec2<i32>(x0, y0), 0);
    let c10 = textureLoad(paint_tex, vec2<i32>(x1, y0), 0);
    let c01 = textureLoad(paint_tex, vec2<i32>(x0, y1), 0);
    let c11 = textureLoad(paint_tex, vec2<i32>(x1, y1), 0);
    return mix(mix(c00, c10, tx), mix(c01, c11, tx), ty);
}

fn linear_to_srgb_channel(x: f32) -> f32 {
    let c = clamp(x, 0.0, 1.0);
    if c <= 0.0031308 {
        return c * 12.92;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let n = normalize(in.world_norm);
    let l = normalize(uni.light_dir_opacity.xyz);
    let ndotl = max(dot(n, l), 0.0);
    let ao_strength = clamp(uni.base_color.w, 0.0, 1.0);
    let ao = 1.0 - (1.0 - clamp(in.ao, 0.0, 1.0)) * ao_strength;
    let hemi = 0.5 + 0.5 * n.y;
    let ambient = mix(vec3<f32>(0.24, 0.26, 0.34), vec3<f32>(0.48, 0.50, 0.56), hemi) * ao;
    let rim = pow(clamp(1.0 - abs(n.z), 0.0, 1.0), 2.4) * 0.18 * ao;

    var albedo = uni.base_color.rgb;
    if uni.tex_params.x > 0.5 {
        let painted = sample_painted_bilinear(in.uv, uni.tex_params.y, uni.tex_params.z);
        albedo = mix(albedo, painted.rgb, clamp(painted.a, 0.0, 1.0));
    }

    let direct = ndotl * 0.72 * (0.35 + 0.65 * ao);
    var lit = albedo * (ambient + direct) + vec3<f32>(rim);
    if uni.tex_params.w < 0.5 {
        lit = vec3<f32>(
            linear_to_srgb_channel(lit.r),
            linear_to_srgb_channel(lit.g),
            linear_to_srgb_channel(lit.b),
        );
    }
    return vec4<f32>(lit, uni.light_dir_opacity.w);
}
