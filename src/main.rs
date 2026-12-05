#![allow(
    dead_code,
    clippy::chunks_exact_to_as_chunks,
    clippy::assertions_on_constants,
    clippy::field_reassign_with_default,
    clippy::unnecessary_sort_by,
    clippy::needless_borrow,
    clippy::manual_clamp,
    clippy::manual_is_multiple_of,
    clippy::manual_map,
    clippy::too_many_arguments,
    clippy::clone_on_copy,
    clippy::collapsible_if
)]

#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod allocator;
mod artwork;
mod audio;
mod audio_policy;
mod desktop;
mod desktop_lyrics;
mod global_shortcuts;
mod gpu;
mod gpui_diagnostics;
mod hotkeys;
mod i18n;
mod library;
mod lucide_assets {
    include!(concat!(env!("OUT_DIR"), "/lucide_assets.rs"));
}
pub mod logger;
mod lyrics;
pub mod media_controls;
mod model;
mod online;
mod playback_cache;
mod plugin;

// Transitional aliases remain only for Host internals that have not yet moved to sibling paths.
// Application-facing plugin code and Component lifecycle code no longer depend on crate-root aliases.
#[allow(unused_imports)]
pub(crate) use plugin::abi as plugins;
#[allow(unused_imports)]
pub(crate) use plugin::host::catalog as plugin_host;
#[allow(unused_imports)]
pub(crate) use plugin::host::http as plugin_http;
#[allow(unused_imports)]
pub(crate) use plugin::host::permissions as plugin_permissions;
#[allow(unused_imports)]
pub(crate) use plugin::host::runtime as plugin_runtime;
#[allow(unused_imports)]
pub(crate) use plugin::host::secrets as plugin_secrets;
#[allow(unused_imports)]
pub(crate) use plugin::host::security as plugin_security;
#[allow(unused_imports)]
pub(crate) use plugin::host::sessions as plugin_sessions;

mod online_cache;
mod preferences;
pub mod runtime;
mod settings;
mod ui;
pub(crate) use ui::audio_debug_window;
mod window_platform;

use anyhow::Result;
use gpui::{
    App, AppContext, Bounds, GpuPowerPreference, GpuSubmissionMode, PresentModePreference,
    RenderPolicy, RendererBackend, RendererOptions, TitlebarOptions, WindowBounds,
    WindowCornerPreference, WindowIconSource, WindowOptions, px, size,
};
use settings::ConfigStore;
use ui::MusicApp;

