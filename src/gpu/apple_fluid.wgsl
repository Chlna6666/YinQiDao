// Nova build-time shader, with one per-draw uniform block and no deprecated mesh ABI.
struct EffectUniforms {
    params: mat4x4<f32>,
    bounds: vec4<f32>,
    viewport_time: vec4<f32>,
    // (diffusion radius px, reserved x3). Host material params occupy 272 bytes.
    fluid: vec4<f32>,
    // (low, mid, high, intensity) from the shared visualizer.
    audio: vec4<f32>,
};
@group(0) @binding(0) var<uniform> effect: EffectUniforms;

struct ShaderEffectVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) params0: vec4<f32>,
    @location(2) params1: vec4<f32>,
    @location(3) params2: vec4<f32>,
    @location(4) params3: vec4<f32>,
    @location(5) bounds_size: vec2<f32>,
};

fn rotate2(value: vec2<f32>, angle: f32) -> vec2<f32> {
    let s = sin(angle);
    let c = cos(angle);
    return vec2<f32>(c * value.x - s * value.y, s * value.x + c * value.y);
}

fn hash21(point: vec2<f32>, seed: f32) -> f32 {
    let seed_offset = vec3<f32>(seed * 0.013, seed * 0.017, seed * 0.019);
    var p3 = fract(
        vec3<f32>(point.x, point.y, point.x) * vec3<f32>(0.1031) + seed_offset,
    );
    let mixing = dot(p3, p3.yzx + vec3<f32>(33.33));
    p3 = p3 + vec3<f32>(mixing);
    return fract((p3.x + p3.y) * p3.z);
}

fn value_noise(point: vec2<f32>, seed: f32) -> f32 {
    let cell = floor(point);
    let local = fract(point);
    let interpolation_curve = local * local * (vec2<f32>(3.0) - 2.0 * local);
    let a = hash21(cell, seed);
    let b = hash21(cell + vec2<f32>(1.0, 0.0), seed);
    let c = hash21(cell + vec2<f32>(0.0, 1.0), seed);
    let d = hash21(cell + vec2<f32>(1.0, 1.0), seed);
    return mix(
        mix(a, b, interpolation_curve.x),
        mix(c, d, interpolation_curve.x),
        interpolation_curve.y,
    );
}

fn octave_transform(point: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(
        point.x * 1.58 + point.y * 1.16,
        -point.x * 1.16 + point.y * 1.58,
    );
}

// Two octaves preserve the large Apple Music-like color flow while removing one third of the
// previous FBM noise work. The surrounding warp/noise field provides the missing fine variation.
fn fbm(point: vec2<f32>, seed: f32) -> f32 {
    var p = point;
    var value = value_noise(p, seed) * 0.6666667;
    p = octave_transform(p) + vec2<f32>(3.7, 1.9);
    value += value_noise(p, seed + 0.17) * 0.3333333;
    return value;
}

@vertex
fn vs_shader_effect(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> ShaderEffectVarying {
    let local = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    )[vertex_index];
    let pixel_position = effect.bounds.xy + local * effect.bounds.zw;
    let viewport = max(effect.viewport_time.xy, vec2<f32>(1.0));
    let device_position = pixel_position / viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);

    var out: ShaderEffectVarying;
    out.position = vec4<f32>(device_position, 0.0, 1.0);
    out.uv = local;
    out.params0 = effect.params[0];
    out.params1 = effect.params[1];
    out.params2 = effect.params[2];
    out.params3 = effect.params[3];
    out.bounds_size = effect.bounds.zw;
    return out;
}

// Protect white lyrics on very bright covers without desaturating darker palettes.
// The gain is continuous at the knee and identical for each RGB channel.
fn stage_color(rgb: vec3<f32>) -> vec4<f32> {
    let color = saturate(rgb);
    let luminance = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    let excess = max(luminance - 0.48, 0.0);
    let luminance_compressed = luminance - excess + excess / (1.0 + excess * 4.5);
    return vec4<f32>(color * (luminance_compressed / max(luminance, 0.0001)), 1.0);
}

