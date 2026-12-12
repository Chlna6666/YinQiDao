use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    Animation, AnimationExt as _, AnimationProperty, AnimationSpec, AnyView, BorrowAppContext as _,
    Context, Easing, ElementId, Entity, Global, IntoElement, ObjectFit, Render, SharedString,
    StatefulInteractiveElement as _, Subscription, WeakEntity, Window, div, img, linear_color_stop,
    linear_gradient, prelude::*, px, relative,
};
use lucide_gpui::icon;

use super::image_cache;

use crate::{
    audio::PlayerCommand,
    model::{PlaybackState, RepeatMode, TrackId},
    plugin::abi::StreamQualityProfile,
};

use super::{
    app_ui_events::{self, AppUiEvent},
    components::{SliderStyle, slider::InteractiveSliderState},
    control_glass,
    player_stage::{PlaybackProgress, PlaybackTime},
    shell::MusicApp,
    theme::{
        self, ACCENT_RED, dark, elegant_gradient_for, press_transition, text_primary,
        text_secondary, text_tertiary, themed_icon,
    },
};

#[derive(Default)]
struct MiniPlayerViewCache {
    view: Option<Entity<MiniPlayerView>>,
}

impl Global for MiniPlayerViewCache {}

const MINI_PLAYBACK_TIME_WIDTH: f32 = 104.0;
const MINI_PLAYBACK_TIME_HEIGHT: f32 = 18.0;
// The cached region is positioned ABOVE the player. Its 7px height
// contains the entire expanded rail without overlapping transport controls.
const MINI_PROGRESS_OUTWARD_REVEAL: f32 = 4.0;
const MINI_PROGRESS_INTERACTION_HEIGHT: f32 = 3.0;
const FLOAT_RAIL_BOTTOM: f32 = 0.0;
const FLOAT_RAIL_MIN_INSET: f32 = 15.0;
const VOLUME_COMMAND_INTERVAL: Duration = Duration::from_micros(16_667);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MiniPlayerRenderKey {
    track_id: Option<TrackId>,
    artwork_ptr: usize,
    artwork_len: usize,
    chrome: crate::settings::PlayerChromeSettings,
    playback_state: PlaybackState,
    shuffle: bool,
    repeat: RepeatMode,
    desktop_lyrics_visible: bool,
    queue_active: bool,
    can_next: bool,
    can_previous: bool,
    liked: bool,
    engagement_like: Option<u64>,
    can_toggle_liked: bool,
    slider_volume_bits: u32,
    icon_volume_bits: u32,
}

#[derive(Clone)]
struct MiniTrackRenderData {
    track_id: Option<TrackId>,
    title: SharedString,
    artist: SharedString,
    artwork: Option<Arc<[u8]>>,
}

impl Default for MiniTrackRenderData {
    fn default() -> Self {
        Self {
            track_id: None,
            title: SharedString::new_static("等待播放"),
            artist: SharedString::new_static("点击曲库开启音乐旅程"),
            artwork: None,
        }
    }
}

