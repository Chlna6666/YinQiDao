use std::{collections::HashMap, ops::Range, sync::Arc};

use gpui::{
    Context, IntoElement, ObjectFit, SharedString, WeakEntity,
    Window, div, img, linear_color_stop, linear_gradient, prelude::*, px, uniform_list,
};
use lucide_gpui::icon;

use crate::{
    library::LocalPlaylistSummary,
    model::{LibraryTab, Track, TrackId},
    plugin::abi::PluginRoute,
    ui::image_cache,
};

#[path = "plugin/provider_playlists.rs"]
mod provider_playlists;

use super::{
    queue_cover,
    shell::{MusicApp, app_listener},
    theme::{
        self, ACCENT_RED, border_card, text_primary, text_secondary, text_tertiary, dark,
        elegant_gradient_for, format_time, press_transition, themed_icon,
    },
};

pub(super) fn render<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
    viewport_width: f32,
) -> gpui::AnyElement {
    let query = normalized_query(&app.search);

    let content = match app.library_tab {
        LibraryTab::Songs => songs_view(app, &query, view, cx).into_any_element(),
        LibraryTab::Favorites => liked_view(app, &query, view).into_any_element(),
        LibraryTab::Recent => recent_view(app, &query, view).into_any_element(),
        LibraryTab::Albums => {
            albums_view(&app.tracks, &query, app, view, viewport_width).into_any_element()
        }
        LibraryTab::Artists => {
            artists_view(&app.tracks, &query, app, view, viewport_width).into_any_element()
        }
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
            .p_8()
            .when(app.config.player_chrome.floating_transport, |view| view.pb_0())
            .gap_4()
            .overflow_hidden()
            .child(header(app, view))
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
            .p_8()
            .gap_6()
            .child(header(app, view))
            .child(content)
            .into_any_element()
    }
}

