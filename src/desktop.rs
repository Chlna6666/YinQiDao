//! Desktop integration policy for YinQiDao. Platform mechanics live in egpui.
use std::{
    path::Path,
    time::{Duration, Instant},
};

use egpui::{
    I18nService,
    desktop::{
        instance::{Instance, Primary},
        notification::Message,
        tray::{self, Entry, Event, Tray},
    },
};
use gpui::{App, Global, Window, WindowHandle};

use crate::ui::MusicApp;

const NAMESPACE: &str = "yinqidao";
const TRAY_GUID: u128 = 0xf332_24ef_1e8d_413c_a204_5a33_1f40_672a;
const OPEN: u32 = 1;
const PLAY_PAUSE: u32 = 2;
const PREVIOUS: u32 = 3;
const NEXT: u32 = 4;
const TEST_NOTICE: u32 = 5;
const QUIT: u32 = 6;

struct Desktop {
    locale: I18nService,
    #[cfg_attr(not(windows), allow(dead_code))] // Retains the native handle.
    tray: Option<Tray>,
    #[cfg(windows)]
    background_notice_sent: bool,
    last_playback_notice: Option<Instant>,
    _primary: Primary,
}
impl Global for Desktop {}

pub fn acquire(profile: &Path) -> anyhow::Result<Option<Primary>> {
    match egpui::desktop::instance::acquire(&profile.join("desktop"))? {
        Instance::Primary(primary) => Ok(Some(primary)),
        Instance::Secondary => Ok(None),
    }
}

use crate::i18n::localized;

pub fn install(
    primary: Primary,
    locale: I18nService,
    main: WindowHandle<MusicApp>,
    preview: bool,
    cx: &mut App,
) {
    match primary.watch() {
        Ok(mut activations) => {
            cx.spawn(async move |cx| {
                loop {
                    match activations.recv().await {
                        Ok(true) => {
                            if cx.update(|app| reveal(main, app)).is_err() {
                                break;
                            }
                        }
                        Ok(false) => break,
                        Err(error) => {
                            tracing::warn!(%error, "读取单实例唤醒信号失败");
                            break;
                        }
                    }
                }
            })
            .detach();
        }
        Err(error) => tracing::warn!(%error, "无法监听单实例唤醒信号"),
    }

    let tray = match build_tray(&locale, preview) {
        Ok((tray, mut events)) => {
            cx.spawn(async move |cx| {
                while let Some(event) = events.recv().await {
                    if cx.update(|app| handle_event(event, main, app)).is_err() {
                        break;
                    }
                }
            })
            .detach();
            Some(tray)
        }
        Err(error) => {
            tracing::warn!(%error, "系统托盘不可用");
            None
        }
    };
    cx.set_global(Desktop {
        locale,
        tray,
        #[cfg(windows)]
        background_notice_sent: false,
        last_playback_notice: None,
        _primary: primary,
    });

    #[cfg(windows)]
    taskbar::install(main, cx);

    // Non-Windows GPUI backends do not all implement hide/show, and Linux
    // desktops without an SNI host must never end up with an invisible app.
    #[cfg(windows)]
    let _ = main.update(cx, |_, window, cx| {
        window.on_window_should_close(cx, |window, cx| !park(window, cx));
    });
}

fn build_tray(
    locale: &I18nService,
    preview: bool,
) -> anyhow::Result<(Tray, tokio::sync::mpsc::Receiver<Event>)> {
    let icon = image::load_from_memory(include_bytes!("../assets/brand/app-icon.png"))?
        .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    let title = localized(locale, "app-name");
    let labels = [
        localized(locale, "tray-open"),
        localized(locale, "tray-play-pause"),
        localized(locale, "tray-previous"),
        localized(locale, "tray-next"),
        localized(locale, "tray-test-notification"),
        localized(locale, "tray-quit"),
    ];
    let options = tray::Options {
        width: icon.width(),
        height: icon.height(),
        rgba: icon.into_raw(),
        tooltip: &title,
        entries: &[
            Entry::Action {
                id: OPEN,
                label: &labels[0],
            },
            Entry::Separator,
            Entry::Action {
                id: PLAY_PAUSE,
                label: &labels[1],
            },
            Entry::Action {
                id: PREVIOUS,
                label: &labels[2],
            },
            Entry::Action {
                id: NEXT,
                label: &labels[3],
            },
            Entry::Separator,
            Entry::Action {
                id: TEST_NOTICE,
                label: &labels[4],
            },
            Entry::Action {
                id: QUIT,
                label: &labels[5],
            },
        ],
        windows_guid: Some(if preview { TRAY_GUID ^ 1 } else { TRAY_GUID }),
    };
    #[cfg(windows)]
    return Tray::with_custom_context_menu(options);
    #[cfg(not(windows))]
    Tray::new(options)
}

fn reveal(main: WindowHandle<MusicApp>, cx: &mut App) {
    #[cfg(windows)]
    crate::ui::compact_player_window::dismiss_for_main(cx);
    let _ = main.update(cx, |_, window, _| {
        window.show_window();
        if window.is_minimized() {
            window.restore_window();
        }
        window.activate_window();
    });
}

