use std::{ops::Range, sync::Arc};

use gpui::{App, IntoElement, WeakEntity, div, prelude::*, px, uniform_list};
use lucide_gpui::icon;

use crate::{
    model::AppPage,
    plugin::abi::{PluginRoute, RemoteTrack},
    ui::{
        components::sortable_header::{SortDirection, sort_indices, sortable_header_cell},
        image_cache,
        shell::{MusicApp, OnlinePlaylistViewData, app_listener},
        theme::{
            self, ACCENT_RED, TEXT_PRIMARY, TEXT_SECONDARY, TEXT_TERTIARY, TEXT_WHITE, format_time,
            press_transition, themed_icon,
        },
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnlinePlaylistSortKey {
    Title,
    Album,
    Duration,
    Liked,
}

impl OnlinePlaylistSortKey {
    pub(crate) fn initial_direction(self) -> SortDirection {
        match self {
            // Liked-first is the useful default for a favorite column.
            Self::Liked => SortDirection::Descending,
            Self::Title | Self::Album | Self::Duration => SortDirection::Ascending,
        }
    }
}

pub(super) fn render<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
) -> gpui::AnyElement {
    let Some(data) = &app.active_online_playlist else {
        return div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(TEXT_SECONDARY)
            .child("暂无歌单数据")
            .into_any_element();
    };

    let title = data.title.clone();
    let subtitle = data.subtitle.clone();
    let cover_url = data.cover_url.clone();
    let track_count = data.tracks.len();
    let loading = data.loading;
    let route = data.route.clone();
    let original_tracks: Arc<[RemoteTrack]> = data.tracks.clone().into();
    let tracks = sorted_online_playlist_tracks(app, &route, &original_tracks);
    let first_track = tracks.first().cloned();
    let all_tracks = tracks.clone();
    let all_route = route.clone();
    let all_title = title.clone();

    let display_subtitle =
        if subtitle.starts_with("共 ") || subtitle == format!("共 {track_count} 首歌曲") {
            String::new()
        } else {
            subtitle
        };

    div()
        .id("online-playlist-page")
        .size_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .px_8()
        .pt_5()
        .pb_6()
        .gap_3p5()
        // Top compact navigation
        .child(
            // A row wrapper stops the column's default stretch from turning the
            // back label into a full-width click target.
            div().w_full().flex().items_center().child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .py_0p5()
                    .cursor_pointer()
                    .text_sm()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(TEXT_SECONDARY)
                    .hover(|s| s.text_color(ACCENT_RED))
                    .transition(theme::hover_transition())
                    .child(themed_icon(icon!(arrow_left), 16.0, TEXT_SECONDARY.into()))
                    .child("返回发现")
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        app_listener(view, |this, _, _, cx| {
                            this.page = AppPage::Home;
                            cx.notify();
                        }),
                    ),
            ),
        )
        // Integrated compact playlist header (no heavy enclosing card)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_5()
                .py_1()
                .child(
                    div()
                        .size(px(88.0))
                        .flex_none()
                        .rounded_xl()
                        .overflow_hidden()
                        .child(image_cache::render_remote_cover(
                            cover_url.as_deref(),
                            88.0,
                            88.0,
                            12.0,
                            cx,
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .min_w(px(0.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_md()
                                        .bg(theme::accent_red_muted())
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(ACCENT_RED)
                                        .child("歌单"),
                                )
                                .child(
                                    div()
                                        .text_xl()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(TEXT_PRIMARY)
                                        .truncate()
                                        .child(title),
                                ),
                        )
                        .children((!display_subtitle.is_empty()).then(|| {
                            div()
                                .text_xs()
                                .text_color(TEXT_SECONDARY)
                                .truncate()
                                .child(display_subtitle)
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .pt_1()
                                .child(
                                    div()
                                        .id("playlist-play-all-btn")
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .px_4()
                                        .py_1p5()
                                        .rounded_full()
                                        .bg(ACCENT_RED)
                                        .text_color(TEXT_WHITE)
                                        .cursor_pointer()
                                        .hover(|s| s.opacity(0.90))
                                        .transition(press_transition())
                                        .active(|s| s.scale(theme::PRESS_STANDARD))
                                        .child(themed_icon(icon!(play), 13.0, TEXT_WHITE.into()))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .child("播放全部"),
                                        )
                                        .on_mouse_down(
                                            gpui::MouseButton::Left,
                                            app_listener(view, move |this, _, _, cx| {
                                                if let Some(first) = first_track.clone() {
                                                    this.play_online_playlist_all(
                                                        all_route.clone(),
                                                        all_title.clone(),
                                                        all_tracks.clone(),
                                                        first,
                                                        cx,
                                                    );
                                                }
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("playlist-download-all-btn")
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .px_3p5()
                                        .py_1p5()
                                        .rounded_full()
                                        .text_color(TEXT_SECONDARY)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme::bg_hover()))
                                        .transition(press_transition())
                                        .child(themed_icon(
                                            icon!(download),
                                            13.0,
                                            TEXT_SECONDARY.into(),
                                        ))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .child("下载全部"),
                                        )
                                        .on_mouse_down(
                                            gpui::MouseButton::Left,
                                            app_listener(view, |this, _, _, cx| {
                                                this.status = "已加入离线下载队列".into();
                                                cx.notify();
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(TEXT_TERTIARY)
                                        .child(if loading {
                                            "正在加载歌曲列表…".to_string()
                                        } else {
                                            format!("共 {track_count} 首歌曲")
                                        }),
                                ),
                        ),
                ),
        )
        .child(div().flex_1().min_h(px(0.0)).overflow_hidden().child(
            if loading && data.tracks.is_empty() {
                div()
                    .size_full()
                    .bg(theme::BG_CARD)
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(themed_icon(icon!(loader_circle), 28.0, ACCENT_RED.into()))
                    .child(
                        div()
                            .text_sm()
                            .text_color(TEXT_SECONDARY)
                            .child("正在从网易云加载歌曲列表…"),
                    )
                    .into_any_element()
            } else {
                render_songs_table(data, &route, view, app, tracks.clone())
            },
        ))
        .into_any_element()
}

fn sorted_online_playlist_tracks(
    app: &MusicApp,
    route: &PluginRoute,
    tracks: &Arc<[RemoteTrack]>,
) -> Arc<[RemoteTrack]> {
    let Some(sort) = app.online_playlist_sort else {
        return tracks.clone();
    };
    let mut order: Vec<usize> = (0..tracks.len()).collect();
    match sort.key {
        OnlinePlaylistSortKey::Title => {
            sort_indices(&mut order, sort.direction, |index| {
                (
                    tracks[index].title.trim().to_lowercase(),
                    tracks[index].artists.join("/").to_lowercase(),
                )
            });
        }
        OnlinePlaylistSortKey::Album => {
            sort_indices(&mut order, sort.direction, |index| {
                (
                    tracks[index].album.trim().to_lowercase(),
                    tracks[index].title.trim().to_lowercase(),
                )
            });
        }
        OnlinePlaylistSortKey::Duration => {
            sort_indices(&mut order, sort.direction, |index| {
                tracks[index].duration_ms.unwrap_or(0)
            });
        }
        OnlinePlaylistSortKey::Liked => {
            let liked = app.online_liked_source_ids(route);
            sort_indices(&mut order, sort.direction, |index| {
                liked.contains(&tracks[index].source.source_id)
            });
        }
    }
    Arc::from(
        order
            .iter()
            .map(|&index| tracks[index].clone())
            .collect::<Vec<_>>(),
    )
}

fn render_songs_table(
    data: &OnlinePlaylistViewData,
    route: &PluginRoute,
    view: &WeakEntity<MusicApp>,
    app: &MusicApp,
    tracks: Arc<[RemoteTrack]>,
) -> gpui::AnyElement {
    let count = tracks.len();
    if count == 0 {
        return div()
            .size_full()
            .bg(theme::BG_CARD)
            .py_12()
            .flex()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(TEXT_TERTIARY)
            .child(if data.loading {
                "正在加载歌曲列表…"
            } else {
                "此歌单暂无可播放歌曲"
            })
            .into_any_element();
    }

    let track_route = route.clone();
    let playlist_title = data.title.clone();
    let view_clone = view.clone();
    let current_index = app
        .current_online_source_for_route(route)
        .and_then(|source| tracks.iter().position(|track| &track.source == source));
    // Cached IDs are not authoritative until the provider has returned a
    // complete snapshot for the current session/account. Host helper also
    // overlays in-flight optimistic heart writes.
    let can_like =
        crate::plugin::management::supports_like_sync(&route.plugin_id, &route.provider_id);
    let liked_source_ids = app.online_liked_source_ids(route);
    // The playing row must agree with the mini player even if the playlist's
    // platform snapshot is still loading or came from a stale account scope.
    let current_liked = current_index.and_then(|_| app.current_liked_state());
    let buffering_index = app.online_track_buffering.as_deref().and_then(|source_id| {
        tracks
            .iter()
            .position(|track| track.source.source_id == source_id)
    });
    let sort = app.online_playlist_sort;

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(theme::BG_CARD)
        .overflow_hidden()
        .child(
            // Table Header
            div()
                .w_full()
                .h(px(40.0))
                .flex_none()
                .flex()
                .items_center()
                .px_4()
                .bg(theme::BG_CANVAS)
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(TEXT_TERTIARY)
                .child(div().w(px(48.0)).child("#"))
                .child(
                    sortable_header_cell(
                        "online-sort-title",
                        "标题",
                        OnlinePlaylistSortKey::Title,
                        sort,
                        app_listener(view, move |this, _, _, cx| {
                            this.toggle_online_playlist_sort(OnlinePlaylistSortKey::Title, cx)
                        }),
                    )
                    .flex_1()
                    .min_w(px(200.0)),
                )
                .child(
                    sortable_header_cell(
                        "online-sort-album",
                        "专辑",
                        OnlinePlaylistSortKey::Album,
                        sort,
                        app_listener(view, move |this, _, _, cx| {
                            this.toggle_online_playlist_sort(OnlinePlaylistSortKey::Album, cx)
                        }),
                    )
                    .flex_1()
                    .min_w(px(110.0))
                    .max_w(px(260.0)),
                )
                .child(
                    sortable_header_cell(
                        "online-sort-duration",
                        "时长",
                        OnlinePlaylistSortKey::Duration,
                        sort,
                        app_listener(view, move |this, _, _, cx| {
                            this.toggle_online_playlist_sort(OnlinePlaylistSortKey::Duration, cx)
                        }),
                    )
                    .w(px(60.0))
                    .justify_end(),
                )
                .child(
                    sortable_header_cell(
                        "online-sort-liked",
                        "喜欢",
                        OnlinePlaylistSortKey::Liked,
                        sort,
                        app_listener(view, move |this, _, _, cx| {
                            this.toggle_online_playlist_sort(OnlinePlaylistSortKey::Liked, cx)
                        }),
                    )
                    .w(px(64.0))
                    .justify_end(),
                ),
        )
        .child(
            div().flex_1().min_h(px(0.0)).overflow_hidden().child(
                uniform_list(
                    "online-playlist-songs-vlist",
                    count,
                    move |range: Range<usize>, _window, cx| {
                        let mut items = Vec::with_capacity(range.end - range.start);
                        for idx in range {
                            if let Some(track) = tracks.get(idx) {
                                let is_buffering = buffering_index == Some(idx);
                                let is_current = current_index == Some(idx);
                                let is_liked = if is_current {
                                    current_liked.unwrap_or_else(|| {
                                        liked_source_ids.contains(&track.source.source_id)
                                    })
                                } else {
                                    liked_source_ids.contains(&track.source.source_id)
                                };

                                items.push(render_online_song_row(
                                    idx + 1,
                                    track,
                                    &track_route,
                                    &playlist_title,
                                    tracks.clone(),
                                    idx,
                                    &view_clone,
                                    is_buffering,
                                    is_current,
                                    is_liked,
                                    can_like,
                                    cx,
                                ));
                            }
                        }
                        items
                    },
                )
                .track_scroll(app.online_playlist_scroll.clone())
                .size_full(),
            ),
        )
        .into_any_element()
}

fn online_row_liked(is_current: bool, current_liked: Option<bool>, snapshot_liked: bool) -> bool {
    if is_current {
        current_liked.unwrap_or(snapshot_liked)
    } else {
        snapshot_liked
    }
}

fn render_online_song_row(
    index: usize,
    track: &RemoteTrack,
    route: &PluginRoute,
    playlist_title: &str,
    playlist_tracks: Arc<[RemoteTrack]>,
    track_index: usize,
    view: &WeakEntity<MusicApp>,
    is_buffering: bool,
    is_current: bool,
    is_liked: bool,
    can_like: bool,
    cx: &mut App,
) -> gpui::AnyElement {
    let track_route = route.clone();
    let song_playlist_title = playlist_title.to_string();
    let song_playlist_tracks = playlist_tracks;
    let cover_url = track.cover_url.as_deref();
    let title = track.title.clone();
    let artists = if track.artists.is_empty() {
        "未知艺术家".to_string()
    } else {
        track.artists.join("/")
    };
    let album = if track.album.is_empty() {
        "未知专辑".to_string()
    } else {
        track.album.clone()
    };
    let duration = format_time(track.duration_ms.unwrap_or(0));
    let num_str = format!("{:02}", index);

    let menu_route = route.clone();
    let menu_track = track.clone();
    let menu_title = track.title.clone();
    let heart_route = route.clone();
    let heart_track = track.clone();
    let heart_view = view.clone();

    let row_bg = if is_current {
        theme::accent_red_muted()
    } else {
        theme::transparent()
    };

    div()
        .w_full()
        .h(px(56.0))
        .flex()
        .items_center()
        .px_4()
        .bg(row_bg)
        .hover(|s| s.bg(theme::bg_hover()))
        .transition(press_transition())
        .cursor_pointer()
        .border_b_1()
        .border_color(theme::BORDER_HAIRLINE)
        // Number / Playing Indicator / Buffering Spinner
        .child(
            div()
                .w(px(48.0))
                .flex()
                .items_center()
                .child(if is_buffering {
                    themed_icon(icon!(loader_circle), 14.0, ACCENT_RED.into()).into_any_element()
                } else if is_current {
                    themed_icon(icon!(play), 13.0, ACCENT_RED.into()).into_any_element()
                } else {
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(if is_current {
                            ACCENT_RED
                        } else {
                            TEXT_TERTIARY
                        })
                        .child(num_str)
                        .into_any_element()
                }),
        )
        // Title + Cover + Artist
        .child(
            div()
                .flex_1()
                .min_w(px(200.0))
                .flex()
                .items_center()
                .gap_3()
                .child(image_cache::render_remote_cover_with_sink(
                    cover_url, 40.0, 40.0, 6.0, view, cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .min_w(px(0.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(if is_current {
                                            ACCENT_RED
                                        } else {
                                            TEXT_PRIMARY
                                        })
                                        .truncate()
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .px(px(3.5))
                                        .py(px(0.5))
                                        .rounded(px(theme::RADIUS_SM))
                                        .bg(theme::accent_red_soft())
                                        .text_color(ACCENT_RED)
                                        .text_size(px(theme::FONT_CAPTION_MIN))
                                        .line_height(px(11.0))
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .child("SQ"),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(TEXT_SECONDARY)
                                .truncate()
                                .child(artists),
                        ),
                ),
        )
        // Album
        .child(
            div()
                .flex_1()
                .min_w(px(110.0))
                .max_w(px(260.0))
                .text_xs()
                .text_color(TEXT_SECONDARY)
                .truncate()
                .child(album),
        )
        // Duration
        .child(
            div()
                .w(px(60.0))
                .text_right()
                .text_xs()
                .text_color(TEXT_TERTIARY)
                .child(duration),
        )
        .child(
            div()
                .id(gpui::SharedString::from(format!(
                    "online-playlist-liked-{index}"
                )))
                .w(px(64.0))
                .flex()
                .items_center()
                .justify_center()
                .child(if is_liked {
                    // A liked row shares the mini player's solid heart for every
                    // provider; a red outline still read as "not liked".
                    lucide_gpui::filled_icon(icon!(heart), 15.0, ACCENT_RED.into())
                        .into_any_element()
                } else {
                    themed_icon(icon!(heart), 15.0, TEXT_TERTIARY.into()).into_any_element()
                })
                .when(can_like, |element| {
                    element
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::bg_hover()))
                        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = heart_view.update(cx, |app, cx| {
                                app.toggle_online_track_liked(
                                    heart_route.clone(),
                                    heart_track.clone(),
                                    cx,
                                );
                            });
                        })
                }),
        )
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(view, move |this, _, _, cx| {
                // A newer selection supersedes/cancels the previous online prepare task in
                // MusicApp. Never turn buffering into a global input lock for the playlist.
                this.play_online_playlist_track_shared(
                    track_route.clone(),
                    song_playlist_title.clone(),
                    song_playlist_tracks.clone(),
                    track_index,
                    cx,
                );
            }),
        )
        .on_mouse_down(
            gpui::MouseButton::Right,
            app_listener(view, move |this, event: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.open_context_menu(
                    event.position,
                    menu_title.clone(),
                    crate::ui::components::modal::ContextMenuTarget::OnlineTrack {
                        route: menu_route.clone(),
                        track: menu_track.clone(),
                    },
                    cx,
                );
            }),
        )
        .into_any_element()
}

