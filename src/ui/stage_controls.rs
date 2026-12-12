use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    AnimationExt as _, AnyView, BorrowAppContext as _, Context, Entity, Global, IntoElement,
    Render, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use lucide_gpui::icon;

use crate::{
    audio::{AudioEngine, PlayerCommand},
    model::{PlaybackState, RepeatMode, TrackId},
};

use super::{
    app_ui_events::{self, AppUiEvent, AppUiEventBridge},
    components::{SliderStyle, slider::InteractiveSliderState, tooltip::tooltip},
    shell::{APP_HEADER_CAPTION_SIZE, APP_HEADER_HEIGHT, APP_HEADER_TOP_PADDING, MusicApp},
    stage_chrome,
    theme::{self, dark, format_remaining_time, format_time, themed_icon},
};

const VOLUME_COMMAND_INTERVAL: Duration = Duration::from_micros(16_667);
const TRANSPORT_MIN_SLEEP_MS: u64 = 8;
const TRANSPORT_MAX_SLEEP_MS: u64 = 1_000;
const STAGE_TRANSPORT_HEIGHT: f32 = 48.0;
const STAGE_PROGRESS_HEIGHT: f32 = 30.0;

/// All stage chrome surfaces use one motion origin and easing curve.
type StageChromeFade = theme::SampledMotion;

#[derive(Default)]
struct StageControlsViewCache {
    view: Option<Entity<StageControlsView>>,
}

impl Global for StageControlsViewCache {}

#[derive(Default)]
struct StageTransportViewCache {
    view: Option<Entity<StageTransportView>>,
}

impl Global for StageTransportViewCache {}

#[derive(Default)]
struct StageTitlebarViewCache {
    view: Option<Entity<StageTitlebarView>>,
}

impl Global for StageTitlebarViewCache {}

pub(super) fn view(app: &MusicApp, cx: &mut Context<MusicApp>) -> Entity<StageControlsView> {
    let ui_events = app_ui_events::bridge(cx);
    let transport = transport_view(app, cx, ui_events.clone());
    let parent = cx.entity().downgrade();
    let engine = app.engine.clone();
    let view = cx.update_default_global(|cache: &mut StageControlsViewCache, cx| {
        if let Some(view) = &cache.view {
            return view.clone();
        }
        let view_events = ui_events.clone();
        let view = cx.new(move |cx| {
            StageControlsView::new(parent, transport.clone(), engine, view_events, cx)
        });
        cache.view = Some(view.clone());
        view
    });

    let stage_active = app.stage_open || app.stage_animating;
    view.update(cx, |view, cx| view.sync_from_app(app, stage_active, cx));
    view
}

pub(super) fn titlebar_view(
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
) -> Entity<StageTitlebarView> {
    let parent = cx.entity().downgrade();
    let view = cx.update_default_global(|cache: &mut StageTitlebarViewCache, cx| {
        if let Some(view) = &cache.view {
            return view.clone();
        }
        let view = cx.new(move |_| StageTitlebarView::new(parent));
        cache.view = Some(view.clone());
        view
    });
    view.update(cx, |view, cx| view.sync_from_app(app, cx));
    view
}

fn transport_view(
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
    ui_events: Entity<AppUiEventBridge>,
) -> Entity<StageTransportView> {
    let parent = cx.entity().downgrade();
    let engine = app.engine.clone();
    let view = cx.update_default_global(|cache: &mut StageTransportViewCache, cx| {
        if let Some(view) = &cache.view {
            return view.clone();
        }
        let view_events = ui_events.clone();
        let view = cx.new(move |cx| StageTransportView::new(parent, engine, view_events, cx));
        cache.view = Some(view.clone());
        view
    });

    let stage_active = app.stage_open || app.stage_animating;
    let controls_visible = stage_chrome::target_visible(app);
    view.update(cx, |view, cx| {
        view.sync_from_app(app, stage_active, controls_visible, cx)
    });
    view
}

pub(super) struct StageControlsView {
    parent: WeakEntity<MusicApp>,
    transport: Entity<StageTransportView>,
    engine: Option<Arc<AudioEngine>>,
    volume_slider: Option<InteractiveSliderState>,
    volume_drag_ratio: Option<f32>,
    stage_active: bool,
    fade: StageChromeFade,
    fade_epoch: u64,
    playback_state: PlaybackState,
    shuffle: bool,
    repeat: RepeatMode,
    volume: f32,
    last_volume_command_at: Instant,
    last_volume_command: f32,
    _ui_subscription: Subscription,
}

