use std::{collections::HashMap, ops::Range, sync::Arc};

use gpui::{
    Context, IntoElement, ObjectFit, SharedString, WeakEntity,
    Window, div, img, linear_color_stop, linear_gradient, prelude::*, px, uniform_list,
};
use lucide_gpui::icon;

use crate::{
    library::LocalPlaylistSummary,
    model::{AppPage, LibraryTab, Track, TrackId},
    plugin::abi::PluginRoute,
    ui::image_cache,
};

#[path = "plugin/provider_playlists.rs"]
mod provider_playlists;

use super::{
    queue_cover,
    shell::{MusicApp, SearchScope, app_listener},
    theme::{
        self, ACCENT_RED, border_card, text_primary, text_secondary, text_tertiary, dark,
        elegant_gradient_for, format_time, press_transition, themed_icon,
    },
};

pub(super) fn render<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    renderer: WeakEntity<V>,
    viewport_width: f32,
) -> gpui::AnyElement {
    if app.page == AppPage::Search {
        return search_page(app, view, renderer, viewport_width);
    }
    let query = "";
    let compact = cfg!(target_os = "android") && viewport_width < 640.0;
    let recent_tracks = if app.library_tab == LibraryTab::Recent {
        collect_recent_tracks(app)
    } else {
        Vec::new()
    };
    let recent_total = recent_tracks.len();

    let content = match app.library_tab {
        LibraryTab::Songs => songs_view(app, query, view, compact).into_any_element(),
        LibraryTab::Favorites => liked_view(app, &query, view).into_any_element(),
        LibraryTab::Recent => recent_view(&query, view, viewport_width, recent_tracks).into_any_element(),
        LibraryTab::Albums => {
            albums_view(&app.tracks, &query, app, view, viewport_width).into_any_element()
        }
        LibraryTab::Artists => {
            artists_view(&app.tracks, &query, app, view, viewport_width).into_any_element()
        }
        LibraryTab::Playlists if cfg!(target_os = "android") => mobile_provider_library(app, view, &renderer),
        LibraryTab::Playlists => queue_view(app, view).into_any_element(),
    };

    let virtualized_tab = matches!(
        app.library_tab,
        LibraryTab::Songs
            | LibraryTab::Favorites
            | LibraryTab::Recent
            | LibraryTab::Playlists
            | LibraryTab::Albums
            | LibraryTab::Artists
    );
    if virtualized_tab {
        div()
            .id(match app.library_tab {
                LibraryTab::Songs => "library-songs-container",
                LibraryTab::Favorites => "library-favorites-container",
                LibraryTab::Recent => "library-recent-container",
                LibraryTab::Albums => "library-albums-container",
                LibraryTab::Artists => "library-artists-container",
                _ => "library-playlists-container",
            })
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .p(px(if compact { 16.0 } else { 32.0 }))
            .when(app.config.player_chrome.floating_transport, |view| {
                if app.library_tab == LibraryTab::Recent {
                    view.pb(px(super::control_glass::FLOAT_RESERVE))
                } else {
                    view.pb_0()
                }
            })
            .gap_4()
            .overflow_hidden()
            .child(header(app, view, recent_total))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_hidden()
                    .child(content),
            )
            .into_any_element()
    } else {
        div()
            .id("library-scroll")
            .size_full()
            .relative()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(px(if compact { 16.0 } else { 32.0 }))
            .gap_6()
            .child(header(app, view, recent_total))
            .child(content)
            .into_any_element()
    }
}

fn header(app: &MusicApp, view: &WeakEntity<MusicApp>, recent_total: usize) -> impl IntoElement {
    let tab_title = match app.library_tab {
        LibraryTab::Songs => crate::i18n::text("ui-local-music-a9531e","本地音乐"),
        LibraryTab::Favorites => crate::i18n::text("ui-local-favorites-66e28b","本地收藏"),
        LibraryTab::Recent => crate::i18n::text("ui-recently-played-c35040","最近播放"),
        LibraryTab::Albums => crate::i18n::text("ui-albums-79eb22","专辑资料库"),
        LibraryTab::Artists => crate::i18n::text("ui-artist-810452","艺术家"),
        LibraryTab::Playlists if cfg!(target_os = "android") =>
            crate::i18n::text("mobile-online-library", "在线资料库"),
        LibraryTab::Playlists => crate::i18n::text("ui-playlists-2a0faa","播放列表"),
    };

    let subtitle = match app.library_tab {
        LibraryTab::Recent => crate::i18n::count("recent-track-count", recent_total, || format!("收录最近播放的 {recent_total} 首曲目")),
        LibraryTab::Favorites => format!(
            "本地文件收藏 · 共 {} 首",
            app.tracks.iter().filter(|track| app.is_local_track_liked(track)).count(),
        ),
        LibraryTab::Playlists if cfg!(target_os = "android") => String::new(),
        _ if cfg!(target_os = "android") => {
            if crate::i18n::locale_tag() == "en" {
                format!("{} tracks", app.tracks.len())
            } else {
                format!("共收录 {} 首曲目", app.tracks.len())
            }
        }
        _ => format!("共收录 {} 首曲目 · 状态: {}", app.tracks.len(), app.status),
    };

    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_2xl()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(text_primary())
                                .child(tab_title),
                        )
                        .child(div().text_sm().text_color(text_secondary())
                            .when(cfg!(target_os = "android"), |item| item.truncate()).child(subtitle)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .children(if cfg!(target_os = "android") && app.library_tab == LibraryTab::Songs {
                            Some(div().id("library-import-audio").flex_none().h(px(44.0)).px_3()
                                .flex().items_center().gap_2().rounded_lg().text_sm().text_color(ACCENT_RED)
                                .active(|button| button.opacity(0.75))
                                .child(themed_icon(icon!(plus), 16.0, ACCENT_RED.into()))
                                .child(crate::i18n::text("mobile-import-audio", "导入歌曲"))
                                .on_click(app_listener(view, |app, _, _, cx| app.choose_audio_files(cx)))
                                .into_any_element())
                        } else if app.library_tab == LibraryTab::Songs {
                            Some(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("library-add-dir-btn")
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .px_4()
                                            .py_2()
                                            .rounded_full()
                                            .cursor_pointer()
                                            .bg(theme::accent_red_muted())
                                            .text_color(ACCENT_RED)
                                            .hover(|s| s.bg(theme::accent_red_active()))
                                            .transition(press_transition())
                                            .active(|s| s.scale(theme::PRESS_STANDARD))
                                            .child(themed_icon(
                                                icon!(folder_plus),
                                                15.0,
                                                ACCENT_RED.into(),
                                            ))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .child(crate::i18n::text("ui-import-folder-c7046b", "导入目录")),
                                            )
                                            .on_mouse_down(gpui::MouseButton::Left, app_listener(view, |this, _, _, cx| {
                                                this.choose_folder(cx)
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("library-rescan-btn")
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .px_4()
                                            .py_2()
                                            .rounded_full()
                                            .cursor_pointer()
                                            .bg(theme::bg_card())
                                            .border_1()
                                            .border_color(border_card())
                                            .text_color(text_primary())
                                            .hover(|s| s.bg(theme::bg_hover()))
                                            .transition(press_transition())
                                            .active(|s| s.scale(theme::PRESS_STANDARD))
                                            .child(themed_icon(
                                                icon!(refresh_cw),
                                                14.0,
                                                text_secondary().into(),
                                            ))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .child(crate::i18n::text("ui-rescan-daf510", "重新扫描")),
                                            )
                                            .on_mouse_down(gpui::MouseButton::Left, app_listener(view, |this, _, _, cx| {
                                                this.rescan_library(cx)
                                            })),
                                    )
                                    .into_any_element(),
                            )
                        } else if app.library_tab == LibraryTab::Recent {
                            Some(
                                div()
                                    .id("clear-recent-plays-btn")
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .px_3p5()
                                    .py_2()
                                    .rounded_full()
                                    .cursor_pointer()
                                    .bg(theme::bg_card())
                                    .border_1()
                                    .border_color(border_card())
                                    .text_color(text_secondary())
                                    .hover(|s| s.bg(theme::bg_hover()).text_color(text_primary()))
                                    .transition(press_transition())
                                    .active(|s| s.scale(theme::PRESS_STANDARD))
                                    .child(themed_icon(icon!(trash_2), 14.0, text_secondary().into()))
                                    .child(div().text_xs().child(crate::i18n::text("ui-clear-history-80e015","清空记录")))
                                    .on_mouse_down(gpui::MouseButton::Left, app_listener(view, |this, _, _, cx| {
                                        this.recent_plays.clear();
                                        cx.notify();
                                    }))
                                    .into_any_element(),
                            )
                        } else {
                            None
                        }),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .when(cfg!(target_os = "android"), |tabs| tabs.flex_wrap())
                .gap_1()
                .p_1()
                .rounded_full()
                .bg(theme::border_card())
                .child(segmented_tab_item(
                    crate::i18n::text("ui-local-tracks-f9c673","本地歌曲"),
                    icon!(music),
                    app.library_tab == LibraryTab::Songs,
                    app_listener(view, |this, _, _, cx| {
                        this.show_library_tab(LibraryTab::Songs, cx)
                    }),
                ))
                .child(segmented_tab_item(
                    crate::i18n::text("ui-my-favorites-9385bf","我的收藏"),
                    icon!(heart),
                    app.library_tab == LibraryTab::Favorites,
                    app_listener(view, |this, _, _, cx| {
                        this.show_library_tab(LibraryTab::Favorites, cx)
                    }),
                ))
                .child(segmented_tab_item(
                    crate::i18n::text("ui-recently-played-c35040","最近播放"),
                    icon!(history),
                    app.library_tab == LibraryTab::Recent,
                    app_listener(view, |this, _, _, cx| {
                        this.show_library_tab(LibraryTab::Recent, cx)
                    }),
                ))
                .child(segmented_tab_item(
                    crate::i18n::text("ui-album-9e0707","专辑"),
                    icon!(disc_3),
                    app.library_tab == LibraryTab::Albums,
                    app_listener(view, |this, _, _, cx| {
                        this.show_library_tab(LibraryTab::Albums, cx)
                    }),
                ))
                .child(segmented_tab_item(
                    crate::i18n::text("ui-artist-810452","艺术家"),
                    icon!(users_round),
                    app.library_tab == LibraryTab::Artists,
                    app_listener(view, |this, _, _, cx| {
                        this.show_library_tab(LibraryTab::Artists, cx)
                    }),
                ))
                .children((!cfg!(target_os = "android") || app.has_online_plugins).then(|| {
                    segmented_tab_item(
                        if cfg!(target_os = "android") {
                            crate::i18n::text("mobile-online-library", "在线资料库")
                        } else {
                            crate::i18n::text("ui-playlists-2a0faa", "播放列表")
                        },
                        icon!(list_music),
                        app.library_tab == LibraryTab::Playlists,
                        app_listener(view, |this, _, _, cx| {
                            this.show_library_tab(LibraryTab::Playlists, cx)
                        }),
                    )
                })),
        )
}