pub(super) fn view(
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
    playback_progress: Entity<PlaybackProgress>,
    playback_time: Entity<PlaybackTime>,
) -> Entity<MiniPlayerView> {
    let parent = cx.entity().downgrade();
    let ui_events = app_ui_events::bridge(cx);
    let initial_progress = playback_progress.clone();
    let initial_time = playback_time.clone();
    let view = cx.update_default_global(move |cache: &mut MiniPlayerViewCache, cx| {
        if let Some(view) = &cache.view {
            return view.clone();
        }
        let view_parent = parent.clone();
        let slider_parent = parent.clone();
        let view_events = ui_events.clone();
        let view = cx.new(move |cx| {
            let volume_slider = mini_volume_slider(slider_parent, cx.weak_entity());
            let ui_subscription =
                cx.subscribe(&view_events, |view, _bridge, event, cx| match event {
                    AppUiEvent::PlaybackStateChanged(state) => {
                        if view.key.playback_state != *state {
                            view.key.playback_state = *state;
                            cx.notify();
                        }
                    }
                    AppUiEvent::ProgressChanged { ratio, .. } => {
                        if view.preview_ratio != *ratio {
                            view.preview_ratio = *ratio;
                            cx.notify();
                        }
                    }
                });
            let progress_subscription =
                cx.subscribe(&initial_progress, |view, _progress, event, cx| {
                    if view.progress_hovered != event.0 {
                        view.progress_hovered = event.0;
                        cx.notify();
                    }
                });
            MiniPlayerView {
                parent: view_parent,
                playback_progress: initial_progress,
                playback_time: initial_time,
                volume_slider,
                #[cfg(nova_liquid_backdrop)]
                dock_lens: Default::default(),
                track: MiniTrackRenderData::default(),
                key: MiniPlayerRenderKey {
                    track_id: None,
                    artwork_ptr: 0,
                    artwork_len: 0,
                    chrome: crate::settings::PlayerChromeSettings::default(),
                    playback_state: PlaybackState::Stopped,
                    shuffle: false,
                    repeat: RepeatMode::Off,
                    desktop_lyrics_visible: false,
                    queue_active: false,
                    can_next: false,
                    can_previous: false,
                    liked: false,
                    engagement_like: None,
                    can_toggle_liked: false,
                    slider_volume_bits: 1.0_f32.to_bits(),
                    icon_volume_bits: 1.0_f32.to_bits(),
                },
                slider_volume: 1.0,
                icon_volume: 1.0,
                last_volume_command_at: Instant::now() - VOLUME_COMMAND_INTERVAL,
                last_volume_command: 1.0,
                quality_route: None,
                selected_quality: None,
                quality_profiles: Vec::new(),
                quality_menu_open: false,
                liked_epoch: 0,
                progress_hovered: false,
                preview_ratio: None,
                _ui_subscription: ui_subscription,
                _progress_subscription: progress_subscription,
            }
        });
        cache.view = Some(view.clone());
        view
    });

    let mini_clock_visible = !(app.stage_open || app.stage_animating);
    playback_progress.update(cx, |progress, cx| {
        progress.sync(
            app.engine.clone(),
            app.snapshot.state,
            mini_clock_visible,
            app.config.player_chrome.floating_transport,
            cx,
        );
    });
    playback_time.update(cx, |time, cx| {
        time.sync(app.engine.clone(), cx);
    });

    let track = app.snapshot.current_track.as_ref();
    let track_id = track.map(|track| track.id);
    let artwork = track_id.and_then(|id| app.artworks.get(&id).cloned());
    let slider_volume = app.displayed_volume_ratio();
    let icon_volume = app.config.volume;
    let engagement = app.current_engagement().unwrap_or_default();
    let key = MiniPlayerRenderKey {
        track_id,
        artwork_ptr: artwork.as_ref().map_or(0, |bytes| bytes.as_ptr() as usize),
        artwork_len: artwork.as_ref().map_or(0, |bytes| bytes.len()),
        chrome: app.config.player_chrome,
        playback_state: app.snapshot.state,
        shuffle: app.snapshot.shuffle,
        repeat: app.snapshot.repeat,
        desktop_lyrics_visible: app.config.desktop_lyrics.visible,
        queue_active: app.queue_drawer_open,
        can_next: app.can_next(),
        can_previous: app.can_previous(),
        liked: app.current_liked_state().unwrap_or(false),
        can_toggle_liked: app.can_toggle_current_liked(),
        engagement_like: engagement.like_count,
        slider_volume_bits: slider_volume.to_bits(),
        icon_volume_bits: icon_volume.to_bits(),
    };

    let quality_route = track_id.and_then(|id| {
        app.online_playback_meta
            .get(&id)
            .map(|(route, _, _)| route)
            .or_else(|| app.online_remote_tracks.get(&id).map(|(route, _)| route))
    });
    let route_key = quality_route.map(|route| (route.plugin_id.clone(), route.provider_id.clone()));
    let quality_selected = quality_route
        .and_then(|route| app.online_quality_for_route(route))
        .map(str::to_owned);

    view.update(cx, |view, cx| {
        let quality_route_changed = view.quality_route != route_key;
        let quality_changed = view.selected_quality != quality_selected;
        if quality_route_changed {
            view.quality_profiles =
                route_key
                    .as_ref()
                    .map_or_else(Vec::new, |(plugin, provider)| {
                        crate::plugin::management::quality_profiles_for(plugin, provider)
                    });
            view.quality_route = route_key;
            view.quality_menu_open = false;
        }
        if quality_changed {
            view.selected_quality = quality_selected;
        }
        let metadata_changed = track.is_some_and(|track| {
            view.track.title.as_ref() != track.title.as_str()
                || view.track.artist.as_ref() != track.artist.as_str()
        });
        let track_changed = view.key.track_id != key.track_id
            || view.key.artwork_ptr != key.artwork_ptr
            || view.key.artwork_len != key.artwork_len
            || metadata_changed;
        if track_changed {
            view.track = if let Some(track) = track {
                MiniTrackRenderData {
                    track_id: Some(track.id),
                    title: SharedString::from(track.title.clone()),
                    artist: SharedString::from(track.artist.clone()),
                    artwork: artwork.clone(),
                }
            } else {
                MiniTrackRenderData {
                    artwork: artwork.clone(),
                    ..MiniTrackRenderData::default()
                }
            };
        }
        if view.key != key || metadata_changed || quality_route_changed || quality_changed {
            if view.key.liked != key.liked {
                view.liked_epoch = view.liked_epoch.wrapping_add(1);
            }
            view.key = key;
            view.slider_volume = slider_volume;
            view.icon_volume = icon_volume;
            cx.notify();
        }
    });

    view
}

