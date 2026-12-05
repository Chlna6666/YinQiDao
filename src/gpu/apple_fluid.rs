use std::time::{Duration, Instant};

use gpui::{Context, IntoElement, Render, Timer, Window, div, prelude::*, rgb};

use crate::{artwork::ArtworkPalette, audio::visualizer};

use super::{
    SHADER_EXTRA_COLUMNS, ShaderKind, ShaderParams16, next_shader_effect_id, shader_effect_canvas,
};

pub(crate) fn apple_fluid_params(
    track_id: i64,
    palette: Option<&ArtworkPalette>,
    time_base_seconds: f32,
    full_effect: bool,
    renderer_clock_running: bool,
    blur_radius: f32,
    audio: [f32; 3],
    audio_intensity: f32,
) -> ShaderParams16 {
    let fallback = ArtworkPalette::default();
    let palette = palette.unwrap_or(&fallback);
    let dominant = rgb01(palette.dominant_rgb);
    let secondary = rgb01(palette.secondary_rgb);
    let tertiary = mix3(dominant, secondary, 0.46);
    let dark = rgb01(palette.dark_ambient_rgb);
    let seed = ((track_id.unsigned_abs() % 10_007) as f32 / 10_007.0).fract();
    // A non-negative seed means the shader should add Nova's renderer presentation clock. A static
    // design packs the same seed negatively so it stays deterministic per track.
    let packed_seed = if renderer_clock_running {
        seed
    } else {
        -(seed + 1.0)
    };
    // Dynamic mode keeps the full mesh field moving. Static mode selects the cheap, stable
    // gradient branch and anchors its phase to the track seed.
    let motion = if full_effect { 1.0 } else { 0.0 };
    let time = if full_effect {
        time_base_seconds
    } else {
        seed * 97.0
    };
    let dim = (palette.mask_alpha * 0.64).clamp(0.18, 0.46);
    let mut extra = [[0.0; 4]; SHADER_EXTRA_COLUMNS];
    // Mesh gradient reads this lane as its diffusion radius in logical pixels.
    extra[0] = [blur_radius.clamp(0.0, 80.0), 0.0, 0.0, 0.0];
    extra[1] = [
        audio[0].clamp(0.0, 1.0),
        audio[1].clamp(0.0, 1.0),
        audio[2].clamp(0.0, 1.0),
        crate::settings::normalize_stage_effect_strength(audio_intensity),
    ];

    ShaderParams16::from_columns([
        [dominant[0], dominant[1], dominant[2], time],
        [secondary[0], secondary[1], secondary[2], motion],
        [tertiary[0], tertiary[1], tertiary[2], packed_seed],
        [dark[0], dark[1], dark[2], dim],
    ])
    .with_extra(extra)
}

const PALETTE_FADE: Duration = Duration::from_millis(360);

pub(crate) struct AppleFluidView {
    track_id: i64,
    palette: Option<ArtworkPalette>,
    field_track_id: i64,
    palette_transition: Option<(ArtworkPalette, Instant)>,
    dynamic: bool,
    blur_radius: f32,
    fluid_color: Option<[u8; 3]>,
    audio_intensity: f32,
    stage_visible: bool,
    playing: bool,
    animation_seconds: f32,
    running_since: Option<Instant>,
    frame_interval: Duration,
    minimized: bool,
    timer_started: bool,
    effect_id: u64,
}

impl AppleFluidView {
    fn freeze_animation_clock(&mut self, now: Instant) {
        if let Some(started_at) = self.running_since.take() {
            self.animation_seconds = (self.animation_seconds
                + now.saturating_duration_since(started_at).as_secs_f32())
            .rem_euclid(21_600.0);
        }
    }

    fn current_animation_seconds(&self, now: Instant) -> f32 {
        let elapsed = self.running_since.map_or(0.0, |started_at| {
            now.saturating_duration_since(started_at).as_secs_f32()
        });
        (self.animation_seconds + elapsed).rem_euclid(21_600.0)
    }

