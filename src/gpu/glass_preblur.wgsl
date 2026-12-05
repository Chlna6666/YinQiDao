// Half-resolution GPU backdrop producer for sampleable, in-app glass.
struct PreblurUniforms {
    columns: array<vec4<f32>, 18>,
};
@group(0) @binding(0) var<uniform> params: PreblurUniforms;
@group(0) @binding(1) var source: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_glass_preblur(@builtin(vertex_index) index: u32) -> Varying {
    let uv = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 0.0), vec2<f32>(2.0, 0.0), vec2<f32>(0.0, 2.0),
    )[index];
    return Varying(vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0), uv);
}

fn sample_source(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(source, linear_sampler, uv, 0.0).rgb;
}

@fragment
fn fs_glass_preblur(input: Varying) -> @location(0) vec4<f32> {
    let step = vec2<f32>(params.columns[17].y) / max(params.columns[2].zw, vec2<f32>(1.0));
    let dx = vec2<f32>(step.x, 0.0);
    let dy = vec2<f32>(0.0, step.y);
    let uv = input.uv;
    let center = sample_source(uv) * 0.25;
    let axes = (sample_source(uv + dx) + sample_source(uv - dx)
        + sample_source(uv + dy) + sample_source(uv - dy)) * 0.125;
    let corners = (sample_source(uv + dx + dy) + sample_source(uv + dx - dy)
        + sample_source(uv - dx + dy) + sample_source(uv - dx - dy)) * 0.0625;
    return vec4<f32>(center + axes + corners, 1.0);
}