pub(super) struct MiniPlayerView {
    parent: WeakEntity<MusicApp>,
    playback_progress: Entity<PlaybackProgress>,
    playback_time: Entity<PlaybackTime>,
    volume_slider: InteractiveSliderState,
    #[cfg(nova_liquid_backdrop)]
    pub(super) dock_lens: super::dock_lens::DockLens,
    track: MiniTrackRenderData,
    key: MiniPlayerRenderKey,
    slider_volume: f32,
    icon_volume: f32,
    last_volume_command_at: Instant,
    last_volume_command: f32,
    quality_route: Option<(String, String)>,
    selected_quality: Option<String>,
    quality_profiles: Vec<StreamQualityProfile>,
    quality_menu_open: bool,
    /// Bumped whenever the displayed heart state changes so the fill animation
    /// restarts from a fresh element id instead of replaying the old timeline.
    liked_epoch: u64,
    /// The progress rail (not the whole player) is expanded under the pointer. The floating time
    /// pill is bound to this state and to the thumb, including during drag previews.
    progress_hovered: bool,
    /// Drag preview emitted by the progress slider. While seeking, the floating
    /// time pill must follow the drag position, not the still-playing engine clock.
    preview_ratio: Option<f32>,
    _ui_subscription: Subscription,
    _progress_subscription: Subscription,
}

#[cfg(nova_liquid_backdrop)]
impl MiniPlayerView {
    pub(super) fn dock_lens_enabled(&self) -> bool {
        self.key.chrome.floating_transport && self.key.chrome.liquid_glass
    }
}

