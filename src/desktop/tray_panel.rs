//! Windows tray context UI; playback and window actions are owned by MusicApp.
mod window_style;

use anyhow::Result;
use egpui::desktop::tray::Anchor;
use gpui::{
    App, AppContext, Bounds, Context, FocusHandle, Global, Hsla, IntoElement, ObjectFit, Render,
    SharedString, Subscription, WeakEntity, Window, WindowAppearance, WindowBounds, WindowHandle,
    WindowOptions, div, img, prelude::*, px, size,
};
use lucide_gpui::icon;

use crate::{
    model::{PlaybackState, RepeatMode},
    ui::{MusicApp, image_cache, theme},
};

const WIDTH: u32 = 268;
const HEIGHT: u32 = 314;

#[derive(Default)]
struct MenuWindow(Option<WindowHandle<TrayMenu>>);
impl Global for MenuWindow {}

pub(super) fn dismiss(cx: &mut App) -> bool {
    let Some(handle) = cx.try_global::<MenuWindow>().and_then(|menu| menu.0) else {
        return false;
    };
    cx.set_global(MenuWindow::default());
    handle
        .update(cx, |_, window, _| window.remove_window())
        .is_ok()
}

pub(super) fn open(main: WindowHandle<MusicApp>, anchor: Anchor, cx: &mut App) -> Result<()> {
    if dismiss(cx) {
        return Ok(());
    }
    let player = main.entity(cx)?;
    let bounds = Bounds::centered(None, size(px(WIDTH as f32), px(HEIGHT as f32)), cx);
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: gpui::WindowKind::PopUp,
            window_background: gpui::WindowBackgroundAppearance::Opaque,
            window_corner_preference: gpui::WindowCornerPreference::Rounded,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            focus: false,
            show: false,
            ..Default::default()
        },
        move |window, cx| {
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                let state = cx.observe(&player, |_, _, cx| cx.notify());
                let appearance = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
                let activation = cx.observe_window_activation(window, |_, window, cx| {
                    if !window.is_window_active() {
                        window.defer(cx, |window, _| {
                            if !window.is_window_active() {
                                window.remove_window();
                            }
                        });
                    }
                });
                TrayMenu {
                    main,
                    player: player.downgrade(),
                    focus,
                    _subscriptions: [state, appearance, activation],
                }
            })
        },
    )?;
    handle.update(cx, |_, window, _| -> Result<()> {
        let placed = crate::window_platform::window_hwnd(window)
            .ok_or_else(|| anyhow::anyhow!("tray popup has no HWND"))
            .and_then(|hwnd| {
                anchor.place(hwnd, WIDTH, HEIGHT, 6)?;
                // Winit rewrites both window styles when the first frame makes
                // the popup visible. Preserve the tool-window bits even then.
                window_style::guard_taskbar_style(hwnd)?;
                Ok(())
            });
        if let Err(error) = placed {
            window.remove_window();
            return Err(error);
        }
        window.show_window();
        window.activate_window();
        Ok(())
    })??;
    cx.set_global(MenuWindow(Some(handle)));
    Ok(())
}

/// Retained transport updates need not repaint the main root.
pub(super) fn refresh(cx: &mut App) {
    if let Some(handle) = cx.try_global::<MenuWindow>().and_then(|menu| menu.0) {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, _, cx| cx.notify());
        });
    }
}

struct TrayMenu {
    main: WindowHandle<MusicApp>,
    player: WeakEntity<MusicApp>,
    focus: FocusHandle,
    _subscriptions: [Subscription; 3],
}

#[derive(Clone, Copy)]
enum Action {
    Previous,
    Toggle,
    Next,
    Favorite,
    Repeat,
    Lyrics,
    Main,
    Compact,
    Settings,
    Quit,
}

#[derive(Clone, Copy)]
struct Palette {
    surface: Hsla,
    text: Hsla,
    muted: Hsla,
    hover: Hsla,
    border: Hsla,
}

