use std::sync::Arc;

use gpui::{AnyElement, App, IntoElement, WeakEntity, div, list, point, prelude::*, px};
use lucide_gpui::icon;

use crate::{
    model::AppPage,
    plugin::abi::{PluginRoute, RemoteTrack},
    ui::{
        components::{
            scrollbar::{scrollbar_geometry, scrollbar_progress_for_pointer},
            sortable_header::{SortDirection, SortState, sort_indices, sortable_header_cell},
        },
        image_cache,
        shell::{MusicApp, app_listener},
        theme::{
            self, ACCENT_RED, text_primary, text_secondary, text_tertiary, TEXT_WHITE, format_time,
            press_transition, themed_icon,
        },
    },
};

const ONLINE_PLAYLIST_HEADER_ITEM: usize = 0;
const ONLINE_PLAYLIST_TABLE_HEADER_ITEM: usize = 1;
const ONLINE_PLAYLIST_SCROLL_TRACK_WIDTH: f32 = 10.0;
const ONLINE_PLAYLIST_SCROLL_THUMB_WIDTH: f32 = 6.0;
const ONLINE_PLAYLIST_SCROLL_RIGHT_INSET: f32 = 2.0;
const ONLINE_PLAYLIST_SCROLL_TRACK_INSET: f32 = 8.0;
const ONLINE_PLAYLIST_SCROLL_MIN_THUMB: f32 = 36.0;

#[derive(Clone, Copy)]
struct OnlinePlaylistScrollDrag;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnlinePlaylistSortKey {
    Title,
    Album,
    Duration,
    Liked,
}

/// The playlist header and table header are the first two list items.
pub(crate) const ONLINE_PLAYLIST_FIRST_TRACK_ITEM: usize = 2;

impl OnlinePlaylistSortKey {
    pub(crate) fn initial_direction(self) -> SortDirection {
        match self {
            // Liked-first is the useful default for a favorite column.
            Self::Liked => SortDirection::Descending,
            Self::Title | Self::Album | Self::Duration => SortDirection::Ascending,
        }
    }
}

fn compact_online_playlist(android: bool, width: f32) -> bool {
    android && width < 620.0
}