impl Render for MiniPlayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_playing = self.key.playback_state == PlaybackState::Playing;
        let floating = self.key.chrome.floating_transport;
        let liquid = self.key.chrome.liquid_glass;
        #[cfg(nova_liquid_backdrop)]
        let lens = self.dock_lens_enabled().then(|| self.dock_lens.sample());
        #[cfg(not(nova_liquid_backdrop))]
        let lens = None;
        let viewport_width = f32::from(window.viewport_size().width);
        let dock_width = super::mini_player_lyrics::floating_width(viewport_width, self.key.chrome);
        let dock_radius = f32::from(self.key.chrome.floating_corner_radius());
        let rail_style = SliderStyle::floating_progress();
        let rail_hit_height = f32::from(rail_style.interaction_height);
        let thumb_radius = f32::from(rail_style.thumb_size) * rail_style.hover_thumb_scale * 0.5;
        let rail_inset =
            floating_rail_inset(dock_width, dock_radius, rail_hit_height, thumb_radius);
        let compact = floating && dock_width < 780.0;
        let left_width = if floating {
            (dock_width * if compact { 0.27 } else { 0.30 }).clamp(154.0, 340.0)
        } else {
            340.0
        };
        let right_width = if floating {
            (dock_width * 0.31).clamp(222.0, 280.0)
        } else {
            280.0
        };
        let scale = window.scale_factor();
        let parent = self.parent.clone();
        let show_time = (self.progress_hovered || self.preview_ratio.is_some())
            && self.track.track_id.is_some();
        if show_time && is_playing && self.preview_ratio.is_none() && !window.is_minimized() {
            // The progress rail itself ticks at 10 Hz; keep the floating pill on the same cadence
            // while it is visible instead of repainting the mini player continuously.
            window.request_invalidation_at(Instant::now() + Duration::from_millis(100), cx);
        }
        let progress_ratio = self
            .preview_ratio
            .or_else(|| {
                self.parent
                    .read_with(cx, |app, _| {
                        app.engine.as_ref().and_then(|engine| {
                            let (_, position_ms, duration_ms) = engine.progress();
                            (duration_ms > 0).then_some(
                                (position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0),
                            )
                        })
                    })
                    .ok()
                    .flatten()
            })
            .unwrap_or(0.0);
        let slider_volume = self.slider_volume;
        let icon_volume = self.icon_volume;
        let quality_label = self
            .selected_quality
            .as_deref()
            .and_then(|selected| {
                self.quality_profiles
                    .iter()
                    .find(|profile| profile.id == selected)
            })
            .map_or("自动音质", |profile| {
                profile.label.split('·').next().unwrap_or("音质").trim()
            })
            .to_owned();
        let pill_x = if floating {
            let x = rail_inset + progress_ratio * (dock_width - 2.0 * rail_inset).max(0.0);
            let half = (MINI_PLAYBACK_TIME_WIDTH * 0.5 + 12.0).min(dock_width * 0.5);
            relative(x.clamp(half, dock_width - half) / dock_width)
        } else {
            relative(progress_ratio)
        };
        let show_quality = !self.quality_profiles.is_empty();
        let quality_menu_open = self.quality_menu_open;
        let quality_profiles = self.quality_profiles.clone();
        let selected_quality = self.selected_quality.clone();
        let liked = self.key.liked;
        let engagement_like = self.key.engagement_like.filter(|count| *count > 0);
        let liked_epoch = self.liked_epoch;
        let filled_heart = lucide_gpui::filled_icon(icon!(heart), 20.0, ACCENT_RED.into());
        let filled_heart = if liked && liked_epoch > 0 {
            filled_heart
                .with_animation(
                    ElementId::NamedInteger(
                        SharedString::new_static("mini-heart-fill"),
                        liked_epoch,
                    ),
                    Animation::from_spec(
                        AnimationSpec::new(Duration::from_millis(240)).ease(Easing::OutCubic),
                    )
                    .with_property(AnimationProperty::uniform_scale(0.72, 1.0)),
                    |icon, _| icon,
                )
                .into_any_element()
        } else {
            filled_heart.into_any_element()
        };

        div()
            .id("mini-player-container")
            .w_full()
            .relative()
            .when(!floating, |element| element.bg(theme::bg_card()))
            .when(floating, |element| {
                element.h(px(control_glass::BAR_HEIGHT)).occlude()
            })
            .children(floating.then(|| {
                control_glass::backplate(
                    dock_radius,
                    scale,
                    liquid,
                    self.key.chrome.blur(liquid),
                    lens,
                )
            }))
            .children({
                #[cfg(nova_liquid_backdrop)]
                {
                    lens.map(|_| {
                        super::dock_lens::pointer_input(cx.weak_entity()).into_any_element()
                    })
                }
                #[cfg(not(nova_liquid_backdrop))]
                {
                    None::<gpui::AnyElement>
                }
            })
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(if compact { 16.0 } else { 24.0 }))
                    .when(!floating, |element| element.py_2())
                    .h(px(if floating {
                        control_glass::BAR_HEIGHT - FLOAT_RAIL_BOTTOM - rail_hit_height
                    } else {
                        control_glass::BAR_HEIGHT
                    }))
                    .child(
                        div()
                            .w(px(left_width))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .id("mini-player-cover-title-trigger")
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .p_1()
                                    .rounded_xl()
                                    .cursor_pointer()
                                    .transition(press_transition())
                                    .active(|style| style.scale(0.98))
                                    .child(mini_cover_element(
                                        self.track.track_id,
                                        self.track.artwork.clone(),
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex_col()
                                            .gap(px(1.0))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(text_primary())
                                                    .truncate()
                                                    .child(self.track.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(text_secondary())
                                                    .truncate()
                                                    .child(self.track.artist.clone()),
                                            ),
                                    )
                                    .on_mouse_down(gpui::MouseButton::Left, {
                                        let parent = parent.clone();
                                        move |_, _, cx| {
                                            cx.stop_propagation();
                                            let _ = parent.update(cx, |app, app_cx| {
                                                app.open_stage(app_cx);
                                            });
                                        }
                                    }),
                            )
                            .child(
                                div()
                                    .id("mini-heart-btn")
                                    .size(px(28.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .transition(press_transition())
                                    .active(|style| style.scale(0.92))
                                    .child(
                                        div()
                                            .relative()
                                            .size(px(20.0))
                                            .child(themed_icon(
                                                icon!(heart),
                                                20.0,
                                                if liked {
                                                    ACCENT_RED.into()
                                                } else {
                                                    theme::text_tertiary().into()
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .absolute()
                                                    .inset_0()
                                                    .opacity(if liked { 1.0 } else { 0.0 })
                                                    .transition(theme::hover_transition())
                                                    .child(filled_heart),
                                            ),
                                    )
                                    .when(self.key.can_toggle_liked, |element| {
                                        element.cursor_pointer().on_mouse_down(
                                            gpui::MouseButton::Left,
                                            {
                                                let parent = parent.clone();
                                                move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    let _ = parent.update(cx, |app, app_cx| {
                                                        app.toggle_current_liked(app_cx);
                                                    });
                                                }
                                            },
                                        )
                                    }),
                            )
                            .children(engagement_like.filter(|_| !compact).map(|count| {
                                div()
                                    .flex_none()
                                    .text_size(px(10.0))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(text_tertiary())
                                    .child(format_engagement_count(count))
                            })),
                    )
                    .child(
                        div().flex().flex_col().items_center().gap_1().child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(if compact { 8.0 } else { 16.0 }))
                                .child(control_button(
                                    "mini-shuffle",
                                    icon!(shuffle),
                                    true,
                                    self.key.shuffle,
                                    true,
                                    {
                                        let parent = parent.clone();
                                        move |cx| {
                                            let _ = parent.update(cx, |app, app_cx| {
                                                app.toggle_shuffle(app_cx);
                                            });
                                        }
                                    },
                                ))
                                .child(control_button(
                                    "mini-previous",
                                    icon!(skip_back),
                                    false,
                                    false,
                                    self.key.can_previous,
                                    {
                                        let parent = parent.clone();
                                        move |cx| {
                                            let _ = parent.update(cx, |app, app_cx| {
                                                app.previous(app_cx);
                                            });
                                        }
                                    },
                                ))
                                .child(
                                    div()
                                        .id(if is_playing {
                                            "mini-play-pause-playing"
                                        } else {
                                            "mini-play-pause-paused"
                                        })
                                        .size(px(36.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded_full()
                                        .cursor_pointer()
                                        // Keep the primary transport surface neutral. The icon
                                        // alone communicates play/pause; a red background made a
                                        // paused player look like an active loop state and could
                                        // retain a stale red layer during retained repaints.
                                        .bg(theme::text_primary())
                                        .hover(|style| style.opacity(0.90))
                                        .transition(press_transition())
                                        .active(|style| style.scale(0.94))
                                        .child(themed_icon(
                                            if is_playing {
                                                icon!(pause)
                                            } else {
                                                icon!(play)
                                            },
                                            18.0,
                                            dark::white(1.0),
                                        ))
                                        .on_mouse_down(gpui::MouseButton::Left, {
                                            let parent = parent.clone();
                                            move |_, _, cx| {
                                                cx.stop_propagation();
                                                let _ = parent.update(cx, |app, app_cx| {
                                                    app.toggle_play(app_cx);
                                                });
                                            }
                                        }),
                                )
                                .child(control_button(
                                    "mini-next",
                                    icon!(skip_forward),
                                    false,
                                    false,
                                    self.key.can_next,
                                    {
                                        let parent = parent.clone();
                                        move |cx| {
                                            let _ = parent.update(cx, |app, app_cx| {
                                                app.next(app_cx);
                                            });
                                        }
                                    },
                                ))
                                .child(repeat_button(self.key.repeat, {
                                    let parent = parent.clone();
                                    move |cx| {
                                        let _ = parent.update(cx, |app, app_cx| {
                                            app.cycle_repeat(app_cx);
                                        });
                                    }
                                })),
                        ),
                    )
                    .child(
                        div()
                            .w(px(right_width))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("mini-quick-audio-btn")
                                    .size(px(30.0))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme::bg_hover()))
                                    .transition(press_transition())
                                    .active(|style| style.scale(0.92))
                                    .child(themed_icon(
                                        icon!(sliders_horizontal),
                                        16.0,
                                        theme::text_tertiary().into(),
                                    ))
                                    .on_mouse_down(gpui::MouseButton::Left, {
                                        let parent = parent.clone();
                                        move |_, _, cx| {
                                            cx.stop_propagation();
                                            let _ = parent.update(cx, |app, app_cx| {
                                                if let Err(error) = super::quick_audio_window::open(
                                                    app_cx.entity(),
                                                    app_cx,
                                                ) {
                                                    app.status =
                                                        format!("打开音效窗口失败: {error:#}");
                                                    app_cx.notify();
                                                }
                                            });
                                        }
                                    }),
                            )
                            .children(show_quality.then(|| {
                                let quality_explicit = selected_quality.is_some();
                                div()
                                    .id("mini-quality-btn")
                                    .size(px(30.0))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .cursor_pointer()
                                    .bg(if quality_menu_open {
                                        theme::bg_active()
                                    } else {
                                        theme::transparent()
                                    })
                                    .hover(|style| style.bg(theme::bg_hover()))
                                    .transition(press_transition())
                                    .active(|style| style.scale(0.92))
                                    .child(themed_icon(
                                        icon!(audio_lines),
                                        16.0,
                                        if quality_menu_open || quality_explicit {
                                            ACCENT_RED.into()
                                        } else {
                                            theme::text_tertiary().into()
                                        },
                                    ))
                                    .on_mouse_down(
                                        gpui::MouseButton::Left,
                                        cx.listener(|view, _, _, cx| {
                                            cx.stop_propagation();
                                            view.quality_menu_open = !view.quality_menu_open;
                                            cx.notify();
                                        }),
                                    )
                            }))
                            .child(
                                div()
                                    .id("mini-desktop-lyrics-btn")
                                    .size(px(30.0))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme::bg_hover()))
                                    .transition(press_transition())
                                    .active(|style| style.scale(0.92))
                                    .child(themed_icon(
                                        icon!(captions),
                                        16.0,
                                        if self.key.desktop_lyrics_visible {
                                            ACCENT_RED.into()
                                        } else {
                                            theme::text_tertiary().into()
                                        },
                                    ))
                                    .on_mouse_down(gpui::MouseButton::Left, {
                                        let parent = parent.clone();
                                        move |_, _, cx| {
                                            cx.stop_propagation();
                                            let _ = parent.update(cx, |app, app_cx| {
                                                app.toggle_desktop_lyrics_visible(app_cx);
                                            });
                                        }
                                    }),
                            )
                            .child(
                                div()
                                    .id("mini-queue-btn")
                                    .size(px(30.0))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme::bg_hover()))
                                    .transition(press_transition())
                                    .active(|style| style.scale(0.92))
                                    .child(themed_icon(
                                        icon!(list_music),
                                        16.0,
                                        if self.key.queue_active {
                                            ACCENT_RED.into()
                                        } else {
                                            theme::text_tertiary().into()
                                        },
                                    ))
                                    .on_mouse_down(gpui::MouseButton::Left, {
                                        let parent = parent.clone();
                                        move |_, _, cx| {
                                            cx.stop_propagation();
                                            let _ = parent.update(cx, |app, app_cx| {
                                                app.toggle_queue_drawer(app_cx);
                                            });
                                        }
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .id("mini-volume-mute-btn")
                                            .cursor_pointer()
                                            .child(themed_icon(
                                                if icon_volume < 0.01 {
                                                    icon!(volume_x)
                                                } else if icon_volume < 0.5 {
                                                    icon!(volume_1)
                                                } else {
                                                    icon!(volume_2)
                                                },
                                                16.0,
                                                theme::text_tertiary().into(),
                                            ))
                                            .on_mouse_down(gpui::MouseButton::Left, {
                                                let parent = parent.clone();
                                                move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    let _ = parent.update(cx, |app, app_cx| {
                                                        app.pending_volume_ratio = None;
                                                        app.toggle_mute(app_cx);
                                                    });
                                                }
                                            }),
                                    )
                                    .child(
                                        self.volume_slider
                                            .render(slider_volume, SliderStyle::mini_volume())
                                            .w(px(if compact { 52.0 } else { 72.0 }))
                                            .on_scroll_wheel({
                                                let parent = parent.clone();
                                                move |event: &gpui::ScrollWheelEvent, _window, cx| {
                                                    cx.stop_propagation();
                                                    let delta = event.delta.pixel_delta(px(48.0)).y;
                                                    let _ = parent.update(cx, |app, app_cx| {
                                                        if delta < px(0.0) {
                                                            app.adjust_volume(0.04, app_cx);
                                                        } else if delta > px(0.0) {
                                                            app.adjust_volume(-0.04, app_cx);
                                                        }
                                                    });
                                                }
                                            }),
                                    ),
                            ),
                    ),
            )
            .child(cached_playback_progress(
                self.playback_progress.clone(),
                floating.then_some((rail_inset, rail_hit_height)),
            ))
            .child(
                div()
                    .absolute()
                    .left(px(if floating {
                        0.0
                    } else {
                        MINI_PLAYBACK_TIME_WIDTH * 0.5
                    }))
                    .right(px(if floating {
                        0.0
                    } else {
                        MINI_PLAYBACK_TIME_WIDTH * 0.5
                    }))
                    .top(px(-30.0))
                    .h(px(MINI_PLAYBACK_TIME_HEIGHT))
                    .child(
                        div()
                            .absolute()
                            .left(pill_x)
                            .top(px(0.0))
                            .bottom(px(0.0))
                            .w(px(0.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(if show_time { 1.0 } else { 0.0 })
                            .transition(theme::hover_transition())
                            .child(
                                div()
                                    .flex_none()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(theme::bg_card())
                                    .border_1()
                                    .border_color(theme::border_card())
                                    .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_md())
                                    .child(cached_playback_time(self.playback_time.clone())),
                            ),
                    ),
            )
            .children((show_quality && quality_menu_open).then(|| {
                let mut list = div()
                    .id("mini-quality-list")
                    .max_h(px(320.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1();

                let mut choices: Vec<(Option<String>, String)> =
                    Vec::with_capacity(quality_profiles.len() + 1);
                choices.push((None, "自动音质".into()));
                for profile in quality_profiles {
                    choices.push((Some(profile.id), profile.label));
                }
                for (index, (quality, label)) in choices.into_iter().enumerate() {
                    let selected = quality == selected_quality;
                    let parent = parent.clone();
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("mini-quality-option-{index}")))
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(if selected {
                                theme::accent_red_muted()
                            } else {
                                theme::transparent()
                            })
                            .hover(|style| style.bg(theme::bg_hover()))
                            .text_sm()
                            .text_color(if selected { ACCENT_RED } else { text_primary() })
                            .child(label)
                            .children(
                                selected
                                    .then(|| themed_icon(icon!(check), 14.0, ACCENT_RED.into())),
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |view, _, _, cx| {
                                    cx.stop_propagation();
                                    view.quality_menu_open = false;
                                    let _ = parent.update(cx, |app, app_cx| {
                                        app.set_current_online_quality(quality.clone(), app_cx);
                                    });
                                    cx.notify();
                                }),
                            ),
                    );
                }

                div()
                    .id("mini-quality-popup")
                    .absolute()
                    .occlude()
                    .right(px(125.0))
                    .bottom(px(76.0))
                    .w(px(216.0))
                    .rounded_xl()
                    .bg(theme::bg_card())
                    .border_1()
                    .border_color(theme::border_card())
                    .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_lg())
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(text_secondary())
                            .child(format!("音质 · {quality_label}")),
                    )
                    .child(list)
            }))
    }
}

