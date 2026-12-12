use std::sync::Arc;

use gpui::{
    AnimationExt as _, AnyView, BorrowAppContext as _, Context, Entity, Global, 
    IntoElement, ObjectFit, Render, SharedString, Subscription, WeakEntity, Window, div,
    img, linear_color_stop, linear_gradient, prelude::*, px,
};
use lucide_gpui::icon;

use crate::{
    gpu::AppleFluidView,
    model::{PlaybackState, Track, TrackId},
    settings::{StageBackground, StageSettings},
};

use super::{
    app_ui_events::{self, AppUiEvent},
    components::{modal::GlobalModal, tooltip::tooltip},
    player_legacy, stage_audio_effects, stage_controls, stage_lyrics, stage_mechanical, stage_settings_panel,
    shell::{MusicApp, app_listener},
    theme::{dark, SampledMotion, STAGE_BG, TEXT_WHITE, elegant_gradient_for, themed_icon},
};

pub(super) use player_legacy::{NowPlaying, PlaybackProgress, PlaybackTime};

// Desktop split follows the golden ratio: 38.2% artwork, 61.8% lyrics.
// The ratio applies to usable column space, not to the square cover image.
const STAGE_LYRICS_GOLDEN_SHARE: f32 = 0.618_034;
const STAGE_STACKED_BREAKPOINT_PX: f32 = 800.0;
const STAGE_CONTROLS_SLOT_HEIGHT_PX: f32 = 158.0;
const STAGE_METADATA_SLOT_HEIGHT_PX: f32 = 52.0;
const STAGE_CONTENT_VISIBLE_TOP_PX: f32 = 46.0;
const STAGE_CONTENT_VISIBLE_BOTTOM_PX: f32 = 32.0;
// Only the lyrics stop above the capsule. Reserve the same space with chrome
// hidden so revealing the controls cannot move the active cue.
const STAGE_LYRIC_CAPSULE_GAP_PX: f32 = 12.0;
const STAGE_LYRIC_EXTRA_BOTTOM_PX: f32 = stage_settings_panel::STAGE_CAPSULE_BOTTOM_PX
    + stage_settings_panel::STAGE_CAPSULE_HEIGHT_PX
    + STAGE_LYRIC_CAPSULE_GAP_PX
    - STAGE_CONTENT_VISIBLE_BOTTOM_PX;
/// The stage keeps fixed geometry during pure-immersion fade: no lyric reflow.
type StageChromeLayoutMotion = SampledMotion;

#[derive(Clone, Copy, Debug)]
struct StageLayoutMetrics {
    /// The content column split never changes when the chrome fades away.
    horizontal: bool,
    bottom_transport: bool,
    gutter: f32,
    column_gap: f32,
    artwork_column_width: f32,
    lyrics_column_width: f32,
    content_height: f32,
    cover_size: f32,
    controls_width: f32,
    content_top: f32,
    content_bottom: f32,
    metadata_height: f32,
    controls_height: f32,
    cluster_gap: f32,
    metadata_offset_y: f32,
}

impl StageLayoutMetrics {
    fn compute(viewport_width: f32, viewport_height: f32, _visible_progress: f32) -> Self {
        Self::for_viewport(viewport_width, viewport_height, cfg!(target_os = "android"))
    }

    fn for_viewport(viewport_width: f32, viewport_height: f32, mobile: bool) -> Self {
        if mobile {
            return Self::mobile(viewport_width, viewport_height);
        }
        let width = viewport_width.max(320.0);
        let height = viewport_height.max(320.0);
        let horizontal = width >= STAGE_STACKED_BREAKPOINT_PX;
        let gutter = (width * 0.035).clamp(20.0, 48.0);
        let content_width = (width - 2.0 * gutter).max(1.0);
        let column_gap = (content_width * 0.04).clamp(24.0, 48.0);
        let column_space = (content_width - column_gap).max(1.0);
        let artwork_column_width = if horizontal {
            column_space * (1.0 - STAGE_LYRICS_GOLDEN_SHARE)
        } else {
            content_width
        };
        let lyrics_column_width = if horizontal {
            column_space - artwork_column_width
        } else {
            content_width
        };
        // Keep text, artwork and lyric viewport metrics invariant across fade frames.
        let content_top = STAGE_CONTENT_VISIBLE_TOP_PX;
        let content_bottom = STAGE_CONTENT_VISIBLE_BOTTOM_PX;
        let metadata_height = STAGE_METADATA_SLOT_HEIGHT_PX;
        let controls_height = STAGE_CONTROLS_SLOT_HEIGHT_PX;
        let cluster_gap = 12.0;
        let available_height = (height - content_top - content_bottom).max(1.0);
        let cover_height_limit = if horizontal {
            (available_height - metadata_height - controls_height - cluster_gap * 2.0)
                .max(1.0)
                * 0.90
        } else {
            // Keep part of the viewport available for lyrics on narrow windows.
            (available_height
                - metadata_height
                - controls_height
                - cluster_gap * 2.0
                - 180.0)
                .max(1.0)
        };
        let cover_width_limit = if horizontal {
            artwork_column_width * 0.88
        } else {
            content_width * 0.60
        };
        let cover_size = cover_width_limit
            .min(cover_height_limit)
            .min(if horizontal { 400.0 } else { 280.0 })
            .max(1.0);
        let controls_width = (artwork_column_width - 12.0).min(320.0).max(1.0);

        Self {
            horizontal,
            bottom_transport: false,
            gutter,
            column_gap,
            artwork_column_width,
            lyrics_column_width,
            content_height: available_height,
            cover_size,
            controls_width,
            content_top,
            content_bottom,
            metadata_height,
            controls_height,
            cluster_gap,
            metadata_offset_y: 0.0,
        }
    }