fn mobile_provider_library<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    renderer: &WeakEntity<V>,
) -> gpui::AnyElement {
    use crate::plugin::{
        abi::{MediaCollectionKind, MediaCollectionRef, PluginCapability},
        accounts::PluginAccountSessionStatus,
    };
    use crate::i18n::{count, text};

    let mut tools = div().flex().flex_none().flex_wrap().gap_2();
    let tile = |id: &'static str, label: &'static str, glyph| {
        div().id(id).h(px(44.0)).px_3().rounded_lg().flex().items_center().gap_2()
            .bg(theme::bg_card()).text_sm().text_color(text_primary())
            .active(|tile| tile.opacity(0.75))
            .child(themed_icon(glyph, 16.0, text_secondary().into())).child(label)
    };

    if !app.online_authenticated {
        return div().size_full().flex().flex_col().items_center().justify_center().gap_3()
            .child(themed_icon(icon!(list_music), 32.0, text_tertiary().into()))
            .child(div().text_sm().text_color(text_secondary())
                .child(text("mobile-online-library-sign-in", "登录音乐平台后查看你的在线资料库。")))
            .child(tile("mobile-online-library-sign-in", text("mobile-online-library-login", "登录平台"), icon!(user))
                .on_click(app_listener(view, |app, _, _, cx| {
                    app.open_modal(super::components::modal::GlobalModal::ServiceAuth, cx);
                })))
            .into_any_element();
    }

    let summaries = crate::plugin::accounts::service_summaries().unwrap_or_default();
    let has_cloud = summaries.iter().filter(|service| service.enabled).any(|service| {
        service.providers.iter().any(|provider| provider.accounts.iter().any(|account| {
            account.state == PluginAccountSessionStatus::Authenticated
                && account.capabilities.contains(&PluginCapability::CloudLibrary)
        }))
    });
    let labels: HashMap<_, _> = summaries.into_iter().flat_map(|service| {
        service.providers.into_iter().map(|provider| (provider.provider_id, provider.display_name))
    }).collect();
    tools = tools.child(tile("mobile-online-liked", text("ui-liked-songs-ce676b", "我喜欢的音乐"), icon!(heart))
        .on_click(app_listener(view, |app, _, _, cx| app.load_and_show_user_favorite_playlist(cx))));
    if has_cloud {
        tools = tools.child(tile("mobile-online-cloud", text("ui-my-music-cloud-6abf4a", "我的音乐网盘"), icon!(cloud))
            .on_click(app_listener(view, |app, _, _, cx| app.load_and_show_cloud_library(cx))));
    }
    tools = tools.child(tile("mobile-online-refresh", text("ui-sync-dcfe51", "同步"), icon!(refresh_cw))
        .on_click(app_listener(view, |app, _, _, cx| app.refresh_saved_online_playlists(false, cx))));

    #[derive(Clone, Copy)]
    enum Row { Heading(&'static str), Playlist(usize) }
    let mut rows = Vec::with_capacity(app.online_user_playlists.len() + 2);
    for (editable, heading) in [
        (true, text("ui-created-playlists-082691", "创建的歌单")),
        (false, text("ui-saved-playlists-006d22", "收藏的歌单")),
    ] {
        let first = rows.len();
        rows.push(Row::Heading(heading));
        rows.extend(app.online_user_playlists.iter().enumerate().filter_map(|(index, (_, playlist))| {
            (playlist.editable == editable).then_some(Row::Playlist(index))
        }));
        if rows.len() == first + 1 {
            rows.pop();
        }
    }
    let view = view.clone();
    let renderer = renderer.clone();
    let mut page = div().size_full().flex().flex_col().gap_2().child(tools);
    if rows.is_empty() {
        return page.child(div().flex_1().flex().flex_col().items_center().justify_center().gap_3()
            .child(themed_icon(icon!(list_music), 32.0, text_tertiary().into()))
            .child(div().text_sm().text_color(text_secondary())
                .child(text("mobile-online-library-empty", "暂无已同步的在线歌单。"))))
            .into_any_element();
    }
    page = page.child(uniform_list("mobile-online-playlists", rows.len(), move |range, _, cx| {
        range.map(|index| {
            let row = div().id(("mobile-online-playlist-row", index)).w_full().h(px(60.0))
                .flex().items_center().gap_3().px_2();
            let Row::Playlist(playlist_index) = rows[index] else {
                let Row::Heading(label) = rows[index] else { unreachable!() };
                return row.text_sm().font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(text_secondary()).child(label).into_any_element();
            };
            let Some((route, playlist)) = view.upgrade().and_then(|app| {
                app.read(cx).online_user_playlists.get(playlist_index).cloned()
            }) else { return row.into_any_element() };
            let label = labels.get(&route.provider_id).cloned().unwrap_or_else(|| route.provider_id.clone());
            let tracks = playlist.track_count.unwrap_or(0) as usize;
            let subtitle = count("tracks-count", tracks, || format!("共 {tracks} 首歌曲"));
            let cover = image_cache::render_remote_cover_with_sink(
                playlist.cover_url.as_deref(), 42.0, 42.0, 7.0, &renderer, cx,
            );
            row.rounded_lg().active(|row| row.bg(theme::bg_hover()))
                .child(cover)
                .child(div().flex_1().min_w(px(0.0)).flex().flex_col().gap_1()
                    .child(div().text_sm().truncate().child(playlist.name.clone()))
                    .child(div().text_xs().text_color(text_secondary()).truncate()
                        .child(format!("{label} · {subtitle}"))))
                .child(themed_icon(icon!(chevron_right), 16.0, text_tertiary().into()))
                .on_click(app_listener(&view, move |app, _, _, cx| {
                    app.load_and_show_online_playlist(
                        route.clone(),
                        MediaCollectionRef {
                            provider_id: route.provider_id.clone(),
                            kind: MediaCollectionKind::Playlist,
                            source_id: playlist.source_id.clone(),
                        },
                        playlist.name.clone(),
                        subtitle.to_string(),
                        playlist.cover_url.clone(),
                        cx,
                    );
                }))
                .into_any_element()
        }).collect::<Vec<_>>()
    }).with_item_height(px(60.0)).flex_1().min_h(px(0.0)).w_full());
    page.into_any_element()
}

fn segmented_tab_item<F>(
    label: &'static str,
    icon: &'static str,
    active: bool,
    on_click: F,
) -> impl IntoElement
where
    F: Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
{
    div()
        .id(SharedString::from(format!("seg-{label}")))
        .flex()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_1p5()
        .rounded_full()
        .cursor_pointer()
        .bg(if active {
            theme::TEXT_WHITE.into()
        } else {
            theme::transparent()
        })
        .hover(|s| s.opacity(if active { 1.0 } else { 0.85 }))
        .transition(press_transition())
        .active(|s| s.scale(theme::PRESS_STANDARD))
        .child(themed_icon(
            icon,
            14.0,
            if active {
                ACCENT_RED.into()
            } else {
                theme::text_tertiary().into()
            },
        ))
        .child(
            div()
                .text_xs()
                .font_weight(if active {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(if active { text_primary() } else { text_secondary() })
                .child(label),
        )
        .on_mouse_down(gpui::MouseButton::Left, on_click)
}

/// 曲目表头（本地/在线共用同一套列规格，仅文案不同）。
fn track_table_header(title_label: &'static str, artist_label: &'static str) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .px_4()
        .py_2()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(text_tertiary())
        .child(div().w(px(36.0)).child("#"))
        .child(div().flex_1().min_w(px(0.0)).child(title_label))
        .child(div().flex_1().min_w(px(110.0)).max_w(px(240.0)).child(artist_label))
        .child(div().flex_1().min_w(px(110.0)).max_w(px(260.0)).child(crate::i18n::text("ui-album-9e0707", "专辑")))
        .child(div().w(px(64.0)).child(crate::i18n::text("ui-duration-04a95e", "时长")))
        .child(div().w(px(80.0)).child(crate::i18n::text("ui-actions-ed31fb", "操作")))
}

fn song_table_header() -> impl IntoElement {
    track_table_header(crate::i18n::text("ui-title-c3405f","标题"), crate::i18n::text("ui-artist-f9b6bb","艺人"))
}

fn search_scope_label(scope: &SearchScope, labels: &std::collections::BTreeMap<String, String>) -> String {
    match scope {
        SearchScope::Online => crate::i18n::text("search-scope-online", "全部在线平台").into(),
        SearchScope::Local => crate::i18n::text("search-scope-local", "本地曲库").into(),
        SearchScope::Platform(provider) => labels.get(provider).cloned().unwrap_or_else(|| provider.clone()),
    }
}

fn search_page<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    renderer: WeakEntity<V>,
    width: f32,
) -> gpui::AnyElement {
    let labels = crate::plugin::management::provider_display_labels();
    let query = normalized_query(&app.search);
    let is_local = app.search_scope == SearchScope::Local;
    let local = if is_local && !query.is_empty() {
        matching_track_indices(&app.tracks, &query).unwrap_or_default()
    } else {
        Arc::<[usize]>::default()
    };
    let count = if is_local { local.len() } else { app.online_search_results.len() };
    let failed = app.online_search_failed || !app.online_search_failed_providers.is_empty();
    let status = if query.is_empty() {
        crate::i18n::text("search-page-empty-query", "输入歌名、艺人或专辑").into()
    } else if app.online_search_loading {
        crate::i18n::text("search-page-loading", "正在搜索…").into()
    } else if failed && !is_local && count == 0 {
        crate::i18n::text("search-page-unavailable", "当前平台暂不可用，请重试或切换搜索范围").into()
    } else if count == 0 {
        crate::i18n::text("search-page-no-results", "没有找到匹配的歌曲").into()
    } else {
        crate::i18n::count("tracks-count", count, || format!("{count} 首"))
    };
    let layout = RecentTableLayout::for_viewport(width);
    let mut page = div().id("platform-search-page").relative().size_full()
        .flex().flex_col().p(px(if cfg!(target_os = "android") { 16.0 } else { 32.0 }))
        .when(!cfg!(target_os = "android") && app.config.player_chrome.floating_transport, |page| page.pb(px(super::control_glass::FLOAT_RESERVE)))
        .gap_4().overflow_hidden()
        .child(div().flex().flex_none().items_center().justify_between().gap_3()
            .child(div().min_w(px(0.0)).flex().flex_col().gap_1()
                .child(div().text_2xl().font_weight(gpui::FontWeight::BOLD)
                    .text_color(text_primary()).child(crate::i18n::text("search-page-title", "搜索")))
                .child(div().text_sm().text_color(text_secondary()).child(status.clone())))
            .child(div().id("search-scope-select").flex().flex_none().items_center().gap_2()
                .px_3().py_2().rounded_lg().bg(theme::bg_card()).border_1().border_color(border_card())
                .cursor_pointer().hover(|style| style.bg(theme::bg_hover()))
                .child(div().text_xs().text_color(text_tertiary()).child(crate::i18n::text("search-scope-label", "搜索范围")))
                .child(div().text_sm().text_color(text_primary()).child(search_scope_label(&app.search_scope, &labels)))
                .child(themed_icon(icon!(chevron_down),14.0,text_secondary().into()))
                .on_mouse_down(gpui::MouseButton::Left, app_listener(view, |app, _, _, cx| app.toggle_search_scope_menu(cx)))));
    if count == 0 {
        page = page.child(div().flex_1().min_h(px(0.0)).flex().flex_col()
            .items_center().justify_center().gap_3().text_sm().text_color(text_tertiary())
            .child(themed_icon(icon!(search), 25.0, text_tertiary().into()))
            .child(status));
    } else {
        let owner = view.clone();
        let labels = std::sync::Arc::new(labels.clone());
        let generation = app.online_search_generation;
        page = page.child(layout.header()).child(
            div().flex_1().min_h(px(0.0)).overflow_hidden().child(
                uniform_list(SharedString::from(format!("platform-search-rows-{generation}")), count,
                    move |range: Range<usize>, _window, cx| {
                        owner.update(cx, |app, cx| {
                            range.map(|index| {
                                if app.online_search_generation != generation {
                                    return div().h(px(52.0)).into_any_element();
                                }
                                if is_local {
                                    if let Some(track) = local.get(index).and_then(|index| app.tracks.get(*index)) {
                                        let current = app.snapshot.current_track.as_ref().is_some_and(|t| t.id == track.id);
                                        return song_table_row_with_layout(index+1, track, current,
                                            app.artwork_display_bytes(track.id), app.track_liked_state(track), &owner, Some(layout));
                                    }
                                } else if let Some((route, track)) = app.online_search_results.get(index) {
                                    return platform_search_row(index+1, track, route, layout,
                                        labels.get(&route.provider_id).map(String::as_str).unwrap_or(&route.provider_id),
                                        app.is_online_track_liked(route, &track.source), &owner, &renderer, cx).into_any_element();
                                }
                                div().h(px(52.0)).into_any_element()
                            }).collect()
                        }).unwrap_or_default()
                    }
                ).size_full(),
            ),
        );
    }
    if app.search_scope_dropdown_open {
        let options = [SearchScope::Local, SearchScope::Online].into_iter()
            .chain(labels.keys().cloned().map(SearchScope::Platform));
        page = page.child(div().id("search-scope-dismiss").absolute().inset_0().occlude()
                .on_mouse_down(gpui::MouseButton::Left, app_listener(view, |app, _, _, cx| {
                    cx.stop_propagation();
                    app.toggle_search_scope_menu(cx);
                })))
            .child(div().id("search-scope-dropdown").absolute().top(px(88.0)).right(px(32.0)).occlude()
                .w(px(216.0)).max_h(px(224.0)).overflow_y_scroll()
                .flex().flex_col().gap_1().p_1p5().rounded_xl()
                .bg(theme::bg_card()).border_1().border_color(border_card())
                .children(options.enumerate().map(|(index, scope)| {
                    let selected = scope == app.search_scope;
                    div().id(("search-scope-option", index)).flex().flex_none().items_center().justify_between()
                        .px_3().py_2().rounded_md().cursor_pointer().text_sm()
                        .text_color(if selected { ACCENT_RED } else { text_primary() })
                        .bg(if selected { theme::accent_red_muted() } else { theme::transparent() })
                        .hover(|style| style.bg(theme::bg_hover()))
                        .child(search_scope_label(&scope, &labels))
                        .children(selected.then(|| themed_icon(icon!(check), 14.0, ACCENT_RED.into())))
                        .on_mouse_down(gpui::MouseButton::Left, app_listener(view, move |app, _, _, cx| {
                            cx.stop_propagation();
                            app.select_search_scope(scope.clone(), cx);
                        }))
                })));
    }
    page.into_any_element()
}

fn platform_search_row<V: 'static>(
    index: usize,
    track: &crate::plugin::abi::RemoteTrack,
    route: &PluginRoute,
    layout: RecentTableLayout,
    provider_name: &str,
    is_liked: bool,
    view: &WeakEntity<MusicApp>,
    renderer: &WeakEntity<V>,
    cx: &mut gpui::App,
) -> impl IntoElement {
    let play_track = track.clone();
    let play_route = route.clone();
    let like_track = track.clone();
    let like_route = route.clone();
    let can_like = crate::plugin::management::supports_like_sync(&route.plugin_id, &route.provider_id);
    div().flex().w_full().h(px(52.0)).items_center().px_4()
        .gap(px(RecentTableLayout::GAP)).rounded_lg()
        .hover(|style| style.bg(theme::bg_hover()))
        .child(div().flex_none().w(px(RecentTableLayout::INDEX)).text_xs()
            .text_color(text_tertiary()).child(format!("{index:02}")))
        .child(div().flex_1().min_w(px(0.0)).flex().items_center().gap_3()
            .child(div().flex_none().child(image_cache::render_remote_cover_with_sink(track.cover_url.as_deref(),36.0,36.0,6.0,renderer,cx)))
            .child(div().min_w(px(0.0)).flex().flex_col()
                .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).truncate()
                    .text_color(text_primary()).child(track.title.clone()))
                .child(div().text_xs().text_color(text_tertiary()).truncate().child(provider_name.to_string()))))
        .child(div().flex_none().w(px(layout.artist)).text_sm().truncate().text_color(text_secondary()).child(track.artists.join(" / ")))
        .children(layout.album.map(|width| div().flex_none().w(px(width)).text_sm().truncate().text_color(text_secondary()).child(track.album.clone())))
        .child(div().flex_none().w(px(RecentTableLayout::DURATION)).text_xs().text_right().text_color(text_tertiary())
            .child(track.duration_ms.map(format_time).unwrap_or_else(|| "—".into())))
        .child(div().flex_none().w(px(RecentTableLayout::ACTIONS)).flex().items_center().gap_1()
            .children(can_like.then(|| div().flex_none().size(px(28.0)).flex().items_center().justify_center()
                .rounded_full().cursor_pointer().hover(|style| style.bg(theme::bg_active()))
                .child(if is_liked {
                    lucide_gpui::filled_icon(icon!(heart), 14.0, ACCENT_RED.into()).into_any_element()
                } else {
                    themed_icon(icon!(heart), 14.0, text_tertiary().into()).into_any_element()
                }).on_mouse_down(gpui::MouseButton::Left, app_listener(view, move |app, _, _, cx| {
                    cx.stop_propagation();
                    app.toggle_online_track_liked(like_route.clone(), like_track.clone(), cx);
                }))))
            .child(div().flex_none().size(px(28.0)).flex().items_center().justify_center()
                .rounded_full().cursor_pointer().bg(theme::accent_red_muted())
                .hover(|style| style.bg(theme::accent_red_active()))
                .child(themed_icon(icon!(play), 13.0, ACCENT_RED.into()))))
        .cursor_pointer()
        .on_mouse_down(gpui::MouseButton::Left, app_listener(view, move |app, _, _, cx| {
            app.play_online_search_result(play_route.clone(), play_track.clone(), cx)
        }))
}

