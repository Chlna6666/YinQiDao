use std::time::{Duration, Instant};

#[cfg(test)]
use std::sync::Arc;

use gpui::{
    Animation, AnimationExt as _, AnimationProperty, Context, ElementId, Entity,
    HorizontalRevealEdge, IntoElement, SharedString, Subscription, WeakEntity, Window,
    WindowControlArea, div, hsla, point, prelude::*, px, rgb,
};

use crate::gpu::{
    LiquidGlassShape, LiquidGlassStyle, desktop_window_backdrop, liquid_glass_view,
    next_shader_effect_id,
};
use crate::ui::theme::{RADIUS_LG, RADIUS_MD};
use crate::{
    desktop_lyrics::LyricsDisplay, lyrics::LyricWord, model::TrackId,
    settings::DesktopLyricsAlignment,
};

use super::{
    app_ui_events::{AppUiEvent, AppUiEventBridge},
    shell::MusicApp,
};

const LIQUID_GLASS_CORNER_RADIUS: f32 = 18.0;
const LIQUID_GLASS_THICKNESS: f32 = 28.0;
const LIQUID_GLASS_BEVEL_WIDTH: f32 = 22.0;
const LIQUID_GLASS_REFRACTION: f32 = 1.0;
const LIQUID_GLASS_FRESNEL: f32 = 1.80;
const LIQUID_GLASS_SPECULAR: f32 = 1.00;
const LIQUID_GLASS_IOR: f32 = 1.45;
const LIQUID_GLASS_ROUGHNESS: f32 = 0.06;
const LYRIC_LINE_TRANSITION_DURATION: Duration = Duration::from_millis(260);

pub(crate) struct DesktopLyricsView {
    parent: WeakEntity<MusicApp>,
    _parent_subscription: Option<Subscription>,
    _ui_subscription: Subscription,
    bounds_subscription: Option<Subscription>,
    /// Pending background press. A release without movement toggles the
    /// controls; movement past the drag threshold starts a native window move.
    press_origin: Option<gpui::Point<gpui::Pixels>>,
    /// A native move was started and its final rect still needs persisting.
    drag_moved: bool,
    /// Throttles the post-move bounds write. GPUI's bounds observer reports
    /// client-size changes, not position-only native moves.
    last_bounds_persist: Option<Instant>,
    /// Explicit click-to-reveal state for the transport controls.
    toolbar_revealed: bool,
    settings_open: bool,
    display_key: Option<(TrackId, usize)>,
    last_display: Option<LyricsDisplay>,
    previous_display: Option<LyricsDisplay>,
    line_transition_epoch: u64,
    line_transition_deadline: Option<Instant>,
    /// The popup observes only semantic source/config changes, not every main-window frame.
    observed_config: Option<crate::settings::DesktopLyricsConfig>,
    observed_track_id: Option<TrackId>,
    playback_state: crate::model::PlaybackState,
    word_animation_epoch: u64,
    scrub_preview_ms: Option<u64>,
    /// Stable GPU slot in this popup; hover and lyric frames reuse the same pipeline.
    optical_glass_effect_id: u64,
}

impl DesktopLyricsView {
    pub(crate) fn new(
        parent: WeakEntity<MusicApp>,
        ui_events: Entity<AppUiEventBridge>,
        cx: &mut Context<Self>,
    ) -> Self {
        let parent_subscription = parent.upgrade().map(|parent_entity| {
            cx.observe(&parent_entity, |this, app, cx| {
                // observe() yields Entity<MusicApp>, not &MusicApp. Read the
                // model through GPUI's context before comparing semantic state.
                let changed = {
                    let app = app.read(cx);
                    let track_id = app.snapshot.current_track.as_ref().map(|track| track.id);
                    this.observed_track_id != track_id
                        || this.observed_config.as_ref() != Some(&app.config.desktop_lyrics)
                };
                if changed {
                    cx.notify();
                }
            })
        });
        let ui_subscription = cx.subscribe(&ui_events, |this, _bridge, event, cx| {
            match *event {
                AppUiEvent::PlaybackStateChanged(state) => {
                    if this.playback_state != state {
                        this.playback_state = state;
                        this.word_animation_epoch = this.word_animation_epoch.wrapping_add(1);
                    }
                    cx.notify();
                }
                AppUiEvent::ProgressChanged { position_ms, ratio } => {
                    // One local preview for the independent lyric HWND. Commit/seek creates a
                    // new animation generation so a stale retained reveal cannot keep running.
                    this.scrub_preview_ms = ratio.map(|_| position_ms);
                    if ratio.is_none() {
                        this.word_animation_epoch = this.word_animation_epoch.wrapping_add(1);
                    }
                    cx.notify();
                }
            }
        });
        Self {
            parent,
            _parent_subscription: parent_subscription,
            _ui_subscription: ui_subscription,
            bounds_subscription: None,
            press_origin: None,
            drag_moved: false,
            last_bounds_persist: None,
            toolbar_revealed: false,
            settings_open: false,
            display_key: None,
            last_display: None,
            previous_display: None,
            line_transition_epoch: 0,
            line_transition_deadline: None,
            observed_config: None,
            observed_track_id: None,
            playback_state: crate::model::PlaybackState::Stopped,
            word_animation_epoch: 0,
            scrub_preview_ms: None,
            optical_glass_effect_id: next_shader_effect_id(),
        }
    }