    fn mobile(width: f32, height: f32) -> Self {
        // Inputs are logical viewport dimensions, never physical pixels or a
        // device-orientation flag. Short wide screens get a two-column layout.
        let gutter = (width * 0.042).clamp(12.0, 26.0);
        let inner = (width - 2.0 * gutter).max(1.0);
        let horizontal = inner >= 510.0 && width >= height;
        let compact_height = height < 480.0;
        let content_top = if horizontal || compact_height { 48.0 } else { 54.0 };
        let content_bottom = if horizontal { 12.0 } else { 56.0 };
        let content_height = (height - content_top - content_bottom).max(1.0);
        let column_gap = 16.0;
        let artwork_column_width = if horizontal {
            // Reserve enough width for the five playback targets even on short,
            // wide phones; give the rest of the viewport to the lyric column.
            ((inner - column_gap) * (1.0 - STAGE_LYRICS_GOLDEN_SHARE)).max(258.0)
        } else {
            inner
        };
        let controls_height = if compact_height { 88.0 } else { 108.0 };
        let metadata_height = if compact_height { 52.0 } else if horizontal { 62.0 } else { 60.0 };
        let cluster_gap = 6.0;
        let cover_budget = if horizontal {
            content_height - controls_height - metadata_height - 2.0 * cluster_gap
        } else {
            // Portrait puts a square thumbnail in the metadata row, not
            // a second artwork row above the lyrics.
            0.0
        };
        let cover_size = cover_budget
            .min(artwork_column_width * if horizontal { 0.83 } else { 0.54 })
            .min(if horizontal { 340.0 } else { 260.0 })
            .max(0.0);
        Self {
            horizontal,
            bottom_transport: !horizontal,
            gutter,
            column_gap,
            artwork_column_width,
            lyrics_column_width: if horizontal { inner - column_gap - artwork_column_width } else { inner },
            content_height,
            cover_size,
            controls_width: artwork_column_width.min(440.0),
            content_top,
            content_bottom,
            metadata_height,
            controls_height,
            cluster_gap,
            metadata_offset_y: 0.0,
        }
    }

    fn artwork_cluster_height(self) -> f32 {
        if self.bottom_transport {
            self.cover_size + self.metadata_height + self.cluster_gap
        } else {
            self.cover_size + self.metadata_height + self.controls_height + 2.0 * self.cluster_gap
        }
    }

    /// The visible player centers the whole artwork/metadata/controls cluster.
    /// When chrome vanishes, move only the cover into the column's center,
    /// leaving the column width and lyrics layout perfectly stationary.
    fn immersive_cover_offset_y(self) -> f32 {
        if !self.horizontal {
            // On narrow stacked layouts vertical translation would overlap
            // lyrics below the artwork; do not move the cover in that mode.
            return 0.0;
        }
        ((self.artwork_cluster_height() - self.cover_size) * 0.5)
            .min((self.content_height - self.cover_size).max(0.0) * 0.5)
    }

    /// Offset relative to the stable visible-chrome flex slot.
    ///
    /// In the compositor the sampled Translation animation on a descendant of
    /// the Stage composite layer can be lost to retained replay. Relative
    /// positioning is deterministic, preserves flex geometry/lyric columns and
    /// is sampled by the same interruptible SampledMotion as the other chrome.
    fn cover_visual_offset_y(self, visible_progress: f32) -> f32 {
        self.immersive_cover_offset_y() * (1.0 - visible_progress.clamp(0.0, 1.0))
    }
}

#[derive(Default)]
struct StagePlayerViewCache {
    view: Option<Entity<StagePlayerView>>,
}

impl Global for StagePlayerViewCache {}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct StagePlayerRenderKey {
    track_id: Option<TrackId>,
    artwork_ptr: usize,
    artwork_len: usize,
}

#[derive(Clone)]
struct StageCoverRenderData {
    track_id: Option<TrackId>,
    title: SharedString,
    artist: SharedString,
    artwork: Option<Arc<[u8]>>,
}

impl Default for StageCoverRenderData {
    fn default() -> Self {
        Self {
            track_id: None,
            title: SharedString::new_static(crate::i18n::text("ui-nothing-is-playing-bb1ae5","未在播放音乐")),
            artist: SharedString::new_static(crate::i18n::text("ui-choose-some-music-931e68", "请选择音乐")),
            artwork: None,
        }
    }
}

impl StageCoverRenderData {
    fn from_track(track: Option<&Track>, artwork: Option<Arc<[u8]>>) -> Self {
        let Some(track) = track else {
            return Self {
                artwork,
                ..Self::default()
            };
        };
        Self {
            track_id: Some(track.id),
            title: SharedString::from(track.title.clone()),
            artist: SharedString::from(track.artist.clone()),
            artwork,
        }
    }
}

pub(super) fn sync_chrome_if_created(app: &MusicApp, cx: &mut Context<MusicApp>) {
    let existing = cx
        .try_global::<StagePlayerViewCache>()
        .and_then(|cache| cache.view.clone());
    let Some(stage) = existing else {
        return;
    };

    stage.update(cx, |stage, cx| {
        if stage.chrome_epoch != app.stage_chrome_epoch {
            stage.chrome_epoch = app.stage_chrome_epoch;
            stage.chrome_layout = app.stage_chrome_motion;
            cx.notify();
        }
    });
}

