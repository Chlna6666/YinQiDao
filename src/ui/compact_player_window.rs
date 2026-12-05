use anyhow::Result;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Entity, FocusHandle, Global, IntoElement,
    ObjectFit, Render, SharedString, Subscription, WeakEntity, Window, WindowBounds,
    WindowControlArea, WindowHandle, WindowOptions, div, img, prelude::*, px, size,
};
use lucide_gpui::icon;

use super::{
    app_ui_events, image_cache,
    player_stage::{PlaybackProgress, PlaybackTime},
    shell::{MusicApp, app_listener},
    theme,
};
use crate::{audio::AudioEngine, model::PlaybackState};
use std::sync::Arc;

#[derive(Default)]
struct CompactWindow(Option<WindowHandle<CompactPlayer>>);
impl Global for CompactWindow {}

pub(crate) fn open(
    main: &mut Window,
    engine: Option<Arc<AudioEngine>>,
    cx: &mut Context<MusicApp>,
) -> Result<()> {
    if let Some(existing) = cx.try_global::<CompactWindow>().and_then(|state| state.0) {
        if existing
            .update(cx, |_, window, _| {
                window.show_window();
                window.activate_window();
            })
            .is_ok()
        {
            park_main(main);
            return Ok(());
        }
    }
    let main_handle = main.window_handle();
    let bounds = Bounds::centered(None, size(px(432.0), px(132.0)), cx);
    let parent = cx.entity();
    let events = app_ui_events::bridge(cx);
    let child = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(432.0), px(132.0))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(crate::i18n::text("compact-title", "音栖岛小窗口").into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_background: gpui::WindowBackgroundAppearance::Opaque,
            window_corner_preference: gpui::WindowCornerPreference::Rounded,
            is_resizable: false,
            ..Default::default()
        },
        move |window, cx| {
            window.on_window_should_close(cx, move |_, cx| {
                restore_main(main_handle, cx);
                true
            });
            create_player(parent, engine, events, main_handle, window, cx)
        },
    )?;
    cx.set_global(CompactWindow(Some(child)));
    park_main(main);
    let _ = child.update(cx, |_, window, _| window.activate_window());
    Ok(())
}

