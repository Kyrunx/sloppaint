// Phase 1.3 canvas viewport compositor shader.
//
// Draws the infinite-plane workspace background, transparent canvas checkerboard
// inside the document bounds, and composites uploaded RGBA32F canvas tile textures
// with subtle impasto directional lighting and linear->sRGB output handling.

struct CanvasUniforms {
    viewport_size: vec2<f32>,
    camera_pan: vec2<f32>,
    camera_zoom: f32,
    tile_size: f32,
    document_width: f32,
    document_height: f32,
    impasto_strength: f32,
    is_srgb_surface: u32,
    camera_cos_rot: f32,
    camera_sin_rot: f32,
    // Phase C.2 canvas background (112-byte block; matches app_shell's
    // `CanvasUniforms` repr(C) layout exactly).
    bg_mode: u32,        // 0 = checkerboard paper, 1 = solid tint, 2 = tiled texture
    bg_tile_scale: f32,  // canvas pixels per texture repeat (tiled mode)
    bg_paper_tooth: f32, // background texture height-map impasto strength (tiled mode)
    desk_r: f32,         // workspace desk linear red channel (aligns bg_tint to 16B)
    bg_tint: vec4<f32>,  // linear-RGBA solid tint / texture tint
    bg_tex_size: vec2<f32>, // tiled texture pixel dimensions
    desk_gb: vec2<f32>,  // workspace desk linear green/blue channels (96B)
    impasto_light_dir: vec3<f32>, // unit directional light vector for impasto & paper tooth
    _pad_light: f32,     // rounds block to 112B
}

@group(0) @binding(0) var<uniform> uniforms: CanvasUniforms;
// Background texture + sampler live in group 0 alongside `uniforms` so both
// `fs_bg` and `fs_tile` (height-map impasto solver) can sample the repeating
// substrate texture without adding per-tile bind-group churn. A 1x1 white
// fallback is always bound when no tiled texture is active.
@group(0) @binding(1) var bg_texture: texture_2d<f32>;
@group(0) @binding(2) var bg_sampler: sampler;
@group(1) @binding(0) var tile_pixels: texture_2d<f32>;
@group(1) @binding(1) var tile_medium: texture_2d<f32>;

struct TilePush {
    tile_origin_x: f32,
    tile_origin_y: f32,
    _pad0: f32,
    _pad1: f32,
}

@group(2) @binding(0) var<uniform> tile_info: TilePush;

struct VertexOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) screen_px: vec2<f32>,
};

fn linear_to_srgb_channel(c: f32) -> f32 {
    if c <= 0.0031308 {
        return c * 12.92;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

fn encode_output(linear_rgb: vec3<f32>) -> vec3<f32> {
    if uniforms.is_srgb_surface != 0u {
        return linear_rgb;
    }
    return vec3<f32>(
        linear_to_srgb_channel(clamp(linear_rgb.x, 0.0, 1.0)),
        linear_to_srgb_channel(clamp(linear_rgb.y, 0.0, 1.0)),
        linear_to_srgb_channel(clamp(linear_rgb.z, 0.0, 1.0))
    );
}

@vertex
fn vs_bg(@builtin(vertex_index) vertex_index: u32) -> VertexOut {
    let positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(-1.0, 3.0),
        vec2<f32>(3.0, -1.0),
    );
    let p = positions[vertex_index];
    var out: VertexOut;
    out.clip_position = vec4<f32>(p, 0.0, 1.0);
    // Screen coordinates with (0, 0) at top-left
    let uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    out.screen_px = uv * uniforms.viewport_size;
    return out;
}

@fragment
fn fs_bg(in: VertexOut) -> @location(0) vec4<f32> {
    let rel = (in.screen_px - uniforms.camera_pan) / uniforms.camera_zoom;
    let c = uniforms.camera_cos_rot;
    let s = uniforms.camera_sin_rot;
    let canvas_px = vec2<f32>(rel.x * c + rel.y * s, -rel.x * s + rel.y * c);

    // Outside document bounds: dark studio desk background
    let in_doc = canvas_px.x >= 0.0
        && canvas_px.y >= 0.0
        && canvas_px.x < uniforms.document_width
        && canvas_px.y < uniforms.document_height;

    if !in_doc {
        let desk = vec3<f32>(uniforms.desk_r, uniforms.desk_gb.x, uniforms.desk_gb.y);
        return vec4<f32>(encode_output(desk), 1.0);
    }

    // Inside document bounds: render the selected canvas background mode.
    if uniforms.bg_mode == 1u {
        // Solid color fill (linear tint already in uniform space).
        return vec4<f32>(encode_output(uniforms.bg_tint.rgb), 1.0);
    }

    if uniforms.bg_mode == 2u {
        // Seamless tiled texture multiplied by its tint. UVs repeat every
        // `bg_tile_scale` canvas pixels; the sampler address mode is Repeat.
        let scale = max(uniforms.bg_tile_scale, 1.0);
        let uv = canvas_px / scale;
        let tex = textureSample(bg_texture, bg_sampler, uv);
        let bg_linear = tex.rgb * uniforms.bg_tint.rgb;
        return vec4<f32>(encode_output(bg_linear), 1.0);
    }

    // Mode 0 (default): subtle paper-white canvas with soft grid hint.
    let cx = floor(canvas_px.x / 32.0);
    let cy = floor(canvas_px.y / 32.0);
    let sum = cx + cy;
    let parity = sum - 2.0 * floor(sum * 0.5);
    let paper = mix(vec3<f32>(0.88, 0.87, 0.85), vec3<f32>(0.93, 0.92, 0.90), parity);
    return vec4<f32>(encode_output(paper), 1.0);
}

struct TileVertexOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) local_px: vec2<f32>,
    @location(1) canvas_px: vec2<f32>,
};