impl StageControlsView {
    fn new(
        parent: WeakEntity<MusicApp>,
        transport: Entity<StageTransportView>,
        engine: Option<Arc<AudioEngine>>,
        ui_events: Entity<AppUiEventBridge>,
        cx: &mut Context<Self>,
    ) -> Self {
        let ui_subscription = cx.subscribe(&ui_events, |this, _bridge, event, cx| {
            if let AppUiEvent::PlaybackStateChanged(state) = *event
                && this.playback_state != state
            {
                this.playback_state = state;
                cx.notify();
            }
        });
        Self {
            parent,
            transport,
            engine,
            volume_slider: None,
            volume_drag_ratio: None,
            stage_active: false,
            fade: stage_chrome::fade_motion(false),
            fade_epoch: 0,
            playback_state: PlaybackState::Paused,
            shuffle: false,
            repeat: RepeatMode::Off,
            volume: 1.0,
            last_volume_command_at: Instant::now() - VOLUME_COMMAND_INTERVAL,
            last_volume_command: 1.0,
            _ui_subscription: ui_subscription,
        }
    }

    fn ensure_volume_slider(&mut self, cx: &mut Context<Self>) {
        if self.volume_slider.is_some() {
            return;
        }

        let parent = self.parent.clone();
        let click_parent = parent.clone();
        let commit_parent = parent;
        let this_click = cx.entity().downgrade();
        let this_drag = this_click.clone();
        let this_commit = this_click.clone();

        self.volume_slider = Some(InteractiveSliderState::new(
            "stage-volume-track",
            move |ratio, cx| {
                let _ = this_click.update(cx, |this, cx| {
                    this.volume_drag_ratio = None;
                    this.volume = ratio;
                    cx.notify();
                });
                let _ = click_parent.update(cx, |app, app_cx| {
                    app.wake_stage_controls_immediately(app_cx);
                    app.pending_volume_ratio = None;
                    app.set_app_volume(ratio, app_cx);
                });
            },
            move |ratio, cx| {
                let ratio = ratio.clamp(0.0, 1.0);
                let _ = this_drag.update(cx, |this, cx| {
                    if this
                        .volume_drag_ratio
                        .is_some_and(|current| (current - ratio).abs() < 0.002)
                    {
                        return;
                    }
                    this.volume_drag_ratio = Some(ratio);
                    let now = Instant::now();
                    let due = now.saturating_duration_since(this.last_volume_command_at)
                        >= VOLUME_COMMAND_INTERVAL;
                    let stepped = (this.last_volume_command - ratio).abs() >= 0.02;
                    if due || stepped {
                        this.last_volume_command_at = now;
                        this.last_volume_command = ratio;
                        if let Some(engine) = &this.engine {
                            let _ = engine.try_send(PlayerCommand::SetVolume(ratio));
                        }
                    }
                    cx.notify();
                });
            },
            move |ratio, cx| {
                let _ = this_commit.update(cx, |this, cx| {
                    this.volume_drag_ratio = None;
                    this.volume = ratio;
                    cx.notify();
                });
                let _ = commit_parent.update(cx, |app, app_cx| {
                    app.wake_stage_controls_immediately(app_cx);
                    app.pending_volume_ratio = None;
                    app.set_app_volume(ratio, app_cx);
                });
            },
        ));
    }

    fn sync_from_app(&mut self, app: &MusicApp, stage_active: bool, cx: &mut Context<Self>) {
        let playback_state = app.snapshot.state;
        let shuffle = app.snapshot.shuffle;
        let repeat = app.snapshot.repeat;
        let engine_changed = match (&self.engine, &app.engine) {
            (Some(current), Some(next)) => !Arc::ptr_eq(current, next),
            (None, None) => false,
            _ => true,
        };
        let app_volume = app.displayed_volume_ratio();
        let volume_changed =
            self.volume_drag_ratio.is_none() && (self.volume - app_volume).abs() > 0.0005;
        let changed = engine_changed
            || self.stage_active != stage_active
            || self.playback_state != playback_state
            || self.shuffle != shuffle
            || self.repeat != repeat
            || volume_changed;
        let fade_changed = self.fade_epoch != app.stage_chrome_epoch;
        if fade_changed {
            self.fade_epoch = app.stage_chrome_epoch;
            self.fade = app.stage_chrome_motion;
        }

        if engine_changed {
            self.engine = app.engine.clone();
        }
        self.stage_active = stage_active;
        self.playback_state = playback_state;
        self.shuffle = shuffle;
        self.repeat = repeat;
        if self.volume_drag_ratio.is_none() {
            self.volume = app_volume;
        }

        if changed || fade_changed {
            cx.notify();
        }
    }
}