pub(super) fn sync_if_created(app: &MusicApp, cx: &mut Context<MusicApp>) {
    let existing = cx
        .try_global::<StagePlayerViewCache>()
        .and_then(|cache| cache.view.clone());
    let Some(stage) = existing else {
        return;
    };

    let track_id = app.snapshot.current_track.as_ref().map(|track| track.id);
    let artwork = track_id.and_then(|id| app.artworks.get(&id).cloned());
    let key = StagePlayerRenderKey {
        track_id,
        artwork_ptr: artwork.as_ref().map_or(0, |bytes| bytes.as_ptr() as usize),
        artwork_len: artwork.as_ref().map_or(0, |bytes| bytes.len()),
    };

    stage.update(cx, |stage, cx| {
        let mut changed = false;
        if stage.key != key {
            stage.key = key;
            stage.cover = StageCoverRenderData::from_track(
                app.snapshot.current_track.as_ref(),
                artwork,
            );
            changed = true;
        }
        if changed {
            stage.audio_effects.update(cx, |_, cx| cx.notify());
            cx.notify();
        }
    });
}

#[cfg(target_os = "android")]
pub(super) fn close_mobile_lyrics(window: &Window, cx: &mut Context<MusicApp>) -> bool {
    let viewport = window.viewport_size();
    if !StageLayoutMetrics::compute(f32::from(viewport.width), f32::from(viewport.height), 1.0)
        .bottom_transport
    {
        return false;
    }
    let stage = cx.try_global::<StagePlayerViewCache>().and_then(|cache| cache.view.clone());
    stage.is_some_and(|stage| stage.update(cx, |stage, cx| {
        if stage.mobile_page != MobileStagePage::Lyrics {
            return false;
        }
        stage.select_mobile_page(MobileStagePage::Cover, cx);
        true
    }))
}

pub(super) fn render(
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
    fluid_background: Entity<AppleFluidView>,
) -> gpui::AnyElement {
    let lyrics = stage_lyrics::view(app, cx);
    let controls = stage_controls::view(app, cx);
    let track_id = app.snapshot.current_track.as_ref().map(|track| track.id);
    let artwork = track_id.and_then(|id| app.artworks.get(&id).cloned());
    let key = StagePlayerRenderKey {
        track_id,
        artwork_ptr: artwork.as_ref().map_or(0, |bytes| bytes.as_ptr() as usize),
        artwork_len: artwork.as_ref().map_or(0, |bytes| bytes.len()),
    };
    let playing = app.snapshot.state == PlaybackState::Playing;
    let visible = app.stage_open || app.stage_animating;
    let initial_chrome_motion = app.stage_chrome_motion;
    let initial_chrome_epoch = app.stage_chrome_epoch;
    let initial_stage_settings = app.config.stage.clone();
    let parent = cx.entity().downgrade();

    let ui_events = app_ui_events::bridge(cx);
    let initial_fluid = fluid_background.clone();
    let initial_lyrics = lyrics.clone();
    let initial_controls = controls.clone();
    let stage = cx.update_default_global(move |cache: &mut StagePlayerViewCache, cx| {
        if let Some(view) = &cache.view {
            return view.clone();
        }
        let view_events = ui_events.clone();
        let audio_effects =
            cx.new(|_| stage_audio_effects::StageAudioEffectsView::new(parent.clone()));
        let view = cx.new(move |cx| {
            let ui_subscription = cx.subscribe(&view_events, |stage: &mut StagePlayerView, _bridge, event, cx| {
                match *event {
                    AppUiEvent::PlaybackStateChanged(state) => {
                        if let Some(model) = stage.mechanical_background.as_ref() {
                            model.update(cx, |_, cx| cx.notify());
                        }
                        let playing = state == PlaybackState::Playing;
                        if stage.playing != playing {
                            stage.playing = playing;
                            stage.fluid_background.update(cx, |view, cx| view.set_playing(playing, cx));
                        }
                        stage.audio_effects.update(cx, |view, cx| view.playback_state_changed(state, cx));
                    }
                    AppUiEvent::ProgressChanged { position_ms, .. } => {
                        if let Some(model) = stage.mechanical_background.as_ref() {
                            model.update(cx, |_, cx| cx.notify());
                        }
                        stage.audio_effects.update(cx, |view, cx| view.request_preview(position_ms, cx));
                    }
                }
            });
            StagePlayerView {
                parent: parent.clone(),
                fluid_background: initial_fluid,
                mechanical_background: None,
                lyrics: initial_lyrics,
                controls: initial_controls,
                cover: StageCoverRenderData::default(),
                key: StagePlayerRenderKey::default(),
                playing: false,
                visible,
                chrome_layout: initial_chrome_motion,
                chrome_epoch: initial_chrome_epoch,
                stage_settings: initial_stage_settings,
                audio_effects,
                mobile_page: MobileStagePage::default(),
                mobile_motion: MobilePageMotion::default(),
                _ui_subscription: ui_subscription,
            }
        });
        cache.view = Some(view.clone());
        view
    });

    stage.update(cx, |stage, cx| {
        let mut changed = false;
        let mut effects_changed = false;
        let fluid_changed = stage.fluid_background != fluid_background;
        if stage.key != key {
            stage.key = key;
            stage.cover = StageCoverRenderData::from_track(
                app.snapshot.current_track.as_ref(),
                artwork.clone(),
            );
            changed = true;
        }
        if fluid_changed {
            stage.fluid_background = fluid_background.clone();
            changed = true;
        }
        if stage.playing != playing || fluid_changed {
            effects_changed |= stage.playing != playing;
            stage.playing = playing;
            let fluid = stage.fluid_background.clone();
            fluid.update(cx, |view, cx| view.set_playing(playing, cx));
        }
        if stage.visible != visible {
            stage.visible = visible;
            effects_changed = true;
        }
        if stage.lyrics != lyrics {
            stage.lyrics = lyrics.clone();
            changed = true;
        }
        if stage.controls != controls {
            stage.controls = controls.clone();
            changed = true;
        }
        if stage.chrome_epoch != app.stage_chrome_epoch {
            stage.chrome_epoch = app.stage_chrome_epoch;
            stage.chrome_layout = app.stage_chrome_motion;
            changed = true;
        }
        if stage.stage_settings != app.config.stage {
            stage.stage_settings = app.config.stage.clone();
            changed = true;
            effects_changed = true;
        }
        if effects_changed {
            stage.audio_effects.update(cx, |_, cx| cx.notify());
        }
        if changed {
            cx.notify();
        }
    });

    // StageLyrics owns its own retained/cached boundary. Keep the stage shell cached as well so
    // a lyric-only notify makes StagePlayerView a TraversalAncestor instead of rerendering cover,
    // metadata, controls, and the whole stage layout. Direct StagePlayer updates (track/chrome
    // layout/etc.) still invalidate this view and take the normal render path.
    div().size_full().child(AnyView::from(stage)).into_any_element()
}


