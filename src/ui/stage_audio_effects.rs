use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::{Context, IntoElement, Render, WeakEntity, Window, div, prelude::*, px};

use gpui_tokio::Tokio;

use crate::{
    audio::visualizer,
    gpu::{
        ShaderKind, next_shader_effect_id, shader_effect_canvas, stage_audio_params,
        stage_effect_color,
    },
    model::{PlaybackState, TrackId},
    settings::{SpectrumAlignment, SpectrumStyle, StageEffect},
};

use super::{player_stage::stage_cover_bounds, shell::MusicApp};

// The analyzer publishes a new frame every 30 ms. Repainting faster only
// replays identical uniforms and makes the retained shell miss its frame
// budget, so the effect view follows the analysis cadence instead of 60 Hz.
const AUDIO_FRAME_INTERVAL: Duration = Duration::from_millis(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewKey {
    track: TrackId,
    position_ms: u64,
}

struct PreviewRequest {
    key: PreviewKey,
    path: PathBuf,
}

pub(super) struct StageAudioEffectsView {
    parent: WeakEntity<MusicApp>,
    breath_effect_id: u64,
    spectrum_effect_id: u64,
    glow_effect_id: u64,
    requested_preview: Option<PreviewKey>,
    pending_preview: Option<PreviewRequest>,
    preview_running: bool,
    paused_frame: Option<(TrackId, visualizer::VisualizerFrame)>,
}

impl StageAudioEffectsView {
    pub(super) fn new(parent: WeakEntity<MusicApp>) -> Self {
        Self {
            parent,
            breath_effect_id: next_shader_effect_id(),
            spectrum_effect_id: next_shader_effect_id(),
            glow_effect_id: next_shader_effect_id(),
            requested_preview: None,
            pending_preview: None,
            preview_running: false,
            paused_frame: None,
        }
    }
    pub(super) fn request_preview(&mut self, position_ms: u64, cx: &mut Context<Self>) {
        let Some(parent) = self.parent.upgrade() else {
            return;
        };
        let app = parent.read(cx);
        if !(app.stage_open || app.stage_animating)
            || app.snapshot.state != PlaybackState::Paused
            || !(app.config.stage.cover_breath
                || app.config.stage.bottom_spectrum
                || app.config.stage.bottom_glow)
        {
            return;
        }
        let Some(track) = app.snapshot.current_track.as_ref() else {
            return;
        };
        let key = PreviewKey {
            track: track.id,
            position_ms,
        };
        if self.requested_preview == Some(key) {
            return;
        }
        self.requested_preview = Some(key);
        self.pending_preview = Some(PreviewRequest {
            key,
            path: track.path.clone(),
        });
        self.start_preview(cx);
    }

    fn start_preview(&mut self, cx: &mut Context<Self>) {
        if self.preview_running {
            return;
        }
        let Some(request) = self.pending_preview.take() else {
            return;
        };
        self.preview_running = true;
        let key = request.key;
        let task = Tokio::spawn_result(cx, async move {
            Ok(tokio::task::spawn_blocking(move || {
                visualizer::preview_at(&request.path, Duration::from_millis(key.position_ms))
            })
            .await?)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.preview_running = false;
                // An older decode may finish after the newest pointer position.
                // Show a completed frame only if it still belongs to the desired time/track.
                if view.requested_preview == Some(key)
                    && let Ok(Some(frame)) = result
                {
                    view.paused_frame = Some((key.track, frame));
                    cx.notify();
                }
                view.start_preview(cx);
            });
        })
        .detach();
    }

    pub(super) fn playback_state_changed(&mut self, state: PlaybackState, cx: &mut Context<Self>) {
        if state != PlaybackState::Paused {
            self.requested_preview = None;
            self.pending_preview = None;
            self.paused_frame = None;
        }
        cx.notify();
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
        let visible = (app.stage_open || app.stage_animating) && !window.is_minimized();
        let playing = app.snapshot.state == PlaybackState::Playing;
        let track_id = app.snapshot.current_track.as_ref().map(|track| track.id);
        let effects = settings.cover_breath || settings.bottom_spectrum || settings.bottom_glow;
        visualizer::set_enabled(visible && effects && playing);
        if !visible
            || !effects
            || track_id.is_none()
            || !matches!(
                app.snapshot.state,
                PlaybackState::Playing | PlaybackState::Paused | PlaybackState::Buffering
            )
        {
            return div().into_any_element();
        }
        if playing {
            window.request_invalidation_at(Instant::now() + AUDIO_FRAME_INTERVAL, cx);
        }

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
        let breath_color = stage_effect_color(palette, settings.cover_breath_color);
        let spectrum_color = stage_effect_color(palette, settings.spectrum_color);
        let glow_color = stage_effect_color(palette, settings.bottom_glow_color);
        let breath = settings.effect_strength(StageEffect::CoverBreath);
        let spectrum = settings.effect_strength(StageEffect::BottomSpectrum);
        let glow = settings.effect_strength(StageEffect::BottomGlow);
        let frame = if app.snapshot.state == PlaybackState::Paused {
            self.paused_frame
                .filter(|(id, _)| Some(*id) == track_id)
                .map_or_else(visualizer::latest, |(_, frame)| frame)
        } else {
            visualizer::latest()
        };
        let viewport_bounds = gpui::Bounds::new(gpui::point(px(0.0), px(0.0)), viewport);
        let mut layer = div().absolute().inset_0();
        if settings.cover_breath && breath > 0.0 {
            layer = layer.child(shader_effect_canvas(
                ShaderKind::StageBreath,
                self.breath_effect_id,
                stage_audio_params(
                    frame,
                    cover,
                    viewport_bounds,
                    breath_color,
                    breath,
                    [0.0, 1.0, 0.0, 0.0, 0.0],
                ),
                None,
                false,
            ));
        }
        if settings.bottom_glow && glow > 0.0 {
            layer = layer.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(settings.glow_height))
                    .child(shader_effect_canvas(
                        ShaderKind::StageGlow,
                        self.glow_effect_id,
                        stage_audio_params(
                            frame,
                            cover,
                            viewport_bounds,
                            glow_color,
                            glow,
                            [0.0, 1.0, 0.0, 0.0, 0.0],
                        ),
                        None,
                        false,
                    )),
            );
        }
        if settings.bottom_spectrum && spectrum > 0.0 {
            const BAND_GAP: f32 = 6.0;
            let band_count = settings.spectrum_bands.clamp(16, 64) as f32;
            let bar_width = settings.spectrum_bar_width.clamp(2.0, 64.0);
            let group_width = (band_count * (bar_width + BAND_GAP) - BAND_GAP)
                .min(width)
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
                .left_0()
                .right_0()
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
                        spectrum_color,
                        spectrum,
                        [bar_width, cell_width, style, band_count, alignment],
                    ),
                    None,
                    false,
                ),
            )));
        }
        layer.into_any_element()
    }
}
