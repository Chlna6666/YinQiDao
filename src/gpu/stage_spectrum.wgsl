struct EffectUniforms {
    params: mat4x4<f32>,
    bounds: vec4<f32>,
    viewport_time: vec4<f32>,
    // [low, mid, high, reserved], cover rect, then 24 spectrum bands.
    audio: array<vec4<f32>, 8>,
};
@group(0) @binding(0) var<uniform> effect: EffectUniforms;

struct SpectrumVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec3<f32>,
};

@vertex
fn vs_stage_spectrum(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> SpectrumVarying {
    let local = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    )[vertex_index];
    let pixel_position = effect.bounds.xy + local * effect.bounds.zw;
    let viewport = max(effect.viewport_time.xy, vec2<f32>(1.0));
    let device_position = pixel_position / viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    var out: SpectrumVarying;
    out.position = vec4<f32>(device_position, 0.0, 1.0);
    out.uv = local;
    out.color = effect.params[0].xyz;
    return out;
}

@fragment
fn fs_stage_spectrum(input: SpectrumVarying) -> @location(0) vec4<f32> {
    let levels = effect.audio[0];
    let intensity = clamp(levels.w, 0.0, 1.5);
    let band_count = 24;
    let index = min(u32(input.uv.x * f32(band_count)), u32(band_count - 1));
    let column = index / 4u;
    let lane = index % 4u;
    let band = clamp(effect.audio[2u + column][lane], 0.0, 1.0);
    let bar = clamp(pow(band, 1.35) * 0.95 * intensity, 0.0, 1.0);
    if input.uv.y < 1.0 - bar {
        return vec4<f32>(0.0);
    }
    let cell = input.uv.x * f32(band_count);
    let edge = smoothstep(0.0, 0.12, fract(cell)) * smoothstep(1.0, 0.88, fract(cell));
    let vertical = smoothstep(1.0 - bar, 1.0 - bar + 0.05, input.uv.y);
    let alpha = edge * vertical * (0.34 + band * 0.58) * intensity;
    let color = mix(input.color, vec3<f32>(1.0), 0.18 + band * 0.35);
    return vec4<f32>(color * alpha, alpha);
}