pub(super) fn stage_cover_bounds(
    viewport_width: f32,
    viewport_height: f32,
    visible_progress: f32,
) -> gpui::Bounds<gpui::Pixels> {
    let layout = StageLayoutMetrics::compute(viewport_width, viewport_height, visible_progress);
    let center_x = layout.gutter
        + if layout.horizontal {
            layout.artwork_column_width * 0.5
        } else {
            (viewport_width - 2.0 * layout.gutter).max(1.0) * 0.5
        };
    let cluster_height = layout.artwork_cluster_height();
    let top = layout.content_top
        + ((layout.content_height - cluster_height) * 0.5).max(0.0)
        + layout.cover_visual_offset_y(visible_progress);
    gpui::Bounds::new(
        gpui::point(
            px(center_x - layout.cover_size * 0.5),
            px(top),
        ),
        gpui::size(px(layout.cover_size), px(layout.cover_size)),
    )
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum MobileStagePage {
    #[default]
    Cover,
    Lyrics,
}

#[derive(Default)]
struct MobilePageMotion {
    position: f32,
    touch_delta: gpui::Point<gpui::Pixels>,
    horizontal: Option<bool>,
    from: f32,
    started: Option<std::time::Instant>,
}

impl MobilePageMotion {
    fn sample(&mut self, target: f32, now: std::time::Instant) -> bool {
        let Some(start) = self.started else { return false };
        let phase = (now.saturating_duration_since(start).as_secs_f32() / 0.23).min(1.0);
        self.position = self.from + (target - self.from) * super::theme::ease_out_cubic(phase);
        if phase >= 1.0 {
            self.position = target;
            self.started = None;
        }
        self.started.is_some()
    }
}

/// Translate the prepaint origin (the same mechanism GPUI uses for scroll)
/// while leaving both pages' layout and the dock geometry unchanged.
struct MobilePageOffset {
    child: gpui::AnyElement,
    x: gpui::Pixels,
}

impl gpui::IntoElement for MobilePageOffset {
    type Element = Self;
    fn into_element(self) -> Self { self }
}

impl gpui::Element for MobilePageOffset {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> { None }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }

    fn request_layout(&mut self, _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::diagnostics::inspector::InspectorElementId>, window: &mut Window, cx: &mut gpui::App,
    ) -> (gpui::LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(&mut self, _: Option<&gpui::GlobalElementId>, _: Option<&gpui::diagnostics::inspector::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>, _: &mut (), window: &mut Window, cx: &mut gpui::App,
    ) {
        window.with_element_offset(gpui::point(self.x, px(0.0)), |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(&mut self, _: Option<&gpui::GlobalElementId>, _: Option<&gpui::diagnostics::inspector::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut gpui::App,
    ) {
        self.child.paint(window, cx);
    }
}

impl MobileStagePage {
    fn position(self) -> f32 {
        if self == Self::Lyrics { 1.0 } else { 0.0 }
    }
}

struct StagePlayerView {
    parent: WeakEntity<MusicApp>,
    fluid_background: Entity<AppleFluidView>,
    mechanical_background: Option<Entity<stage_mechanical::MechanicalStage>>,
    lyrics: Entity<stage_lyrics::StageLyricsView>,
    controls: Entity<stage_controls::StageControlsView>,
    cover: StageCoverRenderData,
    key: StagePlayerRenderKey,
    playing: bool,
    chrome_layout: StageChromeLayoutMotion,
    chrome_epoch: u64,
    stage_settings: StageSettings,
    visible: bool,
    audio_effects: Entity<stage_audio_effects::StageAudioEffectsView>,
    mobile_page: MobileStagePage,
    mobile_motion: MobilePageMotion,
    _ui_subscription: Subscription,
}

impl Render for StagePlayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // with_layout_animation_target already schedules the next platform presentation frame.
        // Sample the shared frame clock instead of running a second fixed 60 Hz timer.
        let layout_animating = self.chrome_layout.advance(window.animation_time());

        let visible_progress = self.chrome_layout.value();
        let viewport = window.viewport_size();
        #[cfg(target_os = "android")]
        let (stage_top, stage_bottom) = {
            let insets = cx.global::<crate::android::ContentInsets>();
            (insets.stage_top, insets.stage_bottom)
        };
        #[cfg(not(target_os = "android"))]
        let (stage_top, stage_bottom) = (0.0, 0.0);
        let layout = StageLayoutMetrics::compute(
            f32::from(viewport.width),
            (f32::from(viewport.height) - stage_top - stage_bottom).max(1.0),
            visible_progress,
        );

        // The exact same golden split is passed to both renderer branches.
        // No independent window-width estimates are used in the lyric column.
        // Current GPUI retains AnyView subtrees automatically; a sized
        // layout boundary replaces the removed AnyView::cached wrapper.
        let lyrics = div()
            .when(layout.horizontal, |column| column.w(px(layout.lyrics_column_width)).h_full())
            .when(!layout.horizontal, |column| column.w_full().flex_1())
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .pb(px(if layout.bottom_transport { 0.0 } else { STAGE_LYRIC_EXTRA_BOTTOM_PX }))
            .child(AnyView::from(self.lyrics.clone()));
        let controls = div()
            .w(px(layout.controls_width))
            .h(px(layout.controls_height))
            .child(AnyView::from(self.controls.clone()));

        let metadata = stage_metadata(
            &self.cover,
            visible_progress,
            layout.metadata_offset_y,
            layout.cover_size.max(if cfg!(target_os = "android") { layout.controls_width } else { 0.0 }),
            self.parent.clone(),
        );
        let control_slot = div()
            .w_full()
            .h(px(layout.controls_height))
            .flex_none()
            .overflow_hidden()
            .flex()
            .justify_center()
            .child(controls);

        // Do not use a frame-local sampled compositor Translation here: when
        // Stage is wrapped in a retained composite layer, that nested binding
        // can replay without moving the cover (verified in capture). A relative
        // top offset is actually painted and leaves the flex slot unchanged.
        // Only one cover node changes position; no lyric geometry is recomputed.
        let cover = div()
            .relative()
            .top(px(layout.cover_visual_offset_y(visible_progress)))
            .w(px(layout.cover_size))
            .h(px(layout.cover_size))
            .flex_none()
            .child(stage_artwork(&self.cover, layout.cover_size));

        let artwork_column = div()
            .w(px(layout.artwork_column_width))
            .h(if layout.horizontal {
                px(layout.content_height)
            } else {
                px(layout.artwork_cluster_height())
            })
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(layout.cluster_gap))
            .children((layout.cover_size >= 1.0).then_some(cover))
            .child(
                div()
                    .w_full()
                    .h(px(layout.metadata_height))
                    .flex_none()
                    .overflow_hidden()
                    .child(metadata),
            );
        let (artwork_column, bottom_controls) = if layout.bottom_transport {
            (artwork_column, Some(control_slot))
        } else {
            (artwork_column.child(control_slot), None)
        };

        let columns = if layout.horizontal {
            div()
                .relative()
                .flex()
                .flex_1()
                .min_h(px(0.0))
                .gap(px(layout.column_gap))
                .items_center()
                .child(artwork_column)
                .child(lyrics)
        } else {
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .gap(px(12.0))
                .items_center()
                .children((!layout.bottom_transport).then_some(artwork_column))
                .child(lyrics)
        };

        let columns = if layout.bottom_transport {
            let moving = self.mobile_motion.sample(self.mobile_page.position(), window.animation_time());
            if moving {
                window.request_animation_frame();
            }
            let position = self.mobile_motion.position;
            let width = layout.artwork_column_width;
            let drag = !super::theme::prefers_reduced_motion();
            let cover = (position < 1.0).then(|| MobilePageOffset {
                child: div().absolute().inset_0().flex().flex_col()
                    .child(self.mobile_cover_page(layout, visible_progress, cx)).into_any_element(),
                x: px(-position * width),
            });
            let lyrics = (position > 0.0).then(|| MobilePageOffset {
                child: div().absolute().inset_0().flex().flex_col().gap_3()
                    .child(mobile_stage_track(&self.cover, visible_progress, self.parent.clone()))
                    .child(columns)
                    .into_any_element(),
                x: px((1.0 - position) * width),
            });
            div()
                .flex_1().min_h(px(0.0)).w_full().flex().flex_col().gap_2()
                .child(div()
                    .id("stage-mobile-swipe-area")
                    .relative().flex_1().min_h(px(0.0)).w_full().overflow_hidden()
                    .on_scroll_wheel(cx.listener(move |view, event: &gpui::ScrollWheelEvent, _, cx| {
                        view.handle_mobile_page_swipe(event, width, drag, cx);
                    }))
                    .children(cover)
                    .children(lyrics))
                .into_any_element()
        } else {
            self.mobile_motion.position = self.mobile_page.position();
            self.mobile_motion.started = None;
            columns.into_any_element()
        };

        let wants_model = self.stage_settings.background == StageBackground::Mechanical;
        let model_mode = wants_model && stage_mechanical::is_available(cx);
        #[cfg(target_os = "android")]
        let use_gpu_background = !wants_model && cx.try_global::<crate::android::ActiveRenderer>()
            .is_some_and(|renderer| matches!(renderer.0, gpui::RendererBackend::NovaOpenGl | gpui::RendererBackend::NovaVulkan));
        #[cfg(not(target_os = "android"))]
        let use_gpu_background = !wants_model;
        let background = if model_mode {
            let parent = self.parent.clone();
            AnyView::from(
                self.mechanical_background
                    .get_or_insert_with(|| cx.new(|_| stage_mechanical::MechanicalStage::new(parent)))
                    .clone(),
            ).into_any_element()
        } else if use_gpu_background {
            self.mechanical_background = None;
            ambient_background(
                self.fluid_background.clone(),
                self.stage_settings.background_brightness,
            )
        } else {
            self.mechanical_background = None;
            div().absolute().inset_0().bg(STAGE_BG).into_any_element()
        };

        div()
            .id("stage-player-root")
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(STAGE_BG)
            .text_color(TEXT_WHITE)
            // Pointer activity is handled once by shell's stage-drawer-root. Duplicating the same
            // move/down handlers here caused nested Entity::update calls for every pointer event.
            .child(background)
            .children(use_gpu_background.then(|| AnyView::from(self.audio_effects.clone())))
            .children(layout.bottom_transport.then(|| {
                div().absolute().inset_0()
                    .bg(dark::scrim(if model_mode { 0.28 } else { 0.80 }))
            }))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .px(px(layout.gutter))
                    .pt(px(stage_top + layout.content_top))
                    .pb(px(stage_bottom + layout.content_bottom))
                    .child(columns)
                    .children(bottom_controls),
            )
            .children((layout.bottom_transport && visible_progress > 0.001).then(|| {
                div().absolute().top(px(stage_top)).left_0().right_0()
                    .child(self.mobile_page_picker(visible_progress, cx))
            }))
            .child(stage_settings_panel::render_trigger(
                self.parent.clone(),
                visible_progress,
                self.stage_settings.lyrics.show_translation,
                layout.bottom_transport,
                stage_bottom,
            ))
            .with_layout_animation_target(layout_animating)
    }
}