    fn attach_bounds_observer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bounds_subscription.is_some() {
            return;
        }
        let parent = self.parent.clone();
        self.bounds_subscription =
            Some(cx.observe_window_bounds(window, move |_view, window, cx| {
                // Show Desktop hides/iconifies the widget before GPUI notices.
                // Never persist those transient bounds: they would replace the
                // user's remembered desktop position with an off-screen rect.
                #[cfg(windows)]
                if window.is_minimized()
                    || !window.is_window_visible()
                    || crate::window_platform::desktop_lyrics_native_hidden(window)
                {
                    tracing::debug!(
                        minimized = window.is_minimized(),
                        gpui_visible = window.is_window_visible(),
                        native_hidden =
                            crate::window_platform::desktop_lyrics_native_hidden(window),
                        "桌面歌词 bounds 观察跳过隐藏/最小化状态"
                    );
                    return;
                }
                let bounds = window.bounds();
                #[cfg(windows)]
                if let Some(config) = _view.observed_config.as_ref() {
                    // Consult the latest rendered popup snapshot, not MusicApp.
                    // Reading or updating MusicApp inside this nested window
                    // callback can run while MusicApp is already being updated.
                    let expected = (
                        config.width.clamp(420.0, 1_600.0),
                        config.height.clamp(92.0, 520.0),
                    );
                    if desktop_popup_size_mismatch(
                        (f32::from(bounds.size.width), f32::from(bounds.size.height)),
                        expected,
                    ) {
                        let corrected = gpui::Bounds {
                            origin: bounds.origin,
                            size: gpui::size(px(expected.0), px(expected.1)),
                        };
                        if crate::window_platform::set_desktop_lyrics_bounds(window, corrected) {
                            return;
                        }
                    }
                }
                // The bounds callback may be dispatched synchronously inside
                // MusicApp::sync_desktop_lyrics_window/reset_desktop_lyrics_bounds.
                // EntityMap forbids reentrant MusicApp::update, so persist only
                // after the whole GPUI effect cycle has unwound.
                let parent = parent.clone();
                cx.defer(move |cx| {
                    let _ = parent.update(cx, |app, _cx| {
                        if app.config.desktop_lyrics.visible {
                            app.persist_desktop_lyrics_bounds(bounds);
                        }
                    });
                });
            }));
    }

    /// Position-only native moves do not emit a content-bounds change, so the
    /// bounds observer alone never remembered dragging. Compare the live
    /// window rect on each rendered frame and persist the final position.
    fn persist_bounds_if_changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(config) = self.observed_config.as_ref() else {
            return;
        };
        #[cfg(windows)]
        if window.is_minimized() || crate::window_platform::desktop_lyrics_native_hidden(window) {
            return;
        }
        let Some((x, y)) = crate::window_platform::desktop_lyrics_window_origin(window) else {
            return;
        };
        let moved = config.x.is_none_or(|old| (old - x).abs() >= 1.0)
            || config.y.is_none_or(|old| (old - y).abs() >= 1.0);
        if !moved {
            return;
        }
        if self
            .last_bounds_persist
            .is_some_and(|instant| instant.elapsed() < Duration::from_millis(250))
        {
            return;
        }
        self.last_bounds_persist = Some(Instant::now());
        // Re-check after the move settles. The parent notify refreshes
        // observed_config so this loop stops once the saved rect matches.
        window.request_invalidation_at(Instant::now() + Duration::from_millis(180), cx);
        let parent = self.parent.clone();
        cx.defer(move |cx| {
            let _ = parent.update(cx, |app, app_cx| {
                if app.config.desktop_lyrics.visible {
                    app.persist_desktop_lyrics_position(x, y);
                    app_cx.notify();
                }
            });
        });
    }

    fn schedule_transport_deadline(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = self.parent.upgrade() else {
            return;
        };
        let Some(delay) = parent.read(cx).desktop_lyrics_next_boundary_delay() else {
            return;
        };

        window.request_invalidation_at(Instant::now() + delay, cx);
    }
}