fn cached_playback_time(view: Entity<PlaybackTime>) -> gpui::AnyElement {
    div()
        .w(px(MINI_PLAYBACK_TIME_WIDTH))
        .min_w(px(MINI_PLAYBACK_TIME_WIDTH))
        .h(px(MINI_PLAYBACK_TIME_HEIGHT))
        .child(AnyView::from(view))
        .into_any_element()
}

/// Measure the curved edge at the lowest point the thumb can occupy, then
/// give the whole thumb a little extra room. DIP coordinates are independent
/// of display density and the track, drag area and tooltip use the same inset.
fn floating_rail_inset(width: f32, radius: f32, hit_height: f32, thumb_radius: f32) -> f32 {
    let r = radius.clamp(0.0, (width.min(control_glass::BAR_HEIGHT) * 0.5).max(0.0));
    let bottom_clearance = (FLOAT_RAIL_BOTTOM + hit_height * 0.5 - thumb_radius).max(0.0);
    let depth = (r - bottom_clearance).max(0.0);
    let curved_inset = r - (r * r - depth * depth).max(0.0).sqrt();
    (curved_inset + thumb_radius + 10.0)
        .ceil()
        .max(FLOAT_RAIL_MIN_INSET)
        .min(width.max(0.0) * 0.25)
}