impl Render for StageControlsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let animating = self.fade.advance(window.animation_time());
        if animating && let Some(deadline) = self.fade.deadline() {
            window.request_invalidation_at(deadline, cx);
        }
        // Sample the motion each frame: target_value() would pin the chrome to its end opacity
        // and turn the per-frame invalidation into a repaint loop without a visible fade.
        let visibility = self.fade.value();
        let playing = self.playback_state == PlaybackState::Playing;
        let shuffle = self.shuffle;
        let repeat = self.repeat;
        if !cfg!(target_os = "android") {
            self.ensure_volume_slider(cx);
        }
        let volume = self.volume_drag_ratio.unwrap_or(self.volume);
        let parent = self.parent.clone();

        let transport_buttons = div()
            .id("stage-transport-buttons")
            .w_full()
            .h(px(52.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .child(stage_mode_button(
                "stage-shuffle-btn",
                icon!(shuffle),
                shuffle,
                {
                    let parent = parent.clone();
                    move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = parent.update(cx, |app, app_cx| {
                            app.wake_stage_controls_immediately(app_cx);
                            app.toggle_shuffle(app_cx);
                        });
                    }
                },
            ))
            .child(control_button("stage-prev-btn", icon!(skip_back), {
                let parent = parent.clone();
                move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = parent.update(cx, |app, app_cx| {
                        app.wake_stage_controls_immediately(app_cx);
                        app.previous(app_cx);
                    });
                }
            }))
            .child(
                div()
                    .id("stage-play-btn")
                    .size(px(50.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|style| style.bg(dark::hover_fill()))
                    .active(|style| style.scale(0.90))
                    .transition(theme::press_transition())
                    .child(themed_icon(
                        if playing { icon!(pause) } else { icon!(play) },
                        30.0,
                        dark::text_primary(),
                    ))
                    .on_mouse_down(gpui::MouseButton::Left, {
                        let parent = parent.clone();
                        move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = parent.update(cx, |app, app_cx| {
                                app.wake_stage_controls_immediately(app_cx);
                                app.toggle_play(app_cx);
                            });
                        }
                    }),
            )
            .child(control_button("stage-next-btn", icon!(skip_forward), {
                let parent = parent.clone();
                move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = parent.update(cx, |app, app_cx| {
                        app.wake_stage_controls_immediately(app_cx);
                        app.next(app_cx);
                    });
                }
            }))
            .child(stage_mode_button(
                "stage-repeat-btn",
                match repeat {
                    RepeatMode::Off | RepeatMode::All => icon!(repeat),
                    RepeatMode::One => icon!(repeat_1),
                },
                repeat != RepeatMode::Off,
                {
                    let parent = parent.clone();
                    move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = parent.update(cx, |app, app_cx| {
                            app.wake_stage_controls_immediately(app_cx);
                            app.cycle_repeat(app_cx);
                        });
                    }
                },
            ));

        let volume_row = (!cfg!(target_os = "android")).then(|| div()
            .id("stage-volume-row")
            .w_full()
            .h(px(24.0))
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("stage-volume-mute")
                    .size(px(24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|style| style.bg(dark::hover_fill()))
                    .transition(theme::hover_transition())
                    .child(themed_icon(
                        if volume <= 0.001 {
                            icon!(volume_x)
                        } else if volume < 0.5 {
                            icon!(volume_1)
                        } else {
                            icon!(volume_2)
                        },
                        12.0,
                        dark::text_tertiary(),
                    ))
                    .on_mouse_down(gpui::MouseButton::Left, {
                        let parent = parent.clone();
                        move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = parent.update(cx, |app, app_cx| {
                                app.wake_stage_controls_immediately(app_cx);
                                app.pending_volume_ratio = None;
                                app.toggle_mute(app_cx);
                            });
                        }
                    }),
            )
            .child(
                self.volume_slider
                    .as_ref()
                    .expect("stage volume slider must be initialized")
                    .render(volume, SliderStyle::stage_volume())
                    .flex_1()
                    .min_w(px(80.0))
                    .on_scroll_wheel({
                        let parent = parent.clone();
                        move |event: &gpui::ScrollWheelEvent, _, cx| {
                            cx.stop_propagation();
                            let delta = event.delta.pixel_delta(px(48.0)).y;
                            let _ = parent.update(cx, |app, app_cx| {
                                if delta < px(0.0) {
                                    app.adjust_volume(0.04, app_cx);
                                } else if delta > px(0.0) {
                                    app.adjust_volume(-0.04, app_cx);
                                }
                                app.wake_stage_controls_immediately(app_cx);
                            });
                        }
                    }),
            )
            .child(themed_icon(icon!(volume_2), 12.0, dark::text_tertiary())));

        // Apple Music-style distribution: progress/time, playback controls, and volume are separate
        // rows. Slider hit-testing never shares a flex row with clock labels or transport buttons.
        div()
            .id("stage-bottom-dock")
            .w_full()
            .flex_none()
            .opacity(visibility)
            .flex()
            .flex_col()
            .gap_1p5()
            .px_1()
            .py_1()
            .on_hover({
                let parent = parent.clone();
                move |hovered: &bool, _, cx| {
                    let _ = parent.update(cx, |app, _app_cx| {
                        // Invisible controls must not wake themselves through
                        // stray hover transitions while the pointer is moving.
                        if !stage_chrome::pointer_motion_may_refresh_activity(app) {
                            return;
                        }
                        let changed = app.stage_controls_hovered != *hovered;
                        app.stage_controls_hovered = *hovered;
                        if changed {
                            app.stage_last_user_activity = Instant::now();
                        }
                    });
                }
            })
            .child(cached_stage_transport(self.transport.clone()))
            .child(transport_buttons)
            .children(volume_row)
            .with_layout_animation_target(animating)
            .into_any_element()
    }
}