impl gpui::Render for DesktopLyricsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // This popup intentionally never activates on Windows. Its retained
        // lyric transitions still need the visible inactive-window cadence.
        super::enable_inactive_window_animations(window);
        self.attach_bounds_observer(window, cx);
        if self.scrub_preview_ms.is_none() {
            self.schedule_transport_deadline(window, cx);
        }

        let Some(parent) = self.parent.upgrade() else {
            return div().size_full().into_any_element();
        };
        let (config, display, playback_state, track_id) = {
            let app = parent.read(cx);
            (
                app.config.desktop_lyrics.clone(),
                app.desktop_lyrics_display_at(self.scrub_preview_ms),
                app.snapshot.state,
                app.snapshot.current_track.as_ref().map(|track| track.id),
            )
        };
        self.observed_config = Some(config.clone());
        self.observed_track_id = track_id;
        self.persist_bounds_if_changed(window, cx);
        if self.playback_state != playback_state {
            self.playback_state = playback_state;
            self.word_animation_epoch = self.word_animation_epoch.wrapping_add(1);
        }
        let playing = playback_state == crate::model::PlaybackState::Playing
            && self.scrub_preview_ms.is_none();
        let lyric_width = (f32::from(window.bounds().size.width) - 48.0).max(1.0);

        // Real monotonic time is required: inactive NOACTIVATE windows may temporarily
        // suspend GPUI's UI animation clock while audio continues.
        let now = Instant::now();
        if !playing {
            // Hold the current lyric without a stale outgoing layer while paused.
            self.previous_display = None;
            self.line_transition_deadline = None;
        }
        if self
            .line_transition_deadline
            .is_some_and(|deadline| deadline <= now)
        {
            self.previous_display = None;
            self.line_transition_deadline = None;
        }

        let next_key = desktop_lyrics_display_key(display.as_ref());
        if next_key != self.display_key {
            // Never crossfade unrelated tracks or stale lines during a scrub.
            if playing
                && self.display_key.is_some()
                && next_key.is_some()
                && self.display_key.map(|key| key.0) == next_key.map(|key| key.0)
            {
                self.previous_display = self.last_display.clone();
                self.line_transition_epoch = self.line_transition_epoch.wrapping_add(1);
                self.line_transition_deadline = Some(now + LYRIC_LINE_TRANSITION_DURATION);
            } else {
                self.previous_display = None;
                self.line_transition_deadline = None;
            }
            self.display_key = next_key;
        }
        self.last_display = display.clone();

        let line_transition_active = self.previous_display.is_some()
            && self
                .line_transition_deadline
                .is_some_and(|deadline| deadline > now);
        if line_transition_active && let Some(deadline) = self.line_transition_deadline {
            // One semantic cleanup wake only; retained animation owns all intermediate frames.
            window.request_invalidation_at(deadline, cx);
        }

        // Controls are revealed by an explicit click, not by pointer presence.
        // The settings panel keeps the toolbar available while it is open.
        let toolbar_visible = self.toolbar_revealed || self.settings_open;
        // Entering or leaving the popup must not flash the entire window from
        // 22% to 36% background opacity. Toolbar hover is independent from the
        // user-selected substrate transparency.
        let background_opacity = config.background_opacity.clamp(0.0, 0.85);
        let lyrics = if let Some(display) = &display {
            desktop_lyrics_stack(
                display,
                &config,
                playing,
                self.word_animation_epoch,
                lyric_width,
            )
        } else {
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(config.font_size))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(config.active_color & 0x00ff_ffff))
                .child("暂无同步歌词")
                .into_any_element()
        };

        // Both animated and steady states share exactly the same full-size
        // layout box. An intrinsic-height incoming wrapper previously
        // re-centered the lyrics as soon as the 260ms animation finished,
        // producing a visible vertical snap (most noticeable on short lines).
        let mut lyric_viewport = div()
            .relative()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_hidden();
        let incoming = div()
            .absolute()
            .inset_0()
            .flex()
            .min_w(px(0.0))
            .child(lyrics);

        if let Some(previous) = self.previous_display.as_ref()
            && line_transition_active
        {
            let travel = (config.font_size * 0.30).clamp(7.0, 17.0);
            let epoch = self.line_transition_epoch;

            // One retained translation+opacity animation, rather than
            // nested translate + scale timelines that fight the active
            // per-word karaoke highlight and change the text's raster bounds.
            let incoming = incoming
                .with_animation(
                    ElementId::NamedInteger(
                        SharedString::new_static("desktop-lyrics-line-in"),
                        epoch,
                    ),
                    Animation::new(LYRIC_LINE_TRANSITION_DURATION)
                        .with_easing(desktop_smootherstep)
                        .with_property(AnimationProperty::translation_opacity(
                            point(px(0.0), px(travel)),
                            point(px(0.0), px(0.0)),
                            0.74,
                            1.0,
                        )),
                    |element, _| element,
                )
                .into_any_element();

            let mut previous_complete = previous.clone();
            previous_complete.position_ms = u64::MAX;
            let outgoing = div()
                .absolute()
                .inset_0()
                .flex()
                // Preserve the same current/next/translation geometry while
                // fading the previous line. A current-only outgoing layer
                // was vertically centered differently from a two-line stack.
                .child(desktop_lyrics_stack(
                    &previous_complete,
                    &config,
                    false,
                    self.word_animation_epoch,
                    lyric_width,
                ))
                .with_animation(
                    ElementId::NamedInteger(
                        SharedString::new_static("desktop-lyrics-line-out"),
                        epoch,
                    ),
                    Animation::new(LYRIC_LINE_TRANSITION_DURATION)
                        .with_easing(desktop_smootherstep)
                        .with_property(AnimationProperty::translation_opacity(
                            point(px(0.0), px(0.0)),
                            point(px(0.0), px(-travel)),
                            1.0,
                            0.0,
                        )),
                    |element, _| element,
                )
                .into_any_element();

            lyric_viewport = lyric_viewport.child(incoming).child(outgoing);
        } else {
            lyric_viewport = lyric_viewport.child(incoming);
        }
        let lyrics = lyric_viewport.into_any_element();

        // Do NOT tag the entire popup as native HTCAPTION/Drag on Windows.
        // The non-activating tool window must route client mouse events to its
        // close/settings/lock buttons before starting a move gesture.
        let mut root = div()
            .id("desktop-lyrics-root")
            .size_full()
            .relative()
            .overflow_hidden()
            .window_control_area(WindowControlArea::Client);

        // Click-to-reveal, drag-to-move. A press only records its origin; a
        // release without movement toggles the controls, while movement past a
        // small threshold starts the native move. Starting a move on every
        // click made the popup jump under the pointer and the old hover
        // auto-hide then removed the controls as soon as the window shifted.
        let locked = config.locked;
        let gesture = div()
            .absolute()
            .inset_0()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    this.press_origin = Some(event.position);
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, window, cx| {
                    if !event.dragging() {
                        return;
                    }
                    let Some(origin) = this.press_origin else {
                        return;
                    };
                    if !desktop_lyrics_drag_started(origin, event.position) {
                        return;
                    }
                    this.press_origin = None;
                    if !locked {
                        this.drag_moved = true;
                        window.start_window_move();
                        // Position-only moves never emit a content-bounds
                        // change, and start_window_move can return before the
                        // OS modal loop finishes. Sample a few settled frames;
                        // the final tick persists the release position.
                        let now = Instant::now();
                        for delay_ms in [80_u64, 240, 600, 1200, 2400] {
                            window
                                .request_invalidation_at(now + Duration::from_millis(delay_ms), cx);
                        }
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _event: &gpui::MouseUpEvent, window, cx| {
                    let clicked = this.press_origin.take().is_some();
                    if this.drag_moved {
                        this.drag_moved = false;
                        this.persist_bounds_if_changed(window, cx);
                    }
                    if !clicked {
                        return;
                    }
                    if this.settings_open {
                        this.settings_open = false;
                        this.toolbar_revealed = false;
                    } else {
                        this.toolbar_revealed = !this.toolbar_revealed;
                    }
                    cx.notify();
                }),
            );

        if background_opacity > 0.001 {
            // The host clips renderer-extension draws with the popup's content mask, and the WGSL
            // shader rejects bounds that do not match this configured popup. A stale DComp/Snap
            // frame therefore cannot expand the glass over the desktop, so the same liquid-glass
            // material runs on Windows and other backends.
            let logical_width = if cfg!(windows) {
                config.width.clamp(420.0, 1_600.0)
            } else {
                f32::from(window.bounds().size.width)
            };
            let logical_height = if cfg!(windows) {
                config.height.clamp(92.0, 520.0)
            } else {
                f32::from(window.bounds().size.height)
            };
            // The standalone transparent window has no sampleable desktop
            // texture. Run the explicit optical-decoration mode: the OS
            // compositor supplies the real desktop through the window and the
            // material adds only light (Fresnel/specular). Never claim this
            // path refracts external pixels.
            root = root.child(liquid_glass_view(
                self.optical_glass_effect_id,
                &LiquidGlassStyle {
                    shape: LiquidGlassShape::RoundedRectangle,
                    corner_radius: LIQUID_GLASS_CORNER_RADIUS,
                    opacity: background_opacity,
                    thickness: LIQUID_GLASS_THICKNESS,
                    bevel_width: LIQUID_GLASS_BEVEL_WIDTH,
                    ior: LIQUID_GLASS_IOR,
                    refraction: LIQUID_GLASS_REFRACTION,
                    dispersion: 0.0,
                    fresnel: LIQUID_GLASS_FRESNEL,
                    specular: LIQUID_GLASS_SPECULAR,
                    roughness: LIQUID_GLASS_ROUGHNESS,
                    f0_scale: 1.0,
                    reflection: 1.80,
                    blur_px: 0.0,
                    tint: [1.0, 1.0, 1.0],
                    transmission: 0.0,
                    droplet_blend: 9.0,
                    interaction: 0.0,
                    host_blur_px: 18.0,
                },
                (logical_width, logical_height),
                window.scale_factor(),
                &[],
                desktop_window_backdrop(false),
                false,
            ));
        }

        root = root.child(
            div()
                .absolute()
                .inset_0()
                .px(px(24.0))
                .py(px(12.0))
                .flex()
                .child(lyrics),
        );

        // Transparent gesture layer above the text so a click anywhere in the
        // glass reveals the controls even when the deepest hit target is a lyric glyph.
        root = root.child(gesture);

        {
            let lock_parent = self.parent.clone();
            let translation_parent = self.parent.clone();
            let close_parent = self.parent.clone();
            let settings_view = cx.weak_entity();
            let toolbar = div()
                .id("desktop-lyrics-toolbar")
                .absolute()
                .top(px(7.0))
                .right(px(8.0))
                .flex()
                .items_center()
                .gap(px(5.0))
                .occlude()
                .window_control_area(WindowControlArea::Client)
                .child(toolbar_button(
                    "desktop-lyrics-lock",
                    if config.locked { "解" } else { "锁" },
                    move |_, _window, cx| {
                        let _ = lock_parent.update(cx, |app, app_cx| {
                            app.toggle_desktop_lyrics_lock(app_cx);
                        });
                    },
                ))
                .child(toolbar_button(
                    "desktop-lyrics-translation",
                    "译",
                    move |_, _window, cx| {
                        let _ = translation_parent.update(cx, |app, app_cx| {
                            app.toggle_desktop_lyrics_translation(app_cx);
                        });
                    },
                ))
                .child(toolbar_button(
                    "desktop-lyrics-settings",
                    "⋯",
                    move |_, _window, cx| {
                        let _ = settings_view.update(cx, |view, view_cx| {
                            view.settings_open = !view.settings_open;
                            view_cx.notify();
                        });
                    },
                ))
                .child(toolbar_button(
                    "desktop-lyrics-close",
                    "×",
                    move |_, _window, cx| {
                        // The owner serializes hide -> native close -> optional reopen. Do not call
                        // remove_window a second time here or clear the tracked handle prematurely.
                        // Hide immediately so the click always has visible feedback even if the
                        // owner performs its native destroy on the next effect turn.
                        _window.hide_window();
                        let closed = close_parent
                            .update(cx, |app, app_cx| {
                                app.desktop_lyrics_window_closed(app_cx);
                            })
                            .is_ok();
                        if !closed {
                            // The owner was already destroyed (or is closing).
                            // Do not leave an orphan topmost popup on the desktop.
                            _window.remove_window();
                        }
                    },
                ));
            // Mount controls only while explicitly revealed. The old always-
            // mounted opacity layer kept invisible hitboxes alive, so merely
            // crossing the top-right corner could reveal the toolbar. Visibility
            // is now click-driven and stable, so mount/unmount cannot loop.
            if toolbar_visible {
                root = root.child(toolbar);
            }
        }

        if self.settings_open {
            root = root.child(settings_panel(&self.parent, &config));
        }

        root.into_any_element()
    }
}