    pub(crate) fn new() -> Self {
        Self {
            track_id: 0,
            palette: None,
            field_track_id: 0,
            palette_transition: None,
            dynamic: true,
            blur_radius: 16.0,
            fluid_color: None,
            audio_intensity: 0.80,
            stage_visible: false,
            playing: false,
            animation_seconds: 0.0,
            running_since: None,
            frame_interval: Duration::from_micros(16_667),
            minimized: false,
            timer_started: false,
            effect_id: next_shader_effect_id(),
        }
    }

    pub(crate) fn sync(
        &mut self,
        track_id: i64,
        palette: Option<ArtworkPalette>,
        dynamic: bool,
        blur_radius: f32,
        fluid_color: Option<[u8; 3]>,
        audio_intensity: f32,
        stage_visible: bool,
        cx: &mut Context<Self>,
    ) {
        let visibility_changed = self.stage_visible != stage_visible;
        let mode_changed = self.dynamic != dynamic;
        let changed = self.track_id != track_id
            || self.palette != palette
            || mode_changed
            || (self.blur_radius - blur_radius).abs() > f32::EPSILON
            || self.fluid_color != fluid_color
            || (self.audio_intensity - audio_intensity).abs() > f32::EPSILON
            || visibility_changed;
        let now = Instant::now();
        if self.stage_visible && !stage_visible {
            self.freeze_animation_clock(now);
        }
        if !self.stage_visible || !stage_visible {
            self.field_track_id = track_id;
            self.palette_transition = None;
        } else if self.palette != palette {
            // The palette often arrives a frame or more after the track ID. Fade from
            // the currently displayed color, including when the previous fade is in flight.
            self.palette_transition = Some((self.displayed_palette(now), now));
        }
        self.track_id = track_id;
        self.palette = palette;
        self.dynamic = dynamic;
        self.blur_radius = blur_radius;
        self.fluid_color = fluid_color;
        self.audio_intensity = audio_intensity;
        self.stage_visible = stage_visible;

        if changed {
            cx.notify();
        }
    }

    pub(crate) fn set_playing(&mut self, playing: bool, cx: &mut Context<Self>) {
        if self.playing == playing {
            return;
        }
        if self.playing && !playing {
            self.freeze_animation_clock(Instant::now());
        }
        self.playing = playing;
        cx.notify();
    }

    fn displayed_palette(&self, now: Instant) -> ArtworkPalette {
        let target = self.palette.clone().unwrap_or_default();
        self.palette_transition.as_ref().map_or_else(
            || target.clone(),
            |(from, started)| blend_palette(from, &target, now.saturating_duration_since(*started)),
        )
    }

    fn start_clock(&mut self, interval: Duration, cx: &mut Context<Self>) {
        if self.timer_started {
            return;
        }
        self.timer_started = true;
        let interval = interval.max(Duration::from_micros(1_000));
        cx.spawn(async move |this, cx| {
            loop {
                Timer::after(interval).await;
                let Ok(active) = this.update(cx, |this, cx| {
                    let active = this.stage_visible
                        && !this.minimized
                        && ((this.dynamic && this.playing) || this.palette_transition.is_some());
                    if active {
                        cx.notify();
                    } else {
                        this.timer_started = false;
                    }
                    active
                }) else {
                    break;
                };
                if !active {
                    break;
                }
            }
        })
        .detach();
    }
}

fn blend_palette(from: &ArtworkPalette, to: &ArtworkPalette, elapsed: Duration) -> ArtworkPalette {
    let phase = (elapsed.as_secs_f32() / PALETTE_FADE.as_secs_f32()).clamp(0.0, 1.0);
    let t = phase * phase * (3.0 - 2.0 * phase);
    ArtworkPalette {
        dominant_rgb: mix_rgb(from.dominant_rgb, to.dominant_rgb, t),
        secondary_rgb: mix_rgb(from.secondary_rgb, to.secondary_rgb, t),
        dark_ambient_rgb: mix_rgb(from.dark_ambient_rgb, to.dark_ambient_rgb, t),
        brightness: from.brightness + (to.brightness - from.brightness) * t,
        mask_alpha: from.mask_alpha + (to.mask_alpha - from.mask_alpha) * t,
    }
}