pub(super) struct StageTitlebarView {
    parent: WeakEntity<MusicApp>,
    fade: StageChromeFade,
    fade_epoch: u64,
}

impl StageTitlebarView {
    fn new(parent: WeakEntity<MusicApp>) -> Self {
        Self {
            parent,
            fade: stage_chrome::fade_motion(false),
            fade_epoch: 0,
        }
    }

    fn sync_from_app(&mut self, app: &MusicApp, cx: &mut Context<Self>) {
        if self.fade_epoch != app.stage_chrome_epoch {
            self.fade_epoch = app.stage_chrome_epoch;
            self.fade = app.stage_chrome_motion;
            cx.notify();
        }
    }
}

impl Render for StageTitlebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let animating = self.fade.advance(window.animation_time());
        if animating && let Some(deadline) = self.fade.deadline() {
            window.request_invalidation_at(deadline, cx);
        }
        // Sample the motion each frame (see StageControlsView::render).
        let visibility = self.fade.value();
        if visibility <= 0.001 {
            return div()
                .w_full()
                .h(px(APP_HEADER_HEIGHT))
                .with_layout_animation_target(animating)
                .into_any_element();
        }

        let hide_parent = self.parent.clone();
        let collapse_parent = self.parent.clone();
        if cfg!(target_os = "android") {
            return div().w_full().h(px(48.0)).px_3().flex().items_center().justify_between()
                .opacity(visibility)
                .child(div().id("mobile-close-stage").size(px(44.0)).flex().items_center().justify_center()
                    .child(themed_icon(icon!(chevron_down), 24.0, dark::text_primary()))
                    .on_click(move |_, _, cx| {
                        let _ = collapse_parent.update(cx, |app, cx| app.close_stage(cx));
                    }))
                .child(div().id("mobile-focus-stage").size(px(44.0)).flex().items_center().justify_center()
                    .child(themed_icon(icon!(maximize), 20.0, dark::text_primary()))
                    .on_click(move |event, _, cx| {
                        let _ = hide_parent.update(cx, |app, cx| {
                            app.hide_stage_controls_immediately(event.position(), cx);
                        });
                    }))
                .with_layout_animation_target(animating)
                .into_any_element();
        }
        let maximized = window.is_maximized();

        div()
            .id("stage-titlebar-shell")
            .w_full()
            .h(px(APP_HEADER_HEIGHT))
            .flex()
            .items_center()
            .px_6()
            .opacity(visibility)
            .child(
                div()
                    .mt(px(APP_HEADER_TOP_PADDING))
                    .flex_none()
                    .child(stage_caption_button(
                        "stage-collapse-btn",
                        icon!(chevron_down),
                        crate::i18n::text("ui-close-stage-esc-3c40ca", "收起舞台 (Esc)"),
                        false,
                        move |_, _, cx| {
                            let _ = collapse_parent.update(cx, |app, app_cx| app.close_stage(app_cx));
                        },
                    )),
            )
            .child({
                let drag = div()
                    .id("stage-drag-region")
                    .flex_1()
                    .h_full()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        |event: &gpui::MouseDownEvent, window, _| {
                            if event.click_count >= 2 {
                                window.titlebar_double_click();
                            }
                        },
                    );
                if visibility >= 0.1 {
                    drag.window_control_area(gpui::WindowControlArea::Drag)
                } else {
                    drag
                }
            })
            .child(
                div()
                    .mt(px(APP_HEADER_TOP_PADDING))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(stage_caption_button(
                        "stage-quick-hide-btn",
                        icon!(maximize),
                        crate::i18n::text("ui-distraction-free-mode-7b58db", "纯享沉浸"),
                        false,
                        move |event, _, cx| {
                            let _ = hide_parent.update(cx, |app, app_cx| {
                                app.hide_stage_controls_immediately(event.position, app_cx);
                            });
                        },
                    ))
                    .child(stage_caption_button(
                        "stage-window-minimize",
                        icon!(minus),
                        crate::i18n::text("ui-minimize-22ce00", "最小化"),
                        false,
                        |_, window, _| window.minimize_window(),
                    ))
                    .child(stage_caption_button(
                        "stage-window-maximize",
                        if maximized {
                            icon!(copy)
                        } else {
                            icon!(square)
                        },
                        if maximized {
                            crate::i18n::text("ui-restore-ddde08", "还原")
                        } else {
                            crate::i18n::text("ui-maximize-82c4aa", "最大化")
                        },
                        false,
                        |_, window, _| {
                            if window.is_maximized() {
                                window.restore_window();
                            } else {
                                window.maximize_window();
                            }
                        },
                    ))
                    .child(stage_caption_button(
                        "stage-window-close",
                        icon!(x),
                        crate::i18n::text("ui-close-b3c8e6", "关闭"),
                        true,
                        |_, window, cx| crate::desktop::close(window, cx),
                    )),
            )
            .with_layout_animation_target(animating)
            .into_any_element()
    }
}