pub(super) fn render<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    viewport_width: f32,
    cx: &gpui::Context<V>,
) -> gpui::AnyElement {
    let mobile = cfg!(target_os = "android");
    let compact = compact_online_playlist(mobile, viewport_width);
    let Some(data) = &app.active_online_playlist else {
        return div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(text_secondary())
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
    let display_subtitle =
        if subtitle.starts_with("共 ") || subtitle == format!("共 {track_count} 首歌曲") {
            String::new()
        } else {
            subtitle
        };

    let content_items = ONLINE_PLAYLIST_FIRST_TRACK_ITEM + tracks.len();
    // Keep the full viewport under the floating capsule; only the final list
    // item reserves enough clearance to reach the last track's controls.
    let item_count = content_items + usize::from(mobile);
    if app.online_playlist_list.item_count() != item_count {
        app.online_playlist_list.reset(item_count);
    }

    let current_index = app
        .current_online_source_for_route(&route)
        .and_then(|source| tracks.iter().position(|track| &track.source == source));
    let can_like =
        crate::plugin::management::supports_like_sync(&route.plugin_id, &route.provider_id);
    let liked_source_ids = app.online_liked_source_ids(&route);
    let current_liked = current_index.and_then(|_| app.current_liked_state());
    let buffering_index = app.online_track_buffering.as_deref().and_then(|source_id| {
        tracks
            .iter()
            .position(|track| track.source.source_id == source_id)
    });
    let sort = app.online_playlist_sort;

    let list_view = view.clone();
    let page_sink = cx.weak_entity();
    let tracks_for_list = tracks.clone();
    let title_for_list = title.clone();
    let route_for_list = route.clone();
    let cover_for_list = cover_url.clone();
    let subtitle_for_list = display_subtitle;

    let list = list(
        app.online_playlist_list.clone(),
        move |item, _window, cx| {
            if mobile && item == content_items {
                return div().w_full().h(px(super::control_glass::MOBILE_CAPSULE_RESERVE))
                    .into_any_element();
            }
            if item == ONLINE_PLAYLIST_HEADER_ITEM {
                return render_playlist_header(
                    &title_for_list,
                    &subtitle_for_list,
                    cover_for_list.as_deref(),
                    &route_for_list,
                    tracks_for_list.clone(),
                    loading,
                    track_count,
                    mobile,
                    compact,
                    &list_view,
                    &page_sink,
                    cx,
                );
            }
            if item == ONLINE_PLAYLIST_TABLE_HEADER_ITEM {
                return if tracks_for_list.is_empty() {
                    render_playlist_empty_state(loading)
                } else {
                    render_online_table_header(sort, compact, &list_view)
                };
            }
            let index = item - ONLINE_PLAYLIST_FIRST_TRACK_ITEM;
            let Some(track) = tracks_for_list.get(index) else {
                return div().into_any_element();
            };
            let is_buffering = buffering_index == Some(index);
            let is_current = current_index == Some(index);
            let is_liked = if is_current {
                current_liked.unwrap_or_else(|| liked_source_ids.contains(&track.source.source_id))
            } else {
                liked_source_ids.contains(&track.source.source_id)
            };
            div()
                .w_full()
                .px(px(if compact { 14.0 } else { 32.0 }))
                .child(render_online_song_row(
                    index + 1,
                    track,
                    &route_for_list,
                    &title_for_list,
                    tracks_for_list.clone(),
                    index,
                    &list_view,
                    is_buffering,
                    is_current,
                    is_liked,
                    can_like,
                    compact,
                    cx,
                ))
                .into_any_element()
        },
    )
    .size_full();

    div()
        .id("online-playlist-page")
        .size_full()
        .overflow_hidden()
        .bg(theme::bg_canvas())
        .flex()
        .flex_col()
        .children((!mobile).then(|| {
            div().flex_none().px_8().pt_5().pb_2().child(
                div().w_full().flex().items_center().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_0p5()
                        .cursor_pointer()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(text_secondary())
                        .hover(|s| s.text_color(ACCENT_RED))
                        .transition(theme::hover_transition())
                        .child(themed_icon(icon!(arrow_left), 16.0, text_secondary().into()))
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
        }))
        .child(
            div().flex_1().min_h(px(0.0)).when(!mobile, |body| body.pb_6()).child(
                div()
                    .relative()
                    .size_full()
                    .group("online-playlist-scroll")
                    .child(list)
                    .children((!cfg!(target_os = "android")).then(|| online_playlist_scrollbar(app, view))),
            ),
        )
        .into_any_element()
}

fn render_playlist_header<V: 'static>(
    title: &str,
    subtitle: &str,
    cover_url: Option<&str>,
    route: &PluginRoute,
    tracks: Arc<[RemoteTrack]>,
    loading: bool,
    track_count: usize,
    mobile: bool,
    compact: bool,
    view: &WeakEntity<MusicApp>,
    page_sink: &WeakEntity<V>,
    cx: &mut App,
) -> AnyElement {
    let first_track = tracks.first().cloned();
    let all_route = route.clone();
    let all_title = title.to_string();
    let all_tracks = tracks.clone();
    let cover_size = if compact { 58.0 } else { 88.0 };

    div()
        .w_full()
        .px(px(if compact { 16.0 } else { 32.0 }))
        .pt(px(if mobile { 12.0 } else { 4.0 }))
        .pb_4()
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(if compact { 12.0 } else { 20.0 }))
                .py_1()
                .child(
                    div()
                        .size(px(cover_size))
                        .flex_none()
                        .rounded_xl()
                        .overflow_hidden()
                        .child(image_cache::render_remote_cover_with_sink(
                            cover_url, cover_size, cover_size, 12.0, page_sink, cx,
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
                                .children((!compact).then(|| {
                                    div()
                                        .flex_none()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_md()
                                        .bg(theme::accent_red_muted())
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(ACCENT_RED)
                                        .child("歌单")
                                }))
                                .child(
                                    div()
                                        .min_w(px(0.0))
                                        .text_xl()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(text_primary())
                                        .truncate()
                                        .child(title.to_string()),
                                ),
                        )
                        .children((!subtitle.is_empty()).then(|| {
                            div()
                                .text_xs()
                                .text_color(text_secondary())
                                .truncate()
                                .child(subtitle.to_string())
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .when(mobile, |row| row.flex_wrap())
                                .pt_1()
                                .child(
                                    div()
                                        .id("playlist-play-all-btn")
                                        .flex_none()
                                        .when(mobile, |button| button.min_h(px(44.0)))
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
                                .children((!mobile).then(|| {
                                    div()
                                        .id("playlist-download-all-btn")
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .px_3p5()
                                        .py_1p5()
                                        .rounded_full()
                                        .text_color(text_secondary())
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme::bg_hover()))
                                        .transition(press_transition())
                                        .child(themed_icon(
                                            icon!(download),
                                            13.0,
                                            text_secondary().into(),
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
                                                this.report_download_unavailable(cx);
                                            }),
                                        )
                                }))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(text_tertiary())
                                        .child(if loading {
                                            "正在加载歌曲列表…".to_string()
                                        } else {
                                            format!("共 {track_count} 首歌曲")
                                        }),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

fn render_online_table_header(
    sort: Option<SortState<OnlinePlaylistSortKey>>,
    compact: bool,
    view: &WeakEntity<MusicApp>,
) -> AnyElement {
    if compact {
        // The compact rows carry artist and duration; no desktop table labels.
        return div().h(px(4.0)).into_any_element();
    }
    div()
        .w_full()
        .px_8()
        .child(
            div()
                .w_full()
                .h(px(40.0))
                .flex()
                .items_center()
                .px_4()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(text_tertiary())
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
        .into_any_element()
}

fn render_playlist_empty_state(loading: bool) -> AnyElement {
    div()
        .w_full()
        .px_8()
        .py_12()
        .flex()
        .items_center()
        .justify_center()
        .text_sm()
        .text_color(text_tertiary())
        .child(if loading {
            "正在加载歌曲列表…"
        } else {
            "此歌单暂无可播放歌曲"
        })
        .into_any_element()
}

fn online_playlist_scrollbar(app: &MusicApp, view: &WeakEntity<MusicApp>) -> AnyElement {
    let state = app.online_playlist_list.clone();
    let viewport_height = f32::from(state.viewport_bounds().size.height);
    let max_offset = f32::from(state.scrollbar_max_offset().height);
    let offset = f32::from(state.scrollbar_offset().y);
    let Some(geometry) = scrollbar_geometry(
        viewport_height,
        max_offset,
        offset,
        ONLINE_PLAYLIST_SCROLL_TRACK_INSET,
        ONLINE_PLAYLIST_SCROLL_MIN_THUMB,
    ) else {
        return div().into_any_element();
    };

    let thumb = div()
        .absolute()
        .top(px(geometry.thumb_top))
        .right(px((ONLINE_PLAYLIST_SCROLL_TRACK_WIDTH
            - ONLINE_PLAYLIST_SCROLL_THUMB_WIDTH)
            / 2.0))
        .w(px(ONLINE_PLAYLIST_SCROLL_THUMB_WIDTH))
        .h(px(geometry.thumb_height))
        .rounded_full()
        .bg(theme::text_tertiary())
        .hover(|s| s.bg(theme::text_secondary()));

    let dragging = app.online_playlist_scroll_grab.is_some();
    div()
        .id("online-playlist-scrollbar")
        .absolute()
        .top(px(ONLINE_PLAYLIST_SCROLL_TRACK_INSET))
        .bottom(px(ONLINE_PLAYLIST_SCROLL_TRACK_INSET))
        .right(px(ONLINE_PLAYLIST_SCROLL_RIGHT_INSET))
        .w(px(ONLINE_PLAYLIST_SCROLL_TRACK_WIDTH))
        .rounded_full()
        .opacity(if dragging { 1.0 } else { 0.55 })
        .group_hover("online-playlist-scroll", |style| style.opacity(1.0))
        .transition(theme::hover_transition())
        .cursor_pointer()
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(view, |this, event: &gpui::MouseDownEvent, _, cx| {
                let state = this.online_playlist_list.clone();
                let viewport = state.viewport_bounds();
                let viewport_height = f32::from(viewport.size.height);
                let max_offset = f32::from(state.scrollbar_max_offset().height);
                let offset = f32::from(state.scrollbar_offset().y);
                let Some(geometry) = scrollbar_geometry(
                    viewport_height,
                    max_offset,
                    offset,
                    ONLINE_PLAYLIST_SCROLL_TRACK_INSET,
                    ONLINE_PLAYLIST_SCROLL_MIN_THUMB,
                ) else {
                    return;
                };
                let local_y = f32::from(event.position.y)
                    - f32::from(viewport.top())
                    - ONLINE_PLAYLIST_SCROLL_TRACK_INSET;
                let on_thumb = local_y >= geometry.thumb_top
                    && local_y <= geometry.thumb_top + geometry.thumb_height;
                let grab_offset = if on_thumb {
                    local_y - geometry.thumb_top
                } else {
                    geometry.thumb_height / 2.0
                };
                this.online_playlist_scroll_grab = Some(grab_offset);
                state.scrollbar_drag_started();
                if !on_thumb
                    && let Some(progress) = scrollbar_progress_for_pointer(
                        local_y,
                        geometry.track_height,
                        geometry.thumb_height,
                        grab_offset,
                    )
                {
                    state.set_offset_from_scrollbar(point(px(0.0), px(progress * max_offset)));
                }
                cx.stop_propagation();
                this.notify_online_playlist_surface(cx);
            }),
        )
        .on_mouse_up(
            gpui::MouseButton::Left,
            app_listener(view, |this, _: &gpui::MouseUpEvent, _, cx| {
                this.online_playlist_scroll_grab = None;
                this.online_playlist_list.scrollbar_drag_ended();
                this.notify_online_playlist_surface(cx);
            }),
        )
        .on_mouse_up_out(
            gpui::MouseButton::Left,
            app_listener(view, |this, _: &gpui::MouseUpEvent, _, cx| {
                this.online_playlist_scroll_grab = None;
                this.online_playlist_list.scrollbar_drag_ended();
                this.notify_online_playlist_surface(cx);
            }),
        )
        .on_drag(OnlinePlaylistScrollDrag, |_, _, _, cx| {
            cx.new(|_| gpui::Empty)
        })
        .on_drag_move::<OnlinePlaylistScrollDrag>(app_listener(
            view,
            |this, event: &gpui::DragMoveEvent<OnlinePlaylistScrollDrag>, _, cx| {
                let state = this.online_playlist_list.clone();
                let viewport_height = f32::from(state.viewport_bounds().size.height);
                let max_offset = f32::from(state.scrollbar_max_offset().height);
                let offset = f32::from(state.scrollbar_offset().y);
                let Some(geometry) = scrollbar_geometry(
                    viewport_height,
                    max_offset,
                    offset,
                    ONLINE_PLAYLIST_SCROLL_TRACK_INSET,
                    ONLINE_PLAYLIST_SCROLL_MIN_THUMB,
                ) else {
                    return;
                };
                let local_y = f32::from(event.event.position.y) - f32::from(event.bounds.top());
                let grab_offset = this
                    .online_playlist_scroll_grab
                    .unwrap_or(geometry.thumb_height / 2.0);
                let Some(progress) = scrollbar_progress_for_pointer(
                    local_y,
                    geometry.track_height,
                    geometry.thumb_height,
                    grab_offset,
                ) else {
                    return;
                };
                state.set_offset_from_scrollbar(point(px(0.0), px(progress * max_offset)));
                this.notify_online_playlist_surface(cx);
            },
        ))
        .child(thumb)
        .into_any_element()
}

pub(crate) fn sorted_online_playlist_tracks(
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
    compact: bool,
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
        .id(("online-track-row", index))
        .relative()
        .w_full()
        .h(px(if compact { 60.0 } else { 56.0 }))
        .flex()
        .items_center()
        .px(px(if compact { 5.0 } else { 16.0 }))
        .rounded_lg()
        .bg(row_bg)
        .children(super::touch_feedback::layer(("online-playlist", index), 8.0, theme::bg_hover()))
        .when(!cfg!(target_os = "android"), |row| row.hover(|style| style.bg(theme::bg_hover())))
        .transition(press_transition())
        .cursor_pointer()
        // Number / Playing Indicator / Buffering Spinner
        .child(
            div()
                .w(px(if compact { 24.0 } else { 48.0 }))
                .flex_none()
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
                            text_tertiary()
                        })
                        .child(num_str)
                        .into_any_element()
                }),
        )
        // Title + Cover + Artist
        .child(
            div()
                .flex_1()
                .min_w(px(if compact { 0.0 } else { 200.0 }))
                .flex()
                .items_center()
                .gap(px(if compact { 8.0 } else { 12.0 }))
                .child(image_cache::render_remote_cover_with_sink(
                    cover_url, 40.0, 40.0, 6.0, view, cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .flex_1()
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
                                            text_primary()
                                        })
                                        .truncate()
                                        .child(title),
                                )
                                .children((!compact).then(|| {
                                    div()
                                        .flex_none()
                                        .px(px(3.5))
                                        .py(px(0.5))
                                        .rounded(px(theme::RADIUS_SM))
                                        .bg(theme::accent_red_soft())
                                        .text_color(ACCENT_RED)
                                        .text_size(px(theme::FONT_CAPTION_MIN))
                                        .line_height(px(11.0))
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .child("SQ")
                                })),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(text_secondary())
                                .truncate()
                                .child(artists),
                        ),
                ),
        )
        // Album stays a separate column on wide windows.
        .children((!compact).then(|| {
            div()
                .flex_1()
                .min_w(px(110.0))
                .max_w(px(260.0))
                .text_xs()
                .text_color(text_secondary())
                .truncate()
                .child(album)
        }))
        // Duration
        .child(
            div()
                .w(px(if compact { 37.0 } else { 60.0 }))
                .flex_none()
                .text_right()
                .text_xs()
                .text_color(text_tertiary())
                .child(duration),
        )
        .children((!compact || can_like).then(|| {
            div()
                .id(gpui::SharedString::from(format!(
                    "online-playlist-liked-{index}"
                )))
                .w(px(if compact { 44.0 } else { 64.0 }))
                .h(px(44.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(if is_liked {
                    // A liked row shares the mini player's solid heart for every
                    // provider; a red outline still read as "not liked".
                    lucide_gpui::filled_icon(icon!(heart), 15.0, ACCENT_RED.into())
                        .into_any_element()
                } else {
                    themed_icon(icon!(heart), 15.0, text_tertiary().into()).into_any_element()
                })
                .when(can_like, |element| {
                    element
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::bg_hover()))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = heart_view.update(cx, |app, cx| {
                                app.toggle_online_track_liked(
                                    heart_route.clone(),
                                    heart_track.clone(),
                                    cx,
                                );
                            });
                        })
                })
        }))
        .on_click(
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