impl Palette {
    fn for_window(window: &Window) -> Self {
        if matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ) {
            Self {
                surface: gpui::rgb(0x202124).into(),
                text: theme::dark::text_primary(),
                muted: theme::dark::text_secondary(),
                hover: theme::dark::hover_fill(),
                border: theme::dark::border(),
            }
        } else {
            Self {
                surface: theme::bg_card().into(),
                text: theme::text_primary().into(),
                muted: gpui::rgb(0x64646d).into(),
                hover: theme::bg_hover(),
                border: theme::border_hairline().into(),
            }
        }
    }
}

impl TrayMenu {
    fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Action::Main | Action::Compact | Action::Settings | Action::Quit => {
                window.remove_window();
                let main = self.main;
                cx.defer(move |cx| match action {
                    Action::Main => super::reveal(main, cx),
                    Action::Compact => {
                        let _ = main.update(cx, |app, window, cx| {
                            if let Err(error) = crate::ui::compact_player_window::open(
                                window,
                                app.engine.clone(),
                                cx,
                            ) {
                                tracing::warn!(%error, "could not open compact player");
                            }
                        });
                    }
                    Action::Settings => {
                        super::reveal(main, cx);
                        let _ = main.update(cx, |app, _, cx| {
                            app.close_stage(cx);
                            app.show_settings_workspace(
                                crate::ui::settings::SettingsWorkspace::Preferences,
                                cx,
                            );
                        });
                    }
                    Action::Quit => super::handle_event(
                        egpui::desktop::tray::Event::Command(super::QUIT),
                        main,
                        cx,
                    ),
                    _ => unreachable!(),
                });
            }
            _ => {
                let _ = self.player.update(cx, |app, cx| match action {
                    Action::Previous if app.can_previous() => app.previous(cx),
                    Action::Toggle => app.toggle_play(cx),
                    Action::Next if app.can_next() => app.next(cx),
                    Action::Favorite if app.can_toggle_current_liked() => {
                        app.toggle_current_liked(cx)
                    }
                    Action::Repeat => app.cycle_repeat(cx),
                    Action::Lyrics => app.toggle_desktop_lyrics_visible(cx),
                    _ => {}
                });
                cx.notify();
            }
        }
    }
}

