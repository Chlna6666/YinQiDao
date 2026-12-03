// Low-frequency Apple Music-style mesh gradient. Four artwork-derived anchors
// are warped by one smooth noise field; there is no high-frequency fluid FBM in
// this pass, so the Stage background stays calm behind shaped lyric glyphs.
struct EffectUniforms {
    params: mat4x4<f32>,
    bounds: vec4<f32>,
    viewport_time: vec4<f32>,
    // (diffusion radius px, reserved x3). Host material params occupy 272 bytes.
    fluid: vec4<f32>,
};
@group(0) @binding(0) var<uniform> effect: EffectUniforms;

struct MeshGradientVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) params0: vec4<f32>,
    @location(2) params1: vec4<f32>,
    @location(3) params2: vec4<f32>,
    @location(4) params3: vec4<f32>,
    @location(5) bounds_size: vec2<f32>,
};

fn hash21(point: vec2<f32>, seed: f32) -> f32 {
    let seed_offset = vec3<f32>(seed * 0.013, seed * 0.017, seed * 0.019);
    var p3 = fract(
        vec3<f32>(point.x, point.y, point.x) * vec3<f32>(0.1031) + seed_offset,
    );
    let mixing = dot(p3, p3.yzx + vec3<f32>(33.33));
    p3 = p3 + vec3<f32>(mixing);
    return fract((p3.x + p3.y) * p3.z);
}

fn smooth_noise(point: vec2<f32>, seed: f32) -> f32 {
    let cell = floor(point);
    let local = fract(point);
    let curve = local * local * (vec2<f32>(3.0) - 2.0 * local);
    let a = hash21(cell, seed);
    let b = hash21(cell + vec2<f32>(1.0, 0.0), seed);
    let c = hash21(cell + vec2<f32>(0.0, 1.0), seed);
    let d = hash21(cell + vec2<f32>(1.0, 1.0), seed);
    return mix(
        mix(a, b, curve.x),
        mix(c, d, curve.x),
        curve.y,
    );
}

@vertex
fn vs_mesh_gradient(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> MeshGradientVarying {
    let local = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    )[vertex_index];
    let pixel_position = effect.bounds.xy + local * effect.bounds.zw;
    let viewport = max(effect.viewport_time.xy, vec2<f32>(1.0));
    let device_position = pixel_position / viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);

    var out: MeshGradientVarying;
    out.position = vec4<f32>(device_position, 0.0, 1.0);
    out.uv = local;
    out.params0 = effect.params[0];
    out.params1 = effect.params[1];
    out.params2 = effect.params[2];
    out.params3 = effect.params[3];
    out.bounds_size = effect.bounds.zw;
    return out;
}

