//! Floating dock material. Nova samples the pixels already painted in this
//! window; this code never captures the desktop.
use gpui::{AnyElement, BackdropBlurStyle, IntoElement, Rgba, div, prelude::*, px};

use super::theme;
use crate::gpu::{LiquidGlassBackdrop, desktop_glass_style, liquid_glass_view};

pub(super) const BAR_HEIGHT: f32 = 72.0;
pub(super) const FLOAT_GUTTER: f32 = 20.0;
pub(super) const FLOAT_BOTTOM: f32 = 14.0;
pub(super) const MOBILE_CAPSULE_HEIGHT: f32 = 58.0;
pub(super) const MOBILE_CAPSULE_RESERVE: f32 = MOBILE_CAPSULE_HEIGHT + FLOAT_BOTTOM + 8.0;
pub(super) const FLOAT_RESERVE: f32 = BAR_HEIGHT + FLOAT_BOTTOM + 8.0;

/// Add inert end rows without shrinking the visible range under the dock.
pub(super) fn dock_list<R: IntoElement>(
    id: impl Into<gpui::ElementId>,
    count: usize,
    floating: bool,
    min_row_height: f32,
    render: impl Fn(std::ops::Range<usize>, &mut gpui::Window, &mut gpui::App) -> Vec<R> + 'static,
) -> gpui::UniformList {
    let trailing = if floating && count != 0 {
        (FLOAT_RESERVE / min_row_height).ceil() as usize
    } else {
        0
    };
    if trailing == 0 {
        return gpui::uniform_list(id, count, render);
    }
    gpui::uniform_list(id, count + trailing, move |range, window, cx| {
        let mut rows = if range.start < count {
            render(range.start..range.end.min(count), window, cx)
                .into_iter()
                .map(|row| row.into_any_element())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        rows.extend(
            (range.start.max(count)..range.end)
                .map(|_| div().h(px(min_row_height)).into_any_element()),
        );
        rows
    })
}

pub(super) fn scroll_tail() -> gpui::Div {
    div().flex_none().h(px(FLOAT_RESERVE))
}

/// Queue sheet clearance; the main shell itself has no floating footer.
pub(super) fn bottom_reserve(floating: bool) -> f32 {
    if floating { FLOAT_RESERVE } else { BAR_HEIGHT }
}

/// Paint order is backdrop → tint → border, with the player controls as
/// siblings above this plane so the refraction never distorts the controls.
pub(super) fn backplate(
    radius: f32,
    scale: f32,
    liquid: bool,
    sigma: u8,
    lens: Option<[f32; 3]>,
) -> AnyElement {
    #[cfg(nova_liquid_backdrop)]
    let native_lens = lens.filter(|_| liquid);
    #[cfg(not(nova_liquid_backdrop))]
    let native_lens = None::<[f32; 3]>;
    #[cfg(not(nova_liquid_backdrop))]
    let _ = lens;

    // Keep sufficient contrast while leaving actual page pixels visible.
    let (fill, border): (Rgba, Rgba) = if theme::is_dark() {
        (
            theme::dark::scrim(if liquid { 0.23 } else { 0.40 }).into(),
            theme::dark::white(if liquid { 0.16 } else { 0.12 }).into(),
        )
    } else {
        (
            Rgba {
                r: 0.95,
                g: 0.965,
                b: 0.99,
                a: if liquid { 0.17 } else { 0.34 },
            },
            Rgba {
                r: 0.38,
                g: 0.43,
                b: 0.56,
                a: if liquid { 0.13 } else { 0.16 },
            },
        )
    };
    let blur = BackdropBlurStyle::new(px(f32::from(sigma)))
        .auto_quality()
        .saturation(if liquid { 1.17 } else { 1.0 });
    // The compact mobile glass must not contrast a half-resolution sampling
    // grid with adjacent full-resolution text. Keep the per-pass region
    // clipped to the pill and use a full-resolution filter for this surface.
    #[cfg(target_os = "android")]
    let blur = blur.downsample(1);

    #[cfg(nova_liquid_backdrop)]
    let blur = if let Some([x, y, strength]) = native_lens {
        gpui::BackdropBlurStyle {
            lens: gpui::BackdropLens {
                displacement: 14.0,
                pointer: [x, y],
                response: strength,
            },
            ..blur
        }
    } else {
        blur
    };
    div()
        .absolute()
        .inset_0()
        .rounded(px(radius))
        .when(sigma != 0 || native_lens.is_some(), |surface| {
            surface.background_blur(blur)
        })
        .bg(fill)
        .border_1()
        .border_color(border)
        .children((liquid && native_lens.is_none()).then(|| glaze(radius, scale)))
        .into_any_element()
}

// Android uses the same tint and optical rim as the desktop's portable path.
// Its pinned GPUI provides blur, but not the desktop-only compositor lens.
#[cfg(target_os = "android")]
pub(super) fn mobile_backplate(scale: f32, sigma: u8) -> AnyElement {
    // Keep the sampling footprint bounded on mobile GPUs.
    backplate(MOBILE_CAPSULE_HEIGHT * 0.5, scale, true, sigma.min(8), None)
}

// Stable portable rim on branches that don't yet export the compositor lens.
fn glaze(radius: f32, scale: f32) -> AnyElement {
    let mut style = desktop_glass_style(if theme::is_dark() { 0.47 } else { 0.28 }, 0.0);
    style.corner_radius = radius;
    style.host_blur_px = 0.0;
    style.reflection = 1.16;
    style.tint = [0.84, 0.92, 1.0];
    liquid_glass_view(
        0xc100_0000_0000_0000,
        &style,
        (1.0, 1.0),
        scale,
        &[],
        LiquidGlassBackdrop::HostCompositor,
        false,
    )
}