const DESKTOP_LYRICS_DRAG_THRESHOLD: f32 = 4.0;

#[inline]
fn desktop_lyrics_drag_started(
    origin: gpui::Point<gpui::Pixels>,
    current: gpui::Point<gpui::Pixels>,
) -> bool {
    let dx = f32::from(current.x - origin.x).abs();
    let dy = f32::from(current.y - origin.y).abs();
    dx.max(dy) > DESKTOP_LYRICS_DRAG_THRESHOLD
}

#[cfg(windows)]
#[inline]
fn desktop_popup_size_mismatch(actual: (f32, f32), expected: (f32, f32)) -> bool {
    (actual.0 - expected.0).abs() > 8.0 || (actual.1 - expected.1).abs() > 8.0
}

/// Word timing changes must not restart the whole line transition.
#[inline]
fn desktop_lyrics_display_key(display: Option<&LyricsDisplay>) -> Option<(TrackId, usize)> {
    display.map(|display| (display.track_id, display.line_index))
}

fn desktop_lyrics_stack(
    display: &LyricsDisplay,
    config: &crate::settings::DesktopLyricsConfig,
    playing: bool,
    animation_epoch: u64,
    available_width: f32,
) -> gpui::AnyElement {
    let mut lyrics = desktop_stack_shell(config).child(desktop_current_group(
        display,
        config,
        playing,
        animation_epoch,
        available_width,
    ));

    if config.two_line
        && let Some(next) = display.next.as_ref().filter(|text| !text.trim().is_empty())
    {
        lyrics = lyrics.child(aligned_line(
            next.clone(),
            config.alignment,
            (config.font_size * 0.66).max(15.0),
            config.inactive_color,
            gpui::FontWeight::MEDIUM,
            0.70,
        ));
    }
    if config.two_line
        && config.show_translation
        && let Some(next_translation) = display
            .next_translation
            .as_ref()
            .filter(|text| !text.trim().is_empty())
    {
        lyrics = lyrics.child(aligned_line(
            next_translation.clone(),
            config.alignment,
            (config.font_size * 0.44).max(12.0),
            config.translation_color,
            gpui::FontWeight::NORMAL,
            0.58,
        ));
    }

    lyrics.into_any_element()
}