fn songs_view(
    app: &MusicApp,
    query: &str,
    view: &WeakEntity<MusicApp>,
    compact: bool,
) -> impl IntoElement {
    let matching_indices_for_rows = matching_track_indices(&app.tracks, query);
    let count = matching_indices_for_rows.as_ref().map_or(app.tracks.len(), |indices| indices.len());
    if count == 0 {
        if cfg!(target_os = "android") && query.is_empty() {
            return div().size_full().flex().items_center().justify_center().text_sm()
                .text_color(text_secondary())
                .child(crate::i18n::text("mobile-local-empty", "还没有本地歌曲，点击「导入歌曲」选择文件。"))
                .into_any_element();
        }
        return empty_filter_state().into_any_element();
    }
    let view_clone = view.clone();
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_2()
        .overflow_hidden()
        .children((!compact).then(song_table_header))
        .child(
            div().flex_1().min_h(px(0.0)).overflow_hidden().child(
                super::control_glass::dock_list(
                    "library-song-table-vlist",
                    count,
                    !cfg!(target_os = "android") && app.config.player_chrome.floating_transport,
                    if compact { 56.0 } else { 52.0 },
                    move |range: Range<usize>, _window, cx| {
                        view_clone
                            .update(cx, |this, _cx| {
                                let mut items = Vec::with_capacity(range.end - range.start);
                                for idx in range {
                                    let track_index = matching_indices_for_rows
                                        .as_ref()
                                        .map_or(idx, |indices| indices[idx]);
                                    if let Some(track) = this.tracks.get(track_index) {
                                        let track_id = track.id;
                                        let is_current = this
                                            .snapshot
                                            .current_track
                                            .as_ref()
                                            .is_some_and(|t| t.id == track_id);
                                        let artwork = this.artwork_display_bytes(track_id);
                                        if compact {
                                            items.push(compact_song_row(track, is_current, &view_clone));
                                            continue;
                                        }
                                        items.push(song_table_row(
                                            idx + 1,
                                            track,
                                            is_current,
                                            artwork,
                                            this.track_liked_state(track),
                                            &view_clone,
                                        ));
                                    }
                                }
                                items
                            })
                            .unwrap_or_default()
                    },
                )
                .track_scroll(app.library_scroll_handle.clone())
                .size_full(),
            ),
        )
        .into_any_element()
}