fn create_player(
    parent: Entity<MusicApp>,
    engine: Option<Arc<AudioEngine>>,
    events: Entity<app_ui_events::AppUiEventBridge>,
    main_handle: AnyWindowHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<CompactPlayer> {
    cx.new(|cx| {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let weak = parent.downgrade();
        // Compact opening may originate while MusicApp is being updated.
        let progress = cx.new(|cx| {
            PlaybackProgress::new(weak.clone(), engine.clone(), events.clone(), cx).for_compact()
        });
        let time = cx.new(|cx| PlaybackTime::new(weak, engine, events.clone(), cx));
        let state = cx.observe(&parent, |this: &mut CompactPlayer, parent, cx| {
            let app = parent.read(cx);
            let engine = app.engine.clone();
            let state = app.snapshot.state;
            this.progress.update(cx, |rail, cx| {
                rail.sync(engine.clone(), state, true, false, cx)
            });
            this.time.update(cx, |clock, cx| clock.sync(engine, cx));
            cx.notify();
        });
        let playback = cx.subscribe(&events, |_, _, event, cx| {
            if matches!(event, app_ui_events::AppUiEvent::PlaybackStateChanged(_)) {
                cx.notify();
            }
        });
        CompactPlayer {
            parent: parent.downgrade(),
            main: main_handle,
            focus,
            progress,
            time,
            _state: state,
            _playback: playback,
        }
    })
}

#[cfg(windows)]
pub(crate) fn dismiss_for_main(cx: &mut App) {
    if let Some(window) = cx.try_global::<CompactWindow>().and_then(|state| state.0) {
        cx.set_global(CompactWindow::default());
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
}

fn park_main(main: &Window) {
    // A minimized Win32 top-level window is still represented in Explorer's
    // taskbar group. Hide it without destroying its route, layout or playback.
    #[cfg(windows)]
    main.hide_window();
    // Some platform backends do not implement hiding. Preserve their working
    // minimize / restore path rather than leaving both windows in the foreground.
    #[cfg(not(windows))]
    main.minimize_window();
}

fn restore_main(main: AnyWindowHandle, cx: &mut App) {
    cx.set_global(CompactWindow::default());
    let _ = main.update(cx, |_, window, _| {
        if window.is_minimized() {
            window.restore_window();
        }
        window.show_window();
        window.activate_window();
    });
}

struct CompactPlayer {
    parent: WeakEntity<MusicApp>,
    main: AnyWindowHandle,
    focus: FocusHandle,
    progress: Entity<PlaybackProgress>,
    time: Entity<PlaybackTime>,
    _state: Subscription,
    _playback: Subscription,
}

impl Render for CompactPlayer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let app = self.parent.upgrade();
        let state = app.as_ref().map(|app| app.read(cx));
        let track = state.and_then(|app| app.snapshot.current_track.as_ref());
        let label =
            |key, fallback: &'static str| -> SharedString { crate::i18n::label(cx, key, fallback) };
        let title = track.map_or_else(
            || label("tray-idle", "等待播放"),
            |track| track.title.clone().into(),
        );
        let artist = track
            .map(|track| track.artist.trim())
            .filter(|artist| !artist.is_empty())
            .map_or_else(
                || {
                    if track.is_some() {
                        label("tray-unknown-artist", "未知艺术家")
                    } else {
                        label("app-name", "音栖岛")
                    }
                },
                |artist| artist.to_owned().into(),
            );
        let prev_label = label("tray-previous", "上一首");
        let next_label = label("tray-next", "下一首");
        let play_label = label("tray-play", "播放 (空格)");
        let pause_label = label("tray-pause", "暂停 (空格)");
        let open_label = label("compact-return", "返回主窗口（Esc）");
        let playing = state.is_some_and(|app| app.snapshot.state == PlaybackState::Playing);
        let can_play = state.is_some_and(|app| track.is_some() || !app.tracks.is_empty());
        let art = track.and_then(|track| state.and_then(|app| app.artwork_display_bytes(track.id)));
        let parent = &self.parent;
        let main = self.main;
        let keyboard_parent = parent.clone();
        let transport =
            |id,
             icon_path,
             label,
             enabled,
             primary,
             action: fn(&mut MusicApp, &mut Context<MusicApp>)| {
                button(
                    id,
                    icon_path,
                    label,
                    enabled,
                    primary,
                    app_listener(parent, move |app, _, _, cx| action(app, cx)),
                )
            };

        div()
            .id("compact-player")
            .track_focus(&self.focus)
            .size_full()
            .bg(theme::bg_canvas())
            .flex()
            .flex_col()
            .justify_center()
            .gap_3()
            .px_4()
            .on_key_down(move |event, window, cx| {
                if event.keystroke.modifiers.alt
                    || event.keystroke.modifiers.control
                    || event.keystroke.modifiers.platform
                {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        restore_main(main, cx);
                        window.remove_window();
                    }
                    "space" | "left" | "right" => {
                        cx.stop_propagation();
                        let key = event.keystroke.key.as_str();
                        let _ = keyboard_parent.update(cx, |app, cx| match key {
                            "space" if can_play => app.toggle_play(cx),
                            "left" if app.snapshot.duration_ms > 0 => app.seek_relative(-5_000, cx),
                            "right" if app.snapshot.duration_ms > 0 => app.seek_relative(5_000, cx),
                            _ => {}
                        });
                    }
                    _ => {}
                }
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .id("compact-drag")
                            .window_control_area(WindowControlArea::Drag)
                            .h(px(60.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap_3()
                            .on_mouse_down(gpui::MouseButton::Left, move |_, window, _| {
                                if !cfg!(windows) {
                                    window.start_window_move();
                                }
                            })
                            .child(
                                div()
                                    .size(px(60.0))
                                    .flex_none()
                                    .rounded_lg()
                                    .overflow_hidden()
                                    .bg(theme::bg_hover())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(if let Some(bytes) = art {
                                        img(image_cache::encoded_png(bytes))
                                            .render_to_bounds()
                                            .size_full()
                                            .object_fit(ObjectFit::Cover)
                                            .into_any_element()
                                    } else {
                                        theme::themed_icon(
                                            icon!(disc_3),
                                            24.0,
                                            theme::text_secondary().into(),
                                        )
                                        .into_any_element()
                                    }),
                            )
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme::text_primary())
                                            .truncate()
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme::text_secondary())
                                            .truncate()
                                            .child(artist),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_none()
                            .child(transport(
                                "compact-prev",
                                icon!(skip_back),
                                prev_label,
                                state.is_some_and(MusicApp::can_previous),
                                false,
                                MusicApp::previous,
                            ))
                            .child(transport(
                                "compact-play",
                                if playing { icon!(pause) } else { icon!(play) },
                                if playing { pause_label } else { play_label },
                                can_play,
                                true,
                                MusicApp::toggle_play,
                            ))
                            .child(transport(
                                "compact-next",
                                icon!(skip_forward),
                                next_label,
                                state.is_some_and(MusicApp::can_next),
                                false,
                                MusicApp::next,
                            ))
                            .child(div().w(px(1.0)).h(px(20.0)).bg(theme::border_hairline()))
                            .child(button(
                                "compact-return",
                                icon!(maximize_2),
                                open_label,
                                true,
                                false,
                                move |_, window, cx| {
                                    restore_main(main, cx);
                                    window.remove_window();
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .id("compact-timeline")
                    .w_full()
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .gap_3()
                    .window_control_area(WindowControlArea::Client)
                    .child(
                        div()
                            .h_full()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.progress.clone()),
                    )
                    .child(
                        div()
                            .h_full()
                            .w(px(84.0))
                            .flex_none()
                            .child(self.time.clone()),
                    ),
            )
    }
}

fn button(
    id: &'static str,
    icon_path: &'static str,
    label: SharedString,
    enabled: bool,
    primary: bool,
    action: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    div()
        .id(id)
        .size(px(if primary { 40.0 } else { 32.0 }))
        .flex_none()
        .rounded_full()
        .window_control_area(WindowControlArea::Client)
        .flex()
        .items_center()
        .justify_center()
        .when(primary, |style| style.bg(theme::text_primary()))
        .when(!enabled, |style| style.opacity(0.35))
        .when(enabled, |style| {
            style
                .cursor_pointer()
                .hover(|style| {
                    if primary {
                        style.opacity(0.86)
                    } else {
                        style.bg(theme::bg_hover())
                    }
                })
                .transition(theme::press_transition())
                .active(|style| style.scale(theme::PRESS_STANDARD))
                .tooltip(super::components::tooltip::tooltip(label))
                .on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    action(event, window, cx);
                })
        })
        .child(theme::themed_icon(
            icon_path,
            if primary { 18.0 } else { 16.0 },
            if primary {
                theme::TEXT_WHITE.into()
            } else {
                theme::text_primary().into()
            },
        ))
        .into_any_element()
}