fn main() -> Result<()> {
    // 在任何大块分配发生前收紧 mimalloc 的空闲页归还节奏。
    allocator::tune_mimalloc_reclamation();
    if std::env::args_os().any(|arg| arg == "--liquid-glass-test") {
        gpu::liquid_glass_lab::open();
        return Ok(());
    }
    #[cfg(windows)]
    if std::env::args_os().any(|arg| arg == "--liquid-glass-corners-test") {
        gpu::liquid_glass_lab::open_corners_test();
        return Ok(());
    }
    // Development-only live UI preview. Use a new temporary profile so the
    // diagnostic never replaces a listener's settings, library or history.
    let preview = std::env::args().skip(1).find_map(|arg| {
        arg.strip_prefix("--player-chrome-preview=")
            .map(str::to_owned)
    });
    let desktop_preview = preview.as_deref() == Some("desktop");
    let primary = if preview.is_none() || desktop_preview {
        let store = ConfigStore::discover()?;
        let profile = store.path().parent().expect("configuration file has a parent");
        let preview_profile = profile.join("desktop-preview");
        let Some(primary) = desktop::acquire(if desktop_preview { &preview_profile } else { profile })? else {
            return Ok(());
        };
        Some(primary)
    } else {
        None
    };
    let preview_stage = preview
        .as_deref()
        .is_some_and(|value| value.starts_with("stage-"));
    let preview_stage_settings = preview.as_deref() == Some("stage-settings");
    let preview_home = preview.as_deref() == Some("home-carousel");
    let preview_stage_lyrics = preview.as_deref() == Some("compact-glass-lyrics");
    let preview_queue_tracks = desktop_preview || preview.as_deref() == Some("stage-queue");
    let preview_translation = preview.as_deref() == Some("stage-translation");
    let mut preview_track = None;
    let mut preview_queue = Vec::new();
    let app_store = if let Some(mode) = preview.as_deref() {
        let (floating_transport, liquid_glass) = match mode {
            "legacy" => (false, false),
            "blur" | "blur-clear" | "stage-blur" => (true, false),
            "glass"
            | "glass-clear"
            | "compact-glass"
            | "compact-glass-round"
            | "compact-glass-lyrics"
            | "stage-glass"
            | "stage-settings"
            | "stage-playback"
            | "stage-queue"
            | "stage-translation"
            | "home-carousel"
            | "desktop" | "onboarding" => (true, true),
            _ => {
                anyhow::bail!("Use legacy, blur, glass, stage-blur, stage-glass or stage-settings")
            }
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "yinqidao-chrome-preview-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir(&path)?;
        let store = ConfigStore::from_path(path.join("config.toml"));
        if mode.starts_with("compact-glass") || mode == "stage-playback" || preview_queue_tracks || preview_translation {
            // Silent, isolated 60-second WAV so the preview exercises the real seek path.
            let music = path.join("music");
            std::fs::create_dir(&music)?;
            let data_len: u32 = 48_000 * 2 * 60;
            let mut wave = Vec::with_capacity(44 + data_len as usize);
            wave.extend_from_slice(b"RIFF");
            wave.extend_from_slice(&(36 + data_len).to_le_bytes());
            wave.extend_from_slice(b"WAVEfmt ");
            wave.extend_from_slice(&16_u32.to_le_bytes());
            wave.extend_from_slice(&1_u16.to_le_bytes());
            wave.extend_from_slice(&1_u16.to_le_bytes());
            wave.extend_from_slice(&48_000_u32.to_le_bytes());
            wave.extend_from_slice(&96_000_u32.to_le_bytes());
            wave.extend_from_slice(&2_u16.to_le_bytes());
            wave.extend_from_slice(&16_u16.to_le_bytes());
            wave.extend_from_slice(b"data");
            wave.extend_from_slice(&data_len.to_le_bytes());
            wave.resize(44 + data_len as usize, 0);
            if preview_queue_tracks {
                std::fs::write(music.join("01 夜色测试.wav"), &wave)?;
                std::fs::write(music.join("02 晨光测试.wav"), &wave)?;
            } else {
                std::fs::write(music.join("进度轨测试.wav"), &wave)?;
            }
            let library = library::Library::new(path.join("library.sqlite3"))?;
            library.scan_root(&music)?;
            let tracks = library.tracks(None)?;
            preview_track = tracks.first().map(|track| track.id);
            if preview_queue_tracks {
                preview_queue.extend(tracks.iter().map(|track| track.id));
            }
        }
        let config = settings::AppConfig {
            player_chrome: settings::PlayerChromeSettings {
                floating_transport,
                liquid_glass,
                liquid_blur: if mode == "glass-clear" {
                    0
                } else {
                    settings::PlayerChromeSettings::default().liquid_blur
                },
                frosted_blur: if mode == "blur-clear" {
                    0
                } else {
                    settings::PlayerChromeSettings::default().frosted_blur
                },
                floating_width_percent: if mode.starts_with("compact-glass") {
                    60
                } else {
                    100
                },
                floating_corner_radius: if mode == "compact-glass-round" {
                    36
                } else {
                    settings::PlayerChromeSettings::default().floating_corner_radius()
                },
                ..Default::default()
            },
            onboarding: if mode == "onboarding" { settings::OnboardingStatus::Pending } else { settings::OnboardingStatus::Finished },
            queue: preview_queue.into(),
            online_metadata: false,
            online_lyrics: false,
            ..Default::default()
        };
        store.save(&config)?;
        store
    } else {
        ConfigStore::discover()
            .unwrap_or_else(|_| ConfigStore::from_path(std::path::PathBuf::from("config.toml")))
    };
    let app_runtime = runtime::initialize_app_runtime()?;
    let io_handle = app_runtime.io_handle().clone();

    let (config, base_dir) = io_handle.block_on(async {
        let config = app_store.load().unwrap_or_default();
        let base_dir = app_store
            .path()
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        (config, base_dir)
    });
    i18n::apply(config.interface_language)?;
    let locale = i18n::service();
    audio_policy::set_audio_runtime_policy(audio_policy::policy_from_config(&config));
    hotkeys::set_enabled(config.lyrics_shortcuts.enabled);

    let _log_guard = logger::init_logging(&config.log, &base_dir);
    // Automatic plain-text backtraces for Rust panics; no debugger required.
    // Windows native stack overflows still require the OS crash-dump path.
    logger::install_panic_diagnostics(&base_dir);
    tracing::info!(
        "音栖岛启动中... 运行模式: 异步多线程, 日志级别: {}",
        config.log.level
    );

    plugin::initialize(&base_dir)?;
    ui::image_cache::init_disk_cache(base_dir.join("cache").join("app").join("images"));

    ensure_gpui_outside_tokio_runtime()?;

    lucide_assets::install();
    let window_icon = embedded_window_icon()?;
    // GPUI trims window-local GPU/image caches after 10 seconds unfocused.
    // On some adapters the retained image scene is replayed before all atlas
    // tiles have been restored, leaving album covers flickering or blank.
    // Preserve image residency across ordinary alt-tab/background sessions;
    // the global idle image budget still caps unused decoded assets.
    let mut image_pipeline = gpui::ImagePipelineConfig::default();
    image_pipeline.trim_memory_on_hidden = false;
    // 播放器可见工作集（可见行/舞台/首页卡片）的解码图约 30–60 张，48MB
    // 足够热路径零重复解码；空闲滞留从 fork 默认 128MB 收紧，miss 直接由
    // 内存中的编码缓存/磁盘缓存重新解码。位图复用池同理 64MB→16MB。
    image_pipeline.idle_image_bytes = 48 * 1024 * 1024;
    image_pipeline.bitmap_pool_bytes = 16 * 1024 * 1024;
    let renderer_options = platform_renderer_options();
    tracing::info!(
        backend = renderer_options.backend.as_str(),
        fallback = ?renderer_options.fallback,
        power_preference = ?renderer_options.power_preference,
        present_mode = ?renderer_options.present_mode,
        submission_mode = ?renderer_options.submission_mode,
        render_policy = ?renderer_options.render_policy,
        "GPUI 渲染后端配置"
    );
    let app = gpui_platform::application_with_renderer_options(renderer_options)
        .with_image_pipeline_config(image_pipeline)
        .with_assets(lucide_gpui::Assets)
        .with_default_window_icon(window_icon);
    app.run(move |cx: &mut App| {
        gpui_tokio::init_from_handle(cx, io_handle);
        gpui_router::init(cx);
        gpui_diagnostics::start(cx);

        let mut options = WindowOptions::default();
        let bounds = Bounds::centered(None, size(px(1120.0), px(720.0)), cx);
        options.window_bounds = Some(WindowBounds::Windowed(bounds));
        options.window_min_size = Some(size(px(800.0), px(560.0)));
        // Only YinQiDao opts in. GPUI's default remains unchanged when
        // inactive_frame_clock is not configured; child windows inherit this.
        options.inactive_frame_clock =
            Some(gpui::FrameClock::fixed_fps(60).expect("60 FPS is nonzero"));
        options.is_resizable = true;
        options.is_minimizable = true;
        options.is_movable = true;

        #[cfg(windows)]
        {
            options.titlebar = Some(TitlebarOptions {
                title: Some(i18n::localized(&locale, "app-name").into()),
                appears_transparent: true,
                ..Default::default()
            });
            options.window_background = gpui::WindowBackgroundAppearance::Opaque;
            options.window_corner_preference = WindowCornerPreference::Rounded;
        }

        let main_window = match cx.open_window(options, |_, cx| {
            cx.new(|_| MusicApp::from_config_store(true, app_store))
        }) {
            Ok(window) => window,
            Err(error) => {
                tracing::error!("打开音栖岛窗口失败: {error:#}");
                cx.quit();
                return;
            }
        };

        desktop_lyrics::initialize(main_window, cx);
        if let Some(primary) = primary {
            desktop::install(primary, locale, main_window, desktop_preview, cx);
        }
        if preview_home {
            let _ = main_window.update(cx, |app, _, cx| {
                use crate::plugin::abi::{RemoteTrack, SourceTrackRef};

                let tracks = |prefix: &str, titles: &[&str]| -> Vec<RemoteTrack> {
                    titles
                        .iter()
                        .enumerate()
                        .map(|(index, title)| RemoteTrack {
                            source: SourceTrackRef {
                                provider_id: "home-preview".into(),
                                source_id: format!("{prefix}-{index}"),
                            },
                            title: (*title).to_owned(),
                            ..Default::default()
                        })
                        .collect()
                };
                app.home_carousel_preview = true;
                app.has_online_plugins = true;
                app.online_authenticated = true;
                app.online_daily_tracks =
                    tracks("daily", &["Scandalous", "BRUTAL (Live)", "情绪回收站"]).into();
                app.online_new_tracks = tracks("new", &["成全", "冬天又来临", "心动一半"]);
                cx.notify();
            });
        }
        if preview_stage {
            let _ = main_window.update(cx, |app, _, cx| {
                app.open_stage(cx);
                if preview_stage_settings {
                    app.open_stage_background_settings(cx);
                }
            });
        }
        if let Some(track) = preview_track {
            let _ = main_window.update(cx, |app, _, cx| {
                if preview_translation {
                    let synced = "[00:00.00]The morning takes its time\n[00:00.25]晨光慢慢铺开\n[00:03.00]A quiet window looks out over the river and all the small lights along its shore\n[00:03.25]一扇安静的窗望着河面和岸边的微光\n[00:17.00]One more song before the sunrise\n[00:17.25]日出之前再听一首歌\n[00:27.00]The city wakes beneath the clouds\n[00:27.25]城市在云下醒来";
                    app.cache_lyrics(track, lyrics::LyricsDocument::from_sources(None, Some(synced.into()), None, "stage-translation-preview"));
                } else if preview_stage_lyrics {
                    let synced = "[00:00.00]Follow the blue lights into the quiet\n[00:12.00]The reflection rises slowly into view\n[00:17.00]A little space for every word\n[00:22.00]夜色轻轻越过窗边\n[00:27.00]One step and then another along a very long road through the blue light\n[00:32.00]The silence leaves an echo behind\n[00:37.00]Morning is waiting on the other side\n[00:42.00]Stay until the last light fades";
                    app.cache_lyrics(track, lyrics::LyricsDocument::from_sources(None, Some(synced.into()), None, "drawer-preview"));
                }
                app.play_track(track, cx);
            });
        }
        global_shortcuts::install_event_bridge(main_window, cx);
        audio::set_audio_debug_enabled(false);

        let main_window_id = main_window.window_id();
        cx.on_window_closed(move |cx| {
            let main_still_open = cx
                .windows()
                .into_iter()
                .any(|window| window.window_id() == main_window_id);
            if !main_still_open {
                desktop_lyrics::shutdown(cx);
                audio_debug_window::shutdown(cx);
                cx.quit();
            }
        })
        .detach();

        cx.activate(true);
    });

    hotkeys::shutdown();
    Ok(())
}

/// Windows defaults to the lighter native DX11 backend. DX12/Vulkan stay
/// compiled as fallback candidates so a machine without a usable DX11 device
/// still starts. Event-driven composition, deferred submission, low-power
/// adapter preference and vblank presentation are the lightweight policy.
fn platform_renderer_options() -> RendererOptions {
    let mut options = RendererOptions::default();
    #[cfg(target_os = "windows")]
    {
        options.backend = RendererBackend::NovaDx11;
        options.power_preference = GpuPowerPreference::AutoLowPower;
        options.present_mode = PresentModePreference::AutoVsync;
        options.submission_mode = GpuSubmissionMode::Deferred;
        options.render_policy = RenderPolicy::EventDriven;
    }
    options
}

fn embedded_window_icon() -> Result<WindowIconSource> {
    let icon = image::load_from_memory_with_format(
        include_bytes!("../assets/brand/app-icon.png"),
        image::ImageFormat::Png,
    )?
    .into_rgba8();
    let (width, height) = icon.dimensions();
    WindowIconSource::from_rgba(width, height, icon.into_raw())
}

fn ensure_gpui_outside_tokio_runtime() -> Result<()> {
    anyhow::ensure!(
        tokio::runtime::Handle::try_current().is_err(),
        "GPUI event loop must not run inside a Tokio runtime context"
    );
    Ok(())
}
