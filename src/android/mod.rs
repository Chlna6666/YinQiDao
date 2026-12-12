//! Android application entry. The JNI host supplies GPUI's platform first.

use std::{cell::{Cell, RefCell}, path::PathBuf};

use gpui::{AppContext as _, Application, Global, RendererBackend, WindowOptions};

use crate::{settings::ConfigStore, ui::MusicApp};

pub(crate) mod desktop;
pub(crate) mod media_controls;

pub fn update_touch_feedback(id: u64, phase: i32, x: f32, y: f32) {
    crate::ui::touch_feedback::input(id, phase, x, y);
}

pub fn seek_touch(id: i32, phase: i32, x: f32, y: f32) -> bool {
    crate::ui::touch_seek::input(id, phase, x, y)
}

pub fn cancel_touch_feedback() {
    crate::ui::touch_seek::cancel();
    crate::ui::touch_feedback::cancel();
}

struct Logging(crate::logger::LogGuards);
impl Global for Logging {}

pub(crate) struct ActiveRenderer(pub(crate) RendererBackend);
impl Global for ActiveRenderer {}

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct ContentInsets {
    pub(crate) keyboard_bottom: f32,
    pub(crate) stage_top: f32,
    pub(crate) stage_bottom: f32,
}
impl Global for ContentInsets {}

#[derive(Default)]
pub(crate) struct AuthImeScroll {
    pub(crate) handle: gpui::ScrollHandle,
    revealed: Cell<Option<gpui::EntityId>>,
}
impl Global for AuthImeScroll {}

impl AuthImeScroll {
    pub(crate) fn reveal(
        &self,
        field: gpui::EntityId,
        bounds: gpui::Bounds<gpui::Pixels>,
    ) -> Option<(gpui::ScrollHandle, gpui::Point<gpui::Pixels>)> {
        if self.revealed.get() == Some(field) {
            return None;
        }
        let viewport = self.handle.bounds();
        if viewport.size.height <= gpui::px(16.0) {
            return None;
        }
        self.revealed.set(Some(field));
        let margin = gpui::px(8.0);
        let mut offset = self.handle.offset();
        if bounds.top() < viewport.top() + margin {
            offset.y += viewport.top() + margin - bounds.top();
        } else if bounds.bottom() > viewport.bottom() - margin {
            offset.y += viewport.bottom() - margin - bounds.bottom();
        } else {
            return None;
        }
        offset.y = offset.y.max(-self.handle.max_offset().height).min(gpui::px(0.0));
        Some((self.handle.clone(), offset))
    }
}

type OpenAudioRoute = Box<dyn FnMut(Option<PathBuf>) -> bool>;

