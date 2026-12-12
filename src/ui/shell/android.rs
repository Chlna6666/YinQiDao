//! Touch-first shell over the shared music library and playback state.
use std::{
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use super::{AppPage, MusicApp, PlaybackState, SearchScope, settings_page, theme};
use crate::ui::app_ui_events;
use crate::{audio::AudioEngine, library::read_track};
use gpui::{
    AnimationExt, App, ClickEvent, Context, Focusable, IntoElement, Subscription, Window, div,
    prelude::*, px, relative,
};
use lucide_gpui::icon;

use super::super::control_glass::MOBILE_CAPSULE_HEIGHT as CAPSULE_HEIGHT;

pub(super) struct MobileCapsuleProgress {
    parent: gpui::WeakEntity<MusicApp>,
    drag_ratio: Option<f32>,
    drag_track: Option<crate::model::TrackId>,
    engine: Arc<AudioEngine>,
    _transport_subscription: Subscription,
}

impl Render for MobileCapsuleProgress {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (state, position, duration) = self.engine.progress();
        if state == PlaybackState::Playing && duration > 0 && !window.is_minimized() {
            // Sample on the rail's own view; do not rebuild Discover to move a thin line.
            window.request_invalidation_at(Instant::now() + Duration::from_millis(250), cx);
        }
        use crate::ui::touch_seek::{self, Event, Surface};
        let current_track = self.parent.read_with(cx, |app, _| {
            app.snapshot.current_track.as_ref().map(|track| track.id)
        }).ok().flatten();
        if self.drag_track.is_some() && self.drag_track != current_track {
            self.drag_ratio = None;
            self.drag_track = None;
        }
        let ratio = self.drag_ratio.unwrap_or_else(|| if duration > 0 {
            (position as f32 / duration as f32).clamp(0.0, 1.0)
        } else {
            0.0
        });
        let rail = div()
            .absolute()
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(4.0))
            .h(px(2.0))
            .rounded_full()
            .overflow_hidden()
            .bg(theme::border_hairline())
            .child(
                div()
                    .h_full()
                    .w(relative(ratio))
                    .rounded_full()
                    .bg(theme::ACCENT_RED),
            );
        if duration == 0 || current_track.is_none() {
            touch_seek::clear(Surface::Capsule);
        }
        let view = cx.entity().downgrade();
        let parent = self.parent.clone();
        let callback: touch_seek::Callback = Rc::new(move |event, cx| {
            let track = parent.read_with(cx, |app, _| {
                app.snapshot.current_track.as_ref().map(|track| track.id)
            }).ok().flatten();
            let committed = view.update(cx, |this, cx| {
                let mut committed = None;
                match event {
                    Event::Begin(ratio) => {
                        this.drag_track = track;
                        this.drag_ratio = track.map(|_| ratio);
                    }
                    Event::Move(ratio) if this.drag_track.is_some() && this.drag_track == track => {
                        this.drag_ratio = Some(ratio);
                    }
                    Event::End(ratio) => {
                        if this.drag_track.is_some() && this.drag_track == track {
                            committed = Some(ratio);
                        }
                        this.drag_ratio = None;
                        this.drag_track = None;
                    }
                    Event::Cancel => {
                        this.drag_ratio = None;
                        this.drag_track = None;
                    }
                    _ => {}
                }
                cx.notify();
                committed
            }).ok().flatten();
            if let Some(ratio) = committed {
                let _ = parent.update(cx, |app, cx| app.seek_to_ratio(ratio, cx));
            }
        });
        div()
            .absolute()
            .left(px(26.0))
            .right(px(26.0))
            .bottom(px(0.0))
            .h(px(14.0))
            .child(rail)
            .on_children_prepainted(move |rects, window, _| {
                if duration > 0 && current_track.is_some()
                    && let Some(mut bounds) = rects.first().copied()
                {
                    bounds.origin.y -= px(8.0);
                    bounds.size.height += px(12.0);
                    touch_seek::register(Surface::Capsule, bounds, window.scale_factor(), callback.clone());
                }
            })
    }
}

fn touch_button(
    id: &'static str,
    glyph: &'static str,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_none()
        .size(px(44.0))
        .pb(px(4.0))
        .rounded_lg()
        .flex()
        .items_center()
        .justify_center()
        .when(active, |el| el.bg(theme::accent_red_muted()))
        .active(|el| el.opacity(0.75))
        .child(theme::themed_icon(
            glyph,
            20.0,
            if active {
                theme::ACCENT_RED.into()
            } else {
                theme::text_primary().into()
            },
        ))
        .on_click(on_click)
}