struct StageTransportView {
    parent: WeakEntity<MusicApp>,
    engine: Option<Arc<AudioEngine>>,
    track_id: Option<TrackId>,
    duration_ms: u64,
    stage_active: bool,
    controls_visible: bool,
    playback_state: PlaybackState,
    drag_progress_ratio: Option<f32>,
    progress: Option<Entity<StageProgressView>>,
    ui_events: Entity<AppUiEventBridge>,
    _ui_subscription: Subscription,
}

impl StageTransportView {
    fn new(
        parent: WeakEntity<MusicApp>,
        engine: Option<Arc<AudioEngine>>,
        ui_events: Entity<AppUiEventBridge>,
        cx: &mut Context<Self>,
    ) -> Self {
        let ui_subscription = cx.subscribe(&ui_events, |this, _bridge, event, cx| match *event {
            AppUiEvent::PlaybackStateChanged(state) => {
                if this.playback_state != state {
                    this.playback_state = state;
                    cx.notify();
                }
            }
            AppUiEvent::ProgressChanged { ratio, .. } => {
                let preview_changed = option_ratio_changed(this.drag_progress_ratio, ratio, 0.0015);
                if preview_changed {
                    this.drag_progress_ratio = ratio;
                }
                // A non-preview progress event is a discrete audio seek, including clicks
                // on a lyric or keyboard navigation. Refresh the elapsed clock immediately
                // even if the scrub preview was already None.
                if seek_event_requires_refresh(preview_changed, ratio) {
                    cx.notify();
                }
            }
        });
        Self {
            parent,
            engine,
            track_id: None,
            duration_ms: 0,
            stage_active: false,
            controls_visible: true,
            playback_state: PlaybackState::Paused,
            drag_progress_ratio: None,
            progress: None,
            ui_events,
            _ui_subscription: ui_subscription,
        }
    }

    fn sync_from_app(
        &mut self,
        app: &MusicApp,
        stage_active: bool,
        controls_visible: bool,
        cx: &mut Context<Self>,
    ) {
        let engine_changed = match (&self.engine, &app.engine) {
            (Some(current), Some(next)) => !Arc::ptr_eq(current, next),
            (None, None) => false,
            _ => true,
        };
        let playback_state = app.snapshot.state;
        let track_id = app.snapshot.current_track.as_ref().map(|track| track.id);
        let duration_ms = app.snapshot.duration_ms;
        let timeline_changed = self.track_id != track_id || self.duration_ms != duration_ms;
        let changed = engine_changed
            || timeline_changed
            || self.stage_active != stage_active
            || self.controls_visible != controls_visible
            || self.playback_state != playback_state;

        if engine_changed {
            self.engine = app.engine.clone();
        }
        if timeline_changed {
            // A next-track command can keep PlaybackState::Playing unchanged.
            // Never replay the prior track's retained progress animation.
            self.drag_progress_ratio = None;
        }
        self.track_id = track_id;
        self.duration_ms = duration_ms;
        self.stage_active = stage_active;
        self.controls_visible = controls_visible;
        self.playback_state = playback_state;

        if let Some(progress) = &self.progress {
            let engine = self.engine.clone();
            let playback_state = self.playback_state;
            let stage_active = self.stage_active;
            let controls_visible = self.controls_visible;
            progress.update(cx, |progress, cx| {
                progress.sync(
                    engine,
                    track_id,
                    duration_ms,
                    playback_state,
                    stage_active,
                    controls_visible,
                    cx,
                )
            });
        }

        if changed {
            cx.notify();
        }
    }

    fn ensure_progress(&mut self, cx: &mut Context<Self>) -> Entity<StageProgressView> {
        if let Some(progress) = &self.progress {
            return progress.clone();
        }
        let parent = self.parent.clone();
        let engine = self.engine.clone();
        let track_id = self.track_id;
        let duration_ms = self.duration_ms;
        let playback_state = self.playback_state;
        let stage_active = self.stage_active;
        let controls_visible = self.controls_visible;
        let drag_progress_ratio = self.drag_progress_ratio;
        let ui_events = self.ui_events.clone();
        let progress = cx.new(move |cx| {
            StageProgressView::new(
                parent,
                engine,
                track_id,
                duration_ms,
                playback_state,
                stage_active,
                controls_visible,
                drag_progress_ratio,
                ui_events,
                cx,
            )
        });
        self.progress = Some(progress.clone());
        progress
    }

    #[inline]
    fn clock_should_run(&self) -> bool {
        self.stage_active
            && self.controls_visible
            && self.playback_state == PlaybackState::Playing
            && self.drag_progress_ratio.is_none()
            && self.engine.is_some()
    }
}

