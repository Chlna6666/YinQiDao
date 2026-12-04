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
    settings::StageSettings,
};

use super::{
    app_ui_events::{self, AppUiEvent},
    components::{modal::GlobalModal, tooltip::tooltip},
    player_legacy, stage_audio_effects, stage_controls, stage_lyrics, stage_settings_panel,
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
const STAGE_CONTENT_VISIBLE_TOP_PX: f32 = 54.0;
const STAGE_CONTENT_VISIBLE_BOTTOM_PX: f32 = 32.0;
/// The stage keeps fixed geometry during pure-immersion fade: no lyric reflow.
type StageChromeLayoutMotion = SampledMotion;

#[derive(Clone, Copy, Debug)]
struct StageLayoutMetrics {
    /// The content column split never changes when the chrome fades away.
    horizontal: bool,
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

    fn artwork_cluster_height(self) -> f32 {
        self.cover_size + self.metadata_height + self.controls_height + 2.0 * self.cluster_gap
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
            title: SharedString::new_static("未在播放音乐"),
            artist: SharedString::new_static("请选择音乐"),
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
                if let AppUiEvent::PlaybackStateChanged(state) = *event {
                    let playing = state == PlaybackState::Playing;
                    if stage.playing != playing {
                        stage.playing = playing;
                        let fluid = stage.fluid_background.clone();
                        fluid.update(cx, |view, cx| view.set_playing(playing, cx));
                        stage.audio_effects.update(cx, |_, cx| cx.notify());
                    }
                }
            });
            StagePlayerView {
                parent: parent.clone(),
                fluid_background: initial_fluid,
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

/// Horizontal bounds of the lyric column. Bottom audio layers live inside this
/// column so a bright spectrum/curve never runs through the artwork, progress
/// bar or volume controls on the left.
pub(super) fn stage_lyrics_bounds(
    viewport_width: f32,
    viewport_height: f32,
    visible_progress: f32,
) -> gpui::Bounds<gpui::Pixels> {
    let layout = StageLayoutMetrics::compute(viewport_width, viewport_height, visible_progress);
    let left = if layout.horizontal {
        layout.gutter + layout.artwork_column_width + layout.column_gap
    } else {
        layout.gutter
    };
    let width = if layout.horizontal {
        layout.lyrics_column_width
    } else {
        (viewport_width - 2.0 * layout.gutter).max(1.0)
    };
    gpui::Bounds::new(
        gpui::point(px(left), px(0.0)),
        gpui::size(px(width), px(viewport_height)),
    )
}

struct StagePlayerView {
    parent: WeakEntity<MusicApp>,
    fluid_background: Entity<AppleFluidView>,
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
    _ui_subscription: Subscription,
}

impl Render for StagePlayerView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // with_layout_animation_target already schedules the next platform presentation frame.
        // Sample the shared frame clock instead of running a second fixed 60 Hz timer.
        let layout_animating = self.chrome_layout.advance(window.animation_time());

        let visible_progress = self.chrome_layout.value();
        let viewport = window.viewport_size();
        let layout = StageLayoutMetrics::compute(
            f32::from(viewport.width),
            f32::from(viewport.height),
            visible_progress,
        );

        // The exact same golden split is passed to both renderer branches.
        // No independent window-width estimates are used in the lyric column.
        // Current GPUI retains AnyView subtrees automatically; a sized
        // layout boundary replaces the removed AnyView::cached wrapper.
        let lyrics = if layout.horizontal {
            div()
                .w(px(layout.lyrics_column_width))
                .h_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .child(AnyView::from(self.lyrics.clone()))
        } else {
            div()
                .w_full()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .child(AnyView::from(self.lyrics.clone()))
        };
        let controls = div()
            .w(px(layout.controls_width))
            .h(px(STAGE_CONTROLS_SLOT_HEIGHT_PX))
            .child(AnyView::from(self.controls.clone()));

        let metadata = stage_metadata(
            &self.cover,
            visible_progress,
            layout.metadata_offset_y,
            layout.cover_size,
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
            .child(cover)
            .child(
                div()
                    .w_full()
                    .h(px(layout.metadata_height))
                    .flex_none()
                    .overflow_hidden()
                    .child(metadata),
            )
            .child(control_slot);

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
                .child(artwork_column)
                .child(lyrics)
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
            .child(ambient_background(
                self.fluid_background.clone(),
                self.stage_settings.background_brightness,
            ))
            .child(AnyView::from(self.audio_effects.clone()))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .px(px(layout.gutter))
                    .pt(px(layout.content_top))
                    .pb(px(layout.content_bottom))
                    .child(columns),
            )
            .child(stage_settings_panel::render_trigger(
                self.parent.clone(),
                visible_progress,
            ))
            .with_layout_animation_target(layout_animating)
    }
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
        .shadow_lg()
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
            .tooltip(tooltip("音频详细信息"))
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
