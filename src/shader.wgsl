struct QuadUniforms {
    uv_scale: vec2<f32>,
    has_frame: u32,
    _pad: u32,
};

@group(0) @binding(0) var video_tex: texture_2d<f32>;
@group(0) @binding(1) var video_sampler: sampler;
@group(1) @binding(0) var<uniform> uniforms: QuadUniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) norm_pos: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    // Full-viewport triangle strip covering NDC [-1, 1]^2 (viewport = widget physical bounds).
    let x = f32(vid & 1u);
    let y = f32((vid >> 1u) & 1u);
    var out: VsOut;
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.norm_pos = vec2<f32>(x, y);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if uniforms.has_frame == 0u {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }

    let uv = (in.norm_pos - vec2<f32>(0.5, 0.5)) / uniforms.uv_scale + vec2<f32>(0.5, 0.5);
    let clamped_uv = clamp(uv, vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0));
    let sample = textureSampleLevel(video_tex, video_sampler, clamped_uv, 0.0);

    if uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }

    return vec4<f32>(sample.rgb, 1.0);
}
