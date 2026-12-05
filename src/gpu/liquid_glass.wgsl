// Unified GPUI/Nova liquid-glass surface.
//
// One analytic evaluation produces the fused silhouette, continuous height
// field and both gradients. The glass body and every droplet share this path;
// there is no second optical implementation and no per-droplet resampling.
//
// Coordinate conventions: logical pixels, +y down, +z toward the viewer. The
// host swapchain is Bgra8Unorm (not sRGB), so color constants are authored in
// the same display-referred space as the other Nova UI shaders.
//
// Backdrop modes:
//   0  none           transparent external window; host compositor shows the
//                     real desktop. This is an optical decoration path and is
//                     never described as desktop refraction.
//   1  texture        renderer-owned GPU crop; full screen-space refraction.
//   2  host material  host compositor already sampled/blurred the scene behind
//                     the element (for example GPUI's backdrop blur primitive).
//   3  native blur   the OS draws the window backdrop; no GPUI blur pass or sampler.
//
// A transparent HWND cannot expose the DWM-composited desktop as a sampleable
// GPU texture through the pinned Nova renderer-extension API. External desktop
// pixels are therefore never fabricated or captured on the CPU.
struct EffectUniforms {
    params: mat4x4<f32>,
    bounds: vec4<f32>,
    viewport_time: vec4<f32>,
    // (droplet count, droplet blend px, blur px, backdrop mode)
    glass: vec4<f32>,
    // (tint rgb, transmission)
    tint: vec4<f32>,
    // (roughness, F0 scale, reflection strength, device scale)
    finish: vec4<f32>,
    // (centre x/y relative to the element centre, radius px, height px)
    droplets: array<vec4<f32>, 8>,
    interaction: vec4<f32>, // spring amount; the remaining lanes are reserved
};
@group(0) @binding(0) var<uniform> effect: EffectUniforms;
@group(0) @binding(1) var backdrop_texture: texture_2d<f32>;
@group(0) @binding(2) var backdrop_sampler: sampler;

struct LiquidGlassVarying {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) size_px: vec2<f32>,
};

struct Surface {
    distance: f32,
    gradient: vec2<f32>,
    height: f32,
    height_gradient: vec2<f32>,
};

@vertex
fn vs_liquid_glass(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> LiquidGlassVarying {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let uv = corners[vertex_index];
    let viewport = max(effect.viewport_time.xy, vec2<f32>(1.0, 1.0));
    let pixel_position = effect.bounds.xy + uv * effect.bounds.zw;

    var out: LiquidGlassVarying;
    out.position = vec4<f32>(
        pixel_position / viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0),
        0.0,
        1.0,
    );
    out.uv = uv;
    out.size_px = effect.bounds.zw;
    return out;
}

fn safe_normalize(value: vec2<f32>) -> vec2<f32> {
    let length_squared = dot(value, value);
    if (length_squared < 1e-8) {
        return vec2<f32>(0.0, 0.0);
    }
    return value * inverseSqrt(length_squared);
}