fn header(app: &MusicApp, view: &WeakEntity<MusicApp>) -> impl IntoElement {
    let tab_title = match app.library_tab {
        LibraryTab::Songs => crate::i18n::text("ui-local-music-a9531e","本地音乐"),
        LibraryTab::Favorites => crate::i18n::text("ui-local-favorites-66e28b","本地收藏"),
        LibraryTab::Recent => crate::i18n::text("ui-recently-played-c35040","最近播放"),
        LibraryTab::Albums => crate::i18n::text("ui-albums-79eb22","专辑资料库"),
        LibraryTab::Artists => crate::i18n::text("ui-artist-810452","艺术家"),
        LibraryTab::Playlists => crate::i18n::text("ui-playlists-2a0faa","播放列表"),
    };

    let subtitle = match app.library_tab {
        LibraryTab::Recent => crate::i18n::count("recent-track-count", app.recent_plays.len(), || format!("收录最近播放的 {} 首曲目", app.recent_plays.len())),
        LibraryTab::Favorites => format!(
            "本地文件收藏 · 共 {} 首",
            app.tracks.iter().filter(|track| app.is_local_track_liked(track)).count(),
        ),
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
                        .child(div().text_sm().text_color(text_secondary()).child(subtitle)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .children(if app.library_tab == LibraryTab::Songs {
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
                .child(segmented_tab_item(
                    crate::i18n::text("ui-playlists-2a0faa","播放列表"),
                    icon!(list_music),
                    app.library_tab == LibraryTab::Playlists,
                    app_listener(view, |this, _, _, cx| {
                        this.show_library_tab(LibraryTab::Playlists, cx)
                    }),
                )),
        )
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

fn online_table_header() -> impl IntoElement {
    track_table_header(crate::i18n::text("ui-track-title-532e47","单曲标题"), crate::i18n::text("ui-artist-cfb624","歌手"))
}

fn online_search_row<V: 'static>(
    index: usize,
    track: &crate::plugin::abi::RemoteTrack,
    route: PluginRoute,
    source_label: Option<String>,
    is_liked: bool,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
) -> impl IntoElement {
    let remote_track = track.clone();
    let play_track = track.clone();
    let route_clone = route.clone();
    let route_like = route.clone();
    let track_like = track.clone();
    let view_like = view.clone();
    let can_like = crate::plugin::management::supports_like_sync(&route.plugin_id, &route.provider_id);
    let cover_url = track.cover_url.as_deref();
    let title = track.title.clone();
    let artists = track.artists.join("/");
    let album = if track.album.is_empty() {
        "—".to_string()
    } else {
        track.album.clone()
    };
    let duration = format_time(track.duration_ms.unwrap_or(0));

    div()
        .w_full()
        .flex()
        .items_center()
        .px_4()
        .py_2()
        .rounded_lg()
        .hover(|s| s.bg(theme::bg_hover()))
        .transition(press_transition())
        .cursor_pointer()
        .child(
            div()
                .w(px(36.0))
                .text_xs()
                .text_color(text_tertiary())
                .child(format!("{index:02}")),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap_3()
                .child(image_cache::render_remote_cover(
                    cover_url, 36.0, 36.0, 6.0, cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(text_primary())
                                .truncate()
                                .child(title),
                        )
                        .child(
                            div()
                                .px_1()
                                .py_0p5()
                                .rounded(px(theme::RADIUS_SM))
                                .bg(theme::accent_red_soft())
                                .border_1()
                                .border_color(theme::accent_red_soft_border())
                                .text_color(ACCENT_RED)
                                .text_xs()
                                .child("SQ"),
                        )
                        .children(source_label.map(|label| {
                            crate::ui::components::source_chip(&label)
                        })),
                ),
        )
        .child(
            div()
                .w(px(200.0))
                .text_xs()
                .text_color(text_secondary())
                .truncate()
                .child(artists),
        )
        .child(
            div()
                .w(px(220.0))
                .text_xs()
                .text_color(text_tertiary())
                .truncate()
                .child(album),
        )
        .child(
            div()
                .w(px(80.0))
                .text_xs()
                .text_color(text_tertiary())
                .child(duration),
        )
        .child(
            div()
                .w(px(32.0))
                .flex()
                .items_center()
                .justify_center()
                .child(if is_liked {
                    lucide_gpui::filled_icon(icon!(heart), 14.0, ACCENT_RED.into())
                        .into_any_element()
                } else {
                    themed_icon(icon!(heart), 14.0, text_tertiary().into())
                        .into_any_element()
                })
                .when(can_like, |element| {
                    element.cursor_pointer()
                        .hover(|style| style.bg(theme::bg_hover()))
                        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = view_like.update(cx, |app, cx| {
                                app.toggle_online_track_liked(route_like.clone(), track_like.clone(), cx);
                            });
                        })
                }),
        )
        .child(
            div()
                .w(px(60.0))
                .flex()
                .items_center()
                .child(
                    div()
                        .px_2p5()
                        .py_1()
                        .rounded_full()
                        .bg(theme::accent_red_muted())
                        .text_color(ACCENT_RED)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::accent_red_active()))
                        .transition(press_transition())
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(crate::i18n::text("ui-play-c33961", "播放")),
                        )
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            app_listener(view, move |this, _, _, cx| {
                                this.play_online_search_result(
                                    index.saturating_sub(1),
                                    route.clone(),
                                    remote_track.clone(),
                                    cx,
                                );
                            }),
                        ),
                ),
        )
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(view, move |this, _, _, cx| {
                this.play_online_search_result(
                    index.saturating_sub(1),
                    route_clone.clone(),
                    play_track.clone(),
                    cx,
                );
            }),
        )
}