fn desktop_stack_shell(config: &crate::settings::DesktopLyricsConfig) -> gpui::Div {
    let lyrics = div()
        .w_full()
        .min_w(px(0.0))
        .flex_1()
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(3.0));
    match config.alignment {
        DesktopLyricsAlignment::Left => lyrics.items_start(),
        DesktopLyricsAlignment::Center => lyrics.items_center(),
        DesktopLyricsAlignment::Right => lyrics.items_end(),
    }
}

fn desktop_current_group(
    display: &LyricsDisplay,
    config: &crate::settings::DesktopLyricsConfig,
    playing: bool,
    animation_epoch: u64,
    available_width: f32,
) -> gpui::AnyElement {
    let mut group = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(animated_current_line(
            display,
            config.alignment,
            config.font_size,
            config.active_color,
            playing,
            animation_epoch,
            available_width,
        ));

    if config.show_translation
        && let Some(translation) = display
            .translation
            .as_ref()
            .filter(|text| !text.trim().is_empty())
    {
        group = group.child(aligned_line(
            translation.clone(),
            config.alignment,
            (config.font_size * 0.52).max(13.0),
            config.translation_color,
            gpui::FontWeight::MEDIUM,
            0.90,
        ));
    }

    group.into_any_element()
}

fn animated_current_line(
    display: &LyricsDisplay,
    alignment: DesktopLyricsAlignment,
    font_size: f32,
    color: u32,
    playing: bool,
    animation_epoch: u64,
    available_width: f32,
) -> gpui::AnyElement {
    let font_size = fit_desktop_lyric_font(&display.current, font_size, available_width);
    if display.current_words.is_empty()
        || !words_cover_primary_text(&display.current, &display.current_words)
    {
        return aligned_line(
            display.current.clone(),
            alignment,
            font_size,
            color,
            gpui::FontWeight::SEMIBOLD,
            1.0,
        );
    }

    let current_word = display
        .current_words
        .partition_point(|word| word.timestamp_ms <= display.position_ms)
        .checked_sub(1);
    let mut content = div()
        .max_w(px(available_width))
        .min_w(px(0.0))
        .flex()
        .items_center()
        .overflow_hidden()
        .text_size(px(font_size))
        .font_weight(gpui::FontWeight::SEMIBOLD);

    for (index, word) in display.current_words.iter().enumerate() {
        content = content.child(desktop_karaoke_word(
            &display.current_words,
            word,
            index,
            current_word,
            display.position_ms,
            color,
            playing,
            animation_epoch,
            desktop_word_animation_id(
                display.track_id,
                display.line_index,
                index,
                word.timestamp_ms,
            ),
        ));
    }

    let row = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .items_center()
        .child(content);
    match alignment {
        DesktopLyricsAlignment::Left => row.justify_start(),
        DesktopLyricsAlignment::Center => row.justify_center(),
        DesktopLyricsAlignment::Right => row.justify_end(),
    }
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn desktop_karaoke_word(
    words: &[LyricWord],
    word: &LyricWord,
    index: usize,
    current_word: Option<usize>,
    position_ms: u64,
    color: u32,
    playing: bool,
    animation_epoch: u64,
    animation_id: u64,
) -> gpui::AnyElement {
    const DIM_ALPHA: f32 = 0.34;
    let color = color & 0x00ff_ffff;

    let Some(current_word) = current_word else {
        return div()
            .flex_none()
            .whitespace_nowrap()
            .opacity(DIM_ALPHA)
            .text_color(rgb(color))
            .child(word.text.clone())
            .into_any_element();
    };
    if index < current_word {
        return div()
            .flex_none()
            .whitespace_nowrap()
            .text_color(rgb(color))
            .child(word.text.clone())
            .into_any_element();
    }
    if index > current_word {
        return div()
            .flex_none()
            .whitespace_nowrap()
            .opacity(DIM_ALPHA)
            .text_color(rgb(color))
            .child(word.text.clone())
            .into_any_element();
    }

    let duration_ms = authored_or_inferred_word_duration(words, index);
    let progress = word_reveal_progress(word, duration_ms, position_ms);
    let base = div()
        .flex_none()
        .whitespace_nowrap()
        .opacity(DIM_ALPHA)
        .text_color(rgb(color))
        .child(word.text.clone());
    let overlay = div()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .w_full()
        .h_full()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_color(rgb(color))
        .child(word.text.clone());

    let overlay = if progress < 1.0 {
        let end_ms = duration_ms
            .map(|duration| word.timestamp_ms.saturating_add(duration))
            .unwrap_or(position_ms);
        let active = desktop_word_reveal_running(playing, position_ms, word.timestamp_ms, end_ms);
        // A paused/scrubbing lyric must not keep advancing a GPU reveal. Zero
        // duration paints exactly the requested fraction without a hidden timer.
        let remaining = if active {
            Duration::from_millis(end_ms.saturating_sub(position_ms).max(1))
        } else {
            Duration::ZERO
        };
        let target = if active { 1.0 } else { progress };
        overlay
            .with_animation(
                ElementId::NamedInteger(
                    SharedString::new_static("desktop-lyrics-word-reveal"),
                    animation_id.wrapping_add(animation_epoch.rotate_left(29)),
                ),
                Animation::new(remaining).with_property(AnimationProperty::horizontal_reveal(
                    HorizontalRevealEdge::Left,
                    progress,
                    target,
                )),
                |element, _| element,
            )
            .into_any_element()
    } else {
        overlay.into_any_element()
    };

    div()
        .relative()
        .flex_none()
        .whitespace_nowrap()
        .child(base)
        .child(overlay)
        .into_any_element()
}

fn authored_or_inferred_word_duration(words: &[LyricWord], index: usize) -> Option<u64> {
    let word = words.get(index)?;
    word.duration_ms
        .filter(|duration| *duration > 0)
        .or_else(|| {
            words.get(index + 1).and_then(|next| {
                let duration = next.timestamp_ms.saturating_sub(word.timestamp_ms);
                (duration > 0).then_some(duration)
            })
        })
}

#[inline]
fn desktop_word_reveal_running(
    playing: bool,
    position_ms: u64,
    word_start_ms: u64,
    word_end_ms: u64,
) -> bool {
    playing && position_ms >= word_start_ms && position_ms < word_end_ms
}

fn word_reveal_progress(word: &LyricWord, duration_ms: Option<u64>, position_ms: u64) -> f32 {
    let Some(duration_ms) = duration_ms.filter(|duration| *duration > 0) else {
        return if position_ms >= word.timestamp_ms {
            1.0
        } else {
            0.0
        };
    };
    let elapsed = position_ms
        .saturating_sub(word.timestamp_ms)
        .min(duration_ms);
    (elapsed as f32 / duration_ms as f32).clamp(0.0, 1.0)
}

fn words_cover_primary_text(text: &str, words: &[LyricWord]) -> bool {
    if words.is_empty() || text.is_empty() {
        return false;
    }
    let mut remaining = text;
    for word in words {
        let Some(rest) = remaining.strip_prefix(word.text.as_str()) else {
            return false;
        };
        remaining = rest;
    }
    remaining.is_empty()
}

#[inline]
fn desktop_word_animation_id(
    track_id: TrackId,
    line_index: usize,
    word_index: usize,
    timestamp_ms: u64,
) -> u64 {
    (track_id as u64)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add((line_index as u64).rotate_left(17))
        .wrapping_add((word_index as u64).rotate_left(33))
        .wrapping_add(timestamp_ms.rotate_left(7))
}

#[inline]
fn desktop_smootherstep(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Approximate static text fitting for a narrow desktop widget. This changes
/// font size only at lyric boundaries, not per frame or karaoke word progress.
fn fit_desktop_lyric_font(text: &str, preferred_px: f32, available_width: f32) -> f32 {
    let advance_em: f32 = text
        .chars()
        .map(|ch| {
            if ch.is_whitespace() {
                0.32
            } else if ch.is_ascii() {
                if "ilI1.,'!:;".contains(ch) {
                    0.30
                } else {
                    0.57
                }
            } else {
                1.0
            }
        })
        .sum();
    let needed = (advance_em * preferred_px).max(1.0);
    let max_width = (available_width * 0.94).max(1.0);
    (preferred_px * (max_width / needed).min(1.0)).clamp(16.0, preferred_px.max(16.0))
}

fn aligned_line(
    text: String,
    alignment: DesktopLyricsAlignment,
    font_size: f32,
    color: u32,
    weight: gpui::FontWeight,
    opacity: f32,
) -> gpui::AnyElement {
    let content = div()
        .max_w(px(1_420.0))
        .min_w(px(0.0))
        .text_size(px(font_size))
        .font_weight(weight)
        .text_color(rgb(color & 0x00ff_ffff))
        .truncate()
        .child(text);

    let row = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .items_center()
        .opacity(opacity)
        .child(content);
    match alignment {
        DesktopLyricsAlignment::Left => row.justify_start(),
        DesktopLyricsAlignment::Center => row.justify_center(),
        DesktopLyricsAlignment::Right => row.justify_end(),
    }
    .into_any_element()
}

fn toolbar_button(
    id: &'static str,
    label: &'static str,
    handler: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .occlude()
        .window_control_area(WindowControlArea::Client)
        .min_w(px(28.0))
        .h(px(24.0))
        .px(px(7.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .bg(hsla(0.0, 0.0, 1.0, 0.58))
        .border_1()
        .border_color(hsla(0.0, 0.0, 1.0, 0.36))
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(0x24242a))
        .hover(|style| style.bg(hsla(0.0, 0.0, 1.0, 0.84)))
        .on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            handler(event, window, cx);
        })
        .child(label)
}

fn settings_panel(
    parent: &WeakEntity<MusicApp>,
    config: &crate::settings::DesktopLyricsConfig,
) -> impl IntoElement {
    let topmost_parent = parent.clone();
    let two_line_parent = parent.clone();
    let translation_parent = parent.clone();
    let alignment_parent = parent.clone();
    let background_parent = parent.clone();
    let alignment_label = match config.alignment {
        DesktopLyricsAlignment::Left => "左",
        DesktopLyricsAlignment::Center => "中",
        DesktopLyricsAlignment::Right => "右",
    };

    div()
        .absolute()
        .top(px(35.0))
        .right(px(8.0))
        .w(px(322.0))
        .p(px(6.0))
        .rounded(px(RADIUS_LG))
        .occlude()
        .window_control_area(WindowControlArea::Client)
        .bg(hsla(0.0, 0.0, 1.0, 0.88))
        .border_1()
        .border_color(hsla(0.0, 0.0, 0.0, 0.08))
        .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_md())
        .flex()
        .flex_wrap()
        .gap(px(4.0))
        .on_mouse_down(
            gpui::MouseButton::Left,
            |_: &gpui::MouseDownEvent, _, cx| cx.stop_propagation(),
        )
        .child(settings_row(
            "desktop-lyrics-menu-topmost",
            "总在最前",
            if config.always_on_top { "✓" } else { "" },
            move |_, _window, cx| {
                let _ = topmost_parent.update(cx, |app, app_cx| {
                    app.toggle_desktop_lyrics_topmost(app_cx);
                });
            },
        ))
        .child(settings_row(
            "desktop-lyrics-menu-two-line",
            "切换双行模式",
            if config.two_line { "✓" } else { "" },
            move |_, _window, cx| {
                let _ = two_line_parent.update(cx, |app, app_cx| {
                    app.toggle_desktop_lyrics_two_line(app_cx);
                });
            },
        ))
        .child(settings_row(
            "desktop-lyrics-menu-translation",
            "外文歌词显示",
            if config.show_translation { "✓" } else { "" },
            move |_, _window, cx| {
                let _ = translation_parent.update(cx, |app, app_cx| {
                    app.toggle_desktop_lyrics_translation(app_cx);
                });
            },
        ))
        .child(settings_row(
            "desktop-lyrics-menu-alignment",
            "对齐方式",
            alignment_label,
            move |_, _window, cx| {
                let _ = alignment_parent.update(cx, |app, app_cx| {
                    let next = match app.config.desktop_lyrics.alignment {
                        DesktopLyricsAlignment::Left => DesktopLyricsAlignment::Center,
                        DesktopLyricsAlignment::Center => DesktopLyricsAlignment::Right,
                        DesktopLyricsAlignment::Right => DesktopLyricsAlignment::Left,
                    };
                    app.set_desktop_lyrics_alignment(next, app_cx);
                });
            },
        ))
        .child(settings_row(
            "desktop-lyrics-menu-background",
            "显示透明背景",
            if config.background_opacity > 0.01 {
                "✓"
            } else {
                ""
            },
            move |_, _window, cx| {
                let _ = background_parent.update(cx, |app, app_cx| {
                    app.toggle_desktop_lyrics_background(app_cx);
                });
            },
        ))
}