fn cached_playback_progress(
    view: Entity<PlaybackProgress>,
    floating_geometry: Option<(f32, f32)>,
) -> gpui::AnyElement {
    if let Some((inset, hit_height)) = floating_geometry {
        return div()
            .absolute()
            .left(px(inset))
            .right(px(inset))
            .bottom(px(FLOAT_RAIL_BOTTOM))
            .h(px(hit_height))
            .child(AnyView::from(view))
            .into_any_element();
    }
    div()
        .absolute()
        .left(px(0.0))
        .right(px(0.0))
        .top(px(-MINI_PROGRESS_OUTWARD_REVEAL))
        .h(px(
            MINI_PROGRESS_INTERACTION_HEIGHT + MINI_PROGRESS_OUTWARD_REVEAL
        ))
        .child(AnyView::from(view))
        .into_any_element()
}

fn mini_volume_slider(
    parent: WeakEntity<MusicApp>,
    owner: WeakEntity<MiniPlayerView>,
) -> InteractiveSliderState {
    let click_parent = parent.clone();
    let drag_parent = parent.clone();
    let click_owner = owner.clone();
    let drag_owner = owner.clone();
    InteractiveSliderState::new(
        "mini-volume-bar",
        move |ratio, cx| {
            let ratio = ratio.clamp(0.0, 1.0);
            let _ = click_owner.update(cx, |view, cx| {
                view.slider_volume = ratio;
                cx.notify();
            });
            let _ = click_parent.update(cx, |app, app_cx| {
                app.pending_volume_ratio = None;
                app.set_app_volume(ratio, app_cx);
            });
        },
        move |ratio, cx| {
            let ratio = ratio.clamp(0.0, 1.0);
            let should_send = drag_owner
                .update(cx, |view, cx| {
                    if (view.slider_volume - ratio).abs() < 0.002 {
                        return false;
                    }
                    view.slider_volume = ratio;
                    let now = Instant::now();
                    let due = now.saturating_duration_since(view.last_volume_command_at)
                        >= VOLUME_COMMAND_INTERVAL;
                    let stepped = (view.last_volume_command - ratio).abs() >= 0.02;
                    let should_send = due || stepped;
                    if should_send {
                        view.last_volume_command_at = now;
                        view.last_volume_command = ratio;
                    }
                    cx.notify();
                    should_send
                })
                .unwrap_or(false);
            if should_send
                && let Ok(Some(engine)) = drag_parent.read_with(cx, |app, _| app.engine.clone())
            {
                let _ = engine.try_send(PlayerCommand::SetVolume(ratio));
            }
        },
        move |ratio, cx| {
            let ratio = ratio.clamp(0.0, 1.0);
            let _ = owner.update(cx, |view, cx| {
                view.slider_volume = ratio;
                cx.notify();
            });
            let _ = parent.update(cx, |app, app_cx| {
                app.pending_volume_ratio = None;
                app.set_app_volume(ratio, app_cx);
            });
        },
    )
}