@vertex
fn vs_tile(@builtin(vertex_index) vertex_index: u32) -> TileVertexOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let unit = corners[vertex_index];
    let local_px = unit * uniforms.tile_size;
    let canvas_px = vec2<f32>(tile_info.tile_origin_x, tile_info.tile_origin_y) + local_px;
    let scaled = canvas_px * uniforms.camera_zoom;
    let c = uniforms.camera_cos_rot;
    let s = uniforms.camera_sin_rot;
    let rot = vec2<f32>(scaled.x * c - scaled.y * s, scaled.x * s + scaled.y * c);
    let screen_px = rot + uniforms.camera_pan;
    let ndc = vec2<f32>(
        (screen_px.x / uniforms.viewport_size.x) * 2.0 - 1.0,
        1.0 - (screen_px.y / uniforms.viewport_size.y) * 2.0
    );

    var out: TileVertexOut;
    out.clip_position = vec4<f32>(ndc, 0.0, 1.0);
    out.local_px = local_px;
    out.canvas_px = canvas_px;
    return out;
}

fn sample_bg_height(canvas_pos: vec2<f32>, scale: f32) -> f32 {
    let tex = textureSampleLevel(bg_texture, bg_sampler, canvas_pos / scale, 0.0);
    return dot(tex.rgb, vec3<f32>(0.2126, 0.7152, 0.0722)) * tex.a;
}

@fragment
fn fs_tile(in: TileVertexOut) -> @location(0) vec4<f32> {
    if in.canvas_px.x < 0.0
        || in.canvas_px.y < 0.0
        || in.canvas_px.x >= uniforms.document_width
        || in.canvas_px.y >= uniforms.document_height
    {
        discard;
    }
    let ts = i32(uniforms.tile_size);
    let coord = clamp(vec2<i32>(floor(in.local_px)), vec2<i32>(0), vec2<i32>(ts - 1));
    let rgba = textureLoad(tile_pixels, coord, 0);
    if rgba.a <= 0.0001 {
        discard;
    }

    var rgb = rgba.rgb;
    let bg_strength = select(
        0.0,
        clamp(uniforms.bg_paper_tooth, 0.0, 2.0),
        uniforms.bg_mode == 2u
    );
    if uniforms.impasto_strength > 0.0 || bg_strength > 0.0 {
        let light_dir = normalize(uniforms.impasto_light_dir);
        let right = clamp(coord + vec2<i32>(1, 0), vec2<i32>(0), vec2<i32>(ts - 1));
        let down = clamp(coord + vec2<i32>(0, 1), vec2<i32>(0), vec2<i32>(ts - 1));
        let h_c = textureLoad(tile_medium, coord, 0).y;
        let h_r = textureLoad(tile_medium, right, 0).y;
        let h_d = textureLoad(tile_medium, down, 0).y;
        var dh_dx = (h_c - h_r) * uniforms.impasto_strength;
        var dh_dy = (h_c - h_d) * uniforms.impasto_strength;
        var bg_relief = 0.0;
        if bg_strength > 0.0 {
            let scale = max(uniforms.bg_tile_scale, 1.0);
            let b_c = sample_bg_height(in.canvas_px, scale);
            let b_l = sample_bg_height(in.canvas_px - vec2<f32>(1.0, 0.0), scale);
            let b_r = sample_bg_height(in.canvas_px + vec2<f32>(1.0, 0.0), scale);
            let b_u = sample_bg_height(in.canvas_px - vec2<f32>(0.0, 1.0), scale);
            let b_d = sample_bg_height(in.canvas_px + vec2<f32>(0.0, 1.0), scale);
            // Thick wet paint slightly cushions fine substrate pores while riding the canvas weave.
            let cushion = 1.0 / (1.0 + 0.35 * max(h_c, 0.0));
            let gx = (b_l - b_r) * 0.5;
            let gy = (b_u - b_d) * 0.5;
            let bg_gain = bg_strength * 3.6 * cushion;
            dh_dx = dh_dx + gx * bg_gain;
            dh_dy = dh_dy + gy * bg_gain;
            let bg_n = normalize(vec3<f32>(gx * 4.0, gy * 4.0, 1.0));
            let slope_light = (bg_n.x * light_dir.x + bg_n.y * light_dir.y) * 0.24 * min(bg_strength, 2.0);
            let cavity = (b_c - 0.5) * 0.14 * min(bg_strength, 1.6);
            bg_relief = (slope_light + cavity) * cushion;
        }
        let normal = normalize(vec3<f32>(dh_dx, dh_dy, 1.0));
        let shade = clamp(0.85 + dot(normal, light_dir) * 0.25 + bg_relief, 0.52, 1.42);
        rgb = rgb * shade;
    }

    // Premultiply for hardware alpha blending over background
    let out_rgb = encode_output(rgb);
    return vec4<f32>(out_rgb * rgba.a, rgba.a);
}