impl Render for StageTransportView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let progress = self.ensure_progress(cx);
        let (_, live_position_ms, duration_ms) = self
            .engine
            .as_ref()
            .map_or((PlaybackState::Stopped, 0, 0), |engine| engine.progress());
        let position = self.drag_progress_ratio.map_or(live_position_ms, |ratio| {
            (duration_ms as f32 * ratio.clamp(0.0, 1.0)).round() as u64
        });

        if self.clock_should_run() {
            let remainder = live_position_ms % 1_000;
            let delay_ms =
                (1_000 - remainder).clamp(TRANSPORT_MIN_SLEEP_MS, TRANSPORT_MAX_SLEEP_MS);
            window.request_invalidation_at(Instant::now() + Duration::from_millis(delay_ms), cx);
        }

        div()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(cached_stage_progress(progress))
            .child(
                div()
                    .w_full()
                    .h(px(14.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(dark::white(0.58))
                    .child(format_time(position))
                    .child(format_remaining_time(position, duration_ms)),
            )
    }
}

struct StageProgressView {
    parent: WeakEntity<MusicApp>,
    engine: Option<Arc<AudioEngine>>,
    track_id: Option<TrackId>,
    duration_ms: u64,
    playback_state: PlaybackState,
    stage_active: bool,
    controls_visible: bool,
    drag_progress_ratio: Option<f32>,
    local_dragging: bool,
    transport_generation: u64,
    animation_epoch: u64,
    slider: Option<InteractiveSliderState>,
    ui_events: Entity<AppUiEventBridge>,
    last_preview_emit_at: Instant,
    _ui_subscription: Subscription,
}

impl StageProgressView {
    fn new(
        parent: WeakEntity<MusicApp>,
        engine: Option<Arc<AudioEngine>>,
        track_id: Option<TrackId>,
        duration_ms: u64,
        playback_state: PlaybackState,
        stage_active: bool,
        controls_visible: bool,
        drag_progress_ratio: Option<f32>,
        ui_events: Entity<AppUiEventBridge>,
        cx: &mut Context<Self>,
    ) -> Self {
        let transport_generation = engine
            .as_ref()
            .map_or(0, |engine| engine.transport_generation());
        let ui_subscription = cx.subscribe(&ui_events, |this, _bridge, event, cx| match *event {
            AppUiEvent::PlaybackStateChanged(state) => {
                if this.playback_state != state {
                    this.playback_state = state;
                    this.animation_epoch = this.animation_epoch.wrapping_add(1);
                    cx.notify();
                }
            }
            AppUiEvent::ProgressChanged { ratio, .. } => {
                if this.local_dragging && ratio.is_some() {
                    return;
                }
                // A committed seek from another surface cancels this local
                // preview; releasing an old pointer must not overwrite it.
                if ratio.is_none() {
                    this.local_dragging = false;
                }
                let preview_changed = option_ratio_changed(this.drag_progress_ratio, ratio, 0.0015);
                if preview_changed {
                    this.drag_progress_ratio = ratio;
                }
                // A seek from lyrics, keyboard or a foreign transport slider does not
                // necessarily carry a drag preview. Rebase the compositor animation
                // for EVERY committed position change instead of continuing the old
                // progress-fill animation until a later playback-state transition.
                if seek_event_requires_refresh(preview_changed, ratio) {
                    this.animation_epoch = this.animation_epoch.wrapping_add(1);
                    cx.notify();
                }
            }
        });
        Self {
            parent,
            engine,
            track_id,
            duration_ms,
            playback_state,
            stage_active,
            controls_visible,
            drag_progress_ratio,
            local_dragging: false,
            transport_generation,
            animation_epoch: 1,
            slider: None,
            ui_events,
            last_preview_emit_at: Instant::now() - app_ui_events::PROGRESS_PREVIEW_INTERVAL,
            _ui_subscription: ui_subscription,
        }
    }

    fn sync(
        &mut self,
        engine: Option<Arc<AudioEngine>>,
        track_id: Option<TrackId>,
        duration_ms: u64,
        playback_state: PlaybackState,
        stage_active: bool,
        controls_visible: bool,
        cx: &mut Context<Self>,
    ) {
        let engine_changed = match (&self.engine, &engine) {
            (Some(current), Some(next)) => !Arc::ptr_eq(current, next),
            (None, None) => false,
            _ => true,
        };
        if engine_changed {
            self.engine = engine;
        }
        let transport_generation = self
            .engine
            .as_ref()
            .map_or(0, |engine| engine.transport_generation());
        let timeline_changed = self.track_id != track_id || self.duration_ms != duration_ms;
        let changed = engine_changed
            || timeline_changed
            || self.transport_generation != transport_generation
            || self.playback_state != playback_state
            || self.stage_active != stage_active
            || self.controls_visible != controls_visible;
        if timeline_changed {
            self.drag_progress_ratio = None;
            self.local_dragging = false;
        }
        self.track_id = track_id;
        self.duration_ms = duration_ms;
        self.playback_state = playback_state;
        self.stage_active = stage_active;
        self.controls_visible = controls_visible;
        if changed {
            self.transport_generation = transport_generation;
            self.animation_epoch = self.animation_epoch.wrapping_add(1);
            cx.notify();
        }
    }