fn top_tab(
    id: &'static str,
    label: &'static str,
    selected: bool,
    action: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .h(px(44.0))
        .min_w(px(44.0))
        .px_2()
        .pb(px(4.0))
        .flex()
        .items_center()
        .justify_center()
        .text_sm()
        .text_color(if selected {
            theme::text_primary()
        } else {
            theme::text_secondary()
        })
        .font_weight(if selected {
            gpui::FontWeight::SEMIBOLD
        } else {
            gpui::FontWeight::MEDIUM
        })
        .active(|tab| tab.opacity(0.75))
        .child(div().min_w(px(0.0)).truncate().child(label))
        .children(selected.then(|| {
            div()
                .absolute()
                .bottom(px(1.0))
                .w(px(16.0))
                .h(px(2.0))
                .rounded_full()
                .bg(theme::ACCENT_RED)
        }))
        .on_click(action)
}

// Disjoint from provider IDs (allocated downward from -1).
static OPEN_AUDIO_ID: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(i64::MIN);

pub(super) fn is_external_audio(id: i64) -> bool {
    id <= i64::MIN / 2
}

struct OpenAudioFile(std::path::PathBuf);

impl Drop for OpenAudioFile {
    fn drop(&mut self) {
        let path = std::mem::take(&mut self.0);
        let _ = crate::runtime::spawn_blocking(move || {
            let _ = std::fs::remove_file(&path);
            if let Some(parent) = path.parent() {
                let _ = std::fs::remove_dir(parent);
            }
        });
    }
}

impl MusicApp {
    pub(crate) fn android_open_audio(
        &mut self,
        path: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        use std::sync::atomic::Ordering;
        let id = OPEN_AUDIO_ID.fetch_add(1, Ordering::Relaxed);
        let Some(path) = path else {
            self.show_external_audio_error(cx);
            return;
        };
        let lease = OpenAudioFile(path);
        let task = gpui_tokio::Tokio::spawn_result(cx, async move {
            tokio::task::spawn_blocking(move || {
                anyhow::ensure!(
                    crate::library::is_supported_audio_path(&lease.0),
                    "unsupported audio extension"
                );
                let mut track = read_track(&lease.0)?;
                track.id = id;
                Ok::<_, anyhow::Error>(track.with_playback_backing(lease))
            })
            .await?
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ =
                this.update(cx, |app, cx| {
                    if OPEN_AUDIO_ID.load(Ordering::Relaxed) != id + 1 {
                        return;
                    }
                    match result {
                        Ok(track) => {
                            if app.engine.as_ref().is_some_and(|engine| {
                                engine.try_play_transient_track(track.clone())
                            }) {
                                let previous = app.config_save_snapshot();
                                app.config.position_ms = previous.position_ms;
                                app.config.current_track = previous.current_track;
                                app.config.last_played_track = previous.last_played_track;
                                app.cancel_online_play_request();
                                app.cancel_online_preload_tasks();
                                app.pending_track_ack_id = Some(id);
                                app.snapshot.current_track = Some(track);
                                app.reset_progress_for_track_switch();
                                app.onboarding = None;
                                // A file opened from another app is not added to the library or history.
                                tracing::info!("Android external audio accepted");
                                cx.notify();
                            } else {
                                app.show_external_audio_error(cx);
                            }
                        }
                        Err(_) => app.show_external_audio_error(cx),
                    }
                });
        })
        .detach();
    }

    fn show_external_audio_error(&mut self, cx: &mut Context<Self>) {
        self.show_toast(
            super::ToastKind::Error,
            crate::i18n::text("mobile-open-audio-failed", "无法播放此文件"),
            crate::i18n::text(
                "mobile-open-audio-help",
                "请检查文件格式，或从系统文件管理器重新打开。",
            ),
            cx,
        );
    }

    pub(super) fn open_mobile_auth(&mut self, cx: &mut Context<Self>) {
        if !self.mobile_auth_open {
            self.mobile_auth_open = true;
            self.mobile_menu_open = false;
            self.active_modal = None;
            self.mobile_auth_password = false;
            self.mobile_auth_platform = None;
            self.mobile_auth_platform_menu = false;
            cx.set_global(crate::android::AuthImeScroll::default());
        }
        cx.notify();
    }