@fragment
fn fs_apple_fluid_opaque(input: ShaderEffectVarying) -> @location(0) vec4<f32> {
    let dominant = input.params0.xyz;
    let secondary = input.params1.xyz;
    let tertiary = input.params2.xyz;
    let dark = input.params3.xyz;
    let motion = input.params1.w;
    let packed_seed = input.params2.w;
    let renderer_clock_running = packed_seed >= 0.0;
    let seed = select(-packed_seed - 1.0, packed_seed, renderer_clock_running);
    let renderer_time_60hz = effect.viewport_time.z;
    let raw_time = input.params0.w + select(
        0.0,
        renderer_time_60hz,
        renderer_clock_running,
    );
    // Keep the ambient field visually at 60 Hz even when another retained animation temporarily
    // drives this window at 120/240 Hz. Wrapping bounds long-running f32 phase precision.
    let time = fract(raw_time / 21600.0) * 21600.0;
    let dim = input.params3.w;
    // The settings radius drives low-frequency diffusion: larger values enlarge
    // the FBM cells, reduce warp contrast and blend toward the broad palette axis.
    let softness = clamp(max(effect.fluid.x, 0.0) / 48.0, 0.0, 1.0);
    let audio_gain = max(effect.audio.w, 0.0);
    let pulse = clamp(effect.audio.x, 0.0, 1.0) * audio_gain;
    let broad = mix(dominant, secondary, 0.5);

    // Stage prewarm and static mode use a stable two-color field.
    if motion < 0.5 {
        let axis = clamp(input.uv.x * 0.68 + (1.0 - input.uv.y) * 0.32, 0.0, 1.0);
        let soft_axis = mix(axis, 0.5, softness * 0.35);
        var color = mix(dominant, secondary, smoothstep(0.06, 0.94, soft_axis));
        let halo = 1.0 - smoothstep(0.08, 0.74, distance(input.uv, vec2<f32>(0.43, 0.42)));
        color = mix(color, tertiary, halo * 0.20);
        color = mix(color, broad, softness * 0.16);
        let centered = (input.uv - vec2<f32>(0.5)) * vec2<f32>(0.86, 1.06);
        let vignette = smoothstep(0.27, 0.77, length(centered));
        let dark_mix = clamp(dim * 0.46 + vignette * 0.18, 0.08, 0.46);
        color = mix(color, dark, dark_mix);
        return stage_color(color);
    }

    let aspect = input.bounds_size.x / max(input.bounds_size.y, 1.0);
    var p = (input.uv - vec2<f32>(0.5)) * vec2<f32>(aspect, 1.0) * 2.35;
    p *= mix(1.0, 0.70, softness);

    let t = time * 0.42 * motion;
    p = rotate2(p, (sin(time * 0.16 + seed * 6.28318) * 0.24) * motion);
    let drift = vec2<f32>(t * 0.34, -t * 0.26);

    let q = vec2<f32>(
        fbm(p * 1.03 + drift, seed + 0.11),
        fbm(p * 1.03 - drift * 0.81 + vec2<f32>(5.2, 1.3), seed + 0.37),
    ) - vec2<f32>(0.5);
    let warped = p + q * (2.14 + pulse * 0.42) * mix(1.0, 0.58, softness);
    let flow = value_noise(
        warped * 0.82 + vec2<f32>(-t * 0.31, t * 0.27),
        seed + 0.71,
    );

    let n0 = value_noise(warped * 1.43 + vec2<f32>(t * 0.49, -t * 0.23), seed + 1.17);
    let n1 = value_noise(
        warped * 1.31 + vec2<f32>(7.1, 2.8) - vec2<f32>(t * 0.31, t * 0.41),
        seed + 2.03,
    );
    // The third color weight does not need an independent four-corner noise lookup. Deriving it
    // from the two decorrelated fields plus the warp keeps three-color motion while cutting another
    // full value-noise sample from every pixel.
    // This lane is a blend weight, not a phase. Wrapping 0 to 1 injected sharp
    // luminance edges that jumped between frames as the field crossed an integer.
    let n2 = clamp(n0 * 0.61 + n1 * 0.39 + q.x * 0.17 - q.y * 0.13 + seed * 0.37, 0.0, 1.0);

    let w0 = 0.18 + smoothstep(0.17, 0.83, n0 + (flow - 0.5) * 0.44) * 0.98;
    let w1 = 0.18 + smoothstep(0.15, 0.85, n1 - (flow - 0.5) * 0.38) * 0.94;
    let w2 = 0.14 + smoothstep(0.19, 0.81, n2 + (q.x - q.y) * 0.50) * 0.84;
    let weight_sum = max(w0 + w1 + w2, 0.001);
    var color = (dominant * w0 + secondary * w1 + tertiary * w2) / weight_sum;

    let luminance = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    color = mix(vec3<f32>(luminance), color, 1.34);
    // Audio only changes the flow field. Modulating the final RGB here made
    // the whole screen pulse with the low band, which read as display flicker.
    color *= 0.87 + (flow - 0.5) * 0.24;
    color = mix(color, broad, softness * 0.22);

    let centered = (input.uv - vec2<f32>(0.5)) * vec2<f32>(0.86, 1.06);
    let vignette = smoothstep(0.27, 0.77, length(centered));
    let dark_mix = clamp(dim * 0.46 + vignette * 0.18, 0.08, 0.46);
    color = mix(color, dark, dark_mix);

    return stage_color(color);
}
