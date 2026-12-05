//! Opt-in, deterministic visual fixture for the production GPUI/Nova glass shader.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, AppContext, Bounds, Context, IntoElement, MouseButton, Render, RenderImage, Rgba, Window,
    WindowBounds, WindowOptions, div, img, prelude::*, px, rgb, size,
};

use super::{
    LiquidGlassBackdrop, ShaderBackdrop, desktop_glass_style, desktop_window_backdrop,
    liquid_glass_view, next_shader_effect_id,
};

const W: u32 = 720;
const H: u32 = 330;
const X: u32 = 48;
const GLASS_W: u32 = W - 2 * X;
const GLASS_H: u32 = 89;
const REFRACTION_Y: u32 = 71;
const DECORATION_Y: u32 = 209;

pub(crate) fn open() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
    gpui_platform::application_with_renderer_options(crate::platform_renderer_options()).run(
        |cx: &mut App| {
            let mut options = WindowOptions::default();
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(W as f32), px(H as f32)),
                cx,
            )));
            options.titlebar = Some(gpui::TitlebarOptions {
                title: Some("YinQiDao GPU Liquid Glass Lab".into()),
                ..Default::default()
            });
            options.is_resizable = false;
            if cx
                .open_window(options, |_, cx| cx.new(|_| Lab::new()))
                .is_err()
            {
                cx.quit();
            }
            cx.on_window_closed(|cx| cx.quit()).detach();
            cx.activate(true);
        },
    );
}

fn pattern(x: u32, y: u32) -> [u8; 4] {
    let palette = [[13, 25, 53], [24, 81, 114], [105, 42, 99], [159, 79, 60]];
    let c = palette[((x + y / 3) / 48 % 4) as usize];
    let grid = if (x + y / 3) % 48 < 2 || y % 22 < 2 {
        48
    } else {
        0
    };
    [c[0] + grid, c[1] + grid, c[2] + grid, 255]
}

struct Lab {
    background: Arc<RenderImage>,
    snapshot: Arc<ShaderBackdrop>,
    refraction_id: u64,
    decoration_id: u64,
    hovered: bool,
    pressed: bool,
    settle: Option<Instant>,
}

impl Lab {
    fn new() -> Self {
        // RenderImage receives BGRA; the shader source is sampled as RGBA.
        let background = image::RgbaImage::from_fn(W, H, |x, y| {
            let [r, g, b, a] = pattern(x, y);
            image::Rgba([b, g, r, a])
        });
        let snapshot = image::RgbaImage::from_fn(W, H, |x, y| image::Rgba(pattern(x, y)));
        Self {
            background: Arc::new(RenderImage::new(vec![image::Frame::new(background)])),
            snapshot: Arc::new(ShaderBackdrop {
                generation: 1,
                width: W,
                height: H,
                origin_in_overlay: [X as f32, REFRACTION_Y as f32],
                size: [W as f32, H as f32],
                data: snapshot.into_raw().into(),
            }),
            refraction_id: next_shader_effect_id(),
            decoration_id: next_shader_effect_id(),
            hovered: false,
            pressed: false,
            settle: None,
        }
    }

    fn animate(&mut self, window: &Window, cx: &mut Context<Self>) {
        let deadline = Instant::now() + Duration::from_millis(520);
        self.settle = Some(deadline);
        window.request_invalidation_at(deadline, cx);
        cx.notify();
    }
}

impl Render for Lab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = window.scale_factor();
        let size = (GLASS_W as f32, GLASS_H as f32);
        let running = self
            .settle
            .is_some_and(|deadline| deadline > Instant::now());
        let interaction = if self.pressed {
            1.0
        } else if self.hovered {
            0.55
        } else {
            0.0
        };
        let mut textured = desktop_glass_style(0.50, interaction);
        textured.refraction = 3.15;
        textured.blur_px = 1.20;

        let panel = |y| {
            div()
                .absolute()
                .left(px(X as f32))
                .top(px(y as f32))
                .w(px(GLASS_W as f32))
                .h(px(GLASS_H as f32))
        };
        let label = |value: &'static str| {
            div()
                .absolute()
                .left(px(24.0))
                .top(px(34.0))
                .text_color(Rgba {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                })
                .text_size(px(16.0))
                .child(value)
        };

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(0x131d36))
            .child(
                img(self.background.clone())
                    .absolute()
                    .inset_0()
                    .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left(px(48.0))
                    .top(px(23.0))
                    .text_size(px(19.0))
                    .text_color(rgb(0xf5f8ff))
                    .child("YinQiDao / Native GPU liquid glass"),
            )
            .child(
                panel(REFRACTION_Y)
                    .id("fixture-refraction")
                    .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                        this.hovered = *hovered;
                        if !hovered {
                            this.pressed = false;
                        }
                        this.animate(window, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.pressed = true;
                            this.animate(window, cx);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.pressed = false;
                            this.animate(window, cx);
                        }),
                    )
                    .child(liquid_glass_view(
                        self.refraction_id,
                        &textured,
                        size,
                        scale,
                        &[],
                        LiquidGlassBackdrop::Texture(self.snapshot.clone()),
                        running,
                    ))
                    .child(label("A   Sampleable backdrop / GPU refraction")),
            )
            .child(
                panel(DECORATION_Y)
                    .child(liquid_glass_view(
                        self.decoration_id,
                        &desktop_glass_style(0.22, 0.0),
                        size,
                        scale,
                        &[],
                        desktop_window_backdrop(false),
                        false,
                    ))
                    .child(label("B   Desktop lyrics / optical glass at default 22%")),
            )
    }
}

/// A real Windows popup using the same widget styles and backdrop code as
/// DesktopLyricsView. No user settings, playback or library is loaded.
#[cfg(windows)]
pub(crate) fn open_corners_test() {
    use gpui::{WindowBackgroundAppearance, WindowKind};
    gpui_platform::application_with_renderer_options(crate::platform_renderer_options()).run(
        |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(760.0), px(148.0)), cx);
            let options = WindowOptions {
                titlebar: None,
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                kind: WindowKind::PopUp,
                show: false,
                focus: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            };
            let result = cx.open_window(options, |_, cx| {
                cx.new(|_| CornersTest {
                    effect: next_shader_effect_id(),
                    applied: false,
                })
            });
            if let Ok(handle) = result {
                let _ = handle.update(cx, |view, window, cx| {
                    crate::window_platform::configure_desktop_lyrics_window(window, true);
                    view.applied =
                        crate::window_platform::sync_desktop_lyrics_backdrop(window, true);
                    window.show_window();
                    window.refresh();
                    window.request_animation_frame();
                    cx.notify();
                });
            } else {
                cx.quit();
            }
            cx.on_window_closed(|cx| cx.quit()).detach();
        },
    );
}

#[cfg(windows)]
struct CornersTest {
    effect: u64,
    applied: bool,
}

#[cfg(windows)]
impl Render for CornersTest {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let bounds = window.bounds().size;
        let scale = window.scale_factor();
        let material = super::desktop_window_glass_style(0.22, 0.0, self.applied);
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .child(liquid_glass_view(
                self.effect,
                &material,
                (bounds.width.into(), bounds.height.into()),
                scale,
                &[],
                desktop_window_backdrop(self.applied),
                false,
            ))
            .child(
                div()
                    .absolute()
                    .left(px(25.0))
                    .top(px(58.0))
                    .text_color(rgb(0xfefefe))
                    .text_size(px(24.0))
                    .child("YinQiDao / Native rounded backdrop"),
            )
    }
}