fn settings_row(
    id: &'static str,
    label: &'static str,
    value: &'static str,
    handler: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(98.0))
        .h(px(20.0))
        .px(px(7.0))
        .rounded(px(RADIUS_MD))
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .window_control_area(WindowControlArea::Client)
        .text_xs()
        .text_color(rgb(0x2a2a30))
        .hover(|style| style.bg(hsla(0.0, 0.0, 0.0, 0.06)))
        .on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            handler(event, window, cx);
        })
        .child(label)
        .child(
            div()
                .min_w(px(18.0))
                .text_right()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(0x1b1b20))
                .child(value),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(timestamp_ms: u64, duration_ms: Option<u64>, text: &str) -> LyricWord {
        LyricWord {
            timestamp_ms,
            duration_ms,
            text: text.to_owned(),
        }
    }

    #[cfg(windows)]
    #[test]
    fn native_snap_geometry_cannot_be_persisted_as_lyric_popup_size() {
        assert!(desktop_popup_size_mismatch((1114.0, 640.0), (760.0, 148.0)));
        assert!(!desktop_popup_size_mismatch((763.0, 151.0), (760.0, 148.0)));
    }

    #[test]
    fn desktop_karaoke_reveal_stops_without_audio_playback() {
        assert!(desktop_word_reveal_running(true, 1_100, 1_000, 1_500));
        assert!(!desktop_word_reveal_running(false, 1_100, 1_000, 1_500));
        assert!(!desktop_word_reveal_running(true, 900, 1_000, 1_500));
        assert!(!desktop_word_reveal_running(true, 1_500, 1_000, 1_500));
    }

    #[test]
    fn desktop_long_english_line_fits_without_window_resizing() {
        let base = 58.0;
        let width = 712.0;
        let fitted = fit_desktop_lyric_font("I couldn't lie couldn't lie couldn't", base, width);
        assert!(fitted < base);
        assert!(fitted >= 16.0);
        assert_eq!(fit_desktop_lyric_font("Hi", base, width), base);
    }

    #[test]
    fn desktop_line_transition_key_ignores_word_position() {
        let mut line = LyricsDisplay {
            track_id: 7,
            line_index: 3,
            position_ms: 1_000,
            current: "line A".into(),
            current_words: Arc::from(Vec::<LyricWord>::new()),
            translation: Some("译文".into()),
            next: Some("line B".into()),
            next_translation: None,
        };
        let initial_key = desktop_lyrics_display_key(Some(&line));
        line.position_ms = 2_500;
        assert_eq!(desktop_lyrics_display_key(Some(&line)), initial_key);
        line.line_index += 1;
        assert_ne!(desktop_lyrics_display_key(Some(&line)), initial_key);
        assert_eq!(desktop_lyrics_display_key(None), None);
    }

    #[test]
    fn desktop_line_transition_easing_keeps_endpoints_and_no_overshoot() {
        assert_eq!(desktop_smootherstep(0.0), 0.0);
        assert_eq!(desktop_smootherstep(1.0), 1.0);
        for step in 0..=100 {
            let t = step as f32 / 100.0;
            let opacity = desktop_smootherstep(t);
            assert!((0.0..=1.0).contains(&opacity));
        }
    }

    #[test]
    fn desktop_karaoke_requires_exact_authored_text_coverage() {
        let words = [
            word(1_000, Some(300), "Hello "),
            word(1_300, Some(400), "world"),
        ];
        assert!(words_cover_primary_text("Hello world", &words));
        assert!(!words_cover_primary_text("Hello, world", &words));
        assert!(!words_cover_primary_text("Hello world!", &words));
    }

    #[test]
    fn desktop_karaoke_infers_enhanced_lrc_duration_from_next_word() {
        let words = [word(1_000, None, "A"), word(1_450, None, "B")];
        assert_eq!(authored_or_inferred_word_duration(&words, 0), Some(450));
        assert_eq!(authored_or_inferred_word_duration(&words, 1), None);
    }

    #[test]
    fn desktop_karaoke_progress_is_continuous_for_authored_duration() {
        let word = word(2_000, Some(400), "AB");
        assert_eq!(word_reveal_progress(&word, Some(400), 1_999), 0.0);
        assert_eq!(word_reveal_progress(&word, Some(400), 2_000), 0.0);
        assert!((word_reveal_progress(&word, Some(400), 2_200) - 0.5).abs() < 0.001);
        assert_eq!(word_reveal_progress(&word, Some(400), 2_400), 1.0);
    }
    #[test]
    fn desktop_lyrics_click_and_drag_are_separated_by_a_small_threshold() {
        let origin = point(px(100.0), px(100.0));
        assert!(!desktop_lyrics_drag_started(
            origin,
            point(px(103.0), px(102.0))
        ));
        assert!(desktop_lyrics_drag_started(
            origin,
            point(px(106.0), px(100.0))
        ));
        assert!(desktop_lyrics_drag_started(
            origin,
            point(px(100.0), px(105.0))
        ));
    }
}