impl Render for TrayMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = Palette::for_window(window);
        let player = self.player.upgrade();
        let app = player.as_ref().map(|entity| entity.read(cx));
        let track = app.and_then(|app| app.snapshot.current_track.as_ref());
        let playing = app.is_some_and(|app| app.snapshot.state == PlaybackState::Playing);
        let liked = app.and_then(MusicApp::current_liked_state).unwrap_or(false);
        let can_change = [
            app.is_some_and(MusicApp::can_previous),
            app.is_some_and(|app| track.is_some() || !app.tracks.is_empty()),
            app.is_some_and(MusicApp::can_next),
            app.is_some_and(MusicApp::can_toggle_current_liked),
        ];
        let lyrics = app.is_some_and(|app| app.config.desktop_lyrics.visible);
        let repeat = app.map_or(RepeatMode::Off, |app| app.config.repeat);
        let label = |key, fallback| crate::i18n::label(cx, key, fallback);
        let title = track.map_or_else(
            || label("tray-idle", "等待播放"),
            |t| t.title.clone().into(),
        );
        let artist = track.filter(|t| !t.artist.trim().is_empty()).map_or_else(
            || {
                if track.is_some() {
                    label("tray-unknown-artist", "未知艺术家")
                } else {
                    label("app-name", "音栖岛")
                }
            },
            |t| crate::i18n::artist(&t.artist).to_owned().into(),
        );
        let art = track.and_then(|t| app.and_then(|a| a.artwork_display_bytes(t.id)));
        let repeat_value = {
            match repeat {
                RepeatMode::Off => label("tray-sequential", "顺序"),
                RepeatMode::All => label("tray-repeat-all", "列表循环"),
                RepeatMode::One => label("tray-repeat-one", "单曲循环"),
            }
        };
        let buttons = [
            (
                "tray-prev",
                icon!(skip_back),
                label("tray-previous", "上一首"),
                Action::Previous,
            ),
            (
                "tray-play",
                if playing { icon!(pause) } else { icon!(play) },
                if playing {
                    label("taskbar-pause", "暂停")
                } else {
                    label("taskbar-play", "播放")
                },
                Action::Toggle,
            ),
            (
                "tray-next",
                icon!(skip_forward),
                label("tray-next", "下一首"),
                Action::Next,
            ),
            (
                "tray-heart",
                icon!(heart),
                if liked {
                    label("taskbar-unlike", "取消收藏")
                } else {
                    label("taskbar-like", "收藏")
                },
                Action::Favorite,
            ),
        ];
        let rows = [
            (
                "tray-repeat",
                icon!(repeat),
                label("tray-playback-mode", "循环模式"),
                Some(repeat_value),
                Action::Repeat,
            ),
            (
                "tray-main",
                icon!(maximize_2),
                label("tray-open", "打开音栖岛"),
                None,
                Action::Main,
            ),
            (
                "tray-compact",
                icon!(minus),
                label("tray-compact", "小窗口模式"),
                None,
                Action::Compact,
            ),
            (
                "tray-lyrics",
                icon!(captions),
                if lyrics {
                    label("tray-hide-lyrics", "关闭桌面歌词")
                } else {
                    label("tray-show-lyrics", "打开桌面歌词")
                },
                None,
                Action::Lyrics,
            ),
            (
                "tray-settings",
                icon!(settings),
                label("nav-settings", "设置"),
                None,
                Action::Settings,
            ),
            (
                "tray-quit",
                icon!(power),
                label("tray-quit", "退出音栖岛"),
                None,
                Action::Quit,
            ),
        ];
        let transport = buttons.into_iter().enumerate().fold(
            div().flex().justify_between().px_2(),
            |bar, (index, (id, glyph, text, action))| {
                let fg = if index == 3 && liked {
                    theme::ACCENT_RED.into()
                } else {
                    color.text
                };
                let symbol = if index == 3 && liked {
                    lucide_gpui::filled_icon(glyph, 19., fg).into_any_element()
                } else {
                    theme::themed_icon(glyph, 19., fg).into_any_element()
                };
                bar.child(
                    div()
                        .id(id)
                        .size(px(36.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_lg()
                        .when(!can_change[index], |b| b.opacity(0.35))
                        .when(can_change[index], |b| {
                            b.cursor_pointer()
                                .hover(move |b| b.bg(color.hover))
                                .tooltip(crate::ui::components::tooltip::tooltip(text))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.act(action, window, cx)
                                }))
                        })
                        .child(symbol),
                )
            },
        );
        div()
            .id("tray-context")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .px_2()
            .pt_2()
            .bg(color.surface)
            .border_1()
            .border_color(color.border)
            .rounded_xl()
            .overflow_hidden()
            .on_key_down(|event, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    window.remove_window();
                }
            })
            .child(
                div()
                    .h(px(48.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .child(
                        div()
                            .size(px(36.))
                            .flex_none()
                            .rounded_md()
                            .overflow_hidden()
                            .bg(color.hover)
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
                                theme::themed_icon(icon!(disc_3), 19., color.muted)
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(color.text)
                                    .truncate()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(color.muted)
                                    .truncate()
                                    .child(artist),
                            ),
                    ),
            )
            .child(transport)
            .child(div().h(px(1.)).mx_2().my_1().bg(color.border))
            .children(rows.into_iter().map(|(id, glyph, text, value, action)| {
                div()
                    .id(id)
                    .h(px(33.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |row| row.bg(color.hover))
                    .on_click(cx.listener(move |this, _, window, cx| this.act(action, window, cx)))
                    .child(theme::themed_icon(glyph, 16., color.muted))
                    .child(div().flex_1().text_sm().text_color(color.text).child(text))
                    .children(value.map(|value: SharedString| {
                        div().text_xs().text_color(color.muted).child(value)
                    }))
            }))
    }
}
