struct EffectUniforms {
    params: mat4x4<f32>,
    bounds: vec4<f32>,
    viewport_time: vec4<f32>,
    // [low, mid, high, intensity], cover rect, 64 spectrum bands, layout, alignment.
    audio: array<vec4<f32>, 20>,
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
    let safe = min(index, 63u);
    let column = safe / 4u;
    let lane = safe % 4u;
    return clamp(effect.audio[2u + column][lane], 0.0, 1.0);
}

fn visual_envelope(x: f32, alignment: f32) -> f32 {
    if alignment < 0.5 {
        return 0.25 + 0.75 * pow(clamp(1.0 - x, 0.0, 1.0), 1.5);
    }
    if alignment > 1.5 {
        return 0.25 + 0.75 * pow(clamp(x, 0.0, 1.0), 1.5);
    }
    let centre = sin(clamp(x, 0.0, 1.0) * 3.14159265);
    return 0.25 + 0.75 * centre * centre;
}

fn source_index(display_index: u32, band_count: u32) -> u32 {
    if band_count <= 1u {
        return 0u;
    }
    return min(
        (display_index * 63u + (band_count - 1u) / 2u) / (band_count - 1u),
        63u,
    );
}

// Preserve the low-end response and compress peaks without flattening high gains.
fn soft_response(value: f32) -> f32 {
    let knee = 0.65;
    let room = 0.35;
    let excess = max(value - knee, 0.0);
    return min(value, knee) + room * excess / (room + excess);
}

@fragment
fn fs_stage_spectrum(input: SpectrumVarying) -> @location(0) vec4<f32> {
    let levels = effect.audio[0];
    let spectrum_layout = effect.audio[18];
    let intensity = max(levels.w, 0.0);
    if intensity <= 0.0 {
        return vec4<f32>(0.0);
    }
    let bar_px = max(spectrum_layout.x, 1.0);
    let cell_px = max(spectrum_layout.y, 1.0);
    let style = spectrum_layout.z;
    let band_count = clamp(u32(spectrum_layout.w), 16u, 64u);
    let count_f = f32(band_count);
    let alignment = effect.audio[19].x;
    let envelope = visual_envelope(input.uv.x, alignment);

    if style < 0.5 {
        let display_index = min(u32(input.uv.x * count_f), band_count - 1u);
        let band = band_value(source_index(display_index, band_count)) * envelope;
        let bar = soft_response(pow(band, 1.35) * 0.95 * intensity);
        if input.uv.y < 1.0 - bar {
            return vec4<f32>(0.0);
        }
        let local = fract(input.uv.x * count_f);
        let half_width = clamp(bar_px / cell_px * 0.5, 0.035, 0.42);
        let edge = 1.0 - smoothstep(half_width - 0.03, half_width + 0.03, abs(local - 0.5));
        if edge <= 0.001 {
            return vec4<f32>(0.0);
        }
        let vertical = smoothstep(1.0 - bar, 1.0 - bar + 0.04, input.uv.y);
        let canvas_fade = smoothstep(0.0, 0.045, input.uv.x)
            * smoothstep(1.0, 0.955, input.uv.x);
        let alpha = soft_response(edge * vertical * (0.34 + band * 0.58) * intensity * canvas_fade);
        let color = mix(input.color, vec3<f32>(1.0), 0.16 + band * 0.34);
        return vec4<f32>(color * alpha, alpha);
    }

    // Curve style: a thin, taut line. Both ends are pinned to the floor so it
    // reads like a rubber band instead of a floating graph edge.
    let sample = input.uv.x * (count_f - 1.0);
    let lower_display = min(u32(floor(sample)), band_count - 1u);
    let upper_display = min(lower_display + 1u, band_count - 1u);
    let fraction = fract(sample);
    let eased = fraction * fraction * (3.0 - 2.0 * fraction);
    let raw_level = mix(
        band_value(source_index(lower_display, band_count)),
        band_value(source_index(upper_display, band_count)),
        eased,
    );
    let ends = smoothstep(0.0, 0.09, input.uv.x) * smoothstep(1.0, 0.91, input.uv.x);
    // Fade the stroke itself out before the group edges. Pinning the level to
    // zero alone still painted a horizontal baseline along the bottom corners,
    // which read as a stray border rather than part of the curve.
    let edge_fade = smoothstep(0.0, 0.07, input.uv.x) * smoothstep(1.0, 0.93, input.uv.x);
    let level = soft_response(raw_level * envelope * intensity * ends);
    let line_y = 1.0 - level;
    let half_px = clamp(bar_px * 0.12, 0.8, 2.5);
    let half_uv = half_px / max(effect.bounds.w, 1.0);
    let distance_to_line = abs(input.uv.y - line_y);
    let line = 1.0 - smoothstep(half_uv, half_uv + 0.05, distance_to_line);
    let glow = 1.0 - smoothstep(0.0, 0.10, distance_to_line);
    let alpha = soft_response((line * 0.86 + glow * 0.12) * intensity * edge_fade);
    let color = mix(input.color, vec3<f32>(1.0), 0.14 + level * 0.30);
    return vec4<f32>(color * alpha, alpha);
}
