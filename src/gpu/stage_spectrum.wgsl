struct EffectUniforms {
    params: mat4x4<f32>,
    bounds: vec4<f32>,
    viewport_time: vec4<f32>,
    // [low, mid, high, reserved], cover rect, then 24 spectrum bands.
    audio: array<vec4<f32>, 9>,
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

fn band_value(index: u32) -> f32 {
    let safe = min(index, 23u);
    let column = safe / 4u;
    let lane = safe % 4u;
    return clamp(effect.audio[2u + column][lane], 0.0, 1.0);
}

@fragment
fn fs_stage_spectrum(input: SpectrumVarying) -> @location(0) vec4<f32> {
    let levels = effect.audio[0];
    let spectrum_layout = effect.audio[8];
    let intensity = clamp(levels.w, 0.0, 1.5);
    let bar_px = max(spectrum_layout.x, 1.0);
    let cell_px = max(spectrum_layout.y, 1.0);
    let style = spectrum_layout.z;

    if style < 0.5 {
        let index = min(u32(input.uv.x * 24.0), 23u);
        let band = band_value(index);
        let bar = clamp(pow(band, 1.35) * 0.95 * intensity, 0.0, 1.0);
        if input.uv.y < 1.0 - bar {
            return vec4<f32>(0.0);
        }
        let local = fract(input.uv.x * 24.0);
        let half_width = clamp(bar_px / cell_px * 0.5, 0.035, 0.47);
        let edge = 1.0 - smoothstep(half_width - 0.03, half_width + 0.03, abs(local - 0.5));
        if edge <= 0.001 {
            return vec4<f32>(0.0);
        }
        let vertical = smoothstep(1.0 - bar, 1.0 - bar + 0.04, input.uv.y);
        let alpha = edge * vertical * (0.34 + band * 0.58) * intensity;
        let color = mix(input.color, vec3<f32>(1.0), 0.16 + band * 0.34);
        return vec4<f32>(color * alpha, alpha);
    }

    // Curve style: interpolate the same 24 bands into one smooth line with a
    // restrained glow. The line thickness follows the bar-width setting.
    let sample = input.uv.x * 23.0;
    let lower = min(u32(floor(sample)), 23u);
    let fraction = fract(sample);
    let eased = fraction * fraction * (3.0 - 2.0 * fraction);
    let level = clamp(
        mix(band_value(lower), band_value(min(lower + 1u, 23u)), eased) * intensity,
        0.0,
        1.0,
    );
    let line_y = 1.0 - level;
    let half_px = clamp(bar_px * 0.22, 1.0, 5.0);
    let half_uv = half_px / max(effect.bounds.w, 1.0);
    let distance_to_line = abs(input.uv.y - line_y);
    let line = 1.0 - smoothstep(half_uv, half_uv + 0.06, distance_to_line);
    let glow = 1.0 - smoothstep(0.0, 0.22, distance_to_line);
    let under = select(
        0.0,
        1.0 - smoothstep(0.0, 0.55, (input.uv.y - line_y) / max(1.0 - line_y, 0.001)),
        input.uv.y > line_y,
    );
    let alpha = (line * 0.88 + glow * 0.20 + under * 0.10 * level) * intensity;
    let color = mix(input.color, vec3<f32>(1.0), 0.16 + level * 0.34);
    return vec4<f32>(color * alpha, alpha);
}