    pub(crate) fn mobile_auth_is_open(&self) -> bool {
        self.mobile_auth_open
    }

    pub(crate) fn finish_mobile_auth(&mut self, cx: &mut Context<Self>) {
        self.mobile_auth_open = false;
        self.mobile_auth_platform_menu = false;
        self.mobile_auth_platform = None;
        self.mobile_auth_password = false;
        cx.set_global(crate::android::AuthImeScroll::default());
        cx.notify();
    }

    pub(super) fn mobile_auth_screen(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let scroll = cx.global::<crate::android::AuthImeScroll>().handle.clone();
        div().size_full().flex().flex_col().bg(theme::bg_canvas()).child(
            div().h(px(44.0)).flex_none().flex().items_center().px_2().child(
                touch_button(
                    "mobile-auth-back", icon!(arrow_left), false,
                    cx.listener(|app, _, window, cx| { app.android_back(window, cx); }),
                ),
            ).child(div().flex_1().text_center()
                .text_base().font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(crate::i18n::text("mobile-auth-title", "账号登录")),
            ).child(div().w(px(44.0)).flex_none()),
        ).child(
            div().id("mobile-auth-page-scroll").flex_1().min_h(px(0.0))
                .overflow_y_scroll().track_scroll(&scroll).px_4().pb_4()
                .child(settings_page::render_mobile_auth(
                    self.mobile_auth_password,
                    self.mobile_auth_platform.as_ref(),
                    self.mobile_auth_platform_menu,
                    cx,
                )),
        ).into_any_element()
    }

    pub(crate) fn android_back(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.mobile_auth_open {
            if settings_page::mobile_auth_has_step() {
                settings_page::cancel_service_auth_if_active(cx);
                self.mobile_auth_password = false;
                cx.set_global(crate::android::AuthImeScroll::default());
            } else if self.mobile_auth_platform_menu {
                self.mobile_auth_platform_menu = false;
            } else {
                self.mobile_auth_open = false;
            }
            cx.notify();
        } else if self.active_modal.is_some() {
            self.close_modal(cx);
        } else if self.mobile_menu_open {
            self.mobile_menu_open = false;
            cx.notify();
        } else if self.queue_drawer_open {
            self.begin_queue_drawer_transition(false, cx);
        } else if self.home_source_menu {
            self.toggle_home_sources(cx);
        } else if self.search_scope_dropdown_open {
            self.toggle_search_scope_menu(cx);
        } else if self.stage_open && self.stage_suppress_wake_until.is_some() {
            self.wake_stage_controls_immediately(cx);
        } else if self.stage_open {
            if !super::player_stage::close_mobile_lyrics(window, cx) {
                self.close_stage(cx);
            }
        } else if self.navigation_history.has_previous() {
            self.navigate_back(cx);
        } else if self.base_page() != AppPage::Home {
            self.display_base_page(AppPage::Home, cx);
        } else {
            return false;
        }
        true
    }

    pub(super) fn mobile_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::i18n::text;
        use settings_page::SettingsWorkspace;