fn compact_song_row(track: &Track, current: bool, view: &WeakEntity<MusicApp>) -> gpui::AnyElement {
    let id = track.id;
    div().id(SharedString::from(format!("compact-song-{id}")))
        .w_full().h(px(56.0)).px_2().rounded_lg()
        .flex().items_center().gap_3()
        .when(current, |row| row.bg(theme::accent_red_muted()))
        .active(|row| row.opacity(0.75))
        .child(themed_icon(icon!(music), 19.0, ACCENT_RED.into()))
        .child(div().flex_1().min_w(px(0.0)).flex().flex_col().gap_0p5()
            .child(div().truncate().text_sm().font_weight(gpui::FontWeight::MEDIUM).child(track.title.clone()))
            .child(div().truncate().text_xs().text_color(text_secondary())
                .child(crate::i18n::artist(&track.artist).to_owned())))
        .child(div().flex_none().text_xs().text_color(text_tertiary()).child(format_time(track.duration_ms)))
        .child(themed_icon(icon!(play), 15.0, text_tertiary().into()))
        .on_click(app_listener(view, move |app, _, _, cx| app.play_track(id, cx)))
        .into_any_element()
}

/// Purely local music favorites. Online hearts belong to the provider and
/// appear in that provider's "Liked" playlist, never in this local library.
fn liked_view(
    app: &MusicApp,
    query: &str,
    view: &WeakEntity<MusicApp>,
) -> impl IntoElement {
    let entries: Arc<Vec<Track>> = Arc::new(
        app.tracks
            .iter()
            .filter(|track| app.is_local_track_liked(track) && track_matches_query(track, query))
            .cloned()
            .collect(),
    );
    if entries.is_empty() {
        return div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(themed_icon(icon!(heart), 22.0, text_tertiary().into()))
            .child(
                div()
                    .text_base()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(text_primary())
                    .child(crate::i18n::text("ui-no-local-favorites-d5b512", "暂无本地收藏")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(text_tertiary())
                    .child(crate::i18n::text("ui-local-favorites-are-saved-here-find-online-f-c3ff43", "本地文件的红心保存在播放器；在线歌曲请查看对应平台的喜欢歌单")),
            )
            .into_any_element();
    }

    let count = entries.len();
    let view_clone = view.clone();
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_2()
        .overflow_hidden()
        .child(song_table_header())
        .child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .overflow_hidden()
                .child(
                    super::control_glass::dock_list(
                        "library-liked-table-vlist",
                        count,
                        app.config.player_chrome.floating_transport,
                        52.0,
                        move |range: Range<usize>, _window, cx| {
                            view_clone
                                .update(cx, |app, _| {
                                    let mut rows = Vec::with_capacity(range.end - range.start);
                                    for index in range {
                                        if let Some(track) = entries.get(index) {
                                            let active = app
                                                .snapshot
                                                .current_track
                                                .as_ref()
                                                .is_some_and(|current| current.id == track.id);
                                            rows.push(song_table_row(
                                                index + 1,
                                                track,
                                                active,
                                                app.artwork_display_bytes(track.id),
                                                Some(true),
                                                &view_clone,
                                            ));
                                        } else {
                                            rows.push(div().h(px(52.0)).into_any_element());
                                        }
                                    }
                                    rows
                                })
                                .unwrap_or_default()
                        },
                    )
                    .size_full(),
                ),
        )
        .into_any_element()
}

#[derive(Clone, Copy)]
struct RecentTableLayout {
    artist: f32,
    album: Option<f32>,
}

impl RecentTableLayout {
    const PAGE_PADDING: f32 = 64.0;
    const ROW_PADDING: f32 = 32.0;
    const INDEX: f32 = 24.0;
    const DURATION: f32 = 44.0;
    const ACTIONS: f32 = 66.0;
    const GAP: f32 = 12.0;

    fn for_viewport(viewport: f32) -> Self {
        let content = (viewport - Self::PAGE_PADDING).max(0.0);
        let show_album = content >= 640.0;
        let gaps = if show_album { 5.0 } else { 4.0 };
        let flexible = (content
            - Self::ROW_PADDING
            - Self::INDEX
            - Self::DURATION
            - Self::ACTIONS
            - gaps * Self::GAP)
            .max(0.0);
        Self {
            artist: (flexible * if show_album { 0.26 } else { 0.32 }).min(240.0),
            album: show_album.then_some((flexible * 0.30).min(280.0)),
        }
    }

    fn header(self) -> gpui::Div {
        div()
            .flex()
            .items_center()
            .px_4()
            .py_2()
            .gap(px(Self::GAP))
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(text_tertiary())
            .child(div().flex_none().w(px(Self::INDEX)).child("#"))
            .child(div().flex_1().min_w(px(0.0)).child(crate::i18n::text("ui-title-c3405f", "标题")))
            .child(div().flex_none().w(px(self.artist)).truncate().child(crate::i18n::text("ui-artist-f9b6bb", "艺人")))
            .children(self.album.map(|width| div().flex_none().w(px(width)).truncate().child(crate::i18n::text("ui-album-9e0707", "专辑"))))
            .child(div().flex_none().w(px(Self::DURATION)).text_right().child(crate::i18n::text("ui-duration-04a95e", "时长")))
            .child(div().flex_none().w(px(Self::ACTIONS)).child(crate::i18n::text("ui-actions-ed31fb", "操作")))
    }
}

