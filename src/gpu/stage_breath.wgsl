struct EffectUniforms {
    params: mat4x4<f32>,
    bounds: vec4<f32>,
    viewport_time: vec4<f32>,
    // [low, mid, high, reserved], cover rect (center xy, size zw), spectrum.
    audio: array<vec4<f32>, 9>,
};
@group(0) @binding(0) var<uniform> effect: EffectUniforms;

struct BreathVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec3<f32>,
};

@vertex
fn vs_stage_breath(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> BreathVarying {
    let local = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    )[vertex_index];
    let pixel_position = effect.bounds.xy + local * effect.bounds.zw;
    let viewport = max(effect.viewport_time.xy, vec2<f32>(1.0));
    let device_position = pixel_position / viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    var out: BreathVarying;
    out.position = vec4<f32>(device_position, 0.0, 1.0);
    out.uv = local;
    out.color = effect.params[0].xyz;
    return out;
}

// Preserve the low-end response and compress peaks without flattening high gains.
fn soft_response(value: f32) -> f32 {
    let knee = 0.65;
    let room = 0.35;
    let excess = max(value - knee, 0.0);
    return min(value, knee) + room * excess / (room + excess);
}

@fragment
fn fs_stage_breath(input: BreathVarying) -> @location(0) vec4<f32> {
    let levels = effect.audio[0];
    let intensity = max(levels.w, 0.0);
    let rect = effect.audio[1];
    let half_size = max(rect.zw * 0.5, vec2<f32>(0.001));
    var delta = abs(input.uv - rect.xy) - half_size;
    // UV x/y are normalized independently; scale x so the halo is round in
    // pixel space instead of stretching with the window aspect.
    let aspect = max(effect.viewport_time.x, 1.0) / max(effect.viewport_time.y, 1.0);
    delta.x *= aspect;
    let outside = length(max(delta, vec2<f32>(0.0)));
    // Low frequencies expand the soft halo; mids/highs only add a restrained
    // brightness lift. Outside the halo remains transparent so lyrics keep the
    // dark ambient background.
    let radius = 0.050 + levels.x * 0.23;
    let halo = 1.0 - smoothstep(0.0, radius, outside);
    let lift = levels.y * 0.16 + levels.z * 0.10;
    let alpha = soft_response(halo * (0.08 + levels.x * 0.46 + lift) * intensity);
    if alpha <= 0.001 {
        return vec4<f32>(0.0);
    }
    let color = mix(input.color, vec3<f32>(1.0), 0.12 + levels.y * 0.30);
    return vec4<f32>(color * alpha, alpha);
}