fn mix_rgb(from: [u8; 3], to: [u8; 3], amount: f32) -> [u8; 3] {
    let amount = amount.clamp(0.0, 1.0);
    [
        (f32::from(from[0]) + (f32::from(to[0]) - f32::from(from[0])) * amount)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f32::from(from[1]) + (f32::from(to[1]) - f32::from(from[1])) * amount)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f32::from(from[2]) + (f32::from(to[2]) - f32::from(from[2])) * amount)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

#[inline]
fn fluid_should_animate(
    stage_visible: bool,
    dynamic: bool,
    playing: bool,
    minimized: bool,
) -> bool {
    stage_visible && dynamic && playing && !minimized
}

impl Render for AppleFluidView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The retained GPU extension advances with RendererExtensionContext::frame_time
        // (monotonic Instant), not GPUI's UI animation clock. That UI clock can
        // be paused or sampled from an older committed layout after focus loss.
        // Mixing the two made a live background appear frozen until another
        // window event repainted the fluid snapshot.
        let now = Instant::now();
        self.minimized = window.is_minimized();
        let running = fluid_should_animate(
            self.stage_visible,
            self.dynamic,
            self.playing,
            self.minimized,
        );
        if let Some(interval) = window
            .refresh_interval(cx)
            .filter(|interval| !interval.is_zero())
        {
            self.frame_interval = interval;
        }

        visualizer::set_fluid_enabled(running);
        if running {
            // The field is independent of audio analysis, but it follows the
            // transport: paused freezes the current phase, resumed playback
            // continues it. Drive the retained view at the display's own cadence,
            // not a fixed 60 Hz poll.
            if self.running_since.is_none() {
                self.running_since = Some(now);
            }
        } else {
            self.freeze_animation_clock(now);
        }

        // The native GPUI renderer extension samples the presentation clock and
        // changes one 512-byte uniform block, without repainting the view tree.
        let frame = if running {
            visualizer::latest()
        } else {
            Default::default()
        };
        if self
            .palette_transition
            .as_ref()
            .is_some_and(|(_, started)| now.saturating_duration_since(*started) >= PALETTE_FADE)
        {
            self.palette_transition = None;
        }
        if running || (self.stage_visible && !self.minimized && self.palette_transition.is_some()) {
            self.start_clock(self.frame_interval, cx);
        }
        let mut palette = self.displayed_palette(now);
        if let Some([red, green, blue]) = self.fluid_color {
            let tint = [red, green, blue];
            palette.dominant_rgb = mix_rgb(palette.dominant_rgb, tint, 0.55);
            palette.secondary_rgb = mix_rgb(palette.secondary_rgb, tint, 0.42);
        }
        let effect = shader_effect_canvas(
            ShaderKind::Fluid,
            self.effect_id,
            apple_fluid_params(
                self.field_track_id,
                Some(&palette),
                self.current_animation_seconds(now),
                self.dynamic,
                running,
                self.blur_radius,
                [frame.low, frame.mid, frame.high],
                self.audio_intensity,
            ),
            None,
            running,
        );

        let dark = ((palette.dark_ambient_rgb[0] as u32) << 16)
            | ((palette.dark_ambient_rgb[1] as u32) << 8)
            | palette.dark_ambient_rgb[2] as u32;
        div()
            .relative()
            .size_full()
            .bg(rgb(dark))
            .child(effect)
            .into_any_element()
    }
}