fn collect_recent_tracks(app: &MusicApp) -> Vec<Track> {
    // One O(n) index build replaces the previous per-row `tracks.iter().find` scan.
    let track_index: HashMap<TrackId, usize> = app
        .tracks
        .iter()
        .enumerate()
        .map(|(index, track)| (track.id, index))
        .collect();
    let mut seen_keys = std::collections::HashSet::new();
    let mut recent_tracks: Vec<Track> = Vec::new();
    for id in &app.recent_plays {
        let track = track_index
            .get(id)
            .map(|&index| app.tracks[index].clone())
            .or_else(|| app.online_track_cache.get(id).cloned());
        if let Some(track) = track {
            let key = (
                track.title.trim().to_lowercase(),
                track.artist.trim().to_lowercase(),
            );
            if seen_keys.insert(key) {
                recent_tracks.push(track);
            }
        }
    }

    recent_tracks
}

fn recent_view(
    query: &str,
    view: &WeakEntity<MusicApp>,
    viewport_width: f32,
    recent_tracks: Vec<Track>,
) -> impl IntoElement {
    let filtered_tracks: Vec<Track> = if query.is_empty() {
        recent_tracks
    } else {
        recent_tracks
            .into_iter()
            .filter(|track| track_matches_query(track, query))
            .collect()
    };

    let count = filtered_tracks.len();

    if count == 0 {
        return div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                div()
                    .size(px(48.0))
                    .rounded_full()
                    .bg(theme::bg_canvas())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(themed_icon(icon!(history), 22.0, text_tertiary().into())),
            )
            .child(
                div()
                    .text_base()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(text_primary())
                    .child(if query.is_empty() {
                        crate::i18n::text("ui-no-recent-playback-b58d40","暂无最近播放记录")
                    } else {
                        crate::i18n::text("ui-no-matching-playback-history-c696b1","未找到匹配的播放历史")
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(text_tertiary())
                    .child(if query.is_empty() {
                        crate::i18n::text("ui-tracks-appear-here-after-you-play-them-b22779","播放歌曲后将自动沉淀足迹，方便随时重温")
                    } else {
                        crate::i18n::text("ui-try-a-different-search-term-e8a4a8","尝试更换关键词重新搜索")
                    }),
            )
            .into_any_element();
    }

    let layout = RecentTableLayout::for_viewport(viewport_width);
    let tracks_arc = std::sync::Arc::new(filtered_tracks);
    let view_clone = view.clone();

    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_2()
        .overflow_hidden()
        .child(layout.header())
        .child(
            div().flex_1().min_h(px(0.0)).overflow_hidden().child(
                uniform_list(
                    "library-recent-table-vlist",
                    count,
                    move |range: Range<usize>, _window, cx| {
                        let tracks = tracks_arc.clone();
                        view_clone
                            .update(cx, |this, _cx| {
                                let mut items = Vec::with_capacity(range.end - range.start);
                                for idx in range {
                                    if let Some(track) = tracks.get(idx) {
                                        let track_id = track.id;
                                        let is_current = this
                                            .snapshot
                                            .current_track
                                            .as_ref()
                                            .is_some_and(|t| t.id == track_id);
                                        let artwork = this.artwork_display_bytes(track_id);
                                        items.push(song_table_row_with_layout(
                                            idx + 1,
                                            track,
                                            is_current,
                                            artwork,
                                            this.track_liked_state(track),
                                            &view_clone,
                                            Some(layout),
                                        ));
                                    }
                                }
                                items
                            })
                            .unwrap_or_default()
                    },
                )
                .size_full(),
            ),
        )
        .into_any_element()
}

fn song_table_row(
    index: usize,
    track: &Track,
    is_current: bool,
    artwork: Option<std::sync::Arc<[u8]>>,
    liked: Option<bool>,
    view: &gpui::WeakEntity<MusicApp>,
) -> gpui::AnyElement {
    song_table_row_with_layout(index, track, is_current, artwork, liked, view, None)
}

fn song_table_row_with_layout(
    index: usize,
    track: &Track,
    is_current: bool,
    artwork: Option<std::sync::Arc<[u8]>>,
    liked: Option<bool>,
    view: &gpui::WeakEntity<MusicApp>,
    recent: Option<RecentTableLayout>,
) -> gpui::AnyElement {
    let track_id = track.id;

    let cover = if let Some(bytes) = artwork {
        img(image_cache::encoded_png(bytes))
            .render_to_bounds()
            .size(px(38.0))
            .rounded_md()
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    } else {
        let (c1, c2) = elegant_gradient_for(track_id);
        div()
            .size(px(38.0))
            .rounded_md()
            .bg(linear_gradient(
                135.0,
                linear_color_stop(c1, 0.0),
                linear_color_stop(c2, 1.0),
            ))
            .flex()
            .items_center()
            .justify_center()
            .child(themed_icon(
                icon!(music),
                16.0,
                dark::white(0.85),
            ))
            .into_any_element()
    };

    let (artist_width, album_width) = recent.map_or((None, Some(None)), |layout| {
        (Some(layout.artist), layout.album.map(Some))
    });
    let meta_cell = |text: &str, width: Option<f32>, max_width: f32| {
        div()
            .when_some(width, |item, width| item.flex_none().w(px(width)))
            .when(width.is_none(), |item| item.flex_1().min_w(px(110.0)).max_w(px(max_width)))
            .text_sm()
            .text_color(text_secondary())
            .truncate()
            .child(text.to_owned())
    };
    let view_add = view.clone();
    let view_like = view.clone();
    let view_play = view.clone();

    div()
        .id(SharedString::from(format!("library-track-{track_id}")))
        .w_full()
        .h(px(52.0))
        .flex()
        .items_center()
        .px_4()
        .when(recent.is_some(), |row| row.gap(px(RecentTableLayout::GAP)))
        .py_1p5()
        .rounded_lg()
        .cursor_pointer()
        .bg(if is_current {
            theme::accent_red_muted()
        } else {
            theme::transparent()
        })
        .when(!cfg!(target_os = "android"), |row| row.hover(|style| style.bg(theme::bg_hover())))
        .transition(press_transition())
        .active(|s| s.scale(theme::PRESS_SUBTLE))
        .child(
            div()
                .w(px(recent.map_or(36.0, |_| RecentTableLayout::INDEX)))
                .when(recent.is_some(), |col| col.flex_none())
                .flex()
                .items_center()
                .child(if is_current {
                    themed_icon(icon!(play), 13.0, ACCENT_RED.into()).into_any_element()
                } else {
                    div()
                        .text_xs()
                        .text_color(text_tertiary())
                        .child(format!("{index:02}"))
                        .into_any_element()
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap_3()
                .child(div().flex_none().child(cover))
                .child(
                    div()
                        .min_w(px(0.0))
                        .text_sm()
                        .font_weight(if is_current {
                            gpui::FontWeight::BOLD
                        } else {
                            gpui::FontWeight::MEDIUM
                        })
                        .text_color(if is_current { ACCENT_RED } else { text_primary() })
                        .truncate()
                        .child(track.title.clone()),
                ),
        )
        .child(meta_cell(&track.artist, artist_width, 240.0))
        .children(album_width.map(|width| meta_cell(&track.album, width, 260.0)))
        .child(
            div()
                .w(px(recent.map_or(64.0, |_| RecentTableLayout::DURATION)))
                .when(recent.is_some(), |col| col.flex_none().text_right())
                .text_xs()
                .text_color(text_tertiary())
                .child(format_time(track.duration_ms)),
        )
        .child(
            div().w(px(recent.map_or(80.0, |_| RecentTableLayout::ACTIONS))).flex().items_center().gap_1()
            .when(recent.is_some(), |col| col.flex_none())
            .children(liked.map(|is_liked| {
                div()
                    .id(SharedString::from(format!("lib-like-{track_id}")))
                    .size(px(26.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(if is_liked {
                        theme::accent_red_muted()
                    } else {
                        theme::transparent()
                    })
                    .hover(|style| style.bg(theme::bg_hover()))
                    .child(if is_liked {
                        lucide_gpui::filled_icon(icon!(heart), 14.0, ACCENT_RED.into())
                            .into_any_element()
                    } else {
                        themed_icon(icon!(heart), 14.0, text_tertiary().into())
                            .into_any_element()
                    })
                    .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = view_like.update(cx, |this, cx| {
                            this.toggle_track_liked_by_id(track_id, cx);
                        });
                    })
            }))
            .child(
                div()
                    .id(SharedString::from(format!("lib-add-q-{track_id}")))
                    .size(px(26.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .hover(|s| s.bg(theme::bg_active()))
                    .transition(theme::hover_transition())
                    .child(themed_icon(
                        icon!(plus),
                        14.0,
                        theme::text_tertiary().into(),
                    ))
                    .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = view_add.update(cx, |this, cx| {
                            this.add_to_queue(track_id, cx);
                        });
                    }),
            ),
        )
        // A row press is the play action. Inline heart/queue buttons stop
        // propagation, so only the row itself starts playback.
        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
            let _ = view_play.update(cx, |this, cx| this.play_track(track_id, cx));
        })
        .into_any_element()
}

/// Poster/circle grid geometry for the virtualized album & artist tabs.
const ALBUM_CARD_MIN: f32 = 144.0;
const ALBUM_CARD_ROW_GAP: f32 = 24.0;
const ARTIST_CARD_SIZE: f32 = 140.0;
const ARTIST_CARD_ROW_GAP: f32 = 32.0;
const ARTIST_ROW_HEIGHT: f32 = 224.0;

/// Virtualized poster grid: only the visible rows build their cards, so thousand-album
/// libraries no longer rebuild the entire tree on every artwork/notify pass.
fn albums_view(
    tracks: &[Track],
    query: &str,
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    viewport_width: f32,
) -> impl IntoElement {
    let mut albums: Vec<(String, String, TrackId, usize)> = Vec::new();
    let mut album_indices: HashMap<String, usize> = HashMap::new();
    for track in tracks {
        if !track_matches_query(track, query) {
            continue;
        }
        let display_name = if track.album.trim().is_empty() {
            crate::i18n::text("ui-unknown-album-a3ef1e","未知专辑")
        } else {
            track.album.as_str()
        };
        if let Some(&index) = album_indices.get(display_name) {
            albums[index].3 += 1;
        } else {
            album_indices.insert(display_name.to_owned(), albums.len());
            albums.push((display_name.to_owned(), track.artist.clone(), track.id, 1));
        }
    }

    if albums.is_empty() {
        return empty_filter_state().into_any_element();
    }

    let usable = (viewport_width - 64.0).max(1.0);
    let preferred_min = (usable * 0.16).clamp(ALBUM_CARD_MIN, 190.0);
    let cols = (((usable + ALBUM_CARD_ROW_GAP) / (preferred_min + ALBUM_CARD_ROW_GAP))
        .floor() as usize).clamp(1, 8);
    let card_size = ((usable - (cols - 1) as f32 * ALBUM_CARD_ROW_GAP) / cols as f32)
        .floor().clamp(1.0, 228.0);
    let row_height = card_size + 78.0;
    let rows = albums.len().div_ceil(cols);
    let albums = std::sync::Arc::new(albums);
    let view_weak = view.clone();

    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_2()
        .overflow_hidden()
        .child(
            div().flex_1().min_h(px(0.0)).overflow_hidden().child(
                super::control_glass::dock_list(
                    "library-albums-vlist",
                    rows,
                    app.config.player_chrome.floating_transport,
                    row_height,
                    move |range: Range<usize>, _window, cx| {
                        let albums = albums.clone();
                        let view = view_weak.clone();
                        view.update(cx, |this, _cx| {
                            let mut items = Vec::with_capacity(range.end - range.start);
                            for row in range {
                                let mut row_cards = div()
                                    .flex()
                                    .flex_none()
                                    .gap(px(ALBUM_CARD_ROW_GAP))
                                    .h(px(row_height))
                                    .items_start();
                                for slot in 0..cols {
                                    let Some((name, artist, track_id, count)) =
                                        albums.get(row * cols + slot)
                                    else {
                                        break;
                                    };
                                    let artwork = this.artwork_display_bytes(*track_id);
                                    row_cards = row_cards.child(album_poster_card(
                                        name.clone(),
                                        artist.clone(),
                                        *track_id,
                                        *count,
                                        artwork,
                                        card_size,
                                        &view,
                                    ));
                                }
                                items.push(row_cards.into_any_element());
                            }
                            items
                        })
                        .unwrap_or_default()
                    },
                )
                .size_full(),
            ),
        )
        .into_any_element()
}

fn album_poster_card(
    name: String,
    artist: String,
    track_id: TrackId,
    count: usize,
    artwork: Option<std::sync::Arc<[u8]>>,
    card_size: f32,
    view: &WeakEntity<MusicApp>,
) -> impl IntoElement {
    let cover = if let Some(bytes) = artwork {
        img(image_cache::encoded_png(bytes))
            .render_to_bounds()
            .size(px(card_size))
            .rounded_xl()
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    } else {
        let (c1, c2) = elegant_gradient_for(track_id);
        div()
            .size(px(card_size))
            .rounded_xl()
            .bg(linear_gradient(
                135.0,
                linear_color_stop(c1, 0.0),
                linear_color_stop(c2, 1.0),
            ))
            .flex()
            .items_center()
            .justify_center()
            .child(themed_icon(
                icon!(disc_3),
                48.0,
                dark::white(0.80),
            ))
            .into_any_element()
    };

    div()
        .id(SharedString::from(format!("lib-album-card-{track_id}")))
        .w(px(card_size))
        .flex_none()
        .flex()
        .flex_col()
        .gap_2()
        .cursor_pointer()
        .hover(|s| s.scale(theme::HOVER_SCALE))
        .transition(press_transition())
        .active(|s| s.scale(theme::PRESS_STANDARD))
        .child(
            div()
                .size(px(card_size))
                .rounded_xl()
                .overflow_hidden()
                .relative()
                .child(cover)
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_xl()
                        .bg(dark::scrim(0.25))
                        .opacity(0.0)
                        .hover(|s| s.opacity(1.0))
                        .transition(press_transition())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .size(px(44.0))
                                .rounded_full()
                                .bg(ACCENT_RED)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(themed_icon(
                                    icon!(play),
                                    22.0,
                                    dark::white(1.0),
                                )),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(text_primary())
                        .truncate()
                        .child(name),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(text_secondary())
                        .truncate()
                        .child(format!("{artist} · {count} 首")),
                ),
        )
        .on_mouse_down(gpui::MouseButton::Left, app_listener(view, move |this, _, _, cx| {
            this.play_track(track_id, cx)
        }))
}