fn control_button(
    id: &'static str,
    icon_name: &'static str,
    compact: bool,
    active: bool,
    enabled: bool,
    action: impl Fn(&mut gpui::App) + 'static,
) -> impl IntoElement {
    let icon_color = if !enabled {
        theme::text_tertiary().opacity(0.42).into()
    } else if active {
        ACCENT_RED.into()
    } else if compact {
        theme::text_tertiary().into()
    } else {
        theme::text_secondary().into()
    };
    let mut button = div()
        .id(id)
        .size(if compact { px(28.0) } else { px(32.0) })
        .flex()
        .items_center()
        .justify_center()
        .opacity(if enabled { 1.0 } else { 0.55 })
        .child(themed_icon(
            icon_name,
            if compact { 15.0 } else { 18.0 },
            icon_color,
        ));
    if enabled {
        button = button
            .cursor_pointer()
            .hover(|style| style.opacity(0.78))
            .transition(press_transition())
            .active(|style| style.scale(0.92))
            .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                action(cx);
            });
    }
    button
}

fn repeat_button(
    repeat: RepeatMode,
    action: impl Fn(&mut gpui::App) + 'static,
) -> impl IntoElement {
    let active = repeat != RepeatMode::Off;
    div()
        .id("mini-repeat")
        .size(px(28.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|style| style.opacity(0.78))
        .transition(press_transition())
        .active(|style| style.scale(0.92))
        .child(themed_icon(
            match repeat {
                RepeatMode::Off => icon!(repeat),
                RepeatMode::All => icon!(repeat_2),
                RepeatMode::One => icon!(repeat_1),
            },
            15.0,
            if active {
                ACCENT_RED.into()
            } else {
                theme::text_tertiary().into()
            },
        ))
        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            action(cx);
        })
}