fn songs_view<V: 'static>(
    app: &MusicApp,
    query: &str,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
) -> impl IntoElement {
    let provider_labels = crate::plugin::management::provider_display_labels();
    let matching_indices = matching_track_indices(&app.tracks, query);
    let count = matching_indices
        .as_ref()
        .map_or(app.tracks.len(), |indices| indices.len());

    let has_search = !query.is_empty();
    let has_online_results = !app.online_search_results.is_empty();
    let online_loading = app.online_search_loading;

    if count == 0 && !has_search {
        return empty_filter_state().into_any_element();
    }

    if count == 0 && !has_online_results && !online_loading {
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
                    .child(themed_icon(icon!(search), 22.0, text_tertiary().into())),
            )
            .child(
                div()
                    .text_base()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(text_primary())
                    .child(crate::i18n::text("ui-no-matching-tracks-locally-or-on-netease-391bcd", "本地与网易云均未找到匹配歌曲")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(text_tertiary())
                    .child(crate::i18n::text("ui-try-a-different-search-term-e8a4a8", "尝试更换关键词重新搜索")),
            )
            .into_any_element();
    }

    let matching_indices_for_rows = matching_indices.clone();
    let view_clone = view.clone();

    if has_search {
        let mut search_view = div()
            .id("library-search-results")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_6();

        // 1. Local results section (if any)
        if count > 0 {
            let mut local_list = div().flex().flex_col().gap_1();
            let limit = count.min(15);
            for idx in 0..limit {
                let track_index = matching_indices_for_rows
                    .as_ref()
                    .map_or(idx, |indices| indices[idx]);
                if let Some(track) = app.tracks.get(track_index) {
                    let track_id = track.id;
                    let is_current = app
                        .snapshot
                        .current_track
                        .as_ref()
                        .is_some_and(|t| t.id == track_id);
                    let artwork = app.artwork_display_bytes(track_id);
                    local_list = local_list.child(song_table_row(
                        idx + 1,
                        track,
                        is_current,
                        artwork,
                        app.track_liked_state(track),
                        view,
                    ));
                }
            }

            search_view = search_view.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(text_primary())
                            .child(format!("本地曲库匹配结果 ({count})")),
                    )
                    .child(song_table_header())
                    .child(local_list),
            );
        }

        // 2. Online search results section
        let mut online_list = div().flex().flex_col().gap_1();

        if online_loading && !has_online_results {
            online_list = online_list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_4()
                    .rounded_xl()
                    .bg(theme::bg_canvas())
                    .border_1()
                    .border_color(border_card())
                    .child(themed_icon(icon!(refresh_cw), 16.0, ACCENT_RED.into()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(text_secondary())
                            .child(crate::i18n::text("ui-searching-netease-cloud-music-717a52", "正在网易云音乐曲库中全力搜索…")),
                    ),
            );
        } else {
            for (idx, (route, remote_track)) in app.online_search_results.iter().enumerate() {
                let source_label = crate::ui::components::source_chip::provider_label_for(&provider_labels, &remote_track.source.provider_id);
                online_list = online_list.child(online_search_row(
                    idx + 1,
                    remote_track,
                    route.clone(),
                    source_label,
                    app.is_online_track_liked(route, &remote_track.source),
                    view,
                    cx,
                ));
            }
        }

        search_view = search_view.child(
            div()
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
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(text_primary())
                                        .child(crate::i18n::text("ui-netease-cloud-music-catalog-e06524", "网易云音乐 在线曲库")),
                                )
                                .child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(theme::accent_red_muted())
                                        .text_color(ACCENT_RED)
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(crate::i18n::count("tracks-count", app.online_search_results.len(), || format!("{} 首", app.online_search_results.len()))),
                                ),
                        )
                        .child_if(online_loading, || {
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .text_color(text_tertiary())
                                .child(themed_icon(icon!(refresh_cw), 12.0, text_tertiary().into()))
                                .child(crate::i18n::text("ui-updating-search-results-047dc2", "正在更新搜索结果…"))
                        }),
                )
                .child(online_table_header())
                .child(online_list),
        );

        return search_view.into_any_element();
    }

    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_2()
        .overflow_hidden()
        .child(song_table_header())
        .child(
            div().flex_1().min_h(px(0.0)).overflow_hidden().child(
                super::control_glass::dock_list(
                    "library-song-table-vlist",
                    count,
                    app.config.player_chrome.floating_transport,
                    52.0,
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

fn recent_view(
    app: &MusicApp,
    query: &str,
    view: &WeakEntity<MusicApp>,
) -> impl IntoElement {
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

    let tracks_arc = std::sync::Arc::new(filtered_tracks);
    let view_clone = view.clone();

    div()
        .size_full()
        .flex()
        .flex_col()
        .gap_2()
        .overflow_hidden()
        .child(song_table_header())
        .child(
            div().flex_1().min_h(px(0.0)).overflow_hidden().child(
                super::control_glass::dock_list(
                    "library-recent-table-vlist",
                    count,
                    app.config.player_chrome.floating_transport,
                    52.0,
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
        .py_1p5()
        .rounded_lg()
        .cursor_pointer()
        .bg(if is_current {
            theme::accent_red_muted()
        } else {
            theme::transparent()
        })
        .hover(|s| s.bg(theme::bg_hover()))
        .transition(press_transition())
        .active(|s| s.scale(theme::PRESS_SUBTLE))
        .child(
            div()
                .w(px(36.0))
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
                .child(cover)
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
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(110.0))
                .max_w(px(240.0))
                .text_sm()
                .text_color(text_secondary())
                .truncate()
                .child(track.artist.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(110.0))
                .max_w(px(260.0))
                .text_sm()
                .text_color(text_secondary())
                .truncate()
                .child(track.album.clone()),
        )
        .child(
            div()
                .w(px(64.0))
                .text_xs()
                .text_color(text_tertiary())
                .child(format_time(track.duration_ms)),
        )
        .child(
            div().w(px(80.0)).flex().items_center().gap_1()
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
