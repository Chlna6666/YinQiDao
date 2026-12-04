use std::time::{Duration, Instant};

use gpui::{Context, IntoElement, Render, WeakEntity, Window, div, prelude::*, px};

use crate::{
    audio::visualizer,
    gpu::{
        ShaderKind, next_shader_effect_id, shader_effect_canvas, stage_audio_params,
        stage_effect_color,
    },
    model::PlaybackState,
    settings::{SpectrumAlignment, SpectrumStyle},
};

use super::{
    player_stage::{stage_cover_bounds, stage_lyrics_bounds},
    shell::MusicApp,
};

// The analyzer publishes a new frame every 30 ms. Repainting faster only
// replays identical uniforms and makes the retained shell miss its frame
// budget, so the effect view follows the analysis cadence instead of 60 Hz.
const AUDIO_FRAME_INTERVAL: Duration = Duration::from_millis(30);

pub(super) struct StageAudioEffectsView {
    parent: WeakEntity<MusicApp>,
    breath_effect_id: u64,
    spectrum_effect_id: u64,
    glow_effect_id: u64,
}

impl StageAudioEffectsView {
    pub(super) fn new(parent: WeakEntity<MusicApp>) -> Self {
        Self {
            parent,
            breath_effect_id: next_shader_effect_id(),
            spectrum_effect_id: next_shader_effect_id(),
            glow_effect_id: next_shader_effect_id(),
        }
    }
}

impl Render for StageAudioEffectsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(parent) = self.parent.upgrade() else {
            visualizer::set_enabled(false);
            return div().into_any_element();
        };
        let app = parent.read(cx);
        let settings = &app.config.stage;
        let visible = app.stage_open || app.stage_animating;
        let playing = app.snapshot.state == PlaybackState::Playing;
        let active = visible
            && playing
            && (settings.cover_breath || settings.bottom_spectrum || settings.bottom_glow);
        visualizer::set_enabled(active);
        if !active {
            return div().into_any_element();
        }
        window.request_invalidation_at(Instant::now() + AUDIO_FRAME_INTERVAL, cx);

        let viewport = window.viewport_size();
        let width = f32::from(viewport.width).max(1.0);
        let height = f32::from(viewport.height).max(1.0);
        let mut chrome_motion = app.stage_chrome_motion;
        chrome_motion.advance(window.animation_time());
        let lyrics = stage_lyrics_bounds(width, height, chrome_motion.value());
        let lyrics_left = f32::from(lyrics.origin.x);
        let lyrics_width = f32::from(lyrics.size.width).max(1.0);
        let cover = stage_cover_bounds(width, height, chrome_motion.value());
        let palette = app
            .snapshot
            .current_track
            .as_ref()
            .and_then(|track| app.artwork_palettes.get(&track.id));
        let color = stage_effect_color(palette, settings.effect_color);
        let intensity = settings.effect_intensity;
        let frame = visualizer::latest();
        let viewport_bounds = gpui::Bounds::new(gpui::point(px(0.0), px(0.0)), viewport);
        let mut layer = div().absolute().inset_0();
        if settings.cover_breath {
            layer = layer.child(shader_effect_canvas(
                ShaderKind::StageBreath,
                self.breath_effect_id,
                stage_audio_params(
                    frame,
                    cover,
                    viewport_bounds,
                    color,
                    intensity,
                    [0.0, 1.0, 0.0, 0.0, 0.0],
                ),
                None,
                true,
            ));
        }
        if settings.bottom_glow {
            layer = layer.child(
                div()
                    .absolute()
                    .left(px(lyrics_left))
                    .w(px(lyrics_width))
                    .bottom_0()
                    .h(px(settings.glow_height))
                    .child(shader_effect_canvas(
                        ShaderKind::StageGlow,
                        self.glow_effect_id,
                        stage_audio_params(
                            frame,
                            cover,
                            viewport_bounds,
                            color,
                            intensity,
                            [0.0, 1.0, 0.0, 0.0, 0.0],
                        ),
                        None,
                        true,
                    )),
            );
        }
        if settings.bottom_spectrum {
            const BAND_GAP: f32 = 6.0;
            let band_count = settings.spectrum_bands.clamp(16, 64) as f32;
            let bar_width = settings.spectrum_bar_width.clamp(2.0, 64.0);
            let group_width = (band_count * (bar_width + BAND_GAP) - BAND_GAP)
                .min(lyrics_width)
                .max(1.0);
            let cell_width = group_width / band_count;
            let style = match settings.spectrum_style {
                SpectrumStyle::Bars => 0.0,
                SpectrumStyle::Curve => 1.0,
            };
            let alignment = match settings.spectrum_alignment {
                SpectrumAlignment::Left => 0.0,
                SpectrumAlignment::Center => 1.0,
                SpectrumAlignment::Right => 2.0,
            };
            let mut dock = div()
                .absolute()
                .left(px(lyrics_left))
                .w(px(lyrics_width))
                .bottom_0()
                .h(px(settings.spectrum_height))
                .overflow_hidden()
                .flex();
            dock = match settings.spectrum_alignment {
                SpectrumAlignment::Left => dock.justify_start(),
                SpectrumAlignment::Center => dock.justify_center(),
                SpectrumAlignment::Right => dock.justify_end(),
            };
            layer = layer.child(dock.child(div().w(px(group_width)).h_full().child(
                shader_effect_canvas(
                    ShaderKind::StageSpectrum,
                    self.spectrum_effect_id,
                    stage_audio_params(
                        frame,
                        cover,
                        viewport_bounds,
                        color,
                        intensity,
                        [bar_width, cell_width, style, band_count, alignment],
                    ),
                    None,
                    true,
                ),
            )));
        }
        layer.into_any_element()
    }
}
