//! Unified GPUI/Nova liquid-glass surface.
//!
//! One WGSL program owns both layers of the material:
//! * the glass body (analytic SDF, continuous height field, analytic normal,
//!   Snell refraction, Fresnel/specular, premultiplied composition, AA);
//! * the droplet layer (smoothly fused caps that modify the same SDF, height
//!   field and optical path).
//!
//! Backdrop policy is explicit:
//! * [`LiquidGlassBackdrop::Texture`] binds a host-owned GPU crop and enables
//!   screen-space refraction, dispersion and optional blur.
//! * [`LiquidGlassBackdrop::HostCompositor`] asks the host (for example GPUI's
//!   native backdrop-blur primitive) to supply the blurred scene; the shader
//!   draws the translucent material and highlights over it.
//! * [`LiquidGlassBackdrop::Unavailable`] is the standalone transparent-window
//!   path. The window transmits the real desktop through the OS compositor;
//!   the material is a translucent optical decoration and is never claimed to refract the
//!   desktop. No CPU pixels are captured or uploaded.

use std::sync::Arc;

use gpui::{AnyElement, div, prelude::*, px};

use super::{
    SHADER_EXTRA_COLUMNS, ShaderBackdrop, ShaderKind, ShaderParams16, shader_effect_canvas,
};

pub(crate) const MAX_LIQUID_GLASS_DROPLETS: usize = 8;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum LiquidGlassShape {
    #[default]
    RoundedRectangle,
    Capsule,
    Circle,
}

impl LiquidGlassShape {
    const fn uniform_kind(self) -> f32 {
        match self {
            Self::RoundedRectangle => 0.0,
            Self::Capsule => 1.0,
            Self::Circle => 2.0,
        }
    }
}

/// One droplet target in logical pixels relative to the glass centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LiquidGlassDroplet {
    pub centre: [f32; 2],
    pub radius: f32,
    pub height: f32,
}

/// Where the glass pixels behind the material come from.
#[derive(Clone, Debug)]
pub(crate) enum LiquidGlassBackdrop {
    /// Renderer-owned GPU crop. Enables true screen-space refraction.
    Texture(Arc<ShaderBackdrop>),
    /// The host compositor already sampled the scene behind this element.
    HostCompositor,
    /// The operating system has already blurred the desktop behind the window.
    NativeCompositor,
    /// No sampleable backdrop exists. Optical decoration only.
    Unavailable,
}

impl LiquidGlassBackdrop {
    const fn mode(&self) -> f32 {
        match self {
            Self::Texture(_) => 1.0,
            Self::HostCompositor => 2.0,
            Self::NativeCompositor => 3.0,
            Self::Unavailable => 0.0,
        }
    }
}

/// The system compositor prepares the native material behind the window.
/// In either mode the shader receives no desktop texture and never samples
/// other windows. It only contributes the GPU glaze and rim light.
pub(crate) fn desktop_window_backdrop(native_blur: bool) -> LiquidGlassBackdrop {
    if native_blur {
        LiquidGlassBackdrop::NativeCompositor
    } else {
        LiquidGlassBackdrop::Unavailable
    }
}

