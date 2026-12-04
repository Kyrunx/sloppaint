// Phase 0 checkerboard: full-screen triangle + procedural checker pattern.
//
// The uniform block below must stay layout-compatible with
// `app_shell::renderer::CheckerUniforms` (16 bytes, 4-byte alignment,
// explicitly padded).

struct Uniforms {
    width: f32,
    height: f32,
    check_size: f32,
    _pad: f32,
}

@group(0) @binding(0) var<uniform> uniforms: Uniforms;

struct VertexOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) pixel_pos: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOut {
    // Oversized 2D triangle covering clip space [-1, 1]^2 with 3 vertices;
    // no vertex buffer is required.
    let positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(-1.0, 3.0),
        vec2<f32>(3.0, -1.0),
    );
    let p = positions[vertex_index];
    var out: VertexOut;
    out.clip_position = vec4<f32>(p.x, p.y, 0.0, 1.0);
    out.pixel_pos = (p * 0.5 + 0.5) * vec2<f32>(uniforms.width, uniforms.height);
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    // Checker parity in floating point (avoids integer modulo sign issues
    // for sub-pixel negative coordinates near the window edges).
    let cx = floor(in.pixel_pos.x / uniforms.check_size);
    let cy = floor(in.pixel_pos.y / uniforms.check_size);
    let sum = cx + cy;
    let parity = sum - 2.0 * floor(sum * 0.5);
    let color = mix(vec3<f32>(0.25), vec3<f32>(0.75), parity);
    return vec4<f32>(color, 1.0);
}