thread_local! {
    static OPEN_AUDIO_ROUTE: RefCell<Option<OpenAudioRoute>> = const { RefCell::new(None) };
    static BACK_ROUTE: RefCell<Option<Box<dyn FnMut() -> bool>>> = const { RefCell::new(None) };
    static IME_ROUTE: RefCell<Option<Box<dyn FnMut(ContentInsets)>>> = const { RefCell::new(None) };
    static STAGE_SYSTEM_BAR: Cell<bool> = const { Cell::new(false) };
    static HIDE_SYSTEM_BARS: Cell<bool> = const { Cell::new(false) };
    static HOME_PAN_GATE: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn set_stage_system_bar(active: bool, hide_system_bars: bool) {
    STAGE_SYSTEM_BAR.set(active);
    HIDE_SYSTEM_BARS.set(active && hide_system_bars);
}

pub(crate) fn set_home_pan_gate(active: bool) {
    HOME_PAN_GATE.set(active);
}

pub fn status_bar_state() -> u64 {
    let canvas = u64::from(if STAGE_SYSTEM_BAR.get() {
        crate::ui::theme::STAGE_BG_RGB
    } else {
        crate::ui::theme::bg_canvas_rgb()
    });
    (u64::from(HOME_PAN_GATE.get()) << 63)
        | (u64::from(HIDE_SYSTEM_BARS.get()) << 62)
        | canvas
}

pub fn handle_back() -> bool {
    BACK_ROUTE.with(|route| route.borrow_mut().as_mut().is_some_and(|route| route()))
}

pub fn handle_open_audio(path: Option<PathBuf>) -> bool {
    OPEN_AUDIO_ROUTE.with(|route| route.borrow_mut().as_mut().is_some_and(|route| route(path)))
}

pub fn set_content_insets(keyboard_bottom: f32, stage_top: f32, stage_bottom: f32) {
    if [keyboard_bottom, stage_top, stage_bottom].into_iter().all(|value| value.is_finite() && value >= 0.0) {
        let insets = ContentInsets { keyboard_bottom, stage_top, stage_bottom };
        IME_ROUTE.with(|route| {
            if let Some(route) = route.borrow_mut().as_mut() {
                route(insets);
            }
        });
    }
}

pub fn clear_back_route() {
    cancel_touch_feedback();
    IME_ROUTE.with(|route| route.borrow_mut().take());
    BACK_ROUTE.with(|route| route.borrow_mut().take());
    OPEN_AUDIO_ROUTE.with(|route| route.borrow_mut().take());
}

/// Start the regular YinQiDao player in the already installed Android platform.
pub fn start(files: PathBuf, backend: RendererBackend) -> anyhow::Result<Application> {
    let store = ConfigStore::from_path(files.join("config.toml"));
    let config = store.load()?;
    crate::i18n::apply(config.interface_language)?;
    crate::audio_policy::set_audio_runtime_policy(crate::audio_policy::policy_from_config(&config));
    let log = crate::logger::init_logging(&config.log, &files);
    crate::logger::install_panic_diagnostics(&files);
    let io = crate::runtime::initialize_app_runtime()?.io_handle().clone();
    let cache = config.storage.active_cache_root(&files);
    let (cache_ready, online_cache) = tokio::sync::oneshot::channel();
    let profile = files.clone();
    io.spawn_blocking(move || {
        let _ = cache_ready.send(crate::online_cache::OnlineCache::load(&profile));
    });
    crate::plugin::initialize(&files, &cache)?;
    crate::ui::image_cache::init_disk_cache(
        cache.join("app/images"),
        files.join("cache/app/images"),
    );
    crate::lucide_assets::install();
    let app = gpui_platform::application_with_renderer_options(gpui::RendererOptions {
        backend,
        ..Default::default()
    })
    .with_assets(lucide_gpui::Assets)
    .with_image_pipeline_config(gpui::ImagePipelineConfig {
        bounds_policy: gpui::ImageBoundsPolicy::Visible,
        ..Default::default()
    });
    app.run_on_android(move |cx| {
        gpui_tokio::init_from_handle(cx, io);
        gpui_router::init(cx);
        cx.set_global(Logging(log));
        cx.set_global(ActiveRenderer(backend));
        cx.set_global(ContentInsets::default());
        cx.set_global(AuthImeScroll::default());
        let options = WindowOptions {
            titlebar: None,
            ..Default::default()
        };
        match cx.open_window(options, |_, cx| {
            cx.new(|_| MusicApp::from_config_store(true, store, cache, Some(online_cache)))
        }) {
            Ok(window) => {
                let mut touch_app = cx.to_async();
                crate::ui::touch_feedback::install(move || {
                    let _ = window.update(&mut touch_app, |_, window, _| window.refresh());
                });
                let seek_app = cx.to_async();
                crate::ui::touch_seek::install(move |callback, event| {
                    let _ = seek_app.update(|cx| callback(event, cx));
                });
                let mut player_app = cx.to_async();
                OPEN_AUDIO_ROUTE.with(|route| route.replace(Some(Box::new(move |path| {
                    window.update(&mut player_app, |player, _, cx| player.android_open_audio(path, cx))
                        .is_ok()
                }))));
                let mut ime_app = cx.to_async();
                IME_ROUTE.with(|route| route.replace(Some(Box::new(move |insets| {
                    let _ = window.update(&mut ime_app, |_, _, cx| {
                        if *cx.global::<ContentInsets>() != insets {
                            cx.set_global(insets);
                            cx.global::<AuthImeScroll>().revealed.set(None);
                            cx.notify();
                        }
                    });
                }))));
                let mut app = cx.to_async();
                BACK_ROUTE.with(|route| route.replace(Some(Box::new(move || {
                    window.update(&mut app, |player, window, cx| player.android_back(window, cx))
                        .unwrap_or(false)
                }))));
            }
            Err(error) => {
                tracing::error!(%error, "打开 Android 音栖岛失败");
                cx.quit();
            }
        }
    });
    Ok(app)
}