/// Shared by the real popup and the visual GPU regression fixture.
pub(crate) fn desktop_glass_style(opacity: f32, interaction: f32) -> LiquidGlassStyle {
    LiquidGlassStyle {
        opacity,
        thickness: 26.0,
        bevel_width: 22.0,
        tint: [0.76, 0.87, 1.0],
        transmission: 0.90,
        reflection: 1.35,
        interaction,
        ..LiquidGlassStyle::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LiquidGlassStyle {
    pub shape: LiquidGlassShape,
    pub corner_radius: f32,
    /// Material strength, 0..=0.85. Zero leaves the underlying scene unchanged.
    pub opacity: f32,
    /// Base height amplitude. Participates in the analytic height field.
    pub thickness: f32,
    /// Width of the flat-to-rim height transition.
    pub bevel_width: f32,
    /// Refraction index used by Snell's law and Fresnel F0.
    pub ior: f32,
    pub refraction: f32,
    pub dispersion: f32,
    pub fresnel: f32,
    pub specular: f32,
    pub roughness: f32,
    pub f0_scale: f32,
    pub reflection: f32,
    pub blur_px: f32,
    pub tint: [f32; 3],
    pub transmission: f32,
    pub droplet_blend: f32,
    /// Host-compositor blur radius used only by [`LiquidGlassBackdrop::HostCompositor`].
    pub host_blur_px: f32,
    /// 0 = idle, 0.55 = hovering, 1 = pressed.
    pub interaction: f32,
}

impl Default for LiquidGlassStyle {
    fn default() -> Self {
        Self {
            shape: LiquidGlassShape::RoundedRectangle,
            corner_radius: 18.0,
            opacity: 0.22,
            thickness: 18.0,
            bevel_width: 26.0,
            ior: 1.45,
            refraction: 1.0,
            dispersion: 0.0,
            fresnel: 0.90,
            specular: 0.85,
            roughness: 0.08,
            f0_scale: 1.0,
            reflection: 1.0,
            blur_px: 0.0,
            tint: [1.0, 1.0, 1.0],
            transmission: 0.0,
            droplet_blend: 9.0,
            host_blur_px: 18.0,
            interaction: 0.0,
        }
    }
}

/// Keep the shader rim aligned with Windows' compositor-controlled radius.
pub(crate) fn desktop_window_glass_style(
    opacity: f32,
    interaction: f32,
    native_blur: bool,
) -> LiquidGlassStyle {
    let mut style = desktop_glass_style(opacity, interaction);
    if cfg!(windows) && native_blur {
        style.corner_radius = 8.0;
    }
    style
}

/// Draws the unified glass + droplet material as one retained Nova draw.
pub(crate) fn liquid_glass_view(
    effect_id: u64,
    style: &LiquidGlassStyle,
    logical_size: (f32, f32),
    device_scale: f32,
    droplets: &[LiquidGlassDroplet],
    backdrop: LiquidGlassBackdrop,
    running: bool,
) -> AnyElement {
    let params = liquid_glass_params(style, logical_size, device_scale, droplets, &backdrop);
    let texture = match &backdrop {
        LiquidGlassBackdrop::Texture(texture) => Some(texture.clone()),
        LiquidGlassBackdrop::HostCompositor
        | LiquidGlassBackdrop::NativeCompositor
        | LiquidGlassBackdrop::Unavailable => None,
    };
    let canvas = shader_effect_canvas(ShaderKind::LiquidGlass, effect_id, params, texture, running);

    // A host-compositor backdrop is sampled by the host renderer before this
    // element; the material only adds optical highlights over that blur.
    if matches!(backdrop, LiquidGlassBackdrop::HostCompositor) && style.host_blur_px > 0.25 {
        return div()
            .absolute()
            .inset_0()
            .background_blur(px(style.host_blur_px))
            .child(canvas)
            .into_any_element();
    }
    canvas
}

pub(crate) fn liquid_glass_params(
    style: &LiquidGlassStyle,
    logical_size: (f32, f32),
    device_scale: f32,
    droplets: &[LiquidGlassDroplet],
    backdrop: &LiquidGlassBackdrop,
) -> ShaderParams16 {
    let (backdrop_origin, backdrop_size) = match backdrop {
        LiquidGlassBackdrop::Texture(backdrop) => (backdrop.origin_in_overlay, backdrop.size),
        LiquidGlassBackdrop::HostCompositor
        | LiquidGlassBackdrop::NativeCompositor
        | LiquidGlassBackdrop::Unavailable => ([0.0, 0.0], [0.0, 0.0]),
    };

    let mut extra = [[0.0_f32; 4]; SHADER_EXTRA_COLUMNS];
    let count = droplets.len().min(MAX_LIQUID_GLASS_DROPLETS);
    extra[0] = [
        count as f32,
        style.droplet_blend.max(0.0),
        style.blur_px.max(0.0),
        backdrop.mode(),
    ];
    extra[1] = [
        style.tint[0].clamp(0.0, 1.0),
        style.tint[1].clamp(0.0, 1.0),
        style.tint[2].clamp(0.0, 1.0),
        style.transmission.clamp(0.0, 1.0),
    ];
    extra[2] = [
        style.roughness.clamp(0.0, 1.0),
        style.f0_scale.clamp(0.0, 2.0),
        style.reflection.clamp(0.0, 2.0),
        device_scale.max(0.5),
    ];
    extra[11][0] = style.interaction.clamp(0.0, 1.0);
    for (index, droplet) in droplets.iter().take(count).enumerate() {
        extra[3 + index] = [
            droplet.centre[0],
            droplet.centre[1],
            droplet.radius.max(0.5),
            droplet.height.max(0.0),
        ];
    }

    ShaderParams16::from_columns([
        [
            logical_size.0.max(1.0),
            logical_size.1.max(1.0),
            style.corner_radius.clamp(0.0, 256.0),
            style.shape.uniform_kind(),
        ],
        [
            style.opacity.clamp(0.0, 0.85),
            style.thickness.clamp(0.0, 128.0),
            style.bevel_width.clamp(1.0, 128.0),
            style.ior.clamp(1.0, 3.0),
        ],
        [
            backdrop_origin[0],
            backdrop_origin[1],
            backdrop_size[0],
            backdrop_size[1],
        ],
        [
            style.refraction.clamp(0.0, 4.0),
            style.dispersion.clamp(0.0, 1.0),
            style.fresnel.clamp(0.0, 2.0),
            style.specular.clamp(0.0, 2.0),
        ],
    ])
    .with_extra(extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn droplets_are_clamped_to_the_uniform_capacity() {
        let droplets = vec![
            LiquidGlassDroplet {
                centre: [12.0, -4.0],
                radius: 22.0,
                height: 7.0,
            };
            MAX_LIQUID_GLASS_DROPLETS + 3
        ];
        let params = liquid_glass_params(
            &LiquidGlassStyle::default(),
            (760.0, 148.0),
            1.5,
            &droplets,
            &LiquidGlassBackdrop::Unavailable,
        );
        assert_eq!(params.extra()[0][0], MAX_LIQUID_GLASS_DROPLETS as f32);
        assert_eq!(params.extra()[3][3], 7.0);
        assert_eq!(params.extra()[0][3], 0.0);
    }

    #[test]
    fn transparent_window_uses_decoration_mode_and_light_tint() {
        let params = liquid_glass_params(
            &LiquidGlassStyle::default(),
            (760.0, 148.0),
            1.0,
            &[],
            &LiquidGlassBackdrop::Unavailable,
        );
        assert_eq!(params.extra()[0][3], 0.0);
        assert_eq!(params.extra()[1], [1.0, 1.0, 1.0, 0.0]);
    }

    #[test]
    fn host_compositor_mode_is_distinct_from_texture_sampling() {
        let params = liquid_glass_params(
            &LiquidGlassStyle::default(),
            (760.0, 148.0),
            1.0,
            &[],
            &LiquidGlassBackdrop::HostCompositor,
        );
        assert_eq!(params.extra()[0][3], 2.0);
        assert_eq!(params.columns()[0][2], 18.0);
    }

    #[test]
    fn native_desktop_blur_does_not_bind_a_desktop_texture() {
        let blur = desktop_window_backdrop(true);
        let plain = desktop_window_backdrop(false);
        assert!(matches!(blur, LiquidGlassBackdrop::NativeCompositor));
        assert!(matches!(plain, LiquidGlassBackdrop::Unavailable));
        let params = liquid_glass_params(
            &desktop_glass_style(0.22, 0.0),
            (760.0, 148.0),
            1.5,
            &[],
            &blur,
        );
        assert_eq!(params.extra()[0][3], 3.0);
        assert_eq!(params.columns()[2], [0.0; 4]);
    }

    #[test]
    fn shape_kind_reaches_the_shader_without_rescaling_geometry() {
        let params = liquid_glass_params(
            &LiquidGlassStyle {
                shape: LiquidGlassShape::Capsule,
                ..LiquidGlassStyle::default()
            },
            (320.0, 64.0),
            1.0,
            &[],
            &LiquidGlassBackdrop::Unavailable,
        );
        assert_eq!(params.columns()[0][0], 320.0);
        assert_eq!(params.columns()[0][1], 64.0);
        assert_eq!(params.columns()[0][3], 1.0);
    }
}

#[cfg(test)]
mod optical_invariants {
    //! CPU mirrors of the analytic profiles used by the WGSL material. These
    //! guard the bounded-gradient and premultiplied-alpha invariants without a
    //! GPU capture harness.

    fn smootherstep_derivative(t: f32) -> f32 {
        30.0 * t * t * (1.0 - t) * (1.0 - t)
    }

    #[test]
    fn base_height_gradient_is_bounded_and_flat_at_both_ends() {
        let mut maximum = 0.0_f32;
        for step in 0..=10_000 {
            let t = step as f32 / 10_000.0;
            maximum = maximum.max(smootherstep_derivative(t));
        }
        assert!(maximum <= 1.875 + 1e-4);
        assert!(smootherstep_derivative(0.0).abs() < 1e-6);
        assert!(smootherstep_derivative(1.0).abs() < 1e-6);
    }

    #[test]
    fn quintic_has_no_curvature_step_at_either_edge() {
        let curvature = |t: f32| 60.0 * t * (1.0 - t) * (1.0 - 2.0 * t);
        assert_eq!(curvature(0.0), 0.0);
        assert_eq!(curvature(1.0), 0.0);
        assert!(curvature(0.00001).abs() < 0.001);
        assert!(curvature(0.99999).abs() < 0.001);
    }

    #[test]
    fn quartic_droplet_cap_has_finite_slope() {
        let mut maximum = 0.0_f32;
        for step in 0..=10_000 {
            let q = step as f32 / 10_000.0;
            maximum = maximum.max(4.0 * q * (1.0 - q * q));
        }
        assert!(maximum <= 1.54 + 1e-3);
    }

    #[test]
    fn smooth_union_keeps_the_distance_field_continuous() {
        fn smooth_min(a: f32, b: f32, k: f32) -> f32 {
            let h = (0.5 + 0.5 * (b - a) / k).clamp(0.0, 1.0);
            b * (1.0 - h) + a * h - k * h * (1.0 - h)
        }
        let k = 9.0;
        for offset in [0.0_f32, 3.0, 6.0] {
            let a = offset;
            let b = 0.0;
            let left = smooth_min(a, b, k);
            let right = smooth_min(a + 1e-4, b, k);
            assert!((left - right).abs() < 1e-3);
        }
    }

    #[test]
    fn premultiplied_decoration_output_never_exceeds_alpha() {
        for opacity in [0.0_f32, 0.22, 0.5, 0.85] {
            for reflection in [0.0_f32, 0.05, 0.4, 0.95] {
                let body_alpha = opacity * 0.94;
                let reflection_alpha = reflection * (1.0 - body_alpha);
                let alpha = body_alpha + reflection_alpha;
                let rgb = 0.17 * body_alpha + reflection_alpha;
                assert!(rgb >= 0.0 && rgb <= alpha + 1e-5);
            }
        }
    }
}