fn rounded_rectangle_distance(p: vec2<f32>, half: vec2<f32>, radius: f32) -> f32 {
    let r = clamp(radius, 0.0, max(min(half.x, half.y) - 1.0, 0.0));
    let q = abs(p) - half + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// Analytic SDF gradient over the whole field, including the interior. The
// largest q component identifies the nearest edge; both corner regions and the
// interior use the same expression, so there is no finite-difference pass.
fn rounded_rectangle_gradient(p: vec2<f32>, half: vec2<f32>, radius: f32) -> vec2<f32> {
    let r = clamp(radius, 0.0, max(min(half.x, half.y) - 1.0, 0.0));
    let q = abs(p) - half + vec2<f32>(r);
    let side = vec2<f32>(
        select(-1.0, 1.0, p.x >= 0.0),
        select(-1.0, 1.0, p.y >= 0.0),
    );
    if (q.x > 0.0 && q.y > 0.0) {
        return safe_normalize(q * side);
    }
    if (q.x > q.y) {
        return vec2<f32>(side.x, 0.0);
    }
    return vec2<f32>(0.0, side.y);
}

fn capsule_extent(p: vec2<f32>, half: vec2<f32>, radius: f32) -> vec2<f32> {
    let r = clamp(radius, 0.0, min(half.x, half.y));
    let extent = max(half - vec2<f32>(r), vec2<f32>(0.0));
    if (half.x >= half.y) {
        return vec2<f32>(clamp(p.x, -extent.x, extent.x), 0.0);
    }
    return vec2<f32>(0.0, clamp(p.y, -extent.y, extent.y));
}

fn capsule_distance(p: vec2<f32>, half: vec2<f32>, radius: f32) -> f32 {
    let r = clamp(radius, 0.0, min(half.x, half.y));
    return length(p - capsule_extent(p, half, r)) - r;
}

fn capsule_gradient(p: vec2<f32>, half: vec2<f32>, radius: f32) -> vec2<f32> {
    let r = clamp(radius, 0.0, min(half.x, half.y));
    return safe_normalize(p - capsule_extent(p, half, r));
}

fn circle_distance(p: vec2<f32>, half: vec2<f32>, radius: f32) -> f32 {
    return length(p) - clamp(radius, 0.0, min(half.x, half.y));
}

fn circle_gradient(p: vec2<f32>, half: vec2<f32>) -> vec2<f32> {
    return safe_normalize(p);
}

fn shape_distance(p: vec2<f32>, half: vec2<f32>, radius: f32, kind: f32) -> f32 {
    if (kind < 0.5) {
        return rounded_rectangle_distance(p, half, radius);
    }
    if (kind < 1.5) {
        return capsule_distance(p, half, radius);
    }
    return circle_distance(p, half, radius);
}

fn shape_gradient(p: vec2<f32>, half: vec2<f32>, radius: f32, kind: f32) -> vec2<f32> {
    if (kind < 0.5) {
        return rounded_rectangle_gradient(p, half, radius);
    }
    if (kind < 1.5) {
        return capsule_gradient(p, half, radius);
    }
    return circle_gradient(p, half);
}

fn evaluate_surface(
    p: vec2<f32>,
    half: vec2<f32>,
    radius: f32,
    kind: f32,
    thickness: f32,
    bevel: f32,
    droplet_count: f32,
    droplet_blend: f32,
) -> Surface {
    var distance = shape_distance(p, half, radius, kind);
    var gradient = shape_gradient(p, half, radius, kind);

    // Smooth SDF union for exterior droplet contours. Droplets fully inside
    // the glass leave the silhouette unchanged; droplets touching the rim
    // extend it continuously instead of being clipped.
    if (droplet_count > 0.5) {
        for (var i: u32 = 0u; i < 8u; i = i + 1u) {
            if (f32(i) >= droplet_count) {
                break;
            }
            let drop = effect.droplets[i];
            if (drop.z <= 0.5) {
                continue;
            }
            let drop_distance = length(p - drop.xy) - drop.z;
            if (drop_distance > distance + droplet_blend) {
                continue;
            }
            let blend_width = max(droplet_blend, 0.001);
            let blend = clamp(0.5 + 0.5 * (drop_distance - distance) / blend_width, 0.0, 1.0);
            // Inside the transition the derivative of the blend coefficient
            // cancels algebraically; outside it the clamped coefficient is constant.
            let drop_gradient = safe_normalize(p - drop.xy);
            gradient = mix(drop_gradient, gradient, blend);
            distance = mix(drop_distance, distance, blend) - blend_width * blend * (1.0 - blend);
        }
    }

    // Quintic C2 height: first and second derivatives vanish at both ends.
    let width = max(bevel, 0.5);
    let t = clamp(-distance / width, 0.0, 1.0);
    let u = 1.0 - t;
    var height = thickness * t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    var height_gradient = -gradient * (30.0 * thickness / width * t * t * u * u);

    // Internal droplet domes use a quartic cap: zero slope at the centre and
    // at the rim, finite maximum slope. Heights add, so merged caps form one
    // continuous surface before normal or optical evaluation.
    if (droplet_count > 0.5) {
        for (var i: u32 = 0u; i < 8u; i = i + 1u) {
            if (f32(i) >= droplet_count) {
                break;
            }
            let drop = effect.droplets[i];
            if (drop.z <= 0.5 || drop.w <= 0.0001) {
                continue;
            }
            let offset = p - drop.xy;
            let radius_squared = max(drop.z * drop.z, 0.25);
            let q2 = dot(offset, offset) / radius_squared;
            if (q2 >= 1.0) {
                continue;
            }
            let one_minus = 1.0 - q2;
            height = height + drop.w * one_minus * one_minus;
            height_gradient = height_gradient
                - 4.0 * drop.w * one_minus * offset / radius_squared;
        }
    }

    return Surface(distance, gradient, height, height_gradient);
}

fn refraction_offset(
    normal: vec3<f32>,
    ior: f32,
    thickness: f32,
    strength: f32,
) -> vec2<f32> {
    let incident = vec3<f32>(0.0, 0.0, -1.0);
    let eta = 1.0 / max(ior, 1.0);
    let refracted = refract(incident, normal, eta);
    if (dot(refracted, refracted) < 1e-8) {
        return vec2<f32>(0.0, 0.0);
    }
    // Thickness is measured in logical pixels; the tangent projection turns
    // the refracted ray into a screen-space sampling displacement.
    return refracted.xy / max(-refracted.z, 0.20) * thickness * strength;
}

fn sample_backdrop_once(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(backdrop_texture, backdrop_sampler, uv, 0.0).rgb;
}

/// 3x3 Gaussian (center 4/16, edges 2/16, diagonals 1/16). Disabled blur takes
/// the single-sample path and performs no extra texture work.
fn sample_backdrop(uv: vec2<f32>, blur_px: f32) -> vec3<f32> {
    let centre = sample_backdrop_once(uv);
    if (blur_px <= 0.25) {
        return centre;
    }
    let step_uv = vec2<f32>(blur_px) / max(effect.params[2].zw, vec2<f32>(1.0));
    let x = vec2<f32>(step_uv.x, 0.0);
    let y = vec2<f32>(0.0, step_uv.y);
    let edge = sample_backdrop_once(uv - x)
        + sample_backdrop_once(uv + x)
        + sample_backdrop_once(uv - y)
        + sample_backdrop_once(uv + y);
    let diagonal = sample_backdrop_once(uv - x - y)
        + sample_backdrop_once(uv + x - y)
        + sample_backdrop_once(uv - x + y)
        + sample_backdrop_once(uv + x + y);
    return centre * 0.25 + edge * 0.125 + diagonal * 0.0625;
}

/// Samples the refracted crop. Near the ROI border the result feathers back to
/// the unrefracted sample instead of switching coordinates abruptly or clamping
/// a wrong crop edge into a smeared stripe. The provider must still expand the
/// ROI by the maximum refraction-plus-blur radius.
fn sample_refracted(base: vec2<f32>, offset_px: vec2<f32>, blur_px: f32) -> vec3<f32> {
    let size = max(effect.params[2].zw, vec2<f32>(1.0));
    let raw = base + offset_px / size;
    let inset = min(min(raw.x, raw.y), min(1.0 - raw.x, 1.0 - raw.y));
    let border_px = inset * min(size.x, size.y);
    let influence = max(2.0, blur_px + 1.0);
    let feather = smoothstep(0.0, influence, border_px);
    let uv = clamp(mix(base, raw, feather), vec2<f32>(0.0), vec2<f32>(1.0));
    return sample_backdrop(uv, blur_px);
}

@fragment
fn fs_liquid_glass(input: LiquidGlassVarying) -> @location(0) vec4<f32> {
    // Packed params:
    // col0 = (logical width, logical height, corner radius, shape kind)
    // col1 = (opacity, thickness, bevel width, IOR)
    // col2 = (backdrop origin x/y, backdrop crop size x/y)
    // col3 = (refraction strength, dispersion, Fresnel strength, specular strength)
    // Derive layout geometry from the real drawable on this frame, not the
    // configured panel size, which can be stale during a DPI transition.
    let logical_size = input.size_px / max(effect.finish.w, 0.5);
    let radius = effect.params[0].z;
    let shape_kind = effect.params[0].w;
    let opacity = clamp(effect.params[1].x, 0.0, 0.85);
    let thickness = clamp(effect.params[1].y, 0.0, 128.0);
    let bevel = clamp(effect.params[1].z, 1.0, 128.0);
    let ior = clamp(effect.params[1].w, 1.0, 3.0);
    let backdrop_origin = effect.params[2].xy;
    let backdrop_size = effect.params[2].zw;
    let refraction_strength = clamp(effect.params[3].x, 0.0, 4.0);
    let dispersion = clamp(effect.params[3].y, 0.0, 1.0);
    let fresnel_strength = clamp(effect.params[3].z, 0.0, 2.0);
    let specular_strength = clamp(effect.params[3].w, 0.0, 2.0);
    let droplet_count = clamp(effect.glass.x, 0.0, 8.0);
    let droplet_blend = clamp(effect.glass.y, 0.0, 96.0);
    let blur_px = clamp(effect.glass.z, 0.0, 64.0);
    let backdrop_mode = effect.glass.w;
    let tint_color = clamp(effect.tint.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let transmission = clamp(effect.tint.a, 0.0, 1.0);
    let roughness = clamp(effect.finish.x, 0.0, 1.0);
    let f0_scale = clamp(effect.finish.y, 0.0, 2.0);
    let reflection_strength = clamp(effect.finish.z, 0.0, 2.0);
    let device_scale = max(effect.finish.w, 0.5);

    if (opacity <= 0.0001 || any(input.size_px <= vec2<f32>(1.0))) {
        discard;
    }

    let logical_px = input.uv * logical_size;
    let centre = (input.uv - vec2<f32>(0.5)) * logical_size;
    let motion = clamp(effect.interaction.x, -0.25, 1.25);
    // Give half the derivative AA band room on all sides of the raster quad.
    let inset = (1.15 - 0.72 * motion) / device_scale;
    let half_size = max(logical_size * 0.5 - vec2<f32>(inset), vec2<f32>(1.0));
    let surface = evaluate_surface(
        centre,
        half_size,
        radius,
        shape_kind,
        thickness,
        bevel,
        droplet_count,
        droplet_blend,
    );

    let pixel_aa = max(fwidth(surface.distance), 0.75 / device_scale);
    let coverage = 1.0 - smoothstep(-pixel_aa, pixel_aa, surface.distance);
    if (coverage <= 0.0001) {
        discard;
    }

    // Single analytic normal. Height is not differentiated by evaluating the
    // whole surface five times.
    let normal = normalize(vec3<f32>(-surface.height_gradient, 1.0));

    // Vertical rim lighting is distance-based, not tied to the height slope:
    // the quintic has zero slope at the silhouette and would hide that edge.
    let depth = max(-surface.distance, 0.0);
    let top = max(-surface.gradient.y, 0.0);
    let bottom = max(surface.gradient.y, 0.0);
    let vertical = top * top + 0.62 * bottom * bottom;
    let line = exp2(-depth * (1.25 - 0.35 * roughness));
    let inner = exp2(-depth * (0.27 - 0.08 * roughness)) - line;
    let f0 = pow((ior - 1.0) / (ior + 1.0), 2.0) * f0_scale;
    let strength = sqrt(opacity / 0.85) * reflection_strength;
    let reflection = clamp(strength * (f0 * 0.16 * fresnel_strength
        + vertical * (0.60 * line + inner * (0.23 + 0.065 * motion))
          * specular_strength), 0.0, 0.82);

    // ---- Optional backdrop refraction --------------------------------------
    let has_texture = backdrop_mode > 0.5
        && backdrop_mode < 1.5
        && backdrop_size.x > 1.0
        && backdrop_size.y > 1.0;
    let reflected_color = mix(vec3<f32>(0.82, 0.89, 1.0), vec3<f32>(1.0), roughness);
    var transmitted = vec3<f32>(1.0);
    // The local surface height lengthens the optical path through the glass;
    // droplets and the raised centre therefore refract more than the rim.
    let optical_thickness = thickness + max(surface.height, 0.0);
    let refraction = refraction_strength * sqrt(opacity / 0.85) * (1.0 + 0.14 * motion);
    if (has_texture) {
        let base_uv = (logical_px + backdrop_origin) / backdrop_size;

        let green_offset = refraction_offset(normal, ior, optical_thickness, refraction);
        if (dispersion > 0.001) {
            let red_offset = refraction_offset(
                normal,
                ior * (1.0 - dispersion * 0.02),
                optical_thickness,
                refraction,
            );
            let blue_offset = refraction_offset(
                normal,
                ior * (1.0 + dispersion * 0.02),
                optical_thickness,
                refraction,
            );
            let red = sample_refracted(base_uv, red_offset, blur_px).r;
            let green = sample_refracted(base_uv, green_offset, blur_px).g;
            let blue = sample_refracted(base_uv, blue_offset, blur_px).b;
            transmitted = vec3<f32>(red, green, blue);
        } else {
            // Dispersion disabled: identical RGB coordinates. Blur is
            // independent and only samples more taps when enabled.
            transmitted = sample_refracted(base_uv, green_offset, blur_px);
        }
    }

    // ---- Premultiplied composition ----------------------------------------
    // Every color term is weighted by the same surface coverage. With a
    // backdrop the sampled crop replaces the composited background (alpha 1).
    // Without one, DWM still supplies the real desktop through the material.
    // The shader provides a translucent substrate and optical highlights only.
    var rgb = vec3<f32>(0.0);
    var alpha = 0.0;
    if (has_texture) {
        let tint_amount = clamp(opacity * (1.0 - transmission), 0.0, 1.0);
        let body = mix(transmitted, tint_color, tint_amount);
        rgb = mix(body, reflected_color, reflection);
        alpha = 1.0;
    } else if (backdrop_mode > 1.5 && backdrop_mode < 2.5) {
        // The host already composited real scene color; add only light.
        rgb = reflected_color * reflection;
        alpha = reflection;
    } else {
        // Use a weak smoky substrate instead of adding two percent white to
        // everything. Premultiply before the window compositor sees the color.
        let body_alpha = opacity * select(0.94, 0.54, backdrop_mode > 1.5);
        let reflection_alpha = reflection * (1.0 - body_alpha);
        let substrate = mix(vec3<f32>(0.035, 0.05, 0.075), tint_color, 0.12);
        rgb = substrate * body_alpha + reflected_color * reflection_alpha;
        alpha = body_alpha + reflection_alpha;
    }
    rgb = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * coverage;
    alpha = clamp(alpha, 0.0, 1.0) * coverage;
    return vec4<f32>(rgb, alpha);
}
