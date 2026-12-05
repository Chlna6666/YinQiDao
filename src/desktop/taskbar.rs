//! Audio-player policy for the Windows taskbar preview.
#![allow(unsafe_code)]

use crate::{
    model::{PlaybackState, TrackId},
    ui::MusicApp,
    ui::theme::ACCENT_RED,
};
use egpui::desktop::taskbar::{Appearance, Artwork, Button, Taskbar};
use gpui::{App, Entity, Global, Subscription, Task, WindowHandle};
use std::{
    rc::Rc,
    sync::{Arc, LazyLock},
};

const PREVIOUS: u16 = 0x6101;
const PLAY_PAUSE: u16 = 0x6102;
const NEXT: u16 = 0x6103;
const LIKE: u16 = 0x6104;

#[derive(Clone, Copy, Eq, PartialEq)]
struct Controls {
    previous: bool,
    play_pause: bool,
    next: bool,
    favorite: bool,
    playing: bool,
    liked: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct ControlStamp {
    controls: Controls,
    appearance: Appearance,
    locale_revision: u64,
}

struct Preview {
    native: Rc<Taskbar>,
    controls: Option<ControlStamp>,
    track: Option<TrackId>,
    bytes: Option<Arc<[u8]>>,
    revision: u64,
    decode: Option<Task<()>>,
    _observe: Subscription,
    _events: Task<()>,
}
impl Global for Preview {}

pub(super) fn install(main: WindowHandle<MusicApp>, cx: &mut App) {
    let Ok(entity) = main.entity(cx) else {
        return;
    };
    let Ok(Some(hwnd)) = main.update(cx, |_, window, _| {
        crate::window_platform::window_hwnd(window)
    }) else {
        return;
    };
    // SAFETY: GPUI provides the live main HWND on its owning thread.
    let (native, mut commands) = match unsafe { Taskbar::attach(hwnd) } {
        Ok(pair) => pair,
        Err(error) => {
            tracing::warn!(%error, "Windows taskbar preview unavailable");
            return;
        }
    };
    let observe = cx.observe(&entity, |app, cx| sync_entity(&app, cx));
    let weak = entity.downgrade();
    let mut appearance = native.appearance_changes();
    let events = cx.spawn(async move |cx| {
        loop {
            let command = tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => Some(command),
                    None => break,
                },
                change = appearance.changed() => match change {
                    Ok(()) => None,
                    Err(_) => break,
                },
            };
            if let Some(command) = command
                && weak
                    .update(cx, |app, cx| match command {
                        PREVIOUS if app.can_previous() => app.previous(cx),
                        PLAY_PAUSE => app.toggle_play(cx),
                        NEXT if app.can_next() => app.next(cx),
                        LIKE if app.can_toggle_current_liked() => app.toggle_current_liked(cx),
                        _ => {}
                    })
                    .is_err()
            {
                break;
            }
            let Some(entity) = weak.upgrade() else {
                break;
            };
            if cx
                .update(|app| {
                    sync_entity(&entity, app);
                    if command.is_some()
                        && let Some(state) = app.try_global::<Preview>()
                    {
                        state.native.refresh_preview();
                    }
                })
                .is_err()
            {
                break;
            }
        }
    });
    cx.set_global(Preview {
        native: Rc::new(native),
        controls: None,
        track: None,
        bytes: None,
        revision: 0,
        decode: None,
        _observe: observe,
        _events: events,
    });
    sync_entity(&entity, cx);
}

fn sync_entity(entity: &Entity<MusicApp>, cx: &mut App) {
    let snapshot = snapshot(entity.read(cx));
    synchronize(snapshot, cx);
}

pub(super) fn sync_player(app: &MusicApp, cx: &mut App) {
    if cx.try_global::<Preview>().is_some() {
        synchronize(snapshot(app), cx);
    }
}

struct Snapshot {
    track: Option<TrackId>,
    controls: Controls,
    bytes: Option<Arc<[u8]>>,
}