fn mini_cover_element(track_id: Option<TrackId>, artwork: Option<Arc<[u8]>>) -> impl IntoElement {
    if let Some(bytes) = artwork {
        return img(image_cache::encoded_png(bytes))
            .render_to_bounds()
            .size(px(46.0))
            .rounded_lg()
            .object_fit(ObjectFit::Cover)
            .into_any_element();
    }

    let id = track_id.unwrap_or(0);
    let (c1, c2) = elegant_gradient_for(id);
    div()
        .size(px(46.0))
        .rounded_lg()
        .bg(linear_gradient(
            135.0,
            linear_color_stop(c1, 0.0),
            linear_color_stop(c2, 1.0),
        ))
        .flex()
        .items_center()
        .justify_center()
        .child(themed_icon(icon!(disc_3), 22.0, dark::white(0.85)))
        .into_any_element()
}

fn format_engagement_count(count: u64) -> String {
    if count >= 100_000_000 {
        format!("{}亿+", count / 100_000_000)
    } else if count >= 10_000 {
        format!("{}w+", count / 10_000)
    } else {
        count.to_string()
    }
}

#[cfg(test)]
mod engagement_tests {
    use super::format_engagement_count;

    #[test]
    fn engagement_counts_match_netease_style_suffixes() {
        assert_eq!(format_engagement_count(0), "0");
        assert_eq!(format_engagement_count(9_999), "9999");
        assert_eq!(format_engagement_count(10_000), "1w+");
        assert_eq!(format_engagement_count(70_530), "7w+");
        assert_eq!(format_engagement_count(1_000_000), "100w+");
        assert_eq!(format_engagement_count(100_000_000), "1亿+");
    }
}

#[cfg(test)]
mod recovered_rail_geometry {
    use super::*;
    #[test]
    fn tight_corners_get_shorter_rails_but_default_stays_long() {
        assert_eq!(floating_rail_inset(620.0, 0.0, 14.0, 5.0), 15.0);
        assert_eq!(floating_rail_inset(620.0, 22.0, 14.0, 5.0), 28.0);
        assert_eq!(floating_rail_inset(620.0, 36.0, 14.0, 5.0), 40.0);
        assert_eq!(floating_rail_inset(1080.0, 36.0, 14.0, 5.0), 40.0);
    }
    #[test]
    fn thumb_bounds_fit_inside_the_lower_corner_for_every_setting() {
        for r in 0..=36 {
            let r = r as f32;
            let side = floating_rail_inset(620.0, r, 14.0, 5.0);
            let bottom = FLOAT_RAIL_BOTTOM + 7.0 - 5.0;
            let outside_x = (r - (side - 5.0)).max(0.0);
            let outside_y = (r - bottom).max(0.0);
            assert!(outside_x * outside_x + outside_y * outside_y <= r * r);
        }
    }
    #[test]
    fn minimum_width_never_yields_a_negative_track_length() {
        for width in [0.0, 1.0, 20.0, 620.0] {
            assert!(width - 2.0 * floating_rail_inset(width, 36.0, 14.0, 5.0) >= 0.0);
        }
    }
}
