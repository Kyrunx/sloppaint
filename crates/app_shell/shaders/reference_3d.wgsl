// 3D studio clay/reference shader for mannequin and .obj/.fbx overlay rendering.

struct RefUniform {
    mvp: mat4x4<f32>,
    light_dir_opacity: vec4<f32>,
    base_color: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> uni: RefUniform;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) norm: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_norm: vec3<f32>,
};

@vertex
fn vs_main(v: VsIn) -> VsOut {
    var out: VsOut;
    out.clip_pos = uni.mvp * vec4<f32>(v.pos, 1.0);
    out.world_norm = v.norm;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let n = normalize(in.world_norm);
    let l = normalize(uni.light_dir_opacity.xyz);
    let ndotl = max(dot(n, l), 0.0);
    let hemi = 0.5 + 0.5 * n.y;
    let ambient = mix(vec3<f32>(0.18, 0.20, 0.28), vec3<f32>(0.42, 0.44, 0.50), hemi);
    let rim = pow(clamp(1.0 - abs(n.z), 0.0, 1.0), 2.4) * 0.22;
    let lit = uni.base_color.rgb * (ambient + ndotl * 0.78) + vec3<f32>(rim);
    return vec4<f32>(lit, uni.light_dir_opacity.w);
}