fn snapshot(app: &MusicApp) -> Snapshot {
    let track = app.snapshot.current_track.as_ref().map(|track| track.id);
    let controls = Controls {
        previous: app.can_previous(),
        play_pause: track.is_some() || !app.tracks.is_empty(),
        next: app.can_next(),
        favorite: app.can_toggle_current_liked(),
        playing: app.snapshot.state == PlaybackState::Playing,
        liked: app.current_liked_state().unwrap_or(false),
    };
    let bytes = track.and_then(|id| app.artwork_display_bytes(id));
    Snapshot {
        track,
        controls,
        bytes,
    }
}

fn synchronize(
    Snapshot {
        track,
        controls,
        bytes,
    }: Snapshot,
    cx: &mut App,
) {
    let Some(state) = cx.try_global::<Preview>() else {
        return;
    };
    let same_bytes = match (&state.bytes, &bytes) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    let native = state.native.clone();
    let track_changed = state.track != track;
    if let Some(desktop) = cx.try_global::<super::Desktop>() {
        let locale = desktop.locale.clone();
        let stamp = ControlStamp {
            controls,
            appearance: native.appearance(),
            locale_revision: locale.snapshot().map_or(0, |snapshot| snapshot.revision),
        };
        if state.controls != Some(stamp) {
            publish_controls(&native, &locale, stamp, cx);
        }
    }
    if !track_changed && same_bytes {
        return;
    }

    let state = cx.global_mut::<Preview>();
    state.track = track;
    state.bytes = bytes.clone();
    state.revision = state.revision.wrapping_add(1);
    let revision = state.revision;
    state.decode.take();
    if track.is_none() {
        native.set_artwork(None);
        return;
    }
    if track_changed || bytes.is_none() {
        // A track switch must not briefly restore the full window preview or show
        // the old cover. Keep the same iconic presentation until decoding completes.
        native.set_artwork(brand_preview());
    }
    let Some(bytes) = bytes else {
        return;
    };
    let task = cx.background_executor().spawn(async move {
        let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .ok()?
            .thumbnail(512, 512)
            .into_rgba8();
        Artwork::new(image.width(), image.height(), image.into_raw()).ok()
    });
    let decode = cx.spawn(async move |cx| {
        let Some(artwork) = task.await else {
            return;
        };
        let _ = cx.update(|app| {
            if let Some(state) = app.try_global::<Preview>()
                && state.revision == revision
            {
                state.native.set_artwork(Some(artwork));
            }
        });
    });
    cx.global_mut::<Preview>().decode = Some(decode);
}

fn publish_controls(
    native: &Taskbar,
    locale: &egpui::I18nService,
    stamp: ControlStamp,
    cx: &mut App,
) {
    let controls = stamp.controls;
    let specs = [
        (
            PREVIOUS,
            "tray-previous",
            Glyph::Previous,
            controls.previous,
        ),
        (
            PLAY_PAUSE,
            if controls.playing {
                "taskbar-pause"
            } else {
                "taskbar-play"
            },
            if controls.playing {
                Glyph::Pause
            } else {
                Glyph::Play
            },
            controls.play_pause,
        ),
        (NEXT, "tray-next", Glyph::Next, controls.next),
        (
            LIKE,
            if controls.liked {
                "taskbar-unlike"
            } else {
                "taskbar-like"
            },
            Glyph::Heart(controls.liked),
            controls.favorite,
        ),
    ];
    let labels = specs.map(|(_, key, _, _)| super::localized(locale, key));
    let icons = specs.map(|(_, _, glyph, _)| draw_icon(glyph, stamp.appearance));
    let buttons: [Button<'_>; 4] = std::array::from_fn(|i| Button {
        id: specs[i].0,
        tooltip: &labels[i],
        enabled: specs[i].3,
        icon: &icons[i],
    });
    match native.set_buttons(&buttons) {
        Ok(()) => cx.global_mut::<Preview>().controls = Some(stamp),
        Err(error) => tracing::warn!(%error, "Windows taskbar control update failed"),
    }
}