/// Virtualized circle-card grid, mirroring `albums_view`.
fn artists_view(
    tracks: &[Track],
    query: &str,
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    viewport_width: f32,
) -> impl IntoElement {
    let mut artists: Vec<(String, TrackId, usize)> = Vec::new();
    let mut artist_indices: HashMap<String, usize> = HashMap::new();
    for track in tracks {
        if !track_matches_query(track, query) {
            continue;
        }
        let display_name = if track.artist.trim().is_empty() {
            crate::i18n::text("ui-unknown-artist-6755a3","未知艺术家")
        } else {
            track.artist.as_str()
        };
        if let Some(&index) = artist_indices.get(display_name) {
            artists[index].2 += 1;
        } else {
            artist_indices.insert(display_name.to_owned(), artists.len());
            artists.push((display_name.to_owned(), track.id, 1));
        }
    }

    if artists.is_empty() {
        return empty_filter_state().into_any_element();
    }

    let usable = (viewport_width - 64.0).max(ARTIST_CARD_SIZE);
    let cols = (((usable + ARTIST_CARD_ROW_GAP) / (ARTIST_CARD_SIZE + ARTIST_CARD_ROW_GAP))
        .floor() as usize).clamp(1, 9);
    let rows = artists.len().div_ceil(cols);
    let artists = std::sync::Arc::new(artists);
    let view_weak = view.clone();

    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_2()
        .overflow_hidden()
        .child(
            div().flex_1().min_h(px(0.0)).overflow_hidden().child(
                super::control_glass::dock_list(
                    "library-artists-vlist",
                    rows,
                    app.config.player_chrome.floating_transport,
                    ARTIST_ROW_HEIGHT,
                    move |range: Range<usize>, _window, cx| {
                        let artists = artists.clone();
                        let view = view_weak.clone();
                        view.update(cx, |_this, _cx| {
                            let mut items = Vec::with_capacity(range.end - range.start);
                            for row in range {
                                let mut row_cards = div()
                                    .flex()
                                    .flex_none()
                                    .gap(px(ARTIST_CARD_ROW_GAP))
                                    .h(px(ARTIST_ROW_HEIGHT))
                                    .items_start();
                                for slot in 0..cols {
                                    let Some((name, track_id, count)) =
                                        artists.get(row * cols + slot)
                                    else {
                                        break;
                                    };
                                    row_cards = row_cards.child(artist_circle_card(
                                        name.clone(),
                                        *track_id,
                                        *count,
                                        &view,
                                    ));
                                }
                                items.push(row_cards.into_any_element());
                            }
                            items
                        })
                        .unwrap_or_default()
                    },
                )
                .size_full(),
            ),
        )
        .into_any_element()
}