fn mesh_color(
    uv: vec2<f32>,
    dominant: vec3<f32>,
    secondary: vec3<f32>,
    tertiary: vec3<f32>,
    dark: vec3<f32>,
    aspect: f32,
    time: f32,
    seed: f32,
    blur_px: f32,
) -> vec3<f32> {
    // "Blur Radius" widens the mesh anchors and damps the warp. This is the
    // low-frequency diffusion the setting describes, without a second
    // fullscreen Gaussian pass over an already animated shader.
    let softness = clamp(blur_px / 80.0, 0.0, 1.0);
    let p = vec2<f32>(uv.x * aspect, uv.y);
    let drift = vec2<f32>(
        sin(time * 0.061 + seed * 6.28318),
        cos(time * 0.047 + seed * 4.71239),
    ) * (0.085 * (1.0 - softness * 0.55));
    let warped = p + vec2<f32>(
        smooth_noise(p * 1.45 + drift, seed + 2.1) - 0.5,
        smooth_noise(p * 1.45 - drift + vec2<f32>(4.3, 7.1), seed + 5.7) - 0.5,
    ) * (0.34 * (1.0 - softness * 0.42));

    // Four soft anchors form the mesh. Each weight is a smooth radial falloff
    // rather than a hard cell, so anchors slide through each other as the
    // artwork-derived field drifts.
    let a0 = vec2<f32>(0.06, 0.02)
        + vec2<f32>(
            sin(time * 0.043 + seed * 5.1),
            cos(time * 0.037 + seed * 2.7),
        ) * (0.10 * (1.0 - softness * 0.45));
    let a1 = vec2<f32>(0.94, 0.08)
        + vec2<f32>(
            sin(time * 0.031 + 1.7 + seed * 3.3),
            cos(time * 0.049 + seed * 6.1),
        ) * (0.11 * (1.0 - softness * 0.45));
    let a2 = vec2<f32>(0.12, 0.96)
        + vec2<f32>(
            sin(time * 0.053 + 3.4 + seed * 2.1),
            cos(time * 0.041 + 4.4 + seed * 1.3),
        ) * (0.09 * (1.0 - softness * 0.45));
    let a3 = vec2<f32>(0.88, 0.92)
        + vec2<f32>(
            sin(time * 0.047 + 5.2 + seed * 4.7),
            cos(time * 0.059 + 2.1 + seed * 5.9),
        ) * (0.10 * (1.0 - softness * 0.45));

    let d0 = distance(warped, a0);
    let d1 = distance(warped, a1);
    let d2 = distance(warped, a2);
    let d3 = distance(warped, a3);
    let widen = softness * 0.09;
    let w0 = 1.0 / (0.10 + d0 * d0 + widen);
    let w1 = 1.0 / (0.12 + d1 * d1 + widen);
    let w2 = 1.0 / (0.11 + d2 * d2 + widen);
    let w3 = 1.0 / (0.13 + d3 * d3 + widen);
    let sum = w0 + w1 + w2 + w3;
    let base = (dominant * w0 + secondary * w1 + tertiary * w2 + dark * w3) / sum;
    // A broad two-color field is the diffusion target: increasing the radius
    // blends the four-anchor mesh toward it instead of merely dimming it.
    let broad = mix(
        dominant,
        secondary,
        smoothstep(0.12, 0.88, uv.x * 0.72 + (1.0 - uv.y) * 0.28),
    );
    let diffused = mix(base, broad, softness * 0.34);

    // Keep the center luminous and settle the corners into the dark ambient
    // color, matching the Stage's existing depth without adding a vignette pass.
    let centered = (uv - vec2<f32>(0.5)) * vec2<f32>(0.82, 1.04);
    let falloff = smoothstep(0.10, 0.78, length(centered));
    return mix(diffused, dark, falloff * 0.34);
}

@fragment
fn fs_mesh_gradient(input: MeshGradientVarying) -> @location(0) vec4<f32> {
    let dominant = input.params0.xyz;
    let secondary = input.params1.xyz;
    let tertiary = input.params2.xyz;
    let dark = input.params3.xyz;
    let motion = input.params1.w;
    let packed_seed = input.params2.w;
    let renderer_clock_running = packed_seed >= 0.0;
    let seed = select(-packed_seed - 1.0, packed_seed, renderer_clock_running);
    let renderer_time_60hz = effect.viewport_time.z;
    let raw_time = input.params0.w + select(0.0, renderer_time_60hz, renderer_clock_running);
    let time = fract(raw_time / 21600.0) * 21600.0;
    let dim = input.params3.w;
    let blur_px = max(effect.fluid.x, 0.0);
    let aspect = max(input.bounds_size.x / max(input.bounds_size.y, 1.0), 0.2);

    if motion < 0.5 {
        // Static design: same anchors, no animated drift.
        let color = mesh_color(
            input.uv,
            dominant,
            secondary,
            tertiary,
            dark,
            aspect,
            seed * 20.0,
            seed,
            blur_px,
        );
        return vec4<f32>(clamp(mix(color, dark, dim * 0.28), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }

    var color = mesh_color(
        input.uv,
        dominant,
        secondary,
        tertiary,
        dark,
        aspect,
        time,
        seed,
        blur_px,
    );
    // A broad, slow sheen gives the mesh a lit-glass quality without becoming a
    // second moving object behind the lyrics.
    let sheen = 1.0 - smoothstep(
        0.12,
        0.48,
        distance(input.uv, vec2<f32>(0.44 + sin(time * 0.021) * 0.10, 0.38)),
    );
    color = mix(color, color * 1.10 + vec3<f32>(0.015), sheen * 0.30);
    let luminance = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    color = mix(vec3<f32>(luminance), color, 1.12);
    color = mix(color, dark, clamp(dim * 0.36, 0.06, 0.34));

    return vec4<f32>(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