    fn ensure_slider(&mut self, cx: &mut Context<Self>) {
        if self.slider.is_some() {
            return;
        }

        let parent = self.parent.clone();
        let press_parent = parent.clone();
        let commit_parent = parent;
        let this_press = cx.entity().downgrade();
        let this_drag = this_press.clone();
        let this_commit = this_press.clone();
        let press_events = self.ui_events.clone();
        let drag_events = self.ui_events.clone();

        self.slider = Some(InteractiveSliderState::new(
            "stage-progress-track",
            move |ratio, cx| {
                let ratio = ratio.clamp(0.0, 1.0);
                let result = this_press.update(cx, |this, cx| {
                    this.local_dragging = true;
                    this.drag_progress_ratio = Some(ratio);
                    this.last_preview_emit_at = Instant::now();
                    let duration_ms = this.engine.as_ref().map_or(0, |engine| engine.progress().2);
                    let position_ms = (duration_ms as f32 * ratio).round() as u64;
                    cx.notify();
                    AppUiEvent::ProgressChanged {
                        position_ms,
                        ratio: Some(ratio),
                    }
                });
                if let Ok(event) = result {
                    app_ui_events::emit_from_app(&press_events, event, cx);
                }
                let _ = press_parent.update(cx, |app, _app_cx| {
                    app.seeking = true;
                    app.stage_last_user_activity = Instant::now();
                });
            },
            move |ratio, cx| {
                let ratio = ratio.clamp(0.0, 1.0);
                let result = this_drag.update(cx, |this, cx| {
                    if this
                        .drag_progress_ratio
                        .is_some_and(|current| (current - ratio).abs() < 0.0015)
                    {
                        return None;
                    }

                    this.local_dragging = true;
                    this.drag_progress_ratio = Some(ratio);
                    let now = Instant::now();
                    let should_emit = now.saturating_duration_since(this.last_preview_emit_at)
                        >= app_ui_events::PROGRESS_PREVIEW_INTERVAL;
                    cx.notify();

                    if !should_emit {
                        return None;
                    }
                    this.last_preview_emit_at = now;
                    let duration_ms = this.engine.as_ref().map_or(0, |engine| engine.progress().2);
                    let position_ms = (duration_ms as f32 * ratio).round() as u64;
                    Some(AppUiEvent::ProgressChanged {
                        position_ms,
                        ratio: Some(ratio),
                    })
                });

                if let Ok(Some(event)) = result {
                    app_ui_events::emit_from_app(&drag_events, event, cx);
                }
            },
            move |ratio, cx| {
                let ratio = ratio.clamp(0.0, 1.0);
                let should_commit = this_commit
                    .update(cx, |this, cx| {
                        // A track switch can cancel a drag before mouse-up. Never seek
                        // the replacement track using coordinates from the old song.
                        let valid = this.local_dragging;
                        this.local_dragging = false;
                        this.drag_progress_ratio = None;
                        this.animation_epoch = this.animation_epoch.wrapping_add(1);
                        cx.notify();
                        valid
                    })
                    .unwrap_or(false);
                if !should_commit {
                    return;
                }
                let _ = commit_parent.update(cx, |app, app_cx| {
                    // A single click AND a full drag both reach this callback on release.
                    // Clear seeking before the audio worker receives the committed seek.
                    app.seeking = false;
                    app.stage_last_user_activity = Instant::now();
                    app.seek_to_ratio(ratio, app_cx);
                    app.wake_stage_controls_immediately(app_cx);
                });
            },
        ));
        // Without this flag a click only previews the thumb on mouse-down; the
        // slider ignores mouse-up unless the pointer moved far enough to drag.
        // That leaves MusicApp.seeking stuck and never sends PlayerCommand::Seek.
        if let Some(slider) = self.slider.as_mut() {
            slider.defer_commit_until_release();
        }
    }
}

impl Render for StageProgressView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (engine_state, live_position_ms, duration_ms) = self
            .engine
            .as_ref()
            .map_or((PlaybackState::Stopped, 0, 0), |engine| engine.progress());
        let drag_progress_ratio = self.drag_progress_ratio;
        let progress_ratio = drag_progress_ratio.unwrap_or_else(|| {
            if duration_ms == 0 {
                0.0
            } else {
                (live_position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
            }
        });

        let renderer_owned = self.stage_active
            && self.controls_visible
            && self.playback_state == PlaybackState::Playing
            && engine_state == PlaybackState::Playing
            && drag_progress_ratio.is_none()
            && live_position_ms < duration_ms;

        self.ensure_slider(cx);
        let slider = self
            .slider
            .as_ref()
            .expect("stage progress slider must be initialized");
        #[cfg(target_os = "android")]
        let touch_track = if self.stage_active && self.controls_visible && duration_ms > 0 {
            let view = cx.entity().downgrade();
            let parent = self.parent.clone();
            let bridge = self.ui_events.clone();
            Some(slider.touch_seek_callback(move |cx| {
                let position_ms = view.update(cx, |this, cx| {
                    if !this.local_dragging {
                        return None;
                    }
                    this.local_dragging = false;
                    this.drag_progress_ratio = None;
                    this.animation_epoch = this.animation_epoch.wrapping_add(1);
                    cx.notify();
                    Some(this.engine.as_ref().map_or(0, |engine| engine.progress().1))
                }).ok().flatten();
                let _ = parent.update(cx, |app, _| app.seeking = false);
                if let Some(position_ms) = position_ms {
                    app_ui_events::emit_from_app(
                        &bridge, AppUiEvent::ProgressChanged { position_ms, ratio: None }, cx,
                    );
                }
            }))
        } else {
            super::touch_seek::clear(super::touch_seek::Surface::Stage);
            None
        };

        let slider = if renderer_owned {
            slider.render_animated(
                progress_ratio,
                Duration::from_millis(duration_ms.saturating_sub(live_position_ms).max(1)),
                self.animation_epoch,
                SliderStyle::stage_progress(),
            )
        } else {
            slider.render(progress_ratio, SliderStyle::stage_progress())
        };

        let slider = slider.w_full().h_full();
        #[cfg(target_os = "android")]
        if let Some(callback) = touch_track {
            use super::touch_seek::{self, Surface};
            return div()
                .size_full()
                .child(slider)
                .on_children_prepainted(move |bounds, window, _cx| {
                    if let Some(bounds) = bounds.first() {
                        touch_seek::register(Surface::Stage, *bounds, window.scale_factor(), callback.clone());
                    }
                })
                .into_any_element();
        }
        slider.into_any_element()
    }
}

