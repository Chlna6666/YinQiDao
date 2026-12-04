struct EffectUniforms {
    params: mat4x4<f32>,
    bounds: vec4<f32>,
    viewport_time: vec4<f32>,
    // [low, mid, high, intensity], then unused stage layout columns.
    audio: array<vec4<f32>, 2>,
};
@group(0) @binding(0) var<uniform> effect: EffectUniforms;

struct GlowVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec3<f32>,
};

@vertex
fn vs_stage_glow(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> GlowVarying {
    let local = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    )[vertex_index];
    let pixel_position = effect.bounds.xy + local * effect.bounds.zw;
    let viewport = max(effect.viewport_time.xy, vec2<f32>(1.0));
    let device_position = pixel_position / viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    var out: GlowVarying;
    out.position = vec4<f32>(device_position, 0.0, 1.0);
    out.uv = local;
    out.color = effect.params[0].xyz;
    return out;
}

@fragment
fn fs_stage_glow(input: GlowVarying) -> @location(0) vec4<f32> {
    let levels = effect.audio[0];
    let intensity = clamp(levels.w, 0.0, 1.5);
    if intensity <= 0.001 {
        return vec4<f32>(0.0);
    }
    let low = clamp(levels.x, 0.0, 1.0);
    let mid = clamp(levels.y, 0.0, 1.0);
    let high = clamp(levels.z, 0.0, 1.0);
    let time = effect.viewport_time.z;

    // Two very low lobes plus a faint centre wash. The top edge only breathes
    // a few percent with the low band, so the effect behaves like a soft floor
    // light rather than a second spectrum.
    let left_x = 0.18 + sin(time * 0.19) * 0.012 + low * 0.018;
    let right_x = 0.82 + cos(time * 0.16) * 0.012 - mid * 0.018;
    let left = exp(-pow((input.uv.x - left_x) / 0.19, 2.0));
    let right = exp(-pow((input.uv.x - right_x) / 0.19, 2.0));
    let centre = exp(-pow((input.uv.x - 0.5) / 0.30, 2.0));
    let energy = max(left * (0.42 + low * 0.58), right * (0.38 + mid * 0.62))
        + centre * (0.12 + high * 0.22);

    let lift = 0.13 + (low * 0.17 + mid * 0.07) * intensity;
    let vertical = smoothstep(1.0 - lift, 1.0, input.uv.y);
    let soft = vertical * vertical * (3.0 - 2.0 * vertical);
    let ripple = 0.92 + sin(input.uv.x * 10.0 + time * 0.55) * 0.08 * low;
    let alpha = clamp(soft * energy * ripple * (0.30 + low * 0.42) * intensity, 0.0, 0.82);
    if alpha <= 0.002 {
        return vec4<f32>(0.0);
    }
    let color = mix(input.color, vec3<f32>(1.0), 0.10 + mid * 0.18);
    return vec4<f32>(color * alpha, alpha);
}