impl StagePlayerView {
    fn handle_mobile_page_swipe(
        &mut self, event: &gpui::ScrollWheelEvent, width: f32, drag: bool, cx: &mut Context<Self>,
    ) {
        use gpui::TouchPhase;
        let delta = event.delta.pixel_delta(px(1.0));
        match event.touch_phase {
            TouchPhase::Started => {
                self.mobile_motion.touch_delta = gpui::point(px(0.0), px(0.0));
                self.mobile_motion.horizontal = None;
            }
            TouchPhase::Moved => {
                let motion = &mut self.mobile_motion;
                motion.touch_delta = motion.touch_delta + delta;
                let x = f32::from(motion.touch_delta.x).abs();
                let y = f32::from(motion.touch_delta.y).abs();
                if motion.horizontal.is_none() && x.max(y) >= 8.0 {
                    motion.horizontal = Some(x > y * 1.25);
                    if drag && motion.horizontal == Some(true) {
                        motion.sample(self.mobile_page.position(), std::time::Instant::now());
                        motion.started = None;
                        motion.position = (motion.position - f32::from(motion.touch_delta.x) / width).clamp(0.0, 1.0);
                    }
                } else if drag && motion.horizontal == Some(true) {
                    motion.position = (motion.position - f32::from(delta.x) / width).clamp(0.0, 1.0);
                }
                if motion.horizontal == Some(true) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            TouchPhase::Ended => {
                let horizontal = self.mobile_motion.horizontal.take() == Some(true);
                let swipe = f32::from(self.mobile_motion.touch_delta.x);
                if horizontal {
                    let page = if swipe <= -36.0 { MobileStagePage::Lyrics }
                        else if swipe >= 36.0 { MobileStagePage::Cover }
                        else { self.mobile_page };
                    self.select_mobile_page(page, cx);
                    cx.stop_propagation();
                }
            }
            _ => {
                if self.mobile_motion.horizontal.take() == Some(true) {
                    self.select_mobile_page(self.mobile_page, cx);
                }
            }
        }
    }

    fn select_mobile_page(&mut self, page: MobileStagePage, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        let motion = &mut self.mobile_motion;
        motion.sample(self.mobile_page.position(), now);
        let target = page.position();
        if super::theme::prefers_reduced_motion() || (motion.position - target).abs() < 0.001 {
            motion.position = target;
            motion.started = None;
        } else {
            motion.from = motion.position;
            motion.started = Some(now);
        }
        if self.mobile_page != page {
            self.mobile_page = page;
            if page == MobileStagePage::Lyrics {
                self.lyrics.update(cx, |lyrics, cx| lyrics.begin_portrait_reveal(cx));
            }
        }
        cx.notify();
    }

    fn mobile_page_picker(&self, visibility: f32, cx: &mut Context<Self>) -> gpui::Div {
        let en = crate::i18n::locale_tag() == "en";
        const TAB_WIDTH: f32 = 62.0;
        let position = self.mobile_motion.position.clamp(0.0, 1.0);
        div().w_full().h(px(44.0)).flex_none().flex().items_center().justify_center()
            .opacity(visibility)
            .child(div().relative().flex().flex_none().items_center().h(px(44.0))
                .child(div().absolute().left_0().right_0().top(px(8.0)).h(px(28.0))
                    .rounded_full().bg(dark::white(0.07)))
                .child(div().absolute().left(px(2.0 + position * TAB_WIDTH)).top(px(10.0))
                    .w(px(TAB_WIDTH - 4.0)).h(px(24.0)).rounded_full().bg(dark::white(0.15)))
                .children([
                    (MobileStagePage::Cover, "stage-mobile-tab-cover", if en { "Cover" } else { "封面" }),
                    (MobileStagePage::Lyrics, "stage-mobile-tab-lyrics", if en { "Lyrics" } else { "歌词" }),
                ].into_iter().map(|(page, id, label)| {
                    let selected = self.mobile_page == page;
                    div().id(id).w(px(TAB_WIDTH)).h(px(44.0)).flex_none()
                        .flex().items_center().justify_center()
                        .rounded_full().text_sm().font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(dark::white(if selected { 1.0 } else { 0.66 }))
                        .active(|tab| tab.opacity(0.78))
                        .on_click(cx.listener(move |view, _, _, cx| view.select_mobile_page(page, cx)))
                        .child(label)
                })))
    }

    fn mobile_cover_page(
        &self,
        layout: StageLayoutMetrics,
        visibility: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // Budget for the page picker, both gaps and the separate title/artist.
        // On low-height split windows, let the artwork disappear before text.
        let available = layout.content_height - layout.controls_height - 44.0 - 80.0;
        let text_width = (layout.artwork_column_width * 0.88).min(360.0);
        let side = available.min(text_width).max(0.0);
        let has_art = self.cover.artwork.is_some();
        let artwork = if has_art {
            stage_artwork(&self.cover, side)
        } else {
            div().size(px(side)).rounded_2xl()
                .bg(dark::white(0.075)).border_1().border_color(dark::white(0.12))
                .flex().items_center().justify_center()
                .child(themed_icon(icon!(music), (side * 0.24).min(67.0), dark::white(0.60)))
                .into_any_element()
        };
        div().id("mobile-stage-cover-page").flex_1().min_h(px(0.0)).w_full()
            .flex().flex_col().items_center().justify_center().gap_3().overflow_hidden()
            .children((side >= 24.0).then(|| {
                div().id("mobile-stage-cover-open-lyrics").flex_none().child(artwork)
                    .on_click(cx.listener(|view, _, _, cx| view.select_mobile_page(MobileStagePage::Lyrics, cx)))
            }))
            .child(div().w(px(text_width)).min_w(px(0.0)).flex_none().opacity(visibility)
                .flex().flex_col().gap_1()
                .child(div().text_xl().font_weight(gpui::FontWeight::SEMIBOLD)
                    .truncate().child(self.cover.title.clone()))
                .child(div().text_sm().text_color(dark::white(0.66)).truncate().child(self.cover.artist.clone())))
            .into_any_element()
    }
}

fn mobile_stage_track(
    data: &StageCoverRenderData,
    visibility: f32,
    parent: WeakEntity<MusicApp>,
) -> gpui::AnyElement {
    let cover = div().size(px(52.0)).flex_none().rounded_lg().overflow_hidden()
        .bg(dark::white(0.08)).border_1().border_color(dark::white(0.12))
        .flex().items_center().justify_center()
        .child(if let Some(bytes) = data.artwork.clone() {
            img(crate::ui::image_cache::encoded_png(bytes)).size_full()
                .object_fit(ObjectFit::Cover).into_any_element()
        } else {
            themed_icon(icon!(music), 23.0, dark::white(0.67)).into_any_element()
        });
    div().w_full().h(px(60.0)).flex_none().flex().items_center().gap_3()
        .opacity(visibility)
        .child(cover)
        .child(div().flex_1().min_w(px(0.0)).flex().flex_col().gap_0p5()
            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).truncate().child(data.title.clone()))
            .child(div().text_sm().text_color(dark::white(0.63)).truncate().child(data.artist.clone())))
        .children(data.track_id.map(|_| {
            div().id("mobile-stage-track-info").size(px(44.0)).flex_none().rounded_full()
                .flex().items_center().justify_center()
                .active(|el| el.bg(dark::white(0.10)))
                .child(themed_icon(icon!(ellipsis), 20.0, dark::white(0.77)))
                .on_click(move |_, _, cx| {
                    let _ = parent.update(cx, |app, cx| app.open_modal(GlobalModal::TrackInfo, cx));
                })
        }))
        .into_any_element()
}

