use std::time::{Duration, Instant};

use gpui::{Context, IntoElement, Render, WeakEntity, Window, div, prelude::*, px};

use crate::{
    audio::visualizer,
    gpu::{
        ShaderKind, next_shader_effect_id, shader_effect_canvas, stage_audio_params,
        stage_effect_color,
    },
    model::PlaybackState,
};

use super::{player_stage::stage_cover_bounds, shell::MusicApp};

const AUDIO_FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

pub(super) struct StageAudioEffectsView {
    parent: WeakEntity<MusicApp>,
    breath_effect_id: u64,
    spectrum_effect_id: u64,
}

impl StageAudioEffectsView {
    pub(super) fn new(parent: WeakEntity<MusicApp>) -> Self {
        Self {
            parent,
            breath_effect_id: next_shader_effect_id(),
            spectrum_effect_id: next_shader_effect_id(),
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
        let active = visible && playing && (settings.cover_breath || settings.bottom_spectrum);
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
                stage_audio_params(frame, cover, viewport_bounds, color, intensity),
                None,
                true,
            ));
        }
        if settings.bottom_spectrum {
            layer = layer.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(settings.spectrum_height))
                    .child(shader_effect_canvas(
                        ShaderKind::StageSpectrum,
                        self.spectrum_effect_id,
                        stage_audio_params(frame, cover, viewport_bounds, color, intensity),
                        None,
                        true,
                    )),
            );
        }
        layer.into_any_element()
    }
}