fn cached_stage_transport(view: Entity<StageTransportView>) -> gpui::AnyElement {
    div()
        .w_full()
        .flex_none()
        .h(px(STAGE_TRANSPORT_HEIGHT))
        .child(AnyView::from(view))
        .into_any_element()
}

fn cached_stage_progress(view: Entity<StageProgressView>) -> gpui::AnyElement {
    div()
        .w_full()
        .flex_none()
        .h(px(STAGE_PROGRESS_HEIGHT))
        .child(AnyView::from(view))
        .into_any_element()
}

fn option_ratio_changed(current: Option<f32>, next: Option<f32>, epsilon: f32) -> bool {
    match (current, next) {
        (Some(current), Some(next)) => (current - next).abs() > epsilon,
        (None, None) => false,
        _ => true,
    }
}

#[inline]
fn seek_event_requires_refresh(preview_changed: bool, ratio: Option<f32>) -> bool {
    preview_changed || ratio.is_none()
}

fn control_button(
    id: &'static str,
    icon: &'static str,
    listener: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .size(px(44.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(|style| style.bg(dark::hover_fill()))
        .active(|style| style.scale(0.90))
        .transition(theme::press_transition())
        .child(themed_icon(icon, 27.0, dark::white(0.94)))
        .on_mouse_down(gpui::MouseButton::Left, listener)
}

fn stage_mode_button(
    id: &'static str,
    icon: &'static str,
    active: bool,
    listener: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .size(px(30.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(|style| style.bg(dark::white(0.06)))
        .active(|style| style.scale(0.90))
        .transition(theme::press_transition())
        .child(themed_icon(
            icon,
            15.0,
            if active {
                dark::white(0.92)
            } else {
                dark::white(0.48)
            },
        ))
        .on_mouse_down(gpui::MouseButton::Left, listener)
}

fn stage_caption_button(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    close: bool,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(28.0))
        .h(px(APP_HEADER_CAPTION_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .cursor_pointer()
        .occlude()
        .window_control_area(gpui::WindowControlArea::Client)
        .hover(move |style| {
            style.bg(if close {
                theme::accent_red_muted()
            } else {
                dark::white(0.12)
            })
        })
        .transition(theme::press_transition())
        .active(|style| style.scale(theme::PRESS_STANDARD))
        .tooltip(tooltip(label))
        .child(themed_icon(icon, 15.0, dark::white(0.91)))
        .on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            listener(event, window, cx);
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_seek_rebases_progress_even_without_a_drag_preview() {
        // Lyrics and keyboard seeks emit ratio=None without a preceding slider preview.
        assert!(seek_event_requires_refresh(false, None));
        assert!(seek_event_requires_refresh(true, Some(0.6)));
        assert!(!seek_event_requires_refresh(false, Some(0.6)));
    }

    #[test]
    fn option_ratio_change_uses_epsilon() {
        assert!(!option_ratio_changed(Some(0.5), Some(0.5001), 0.001));
        assert!(option_ratio_changed(Some(0.5), Some(0.51), 0.001));
        assert!(option_ratio_changed(None, Some(0.5), 0.001));
        assert!(!option_ratio_changed(None, None, 0.001));
    }

    #[test]
    fn stage_chrome_easing_is_bounded() {
        assert_eq!(theme::ease_in_out_cubic(0.0), 0.0);
        assert!((theme::ease_in_out_cubic(0.5) - 0.5).abs() < f32::EPSILON);
        assert_eq!(theme::ease_in_out_cubic(1.0), 1.0);
    }

    #[test]
    fn stage_chrome_timeout_matches_stage_policy() {
        assert_eq!(stage_chrome::IDLE_TIMEOUT, Duration::from_secs(20));
    }
}