fn stage_artwork(data: &StageCoverRenderData, size_px: f32) -> gpui::AnyElement {
    let cover = if let Some(bytes) = data.artwork.clone() {
        img(crate::ui::image_cache::encoded_png(bytes))
            .size_full()
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    } else {
        let (c1, c2) = elegant_gradient_for(data.track_id.unwrap_or(0));
        div()
            .size_full()
            .bg(linear_gradient(
                135.0,
                linear_color_stop(c1, 0.0),
                linear_color_stop(c2, 1.0),
            ))
            .flex()
            .items_center()
            .justify_center()
            .child(themed_icon(
                icon!(disc_3),
                (size_px * 0.32).clamp(64.0, 88.0),
                dark::white(0.7),
            ))
            .into_any_element()
    };

    div()
        .id("stage-cover-card")
        .size(px(size_px))
        .flex_none()
        .rounded_2xl()
        .overflow_hidden()
        .border_1()
        .border_color(dark::white(0.15))
        .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_lg())
        .child(cover)
        .into_any_element()
}

fn stage_metadata(
    data: &StageCoverRenderData,
    visibility: f32,
    offset_y: f32,
    artwork_width: f32,
    parent: WeakEntity<MusicApp>,
) -> gpui::AnyElement {
    let info = data.track_id.map(|_| {
        div()
            .id("stage-track-info")
            .size(px(22.0))
            .flex_none()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .opacity(0.62)
            .hover(|style| style.opacity(1.0).bg(dark::white(0.10)))
            .transition(super::theme::press_transition())
            .child(themed_icon(icon!(ellipsis), 18.0, dark::white(0.72)))
            .tooltip(tooltip(crate::i18n::text("ui-audio-details-739afc","音频详细信息")))
            .on_mouse_down(
                gpui::MouseButton::Left,
                app_listener(&parent, |app, _, _, cx| {
                    cx.stop_propagation();
                    app.open_modal(GlobalModal::TrackInfo, cx);
                }),
            )
    });

    div()
        .relative()
        .top(px(offset_y))
        .w_full()
        .flex()
        .justify_center()
        .opacity(visibility)
        .child(
            div()
                // Text aligns with the artwork's leading edge instead
                // of retaining a fixed 280px width when the cover grows.
                .w(px(artwork_width))
                .flex()
                .flex_col()
                .items_start()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_lg()
                                .font_weight(gpui::FontWeight::BOLD)
                                .truncate()
                                .child(data.title.clone()),
                        )
                        .children(info),
                )
                .child(
                    div()
                        .w_full()
                        .text_sm()
                        .text_color(dark::white(0.70))
                        .truncate()
                        .child(data.artist.clone()),
                ),
        )
        .into_any_element()
}