#[cfg(test)]
mod heart_state_tests {
    use super::online_row_liked;

    #[test]
    fn current_row_uses_the_playing_tracks_authoritative_like_state() {
        assert!(online_row_liked(true, Some(true), false));
        assert!(!online_row_liked(true, Some(false), true));
        assert!(online_row_liked(true, None, true));
        assert!(!online_row_liked(false, Some(true), false));
        assert!(online_row_liked(false, Some(false), true));
    }
}

#[cfg(test)]
mod sort_tests {
    use super::*;
    use crate::ui::components::sortable_header::{SortDirection, SortState};

    fn track(title: &str, album: &str, duration: Option<u64>) -> RemoteTrack {
        RemoteTrack {
            source: crate::plugin::abi::SourceTrackRef {
                provider_id: "netease".into(),
                source_id: title.into(),
            },
            title: title.into(),
            artists: vec!["artist".into()],
            album: album.into(),
            duration_ms: duration,
            ..Default::default()
        }
    }

    fn titles(tracks: &[RemoteTrack]) -> Vec<&str> {
        tracks.iter().map(|track| track.title.as_str()).collect()
    }

    #[test]
    fn sorted_tracks_follow_title_and_duration_directions() {
        let mut app = MusicApp::new(false);
        let route = PluginRoute {
            plugin_id: "plugin".into(),
            provider_id: "netease".into(),
            account_id: "account".into(),
            priority: 0,
            is_default: true,
        };
        let tracks: Arc<[RemoteTrack]> = vec![
            track("Bravo", "B", Some(300_000)),
            track("alpha", "A", Some(100_000)),
            track("Charlie", "C", None),
        ]
        .into();
        app.online_playlist_sort = Some(SortState {
            key: OnlinePlaylistSortKey::Title,
            direction: SortDirection::Ascending,
        });

        let sorted = sorted_online_playlist_tracks(&app, &route, &tracks);
        assert_eq!(titles(&sorted), vec!["alpha", "Bravo", "Charlie"]);

        app.online_playlist_sort = Some(SortState {
            key: OnlinePlaylistSortKey::Duration,
            direction: SortDirection::Descending,
        });
        let sorted = sorted_online_playlist_tracks(&app, &route, &tracks);
        assert_eq!(titles(&sorted), vec!["Bravo", "alpha", "Charlie"]);
    }

    #[test]
    fn sorted_tracks_preserve_album_ties_by_title() {
        let mut app = MusicApp::new(false);
        let route = PluginRoute {
            plugin_id: "plugin".into(),
            provider_id: "netease".into(),
            account_id: "account".into(),
            priority: 0,
            is_default: true,
        };
        let tracks: Arc<[RemoteTrack]> = vec![
            track("Zulu", "Same", Some(1)),
            track("Alpha", "Same", Some(2)),
        ]
        .into();
        app.online_playlist_sort = Some(SortState {
            key: OnlinePlaylistSortKey::Album,
            direction: SortDirection::Ascending,
        });

        let sorted = sorted_online_playlist_tracks(&app, &route, &tracks);
        assert_eq!(titles(&sorted), vec!["Alpha", "Zulu"]);
    }
}