fn rgb01(rgb: [u8; 3]) -> [f32; 3] {
    [
        rgb[0] as f32 / 255.0,
        rgb[1] as f32 / 255.0,
        rgb[2] as f32 / 255.0,
    ]
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stage_palette_has_exact_endpoints_and_smooth_midpoint() {
        let a = ArtworkPalette::default();
        let b = ArtworkPalette {
            dominant_rgb: [250, 250, 250],
            ..a.clone()
        };
        assert_eq!(blend_palette(&a, &b, Duration::ZERO), a);
        assert_eq!(blend_palette(&a, &b, PALETTE_FADE), b);
        assert_eq!(
            blend_palette(&a, &b, PALETTE_FADE / 2).dominant_rgb,
            [235, 145, 155]
        );
    }

    #[test]
    fn fluid_clock_follows_transport_and_visibility() {
        assert!(fluid_should_animate(true, true, true, false));
        assert!(!fluid_should_animate(true, true, false, false));
        assert!(!fluid_should_animate(true, false, true, false));
        assert!(!fluid_should_animate(false, true, true, false));
        assert!(!fluid_should_animate(true, true, true, true));
    }

    #[test]
    fn apple_fluid_shader_validates() {
        gpui::WgslShaderSource::from_source(
            "src/gpu/apple_fluid.wgsl",
            include_str!("apple_fluid.wgsl"),
        )
        .expect("Apple fluid WGSL should validate");
    }

    #[test]
    fn fluid_clock_continues_across_focus_and_preserves_pause_phase() {
        let mut fluid = AppleFluidView::new();
        let started_at = Instant::now();
        fluid.animation_seconds = 12.0;
        fluid.running_since = Some(started_at);
        let running = fluid.current_animation_seconds(started_at + Duration::from_secs(3));
        assert!((running - 15.0).abs() < 0.001);

        fluid.freeze_animation_clock(started_at + Duration::from_secs(3));
        assert!(
            (fluid.current_animation_seconds(started_at + Duration::from_secs(10)) - 15.0).abs()
                < 0.001
        );

        fluid.running_since = Some(started_at + Duration::from_secs(10));
        let resumed = fluid.current_animation_seconds(started_at + Duration::from_secs(11));
        assert!((resumed - 16.0).abs() < 0.001);
    }

    #[test]
    fn fluid_time_is_not_audio_position() {
        let first = apple_fluid_params(7, None, 12.5, true, false, 16.0, [0.0; 3], 0.8);
        let second = apple_fluid_params(7, None, 18.5, true, false, 16.0, [0.0; 3], 0.8);
        assert_ne!(first, second);
    }

    #[test]
    fn renderer_clock_state_changes_only_time_control_encoding() {
        let frozen = apple_fluid_params(7, None, 12.5, true, false, 16.0, [0.0; 3], 0.8);
        let running = apple_fluid_params(7, None, 12.5, true, true, 16.0, [0.0; 3], 0.8);
        assert_ne!(frozen, running);
    }

    #[test]
    fn static_design_is_deterministic_for_a_track() {
        let first = apple_fluid_params(7, None, 12.5, false, false, 16.0, [0.0; 3], 0.8);
        let second = apple_fluid_params(7, None, 42.0, false, false, 16.0, [0.0; 3], 0.8);
        assert_eq!(first, second);
        assert_ne!(
            first,
            apple_fluid_params(7, None, 12.5, true, false, 16.0, [0.0; 3], 0.8)
        );
    }

    #[test]
    fn blur_radius_reaches_the_fluid_uniforms() {
        let sharp = apple_fluid_params(7, None, 12.5, true, false, 4.0, [0.0; 3], 0.8);
        let soft = apple_fluid_params(7, None, 12.5, true, false, 24.0, [0.0; 3], 0.8);
        assert_ne!(sharp, soft);
        assert_eq!(soft.extra()[0][0], 24.0);
    }

    #[test]
    fn cheap_fallback_differs_from_full_fluid_parameter_set() {
        let fallback = apple_fluid_params(7, None, 12.5, false, false, 16.0, [0.0; 3], 0.8);
        let full = apple_fluid_params(7, None, 12.5, true, false, 16.0, [0.0; 3], 0.8);
        assert_ne!(fallback, full);
    }
}