#[cfg(windows)]
mod taskbar;
#[cfg(windows)]
mod tray_panel;

pub(crate) fn refresh_taskbar(_app: &MusicApp, _cx: &mut App) {
    #[cfg(windows)]
    {
        taskbar::sync_player(_app, _cx);
        tray_panel::refresh(_cx);
    }
}

fn handle_event(event: Event, main: WindowHandle<MusicApp>, cx: &mut App) {
    match event {
        Event::Activate => {
            #[cfg(windows)]
            tray_panel::dismiss(cx);
            reveal(main, cx);
        }
        #[cfg(windows)]
        Event::ContextMenu {
            x,
            y,
            width,
            height,
        } => {
            if let Some(anchor) = tray::Anchor::from_rect(x, y, width, height)
                && let Err(error) = tray_panel::open(main, anchor, cx)
            {
                tracing::warn!(%error, "托盘面板不可用");
            }
        }
        Event::Command(OPEN) => reveal(main, cx),
        Event::Command(QUIT) => {
            crate::desktop_lyrics::shutdown(cx);
            crate::audio_debug_window::shutdown(cx);
            cx.quit();
        }
        Event::Command(TEST_NOTICE) => {
            if let Some(state) = cx.try_global::<Desktop>() {
                notify(
                    cx,
                    &localized(&state.locale, "app-name"),
                    &localized(&state.locale, "notification-test"),
                    true,
                );
            }
        }
        Event::Command(id) => {
            let _ = main.update(cx, |app, _, cx| match id {
                PLAY_PAUSE => app.toggle_play(cx),
                PREVIOUS => app.previous(cx),
                NEXT => app.next(cx),
                _ => {}
            });
        }
    }
}

/// Handles the custom main-window close button the same way as native close.
pub fn close(window: &mut Window, cx: &mut App) {
    if !park(window, cx) {
        cx.quit();
    }
}

#[cfg(windows)]
fn park(window: &mut Window, cx: &mut App) -> bool {
    let Some(state) = cx.try_global::<Desktop>() else {
        return false;
    };
    if !state.tray.as_ref().is_some_and(Tray::is_registered) {
        return false;
    }
    if !state.background_notice_sent {
        notify(
            cx,
            &localized(&state.locale, "app-name"),
            &localized(&state.locale, "notification-running"),
            false,
        );
        cx.global_mut::<Desktop>().background_notice_sent = true;
    }
    window.hide_window();
    true
}

#[cfg(not(windows))]
fn park(_: &mut Window, _: &mut App) -> bool {
    false
}

pub fn playback_error(cx: &mut App) {
    if cx.active_window().is_some() {
        return;
    }
    let Some(state) = cx.try_global::<Desktop>() else {
        return;
    };
    let now = Instant::now();
    if state
        .last_playback_notice
        .is_some_and(|last| now.duration_since(last) < Duration::from_secs(30))
    {
        return;
    }
    notify(
        cx,
        &localized(&state.locale, "notification-playback-error"),
        &localized(&state.locale, "notification-playback-details"),
        false,
    );
    cx.global_mut::<Desktop>().last_playback_notice = Some(now);
}

fn notify(cx: &App, title: &str, body: &str, _test: bool) {
    #[cfg(windows)]
    if let Some(tray) = cx
        .try_global::<Desktop>()
        .and_then(|state| state.tray.as_ref())
    {
        match tray.notify(Message { title, body }) {
            Ok(()) => tracing::info!("Windows 已接受托盘通知"),
            Err(error) => tracing::warn!(%error, "系统通知未提交"),
        }
    }
    #[cfg(not(windows))]
    {
        let title = title.to_owned();
        let body = body.to_owned();
        let name = cx.try_global::<Desktop>().map_or_else(
            || "YinQiDao".into(),
            |state| localized(&state.locale, "app-name"),
        );
        cx.background_executor()
            .spawn(async move {
                #[cfg(target_os = "macos")]
                if _test {
                    match egpui::desktop::notification::request_permission() {
                        Ok(true) => {}
                        Ok(false) => return,
                        Err(error) => {
                            tracing::warn!(%error, "无法请求系统通知权限");
                            return;
                        }
                    }
                }
                if let Err(error) = egpui::desktop::notification::show(
                    egpui::desktop::notification::Identity {
                        name: &name,
                        app_id: "yinqidao",
                    },
                    Message {
                        title: &title,
                        body: &body,
                    },
                ) {
                    tracing::warn!(%error, "系统通知未提交");
                }
            })
            .detach();
    }
}

pub(crate) fn refresh_language(cx: &mut App) {
    if let Some(state) = cx.try_global::<Desktop>()
        && let Some(tray) = state.tray.as_ref()
    {
        let _ = tray.set_tooltip(&localized(&state.locale, "app-name"));
        for (id, key) in [
            (OPEN, "tray-open"),
            (PLAY_PAUSE, "tray-play-pause"),
            (PREVIOUS, "tray-previous"),
            (NEXT, "tray-next"),
            (TEST_NOTICE, "tray-test-notification"),
            (QUIT, "tray-quit"),
        ] {
            tray.set_entry_label(id, &localized(&state.locale, key));
        }
    }
    cx.refresh_windows();
}