        let page = self.base_page();
        let root = matches!(page, AppPage::Home | AppPage::Library);
        let tabs = div().flex().flex_1().min_w(px(0.0)).h_full().items_center();
        let current_workspace = settings_page::workspace();
        let body = match page {
            AppPage::Home | AppPage::Library => tabs
                .justify_center()
                .gap_2()
                .children(
                    [
                        (
                            "mobile-discover",
                            text("ui-discover-10493d", "发现"),
                            AppPage::Home,
                        ),
                        (
                            "mobile-library",
                            text("mobile-my-music", "我的"),
                            AppPage::Library,
                        ),
                    ]
                    .into_iter()
                    .map(|(id, label, target)| {
                        top_tab(
                            id,
                            label,
                            page == target,
                            cx.listener(move |app, _, _, cx| {
                                if app.base_page() == target {
                                    return;
                                }
                                // Switching between root tabs isn't another level in Back.
                                app.display_base_page(target, cx);
                                if target == AppPage::Home && app.online_authenticated {
                                    app.refresh_home_other_sources(cx);
                                }
                            }),
                        )
                    }),
                )
                .into_any_element(),
            AppPage::Settings if current_workspace != SettingsWorkspace::Authentication => tabs
                .children(
                    [
                        (
                            "android-preferences",
                            text("ui-preferences-57907a", "偏好设置"),
                            SettingsWorkspace::Preferences,
                        ),
                        (
                            "android-plugins",
                            text("mobile-plugins", "插件中心"),
                            SettingsWorkspace::Plugins,
                        ),
                        (
                            "android-accounts",
                            text("mobile-accounts", "账号管理"),
                            SettingsWorkspace::Services,
                        ),
                    ]
                    .into_iter()
                    .map(|(id, label, target)| {
                        top_tab(
                            id,
                            label,
                            current_workspace == target,
                            cx.listener(move |_app, _, _, cx| {
                                settings_page::set_workspace(target);
                                cx.notify();
                            }),
                        )
                        .flex_1()
                    }),
                )
                .into_any_element(),
            AppPage::Search => tabs
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .children(self.search_input.clone()),
                )
                .into_any_element(),
            _ => tabs
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_base()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(if page == AppPage::OnlinePlaylist {
                            text("ui-playlists-2a0faa", "播放列表")
                        } else {
                            text("mobile-accounts", "账号管理")
                        }),
                )
                .into_any_element(),
        };
        div()
            .id("android-header")
            .flex_none()
            .w_full()
            .h(px(44.0))
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            .when(!root, |header| header.border_b_1().border_color(theme::border_hairline()))
            .child(if root {
                touch_button(
                    "mobile-menu",
                    icon!(menu),
                    false,
                    cx.listener(|app, _, _, cx| {
                        app.mobile_menu_open = true;
                        cx.notify();
                    }),
                )
                .into_any_element()
            } else {
                touch_button(
                    "mobile-back",
                    icon!(arrow_left),
                    false,
                    cx.listener(|app, _, window, cx| {
                        app.android_back(window, cx);
                    }),
                )
                .into_any_element()
            })
            .child(body)
            .children(root.then(|| {
                touch_button(
                    "mobile-search",
                    icon!(search),
                    false,
                    cx.listener(|app, _, window, cx| {
                        let scope = if app.base_page() == AppPage::Library {
                            SearchScope::Local
                        } else {
                            SearchScope::Online
                        };
                        app.show_page(AppPage::Search, cx);
                        app.select_search_scope(scope, cx);
                        if let Some(input) = &app.search_input {
                            let handle = input.read(cx).focus_handle(cx);
                            window.focus(&handle, cx);
                        }
                    }),
                )
            }))
    }

    pub(super) fn mobile_menu(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        use crate::i18n::text;
        use crate::settings::AppearancePreference;
        use settings_page::SettingsWorkspace;
        let size = window.viewport_size();
        let width = (f32::from(size.width) - 64.0).clamp(1.0, 300.0);
        let safe = super::android_safe_bars(cx);
        let close = cx.listener(|app, _, _, cx| {
            app.mobile_menu_open = false;
            cx.notify();
        });
        let panel = div()
            .id("mobile-menu-panel")
            .absolute()
            .top(px(safe.0 + 6.0))
            .left(px(8.0))
            .w(px(width))
            .max_h((size.height - px(safe.0 + safe.1 + 12.0)).max(px(1.0)))
            .overflow_y_scroll()
            .rounded_xl()
            .occlude()
            .bg(theme::bg_sidebar())
            .border_1()
            .border_color(theme::border_hairline())
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(56.0))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        gpui::img(super::super::image_cache::encoded_png(super::header_brand_icon()))
                            .size(px(32.0))
                            .flex_none()
                            .object_fit(gpui::ObjectFit::Contain)
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(text("ui-yinqidao-16a72c", "音栖岛")),
                    )
                    .child(touch_button(
                        "mobile-menu-close",
                        icon!(x),
                        false,
                        cx.listener(|app, _, _, cx| {
                            app.mobile_menu_open = false;
                            cx.notify();
                        }),
                    )),
            )
            .child(
                div()
                    .id("mobile-menu-list")
                    .flex_none()
                    .flex()
                    .flex_col()
                    .mx_2()
                    .rounded_lg()
                    .bg(theme::bg_card())
                    .children(
                        [
                            (
                                "mobile-menu-preferences",
                                icon!(settings),
                                text("ui-preferences-57907a", "偏好设置"),
                                SettingsWorkspace::Preferences,
                            ),
                            (
                                "mobile-menu-plugins",
                                icon!(puzzle),
                                text("mobile-plugins", "插件中心"),
                                SettingsWorkspace::Plugins,
                            ),
                            (
                                "mobile-menu-accounts",
                                icon!(user),
                                text("mobile-accounts", "账号管理"),
                                SettingsWorkspace::Services,
                            ),
                        ]
                        .into_iter()
                        .map(|(id, glyph, label, target)| {
                            div()
                                .id(id)
                                .h(px(49.0))
                                .flex_none()
                                .px_3()
                                .flex()
                                .items_center()
                                .gap_3()
                                .rounded_lg()
                                .text_sm()
                                .text_color(theme::text_primary())
                                .active(|row| row.bg(theme::bg_hover()))
                                .child(theme::themed_icon(
                                    glyph,
                                    18.0,
                                    theme::text_secondary().into(),
                                ))
                                .child(div().flex_1().min_w(px(0.0)).truncate().child(label))
                                .child(theme::themed_icon(
                                    icon!(chevron_right), 15.0, theme::text_tertiary().into(),
                                ))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.mobile_menu_open = false;
                                    app.show_settings_workspace(target, cx);
                                }))
                        }),
                    ),
            )
            .child(
                div()
                    .id("mobile-menu-appearance")
                    .flex_none()
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().px_1().text_xs().text_color(theme::text_secondary())
                        .child(text("mobile-menu-appearance", "应用主题")))
                    .child(div().flex().gap_1().rounded_lg().p_1().bg(theme::bg_pill())
                        .children([
                            ("mobile-theme-system", icon!(monitor), text("mobile-theme-system", "系统"), AppearancePreference::System),
                            ("mobile-theme-light", icon!(sun), text("appearance-light", "浅色"), AppearancePreference::Light),
                            ("mobile-theme-dark", icon!(moon), text("appearance-dark", "深色"), AppearancePreference::Dark),
                        ].into_iter().map(|(id, glyph, label, preference)| {
                            let selected = self.config.appearance == preference;
                            div().id(id).flex_1().min_w(px(0.0)).h(px(44.0))
                                .rounded_md().flex().flex_col().items_center().justify_center().gap_0p5()
                                .text_xs().text_color(if selected { theme::text_primary() } else { theme::text_secondary() })
                                .when(selected, |button| button.bg(theme::bg_card()))
                                .active(|button| button.opacity(0.75))
                                .child(theme::themed_icon(glyph, 16.0, if selected {
                                    theme::ACCENT_RED.into()
                                } else {
                                    theme::text_secondary().into()
                                }))
                                .child(div().w_full().text_center().truncate().child(label))
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.set_appearance(preference, window, cx);
                                }))
                        }))),
            );
        let panel = if theme::prefers_reduced_motion() {
            panel.into_any_element()
        } else {
            panel
                .with_animation(
                    "mobile-menu-enter",
                    gpui::Animation::from_spec(
                        gpui::AnimationSpec::new(theme::DURATION_POPOVER)
                            .ease(gpui::Easing::OutCubic),
                    ),
                    // Keep the whole panel inside the viewport from its first
                    // frame, so the screen edge never reveals words in pieces.
                    |panel, progress| {
                        panel.left(px(4.0 + 4.0 * progress)).opacity(progress)
                    },
                )
                .into_any_element()
        };
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("mobile-menu-scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(gpui::black().opacity(0.28))
                    .on_click(close),
            )
            .child(panel)
            .into_any_element()
    }

    pub(super) fn mobile_transport(
        &mut self,
        content_supports_backdrop: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // Android Vulkan can fail to allocate the backdrop on real devices.
        // Keep the theme-colored capsule on that backend without changing the saved preference.
        let supports_backdrop = cx.try_global::<crate::android::ActiveRenderer>().is_some_and(
            |renderer| matches!(renderer.0, gpui::RendererBackend::NovaOpenGl),
        );
        let glass = mobile_transport_uses_backdrop(
            content_supports_backdrop,
            self.config.player_chrome.liquid_glass,
            supports_backdrop,
        );
        let progress = if let Some(engine) = self.engine.clone() {
            let bridge = app_ui_events::bridge(cx);
            let parent = cx.entity().downgrade();
            Some(
                self.mobile_capsule_progress
                    .get_or_insert_with(|| {
                        cx.new(|cx| MobileCapsuleProgress {
                            parent,
                            drag_ratio: None,
                            drag_track: None,
                            engine,
                            _transport_subscription: cx
                                .subscribe(&bridge, |_, _, _, cx| cx.notify()),
                        })
                    })
                    .clone(),
            )
        } else {
            None
        };
        let track = self.snapshot.current_track.as_ref();
        let title = track.map(|track| track.title.clone()).unwrap_or_else(|| {
            if crate::i18n::locale_tag() == "en" {
                "Nothing playing".into()
            } else {
                "暂无播放".into()
            }
        });
        let playing = self.snapshot.state == PlaybackState::Playing;
        let viewport_width = f32::from(window.viewport_size().width);
        let dock_width = (viewport_width - 24.0).clamp(1.0, 520.0);
        let track_cover = {
            let picture = track
                .and_then(|track| self.artworks.get(&track.id))
                .cloned();
            div()
                .size(px(34.0))
                .flex_none()
                .overflow_hidden()
                .rounded(px(9.0))
                .bg(theme::accent_red_muted())
                .flex()
                .items_center()
                .justify_center()
                .child(if let Some(bytes) = picture {
                    gpui::img(crate::ui::image_cache::encoded_png(bytes))
                        .size_full()
                        .object_fit(gpui::ObjectFit::Cover)
                        .into_any_element()
                } else {
                    theme::themed_icon(icon!(music), 16.0, theme::ACCENT_RED.into())
                        .into_any_element()
                })
        };
        let buttons = div()
            .flex()
            .items_center()
            .px_3()
            .h(px(CAPSULE_HEIGHT))
            .pb(px(6.0))
            .child(div().pl_1().pr_2().child(track_cover))
            .child(
                div()
                    .id("mobile-open-stage")
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .justify_center()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .pr_2()
                    .on_click(cx.listener(|app, _, _, cx| {
                        if app.snapshot.current_track.is_some() {
                            app.open_stage(cx);
                        }
                    }))
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .line_height(px(17.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .children(track.map(|track| {
                        div()
                            .truncate()
                            .text_xs()
                            .line_height(px(14.0))
                            .text_color(theme::text_secondary())
                            .child(track.artist.clone())
                    })),
            )
            .child(capsule_button(
                "mobile-play",
                if playing { icon!(pause) } else { icon!(play) },
                !playing,
                0,
                cx.listener(|app, _, _, cx| app.toggle_play(cx)),
            ))
            .child(capsule_button(
                "mobile-queue",
                icon!(list_music),
                false,
                1,
                cx.listener(|app, _, _, cx| app.toggle_queue_drawer(cx)),
            ));
        div()
            .id("android-transport")
            .flex_none()
            .absolute()
            .bottom(px(super::super::control_glass::FLOAT_BOTTOM + super::android_safe_bars(cx).1))
            .left(px(((viewport_width - dock_width) * 0.5).max(0.0)))
            .w(px(dock_width))
            .h(px(CAPSULE_HEIGHT))
            .rounded_full()
            .occlude()
            .when(glass, |dock| {
                dock.child(super::super::control_glass::mobile_backplate(
                    window.scale_factor(),
                    self.config.player_chrome.blur(true),
                ))
            })
            .when(!glass, |dock| {
                dock.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_full()
                        .border_1()
                        .border_color(theme::border_hairline())
                        .bg(theme::bg_card()),
                )
            })
            .child(buttons)
            .children(progress.map(gpui::AnyView::from))
    }
}

fn capsule_button(
    id: &'static str,
    glyph: &'static str,
    accent: bool,
    index: usize,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .relative()
        .flex_none()
        .size(px(44.0))
        .flex()
        .items_center()
        .justify_center()
        .children(super::super::touch_feedback::layer(
            ("mobile-capsule", index),
            10.0,
            theme::bg_hover(),
        ))
        .child(theme::themed_icon(
            glyph,
            20.0,
            if accent { theme::ACCENT_RED.into() } else { theme::text_primary().into() },
        ))
        .on_click(on_click)
}

fn mobile_transport_uses_backdrop(
    content_supports_backdrop: bool,
    liquid_glass_enabled: bool,
    supports_backdrop: bool,
) -> bool {
    content_supports_backdrop && liquid_glass_enabled && supports_backdrop
}

#[cfg(test)]
#[test]
fn mobile_transport_only_uses_the_optional_backdrop_on_supported_pages() {
    assert!(!mobile_transport_uses_backdrop(true, false, true));
    assert!(!mobile_transport_uses_backdrop(false, true, true));
    assert!(!mobile_transport_uses_backdrop(true, true, false));
    assert!(mobile_transport_uses_backdrop(true, true, true));
}