fn ambient_background(
    fluid_background: Entity<AppleFluidView>,
    brightness: f32,
) -> gpui::AnyElement {
    let fluid = div().size_full().child(AnyView::from(fluid_background));
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .bg(STAGE_BG)
        .child(fluid)
        .child(
            div()
                .absolute()
                .inset_0()
                .bg(dark::scrim((1.0 - brightness.clamp(0.4, 1.0)) * 0.65)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_portrait_reserves_lyrics_and_bottom_transport() {
        for (width, height) in [(320.0, 480.0), (360.0, 640.0), (390.0, 844.0), (360.0, 810.0), (600.0, 800.0)] {
            let layout = StageLayoutMetrics::for_viewport(width, height, true);
            assert!(layout.bottom_transport && !layout.horizontal);
            assert!(layout.cover_size <= layout.artwork_column_width);
            assert!(layout.content_height - layout.artwork_cluster_height()
                - layout.controls_height - 12.0 >= 104.0);
        }
    }

    #[test]
    fn mobile_landscape_leaves_room_for_both_columns() {
        let layout = StageLayoutMetrics::for_viewport(844.0, 390.0, true);
        assert!(layout.horizontal && !layout.bottom_transport);
        assert!(layout.artwork_cluster_height() <= layout.content_height);
        assert!(layout.lyrics_column_width > layout.artwork_column_width);
    }

    #[test]
    fn short_wide_stage_preserves_controls_and_lyrics() {
        for (width, height) in [(560.0, 288.0), (640.0, 360.0), (900.0, 400.0), (1024.0, 768.0)] {
            let layout = StageLayoutMetrics::for_viewport(width, height, true);
            assert!(layout.horizontal);
            assert!(layout.controls_width >= 258.0);
            assert!(layout.lyrics_column_width >= 236.0);
            assert!(layout.artwork_cluster_height() <= layout.content_height);
        }
    }

    #[test]
    fn chrome_hidden_centers_cover_without_changing_column_geometry() {
        let hidden = StageLayoutMetrics::compute(1099.0, 706.0, 0.0);
        let visible = StageLayoutMetrics::compute(1099.0, 706.0, 1.0);
        assert!(hidden.horizontal);
        assert_eq!(hidden.cover_size, visible.cover_size);
        assert_eq!(hidden.lyrics_column_width, visible.lyrics_column_width);
        let original_cover_top =
            (hidden.content_height - hidden.artwork_cluster_height()) * 0.5;
        let centered_cover_top = original_cover_top + hidden.cover_visual_offset_y(0.0);
        assert!(
            (centered_cover_top - (hidden.content_height - hidden.cover_size) * 0.5).abs()
                < 0.01
        );
        let full_offset = hidden.cover_visual_offset_y(0.0);
        assert!(full_offset > 100.0, "the cover must visibly move in immersion");
        assert!((hidden.cover_visual_offset_y(0.5) - full_offset * 0.5).abs() < 0.01);
        assert_eq!(hidden.cover_visual_offset_y(1.0), 0.0);
        // The 1118x726 recording leaves the cover at y≈77 when chrome hides.
        // Centering the square, not the now two-line metadata/controls,
        // requires roughly 120px within the stable artwork column.
        let captured = StageLayoutMetrics::compute(1118.0, 726.0, 0.0);
        let captured_offset = captured.cover_visual_offset_y(0.0);
        assert!(captured_offset > 105.0 && captured_offset < 140.0);
        assert_eq!(
            StageLayoutMetrics::compute(640.0, 700.0, 0.0).cover_visual_offset_y(0.0),
            0.0
        );
    }

    #[test]
    fn golden_ratio_allocates_desktop_columns_without_hidden_chrome_drift() {
        let hidden = StageLayoutMetrics::compute(1116.0, 713.0, 0.0);
        let visible = StageLayoutMetrics::compute(1116.0, 713.0, 1.0);
        assert!(hidden.horizontal);
        let usable = 1116.0 - hidden.gutter * 2.0 - hidden.column_gap;
        assert!((hidden.artwork_column_width / usable - 0.381_966).abs() < 0.0001);
        assert!((hidden.lyrics_column_width / usable - 0.618_034).abs() < 0.0001);
        assert!((hidden.artwork_column_width - visible.artwork_column_width).abs() < 0.01);
        assert!((hidden.lyrics_column_width - visible.lyrics_column_width).abs() < 0.01);
        assert!(hidden.cover_size > 280.0);
        assert!(hidden.cover_size <= hidden.artwork_column_width);
    }

    #[test]
    fn chrome_fade_does_not_reflow_lyrics_or_artwork() {
        for (width, height) in [(640.0, 540.0), (1116.0, 713.0), (1920.0, 1080.0)] {
            let visible = StageLayoutMetrics::compute(width, height, 1.0);
            for progress in [0.75, 0.5, 0.25, 0.0] {
                let faded = StageLayoutMetrics::compute(width, height, progress);
                assert_eq!(visible.content_height, faded.content_height);
                assert_eq!(visible.cover_size, faded.cover_size);
                assert_eq!(visible.content_top, faded.content_top);
                assert_eq!(visible.content_bottom, faded.content_bottom);
                assert_eq!(visible.metadata_height, faded.metadata_height);
                assert_eq!(visible.controls_height, faded.controls_height);
                assert_eq!(visible.lyrics_column_width, faded.lyrics_column_width);
            }
        }
    }

    #[test]
    fn artwork_and_controls_fit_at_visible_and_hidden_extremes() {
        for width in [640.0, 800.0, 1116.0, 1920.0] {
            for height in [540.0, 713.0, 1080.0] {
                for progress in [0.0, 0.5, 1.0] {
                    let metrics = StageLayoutMetrics::compute(width, height, progress);
                    let available = height - metrics.content_top - metrics.content_bottom;
                    assert!(metrics.cover_size <= metrics.artwork_column_width);
                    assert!(metrics.controls_width <= metrics.artwork_column_width);
                    assert!(metrics.artwork_cluster_height() <= available + 0.01);
                    assert!(metrics.lyrics_column_width > 0.0);
                }
            }
        }
    }

    #[test]
    fn narrow_windows_stack_without_horizontal_overflow() {
        let metrics = StageLayoutMetrics::compute(700.0, 720.0, 0.0);
        assert!(!metrics.horizontal);
        assert!((metrics.artwork_column_width - metrics.lyrics_column_width).abs() < 0.01);
        // The stacked stage reserves 180px for lyrics after artwork/metadata/controls.
        // Fixed chrome geometry intentionally preserves this space while fading.
        assert!(metrics.artwork_cluster_height() <= metrics.content_height - 180.0 + 0.01);
    }
}