fn artist_circle_card(
    name: String,
    track_id: TrackId,
    count: usize,
    view: &WeakEntity<MusicApp>,
) -> impl IntoElement {
    let (c1, c2) = elegant_gradient_for(track_id);

    div()
        .id(SharedString::from(format!("lib-artist-card-{track_id}")))
        .w(px(140.0))
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .gap_2p5()
        .cursor_pointer()
        .hover(|s| s.scale(theme::HOVER_SCALE))
        .transition(press_transition())
        .active(|s| s.scale(theme::PRESS_STANDARD))
        .child(
            div()
                .size(px(130.0))
                .rounded_full()
                .p_1()
                .bg(theme::bg_card())
                .border_1()
                .border_color(border_card())
                .child(
                    div()
                        .size_full()
                        .rounded_full()
                        .bg(linear_gradient(
                            140.0,
                            linear_color_stop(c1, 0.0),
                            linear_color_stop(c2, 1.0),
                        ))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(themed_icon(
                            icon!(users_round),
                            44.0,
                            dark::white(0.85),
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(text_primary())
                        .truncate()
                        .child(name),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(text_secondary())
                        .child(format!("{count} 首作品")),
                ),
        )
        .on_mouse_down(gpui::MouseButton::Left, app_listener(view, move |this, _, _, cx| {
            this.play_track(track_id, cx)
        }))
}

fn queue_view(app: &MusicApp, view: &WeakEntity<MusicApp>) -> impl IntoElement {
    let playlists = app
        .library
        .as_ref()
        .map(|library| library.playlist_summaries())
        .unwrap_or_else(|| Arc::<[LocalPlaylistSummary]>::from([]));

    // Playlist management stays in the library. The current playback queue is a
    // contextual side sheet, so it never replaces the page being browsed.
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_4()
        .overflow_hidden()
        .child(local_playlists_section(playlists))
        .child(provider_playlists::render(view))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .p_4()
                .rounded_xl()
                .bg(theme::bg_card())
                .child(
                    div()
                        .text_sm()
                        .text_color(text_secondary())
                        .child(crate::i18n::text("ui-open-the-current-queue-from-the-player-bar-da1d57", "当前播放队列可从底部播放器随时打开")),
                )
                .child(
                    div()
                        .id("library-open-queue-drawer")
                        .cursor_pointer()
                        .rounded_full()
                        .px_3()
                        .py_2()
                        .bg(theme::accent_red_muted())
                        .text_color(ACCENT_RED)
                        .text_sm()
                        .child(crate::i18n::text("ui-view-queue-f9c574", "查看队列"))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            app_listener(view, |app, _, _, cx| app.toggle_queue_drawer(cx)),
                        ),
                ),
        )
}

/// Reuses the existing virtualized local queue rows in the side sheet.
/// Queue mutations still call MusicApp's existing playback and persistence APIs.
pub(super) fn queue_drawer_items(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
) -> gpui::AnyElement {
    let queue_ids = &app.config.queue;
    if cfg!(target_os = "android") && !queue_ids.is_empty() {
        // A retained UniformList may build while its root MusicApp is still
        // borrowed. Hand it owned display data rather than reentering the root
        // from inside the row provider.
        let current = app.snapshot.current_track.as_ref().map(|track| track.id);
        let rows: Arc<[_]> = queue_ids.iter().map(|&id| {
            let track = app.track_index_by_id.get(&id).and_then(|&index| app.tracks.get(index))
                .filter(|track| track.id == id).or_else(|| app.online_track_cache.get(&id));
            (id, track.map(|track| (
                SharedString::from(track.title.clone()),
                SharedString::from(track.artist.clone()),
                SharedString::from(format_time(track.duration_ms)),
            )))
        }).collect::<Vec<_>>().into();
        let view = view.clone();
        return gpui::uniform_list("mobile-queue-rows", rows.len(), move |range, _, _| {
            range.map(|index| {
                let (id, detail) = &rows[index];
                let id = *id;
                let selected = current == Some(id);
                let mut row = div().id(("mobile-queue-row", index)).h(px(56.0)).w_full()
                    .flex().items_center().gap_3().px_3().rounded_lg()
                    .when(selected, |row| row.bg(theme::accent_red_muted()));
                if let Some((title, artist, time)) = detail {
                    row = row.child(div().flex_1().min_w(px(0.0)).flex().flex_col().gap_1()
                            .child(div().truncate().text_sm()
                                .text_color(if selected { ACCENT_RED } else { text_primary() })
                                .child(title.clone()))
                            .child(div().truncate().text_xs().text_color(text_secondary()).child(artist.clone())))
                        .child(div().flex_none().text_xs().text_color(text_tertiary()).child(time.clone()))
                        .on_click(app_listener(&view, move |app, _, _, cx| play_queued_track(app, id, cx)))
                        .child(div().id(("mobile-queue-remove", index)).size(px(44.0)).flex_none()
                            .flex().items_center().justify_center()
                            .child(themed_icon(icon!(x), 16.0, text_tertiary().into()))
                            .on_click(app_listener(&view, move |app, _, _, cx| {
                                cx.stop_propagation();
                                app.remove_from_queue(id, cx);
                            })));
                } else {
                    row = row.child(div().text_sm().text_color(text_tertiary())
                        .child(if crate::i18n::locale_tag() == "en" { "Track unavailable" } else { "曲目不可用" }));
                }
                row
            }).collect::<Vec<_>>()
        })
        .with_item_height(px(56.0))
        .track_scroll(app.queue_drawer_local_scroll.clone())
        .flex_1().min_h(px(0.0)).w_full().into_any_element();
    }
    let queue_ids_for_rows = queue_ids.clone();
    let track_indices_for_rows = Arc::clone(&app.track_index_by_id);
    let view_for_rows = view.clone();

    if queue_ids.is_empty() {
        div()
            .flex_1()
            .min_h(px(0.0))
            .p_8()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .rounded_2xl()
            .bg(theme::bg_card())
            .border_1()
            .border_color(border_card())
            .child(themed_icon(
                icon!(list_music),
                32.0,
                text_tertiary().into(),
            ))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(text_primary())
                    .child(crate::i18n::text("ui-the-play-queue-is-empty-d51c93", "待播队列为空")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(text_secondary())
                    .child(crate::i18n::text("ui-select-next-to-any-track-to-queue-it-222cd1", "在任意歌曲右侧点击“+”，即可将其加入待播队列")),
            )
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_h(px(0.0))
            .overflow_hidden()
            .child(
                gpui::uniform_list(
                    "queue-drawer-vlist",
                    queue_ids.len(),
                    move |range: Range<usize>, _window, cx| {
                        view_for_rows
                            .update(cx, |this, cx| {
                                let mut items = Vec::with_capacity(range.end - range.start);
                                for queue_index in range {
                                    let Some(&track_id) = queue_ids_for_rows.get(queue_index) else {
                                        continue;
                                    };
                                    let track = track_indices_for_rows
                                        .get(&track_id)
                                        .and_then(|&track_index| {
                                            this.tracks
                                                .get(track_index)
                                                .filter(|track| track.id == track_id)
                                        })
                                        .cloned()
                                        .or_else(|| this.online_track_cache.get(&track_id).cloned());
                                    let Some(track) = track else {
                                        // The virtual list must return one uniform-height row per
                                        // requested index, including unresolved restored tracks.
                                        items.push(div().h(px(64.0)).into_any_element());
                                        continue;
                                    };
                                    items.push(
                                        div()
                                            .h(px(64.0))
                                            .child(queue_item_row(
                                                &track,
                                                this,
                                                &view_for_rows,
                                                queue_index,
                                                cx,
                                            ))
                                            .into_any_element(),
                                    );
                                }
                                items
                            })
                            .unwrap_or_default()
                    },
                )
                .with_sizing_behavior(gpui::ListSizingBehavior::Auto)
                .with_item_height(px(64.0))
                .track_scroll(app.queue_drawer_local_scroll.clone())
                .size_full(),
            )
            .into_any_element()
    }
}

fn local_playlists_section(playlists: Arc<[LocalPlaylistSummary]>) -> gpui::AnyElement {
    if playlists.is_empty() {
        return div()
            .flex_none()
            .h(px(76.0))
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .rounded_xl()
            .bg(theme::bg_card())
            .border_1()
            .border_color(border_card())
            .child(themed_icon(
                icon!(list_music),
                20.0,
                text_tertiary().into(),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(text_primary())
                            .child(crate::i18n::text("ui-local-playlists-dcfdb6", "本地播放列表")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(text_tertiary())
                            .child(crate::i18n::text("ui-there-are-no-playlists-in-your-library-3d7b94", "当前数据库中没有播放列表")),
                    ),
            )
            .into_any_element();
    }

    let row_height = 56.0;
    let visible_rows = playlists.len().min(3) as f32;
    let list_height = (visible_rows * row_height).max(row_height);
    let rows = playlists.clone();

    div()
        .flex_none()
        .h(px(38.0 + list_height))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(text_primary())
                        .child(format!("本地播放列表 · {} 个", playlists.len())),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(text_tertiary())
                        .child(crate::i18n::text("ui-local-database-069464", "本地数据库")),
                ),
        )
        .child(
            div()
                .h(px(list_height))
                .overflow_hidden()
                .child(
                    uniform_list(
                        "library-local-playlists-vlist",
                        playlists.len(),
                        move |range: Range<usize>, _window, _cx| {
                            let mut items = Vec::with_capacity(range.end - range.start);
                            for index in range {
                                if let Some(playlist) = rows.get(index) {
                                    items.push(local_playlist_row(playlist));
                                }
                            }
                            items
                        },
                    )
                    .size_full(),
                ),
        )
        .into_any_element()
}