fn brand_preview() -> Option<Artwork> {
    const SIZE: u32 = 192;
    const ICON: u32 = 120;
    static PREVIEW_RGBA: LazyLock<Option<Vec<u8>>> = LazyLock::new(|| {
        let brand = image::load_from_memory_with_format(
            include_bytes!("../../assets/brand/app-icon.png"),
            image::ImageFormat::Png,
        )
        .ok()?
        .thumbnail(ICON, ICON)
        .into_rgba8();
        let mut canvas = image::RgbaImage::new(SIZE, SIZE);
        let x = i64::from((SIZE - brand.width()) / 2);
        let y = i64::from((SIZE - brand.height()) / 2);
        image::imageops::overlay(&mut canvas, &brand, x, y);
        Some(canvas.into_raw())
    });
    Artwork::new(SIZE, SIZE, PREVIEW_RGBA.as_ref()?.clone()).ok()
}

#[derive(Clone, Copy)]
enum Glyph {
    Previous,
    Play,
    Pause,
    Next,
    Heart(bool),
}

fn draw_icon(glyph: Glyph, appearance: Appearance) -> Artwork {
    const SIZE: u32 = 24;
    let ink = glyph_ink(glyph, appearance);
    let mut bytes = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut fill = 0;
            for j in 0..4 {
                for i in 0..4 {
                    let x = (x as f32 + (i as f32 + 0.5) / 4.0) / SIZE as f32;
                    let y = (y as f32 + (j as f32 + 0.5) / 4.0) / SIZE as f32;
                    if shape(glyph, x, y) {
                        fill += 1;
                    }
                }
            }
            bytes.extend(ink);
            bytes.push((fill * 255 / 16) as u8);
        }
    }
    Artwork::new(SIZE, SIZE, bytes).expect("static taskbar glyph dimensions")
}

fn glyph_ink(glyph: Glyph, appearance: Appearance) -> [u8; 3] {
    match (appearance, glyph) {
        (Appearance::HighContrast { foreground }, _) => foreground,
        (_, Glyph::Heart(true)) => [ACCENT_RED.r, ACCENT_RED.g, ACCENT_RED.b]
            .map(|channel| (channel * 255.0).round() as u8),
        (Appearance::Light, _) => [35; 3],
        (Appearance::Dark, _) => [246; 3],
    }
}

fn shape(glyph: Glyph, x: f32, y: f32) -> bool {
    let bar = |left, right| (left..=right).contains(&x) && (0.24..=0.76).contains(&y);
    let triangle = |x: f32, start: f32, end: f32| {
        x >= start && x <= end && (y - 0.5).abs() <= (end - x) * 0.28 / (end - start)
    };
    match glyph {
        Glyph::Previous => bar(0.18, 0.30) || triangle(1.0 - x, 0.22, 0.68),
        Glyph::Next => bar(0.70, 0.82) || triangle(x, 0.22, 0.68),
        Glyph::Play => triangle(x, 0.30, 0.80),
        Glyph::Pause => bar(0.27, 0.44) || bar(0.56, 0.73),
        Glyph::Heart(solid) => {
            let heart = |x: f32, y: f32| {
                let x = (x - 0.5) * 3.6;
                let y = (0.52 - y) * 3.5;
                let n = x * x + y * y - 1.0;
                n * n * n <= x * x * y * y * y
            };
            heart(x, y) && (solid || !heart((x - 0.5) * 1.32 + 0.5, (y - 0.49) * 1.32 + 0.49))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taskbar_glyphs_use_shell_foreground_and_keep_active_heart_red() {
        assert_eq!(glyph_ink(Glyph::Play, Appearance::Light), [35; 3]);
        assert_eq!(glyph_ink(Glyph::Heart(false), Appearance::Dark), [246; 3]);
        assert_eq!(
            glyph_ink(Glyph::Heart(true), Appearance::Light),
            [250, 35, 59]
        );
        let foreground = [180, 255, 0];
        assert_eq!(
            glyph_ink(Glyph::Heart(true), Appearance::HighContrast { foreground }),
            foreground
        );
    }

    #[test]
    fn switching_language_or_appearance_invalidates_button_cache() {
        let stamp = ControlStamp {
            controls: Controls {
                previous: true,
                play_pause: true,
                next: true,
                favorite: true,
                playing: true,
                liked: false,
            },
            appearance: Appearance::Dark,
            locale_revision: 7,
        };
        assert!(
            stamp
                != ControlStamp {
                    locale_revision: 8,
                    ..stamp
                }
        );
        assert!(
            stamp
                != ControlStamp {
                    appearance: Appearance::Light,
                    ..stamp
                }
        );
    }
}
