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

// Preserve the low-end response and compress peaks without flattening high gains.
fn soft_response(value: f32) -> f32 {
    let knee = 0.55;
    let room = 0.35;
    let excess = max(value - knee, 0.0);
    return min(value, knee) + room * excess / (room + excess);
}

@fragment
fn fs_stage_glow(input: GlowVarying) -> @location(0) vec4<f32> {
    let levels = effect.audio[0];
    let intensity = max(levels.w, 0.0);
    if intensity <= 0.001 {
        return vec4<f32>(0.0);
    }
    let low = clamp(levels.x, 0.0, 1.0);
    let mid = clamp(levels.y, 0.0, 1.0);
    let high = clamp(levels.z, 0.0, 1.0);
    let time = effect.viewport_time.z;
    let x = clamp(input.uv.x, 0.0, 1.0);

    // One broad centre-weighted floor light: highest under the lyrics and
    // softly fading toward both sides. The low band makes it breathe; mid/high
    // only add a small lift so it never becomes a second spectrum.
    let centre = sin(x * 3.14159265);
    let shape = 0.12 + 0.88 * centre * centre;
    let sway = 0.94 + sin(x * 9.0 + time * 0.5) * 0.06 * low;
    // The top edge follows the same centre-high profile as the intensity;
    // a constant lift produced a flat rectangular band instead of a dome.
    let lift = (0.16 + (low * 0.26 + mid * 0.10) * intensity) * (0.30 + 0.70 * shape);
    let vertical = smoothstep(1.0 - lift, 1.0, input.uv.y);
    let soft = vertical * vertical * (3.0 - 2.0 * vertical);
    // Soften the canvas boundary so docking to the lyric column does not leave
    // a hard vertical cut where the glow begins.
    let edge_fade = smoothstep(0.0, 0.10, x) * smoothstep(1.0, 0.90, x);
    let alpha = soft_response(soft * shape * sway * (0.38 + low * 0.46) * intensity * edge_fade);
    if alpha <= 0.002 {
        return vec4<f32>(0.0);
    }
    let color = mix(input.color, vec3<f32>(1.0), 0.10 + mid * 0.16 + high * 0.04);
    return vec4<f32>(color * alpha, alpha);
}