fn local_playlist_row(playlist: &LocalPlaylistSummary) -> gpui::AnyElement {
    let playlist = playlist.clone();
    let playlist_id = playlist.id;

    div()
        .id(SharedString::from(format!("local-playlist-{playlist_id}")))
        .h(px(52.0))
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_4()
        .rounded_xl()
        .bg(theme::bg_card())
        .border_1()
        .border_color(border_card())
        .hover(|style| style.bg(theme::bg_hover()))
        .transition(theme::hover_transition())
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .min_w(px(0.0))
                .child(
                    div()
                        .size(px(32.0))
                        .rounded_lg()
                        .bg(theme::accent_red_muted())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(themed_icon(icon!(list_music), 15.0, ACCENT_RED.into())),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w(px(0.0))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(text_primary())
                                .truncate()
                                .child(playlist.name.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(text_tertiary())
                                .child(crate::i18n::count("local-track-count", playlist.track_count as usize, || format!("{} 首本地曲目", playlist.track_count))),
                        ),
                ),
        )
        .into_any_element()
}

fn queue_item_row(
    track: &Track,
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    queue_index: usize,
    cx: &mut Context<MusicApp>,
) -> impl IntoElement {
    let track_id = track.id;
    let is_current = app
        .snapshot
        .current_track
        .as_ref()
        .is_some_and(|t| t.id == track_id);

    let hovered = app.queue_drawer_hovered_cover == Some(queue_index);
    let source_name = app.online_remote_tracks.get(&track_id)
        .map(|(route, _)| {
            crate::plugin::management::provider_display_labels()
                .get(&route.provider_id)
                .cloned()
                .unwrap_or_else(|| route.provider_id.clone())
        })
        .unwrap_or_else(|| crate::i18n::text("ui-local-music-a9531e", "本地音乐").to_owned());
    let artwork = if let Some(bytes) = app.artwork_display_bytes(track_id) {
        img(image_cache::encoded_png(bytes.clone()))
            .render_to_bounds()
            .size(px(42.0))
            .rounded(px(9.0))
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    } else if let Some((_, remote)) = app.online_remote_tracks.get(&track_id) {
        image_cache::render_remote_cover(
            remote.cover_url.as_deref(), 42.0, 42.0, 9.0, cx,
        )
    } else {
        div()
            .size(px(42.0))
            .bg(theme::bg_canvas())
            .rounded(px(9.0))
            .flex()
            .items_center()
            .justify_center()
            .child(themed_icon(icon!(music), 17.0, text_secondary().into()))
            .into_any_element()
    };
    let cover = queue_cover::tile(
        artwork, is_current, app.snapshot.state, false, hovered, queue_index as u64,
    );

    div()
        .id(SharedString::from(format!(
            "queue-row-{queue_index}-{track_id}"
        )))
        .w_full()
        .h(px(58.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .px_4()
        .py_2p5()
        .rounded_xl()
        .bg(if is_current {
            theme::accent_red_muted()
        } else {
            theme::TEXT_WHITE.into()
        })
        .hover(|s| s.bg(theme::bg_hover()))
        .transition(theme::press_transition())
        .cursor_pointer()
        .border_1()
        .border_color(border_card())
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(view, move |this, _, _, cx| {
                if track_id < 0 {
                    if let Some((route, remote)) = this.online_remote_tracks.get(&track_id).cloned()
                    {
                        this.play_online_remote_track(route, remote, cx);
                    } else if let Some(t) = this.online_track_cache.get(&track_id).cloned() {
                        this.play_prepared_remote_track(t, cx);
                    }
                } else {
                    this.play_track(track_id, cx);
                }
            }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    div()
                        .id(SharedString::from(format!("queue-cover-{queue_index}-{track_id}")))
                        .size(px(42.0))
                        .flex_none()
                        .cursor_pointer()
                        .on_hover(app_listener(view, move |this, is_hovered: &bool, _, cx| {
                            let next = if *is_hovered { Some(queue_index) } else { None };
                            if (*is_hovered || this.queue_drawer_hovered_cover == Some(queue_index))
                                && this.queue_drawer_hovered_cover != next
                            {
                                this.queue_drawer_hovered_cover = next;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            app_listener(view, move |this, _, _, cx| {
                                cx.stop_propagation();
                                if is_current {
                                    this.seek_to_ms(0, cx);
                                    if this.snapshot.state != crate::model::PlaybackState::Playing {
                                        this.toggle_play(cx);
                                    }
                                } else {
                                    play_queued_track(this, track_id, cx);
                                }
                            }),
                        )
                        .child(cover),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(if is_current {
                                    gpui::FontWeight::BOLD
                                } else {
                                    gpui::FontWeight::MEDIUM
                                })
                                .text_color(if is_current { ACCENT_RED } else { text_primary() })
                                .truncate()
                                .child(track.title.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(text_secondary())
                                .truncate()
                                .child(format!("{} · {} · {}", track.artist, track.album, source_name)),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .text_xs()
                        .text_color(text_tertiary())
                        .child(format_time(track.duration_ms)),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "queue-remove-{queue_index}-{track_id}"
                        )))
                        .size(px(26.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .hover(|s| s.bg(theme::bg_active()))
                        .transition(theme::hover_transition())
                        .child(themed_icon(
                            icon!(x),
                            14.0,
                            text_tertiary().into(),
                        ))
                        .on_mouse_down(gpui::MouseButton::Left, app_listener(view, move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.remove_from_queue(track_id, cx);
                        })),
                ),
        )
}

fn play_queued_track(app: &mut MusicApp, track_id: TrackId, cx: &mut Context<MusicApp>) {
    if track_id < 0 {
        if let Some((route, remote)) = app.online_remote_tracks.get(&track_id).cloned() {
            app.play_online_remote_track(route, remote, cx);
        } else if let Some(track) = app.online_track_cache.get(&track_id).cloned() {
            app.play_prepared_remote_track(track, cx);
        }
    } else {
        app.play_track(track_id, cx);
    }
}

fn empty_filter_state() -> impl IntoElement {
    div()
        .w_full()
        .p_12()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .rounded_2xl()
        .bg(theme::bg_card())
        .border_1()
        .border_color(border_card())
        .child(
            div()
                .text_base()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(text_primary())
                .child(crate::i18n::text("ui-no-matches-e02b96", "没有匹配的内容")),
        )
        .child(
            div()
                .text_xs()
                .text_color(text_tertiary())
                .child(crate::i18n::text("ui-change-the-filters-or-add-a-music-folder-5d47e6", "尝试更改过滤条件或添加新的音乐文件夹")),
        )
}

fn normalized_query(search: &str) -> String {
    search.trim().to_lowercase()
}

fn track_matches_query(track: &Track, query: &str) -> bool {
    query.is_empty()
        || track.title.to_lowercase().contains(query)
        || track.artist.to_lowercase().contains(query)
        || track.album.to_lowercase().contains(query)
}

fn matching_track_indices(tracks: &[Track], query: &str) -> Option<Arc<[usize]>> {
    if query.is_empty() {
        return None;
    }

    Some(
        tracks
            .iter()
            .enumerate()
            .filter_map(|(index, track)| track_matches_query(track, query).then_some(index))
            .collect::<Vec<_>>()
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn recent_columns_preserve_title_space_at_minimum_window_width() {
        let page_width = 800.0 - 192.0;
        let compact = RecentTableLayout::for_viewport(page_width);
        assert_eq!(compact.album, None);
        let title = page_width - RecentTableLayout::PAGE_PADDING - RecentTableLayout::ROW_PADDING
            - RecentTableLayout::INDEX - RecentTableLayout::DURATION - RecentTableLayout::ACTIONS
            - 4.0 * RecentTableLayout::GAP - compact.artist;
        assert!(title >= 220.0);
    }

    #[test]
    fn recent_columns_show_album_with_room_for_artwork_and_title() {
        let page_width = 884.0;
        let layout = RecentTableLayout::for_viewport(page_width);
        let album = layout.album.expect("album column fits");
        let title = page_width - RecentTableLayout::PAGE_PADDING - RecentTableLayout::ROW_PADDING
            - RecentTableLayout::INDEX - RecentTableLayout::DURATION - RecentTableLayout::ACTIONS
            - 5.0 * RecentTableLayout::GAP - layout.artist - album;
        assert!(title >= 250.0 && title > album && album > layout.artist);
    }

    fn track(title: &str, artist: &str, album: &str) -> Track {
        Track::new(crate::model::TrackData {
            id: 1,
            path: PathBuf::from("song.mp3"),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            year: None,
            genre: None,
            duration_ms: 0,
            codec: "MP3".into(),
            sample_rate: 44_100,
            channels: 2,
            artwork_key: None,
        })
    }

    #[test]
    fn empty_query_uses_original_track_order_without_indices() {
        let tracks = vec![track("One", "Artist", "Album")];

        assert!(matching_track_indices(&tracks, "").is_none());
    }

    #[test]
    fn matching_indices_are_case_insensitive_and_keep_source_indices() {
        let tracks = vec![
            track("First", "Artist", "Album"),
            track("Second", "Singer", "Record"),
            track("Third", "Artist", "Collection"),
        ];

        let query = normalized_query("sInGeR");
        assert_eq!(
            matching_track_indices(&tracks, &query)
                .expect("non-empty query")
                .as_ref(),
            &[1]
        );
    }
}
