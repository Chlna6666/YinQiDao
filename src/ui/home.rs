use std::collections::HashSet;

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnimationProperty, Context, ElementId, IntoElement, ObjectFit,
    SharedString, TransformOrigin, WeakEntity, deferred, div, img, linear_color_stop,
    linear_gradient, point, prelude::*, px, rgb,
};
use lucide_gpui::icon;

use crate::{model::Track, plugin::abi::PluginRoute, ui::image_cache};

use super::{
    components::scrollbar::{scrollbar_geometry, scrollbar_progress_for_pointer},
    shell::{MusicApp, app_listener},
    theme::{
        self, ACCENT_RED, border_card, text_primary, text_secondary, text_tertiary, TEXT_WHITE,
        dark, elegant_gradient_for, format_time, press_transition, themed_icon,
    },
};

/// Local-library statistics and featured albums, built only when the catalog changes.
///
/// GPUI can render HomePage for unrelated root invalidations. Cache catalog
/// aggregation instead of repeating two O(N) HashSet scans and an album search.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct HomeLibrarySummary {
    track_count: usize,
    album_count: usize,
    artist_count: usize,
    featured_indices: [Option<usize>; 8],
}

impl HomeLibrarySummary {
    pub(super) fn from_tracks(tracks: &[Track]) -> Self {
        Self::from_catalog(
            tracks
                .iter()
                .map(|track| (track.album.as_str(), track.artist.as_str())),
        )
    }

    fn from_catalog<'a>(catalog: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut albums = HashSet::new();
        let mut artists = HashSet::new();
        let mut summary = Self::default();
        let mut featured_count = 0;
        for (index, (album, artist)) in catalog.into_iter().enumerate() {
            summary.track_count += 1;
            if albums.insert(album) && featured_count < summary.featured_indices.len() {
                summary.featured_indices[featured_count] = Some(index);
                featured_count += 1;
            }
            artists.insert(artist);
        }
        summary.album_count = albums.len();
        summary.artist_count = artists.len();
        summary
    }
}

pub(super) const FEATURE_CARD_COUNT: usize = 6;

pub(super) fn render<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
    catalog: &HomeLibrarySummary,
) -> gpui::AnyElement {
    let has_online_plugin = app.has_online_plugins;
    let is_authenticated = app.online_authenticated;
    let has_online_content = !app.online_daily_tracks.is_empty()
        || !app.online_playlists.is_empty()
        || !app.online_new_tracks.is_empty();

    let mut home = div()
        .id("home-scroll")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(&app.home_scroll)
        .flex()
        .flex_col()
        .p_8()
        .gap_8()
        .child(header(app, view));

    if has_online_plugin && is_authenticated {
        // 在线服务已登录：优先显示在线音乐推荐
        home = home
            .child(discover_feature_cards(app, view, cx))
            .children(recommended_playlists_section(app, view, cx))
            .children(daily_recommended_tracks_section(app, view, cx));

        if !app.tracks.is_empty() {
            home = home.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_8()
                    .child(stats_overview(catalog))
                    .child(featured_albums_section(app, view, catalog))
                    .child(recent_tracks_section(app, view)),
            );
        } else if !has_online_content && !app.online_recommendations_loading {
            home = home.child(empty_state(app, view));
        }
    } else if has_online_plugin && !is_authenticated {
        // 在线服务可用但未登录：提供登录引导卡片与本地音乐展示
        home = home.child(login_invitation_card(view));

        if !app.tracks.is_empty() {
            home = home.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_8()
                    .child(stats_overview(catalog))
                    .child(featured_albums_section(app, view, catalog))
                    .child(recent_tracks_section(app, view)),
            );
        } else {
            home = home.child(empty_state(app, view));
        }
    } else {
        // 纯本地音乐模式（无在线插件或已禁用）：只展示本地音乐库，绝不展示登录卡片
        if !app.tracks.is_empty() {
            home = home.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_8()
                    .child(stats_overview(catalog))
                    .child(featured_albums_section(app, view, catalog))
                    .child(recent_tracks_section(app, view)),
            );
        } else {
            home = home.child(empty_state(app, view));
        }
    }

    div()
        .id("home-root")
        .group("home-scroll")
        .relative()
        .size_full()
        .child(home)
        .child(home_scrollbar(app, view))
        .into_any_element()
}

const HOME_SCROLL_TRACK_INSET: f32 = 8.0;
const HOME_SCROLL_TRACK_WIDTH: f32 = 10.0;
const HOME_SCROLL_THUMB_WIDTH: f32 = 6.0;
const HOME_SCROLL_RIGHT_INSET: f32 = 3.0;
const HOME_SCROLL_MIN_THUMB: f32 = 36.0;

#[derive(Clone)]
struct HomeScrollDrag;

fn home_scrollbar(app: &MusicApp, view: &WeakEntity<MusicApp>) -> gpui::AnyElement {
    let viewport = app.home_scroll.bounds();
    let viewport_height = f32::from(viewport.size.height);
    let max_offset = f32::from(app.home_scroll.max_offset().height);
    let offset = f32::from(app.home_scroll.offset().y);
    let Some(geometry) = scrollbar_geometry(
        viewport_height,
        max_offset,
        offset,
        HOME_SCROLL_TRACK_INSET,
        HOME_SCROLL_MIN_THUMB,
    ) else {
        return div().into_any_element();
    };
    let dragging = app.home_scroll_grab.is_some();
    let thumb = div()
        .absolute()
        .top(px(geometry.thumb_top))
        .right(px((HOME_SCROLL_TRACK_WIDTH - HOME_SCROLL_THUMB_WIDTH) / 2.0))
        .w(px(HOME_SCROLL_THUMB_WIDTH))
        .h(px(geometry.thumb_height))
        .rounded_full()
        .bg(theme::text_tertiary())
        .hover(|style| style.bg(theme::text_secondary()));
    let mut rail = div()
        .id("home-scrollbar")
        .absolute()
        .top(px(HOME_SCROLL_TRACK_INSET))
        .bottom(px(HOME_SCROLL_TRACK_INSET))
        .right(px(HOME_SCROLL_RIGHT_INSET))
        .w(px(HOME_SCROLL_TRACK_WIDTH))
        .rounded_full()
        .opacity(if dragging { 1.0 } else { 0.0 })
        .transition(theme::hover_transition())
        .cursor_pointer()
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(view, |this, event: &gpui::MouseDownEvent, _, cx| {
                let viewport = this.home_scroll.bounds();
                let viewport_height = f32::from(viewport.size.height);
                let max_offset = f32::from(this.home_scroll.max_offset().height);
                let offset = f32::from(this.home_scroll.offset().y);
                let Some(geometry) = scrollbar_geometry(
                    viewport_height,
                    max_offset,
                    offset,
                    HOME_SCROLL_TRACK_INSET,
                    HOME_SCROLL_MIN_THUMB,
                ) else {
                    return;
                };
                let local_y = f32::from(event.position.y)
                    - f32::from(viewport.top())
                    - HOME_SCROLL_TRACK_INSET;
                let on_thumb = local_y >= geometry.thumb_top
                    && local_y <= geometry.thumb_top + geometry.thumb_height;
                let grab_offset = if on_thumb {
                    local_y - geometry.thumb_top
                } else {
                    geometry.thumb_height / 2.0
                };
                this.home_scroll_grab = Some(grab_offset);
                cx.notify();
                if on_thumb {
                    return;
                }
                let Some(progress) = scrollbar_progress_for_pointer(
                    local_y,
                    geometry.track_height,
                    geometry.thumb_height,
                    grab_offset,
                ) else {
                    return;
                };
                this.home_scroll
                    .set_offset(point(px(0.0), px(-progress * max_offset)));
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_mouse_up(
            gpui::MouseButton::Left,
            app_listener(view, |this, _, _, cx| {
                this.home_scroll_grab = None;
                cx.notify();
            }),
        )
        .on_mouse_up_out(
            gpui::MouseButton::Left,
            app_listener(view, |this, _, _, cx| {
                this.home_scroll_grab = None;
                cx.notify();
            }),
        )
        .on_drag(HomeScrollDrag, |_, _, _, cx| cx.new(|_| gpui::Empty))
        .on_drag_move::<HomeScrollDrag>(app_listener(
            view,
            |this, event: &gpui::DragMoveEvent<HomeScrollDrag>, _, cx| {
                let viewport_height = f32::from(this.home_scroll.bounds().size.height);
                let max_offset = f32::from(this.home_scroll.max_offset().height);
                let offset = f32::from(this.home_scroll.offset().y);
                let Some(geometry) = scrollbar_geometry(
                    viewport_height,
                    max_offset,
                    offset,
                    HOME_SCROLL_TRACK_INSET,
                    HOME_SCROLL_MIN_THUMB,
                ) else {
                    return;
                };
                let local_y = f32::from(event.event.position.y) - f32::from(event.bounds.top());
                let grab_offset = this.home_scroll_grab.unwrap_or(geometry.thumb_height / 2.0);
                let Some(progress) = scrollbar_progress_for_pointer(
                    local_y,
                    geometry.track_height,
                    geometry.thumb_height,
                    grab_offset,
                ) else {
                    return;
                };
                let target = -progress * max_offset;
                if (offset - target).abs() < 0.5 {
                    return;
                }
                this.home_scroll.set_offset(point(px(0.0), px(target)));
                cx.notify();
            },
        ))
        .child(thumb);
    if !dragging {
        rail = rail.group_hover("home-scroll", |style| style.opacity(1.0));
    }
    rail.into_any_element()
}

fn login_invitation_card(view: &WeakEntity<MusicApp>) -> gpui::AnyElement {
    div()
        .id("home-login-card")
        .w_full()
        .flex_none()
        .p_6()
        .rounded_2xl()
        .bg(theme::bg_card())
        .border_1()
        .border_color(border_card())
        .flex()
        .items_center()
        .justify_between()
        .gap_6()
        .child(
            div()
                .flex()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .size(px(48.0))
                        .rounded_xl()
                        .bg(theme::accent_red_muted())
                        .border_1()
                        .border_color(theme::accent_red_border())
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_none()
                        .child(themed_icon(icon!(sparkles), 24.0, ACCENT_RED.into())),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_base()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(text_primary())
                                .child("登录网易云音乐 · 解锁在线推荐与云端曲库"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(text_secondary())
                                .child("支持扫码、Cookie、手机号等快捷认证；登录后即可同步每日推荐、私人雷达、云端歌单与 SQ 无损试听。"),
                        ),
                ),
        )
        .child(
            div()
                .id("home-login-card-btn")
                .flex_none()
                .h(px(38.0))
                .px_5()
                .py_2_5()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .bg(ACCENT_RED)
                .text_color(gpui::white())
                .hover(|s| s.bg(theme::accent_red_active()))
                .transition(press_transition())
                .active(|s| s.scale(theme::PRESS_STANDARD))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("立即登录"),
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    app_listener(view, |this, _, _, cx| {
                        this.open_modal(crate::ui::components::modal::GlobalModal::ServiceAuth, cx);
                    }),
                ),
        )
        .into_any_element()
}

fn header(app: &MusicApp, view: &WeakEntity<MusicApp>) -> impl IntoElement {
    let greeting = current_time_greeting();
    let platform_name = available_platform_routes(app)
        .into_iter()
        .find(|(route, _)| {
            app.online_route.as_ref().is_some_and(|current| {
                current.plugin_id == route.plugin_id
                    && current.provider_id == route.provider_id
                    && current.account_id == route.account_id
            })
        })
        .map(|(_, label)| label)
        .unwrap_or_else(|| "在线音乐".to_string());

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
                        .child(greeting),
                )
                .child(div().text_sm().text_color(text_secondary()).child(
                    if app.has_online_plugins && app.online_authenticated {
                        if app.online_recommendations_loading {
                            format!("正在同步{platform_name}每日推荐与个性化歌单…")
                        } else if !app.online_daily_tracks.is_empty()
                            || !app.online_playlists.is_empty()
                        {
                            format!("{platform_name}推荐已同步 · 畅享高品质音乐")
                        } else {
                            "畅享海量云端曲库与每日个性化推荐".to_string()
                        }
                    } else if app.scan_in_progress {
                        "正在高速扫描音乐目录元数据…".to_string()
                    } else if app.has_online_plugins {
                        "畅享海量云端曲库与本地离线音乐库".to_string()
                    } else {
                        "本地音乐库 · 离线畅享高品质音乐".to_string()
                    },
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .children(platform_switcher(app, view))
                .children(
                    (app.has_online_plugins && !app.online_authenticated).then(|| {
                        div()
                            .id("home-login-header")
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_4()
                            .py_2()
                            .rounded_full()
                            .cursor_pointer()
                            .bg(theme::accent_red_muted())
                            .text_color(ACCENT_RED)
                            .border_1()
                            .border_color(theme::accent_red_border())
                            .hover(|s| s.bg(theme::accent_red_active()))
                            .transition(press_transition())
                            .active(|s| s.scale(theme::PRESS_STANDARD))
                            .child(themed_icon(icon!(user), 15.0, ACCENT_RED.into()))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("登录网易云"),
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                app_listener(view, |this, _, _, cx| {
                                    this.open_modal(
                                        crate::ui::components::modal::GlobalModal::ServiceAuth,
                                        cx,
                                    );
                                }),
                            )
                    }),
                ),
        )
}
fn available_platform_routes(app: &MusicApp) -> Vec<(PluginRoute, String)> {
    let Ok(services) = crate::plugin::accounts::service_summaries() else {
        return app
            .online_route
            .clone()
            .map(|route| (route, "当前平台".to_string()))
            .into_iter()
            .collect();
    };
    let mut routes = Vec::new();
    for service in services.into_iter().filter(|service| service.enabled) {
        for provider in service.providers {
            for account in &provider.accounts {
                if account.state
                    != crate::plugin::accounts::PluginAccountSessionStatus::Authenticated
                {
                    continue;
                }
                let label = if provider.accounts.len() > 1 {
                    format!("{} · {}", provider.display_name, account.display_name)
                } else {
                    provider.display_name.clone()
                };
                routes.push((
                    PluginRoute {
                        plugin_id: service.plugin_id.clone(),
                        provider_id: provider.provider_id.clone(),
                        account_id: account.account_id.clone(),
                        priority: account.priority,
                        is_default: account.is_default,
                    },
                    label,
                ));
            }
        }
    }
    routes.sort_by(|left, right| left.1.cmp(&right.1));
    routes.dedup_by(|left, right| left.1 == right.1);
    if routes.is_empty()
        && let Some(route) = &app.online_route
    {
        routes.push((route.clone(), "当前平台".to_string()));
    }
    routes
}

fn platform_switcher(app: &MusicApp, view: &WeakEntity<MusicApp>) -> Option<gpui::AnyElement> {
    if !app.online_authenticated {
        return None;
    }
    let routes = available_platform_routes(app);
    if routes.is_empty() {
        return None;
    }
    let current = app.online_route.as_ref();
    Some(
        div()
            .flex()
            .items_center()
            .gap_2()
            .children(routes.into_iter().map(|(route, label)| {
                let active = current.is_some_and(|current| {
                    current.plugin_id == route.plugin_id
                        && current.provider_id == route.provider_id
                        && current.account_id == route.account_id
                });
                let route = route.clone();
                div()
                    .id(SharedString::from(format!(
                        "home-platform-{}-{}",
                        route.provider_id, route.account_id
                    )))
                    .px_3()
                    .py_1p5()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(if active {
                        theme::accent_red_muted()
                    } else {
                        theme::bg_card().into()
                    })
                    .border_1()
                    .border_color(if active {
                        theme::accent_red_border()
                    } else {
                        border_card().into()
                    })
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(if active { ACCENT_RED } else { text_secondary() })
                    .hover(|style| style.bg(theme::accent_red_active()))
                    .transition(press_transition())
                    .child(label)
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        app_listener(view, move |this, _, _, cx| {
                            this.switch_online_route(route.clone(), cx);
                        }),
                    )
                    .into_any_element()
            }))
            .into_any_element(),
    )
}

fn format_play_count(score: Option<f32>) -> String {
    match score {
        Some(s) if s >= 100_000_000.0 => format!("{:.1}亿", s / 100_000_000.0),
        Some(s) if s >= 10_000.0 => format!("{:.1}万", s / 10_000.0),
        Some(s) if s > 0.0 => format!("{:.0}", s),
        _ => "精选".to_string(),
    }
}

/// 在线兜底路由：优先复用会话内已知的任意来源路由（多插件均适用），
/// 全部缺失时返回空路由（点击目标保持惰性，而不是错误地落到某个固定来源）。
pub(crate) fn fallback_online_route(app: &MusicApp) -> PluginRoute {
    app.online_route
        .clone()
        .or_else(|| {
            app.online_user_playlists
                .first()
                .map(|(route, _)| route.clone())
        })
        .unwrap_or(PluginRoute {
            plugin_id: String::new(),
            provider_id: String::new(),
            account_id: String::new(),
            priority: 0,
            is_default: true,
        })
}

fn discover_feature_cards<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
) -> impl IntoElement {
    let route = app
        .online_route
        .clone()
        .unwrap_or_else(|| fallback_online_route(app));

    // Card 1: 每日推荐
    let card1_subtitle = if let Some(track) = app.online_daily_tracks.first() {
        format!("每日推荐 | 从 [{}] 听起", track.title)
    } else {
        "每日 6:00 更新 · 专属精选".to_string()
    };
    let card1_cover = app
        .online_daily_tracks
        .first()
        .and_then(|t| t.cover_url.as_deref());
    let card1_tracks = app.online_daily_tracks.clone();
    let card1_route = route.clone();

    // Card 2: 心动模式
    let card2_cover = app
        .online_daily_tracks
        .get(1)
        .and_then(|t| t.cover_url.as_deref());
    let card2_track = app
        .online_daily_tracks
        .get(1)
        .cloned()
        .or_else(|| app.online_daily_tracks.first().cloned());
    let card2_route = route.clone();
    let card2_track_rc = card2_track.clone();
    let card2_route_rc = card2_route.clone();

    // Card 3: 私人雷达
    let card3_subtitle = if let Some(pl) = app.online_playlists.first() {
        format!("今天《{}》爱不释耳", pl.collection.title)
    } else {
        "发掘你的专属音乐".to_string()
    };
    let card3_cover = app
        .online_playlists
        .first()
        .and_then(|pl| pl.collection.artwork_url.as_deref());
    let card3_title = app
        .online_playlists
        .first()
        .map(|pl| pl.collection.title.clone())
        .unwrap_or_else(|| "私人雷达".to_string());
    let card3_collection = app
        .online_playlists
        .first()
        .map(|pl| pl.collection.source.clone());
    let card3_route = route.clone();
    let card3_col_rc = card3_collection.clone();
    let card3_route_rc = card3_route.clone();
    let card3_title_rc = card3_title.clone();
    let card3_sub_rc = card3_subtitle.clone();
    let card3_cov_rc = card3_cover.map(String::from);

    // Card 4: 私人漫游
    let card4_cover = app
        .online_daily_tracks
        .get(2)
        .and_then(|t| t.cover_url.as_deref());
    let card4_track = app
        .online_daily_tracks
        .get(2)
        .cloned()
        .or_else(|| app.online_new_tracks.first().cloned());
    let card4_route = route.clone();
    let card4_track_rc = card4_track.clone();
    let card4_route_rc = card4_route.clone();

    // Card 5: 新歌速递
    let card5_subtitle = if let Some(track) = app.online_new_tracks.first() {
        format!("最新《{}》新鲜出炉", track.title)
    } else {
        "精选最新上线新歌".to_string()
    };
    let card5_cover = app
        .online_new_tracks
        .first()
        .and_then(|t| t.cover_url.as_deref());
    let card5_track = app.online_new_tracks.first().cloned();
    let card5_route = route.clone();
    let card5_track_rc = card5_track.clone();
    let card5_route_rc = card5_route.clone();

    // Card 6: 歌单精选
    let card6_subtitle = if let Some(pl) = app.online_playlists.get(1) {
        format!("热门《{}》超高人气", pl.collection.title)
    } else {
        "超十万用户正在收听".to_string()
    };
    let card6_cover = app
        .online_playlists
        .get(1)
        .and_then(|pl| pl.collection.artwork_url.as_deref());
    let card6_title = app
        .online_playlists
        .get(1)
        .map(|pl| pl.collection.title.clone())
        .unwrap_or_else(|| "精选歌单".to_string());
    let card6_collection = app
        .online_playlists
        .get(1)
        .map(|pl| pl.collection.source.clone());
    let card6_route = route.clone();
    let card6_col_rc = card6_collection.clone();
    let card6_route_rc = card6_route.clone();
    let card6_title_rc = card6_title.clone();
    let card6_sub_rc = card6_subtitle.clone();
    let card6_cov_rc = card6_cover.map(String::from);

    // One horizontal track, moved by the renderer-owned compositor. The
    // viewport clips off-screen cards without nesting a wheel scroller inside
    // the vertically scrolling home page.
    let cards = div()
        .id("discover-feature-cards")
        .flex()
        .flex_none()
        .gap_4()
        .child(feature_card(
            app,
            0,
            false,
            "每日推荐",
            card1_subtitle,
            icon!(calendar_heart),
            card1_cover,
            (rgb(0x3a1c1c), rgb(0x6b2222)),
            view,
            cx,
            move |this, cx| {
                if !card1_tracks.is_empty() {
                    this.play_online_playlist_track_shared(
                        card1_route.clone(),
                        "每日歌曲推荐".into(),
                        card1_tracks.clone(),
                        0,
                        cx,
                    );
                } else {
                    this.refresh_online_recommendations(cx);
                }
            },
            move |this, pos, cx| {
                this.open_context_menu(
                    pos,
                    "每日推荐".into(),
                    crate::ui::components::modal::ContextMenuTarget::DailyRecommendations,
                    cx,
                );
            },
        ))
        .child(feature_card(
            app,
            1,
            false,
            "心动模式",
            "你的红心歌曲和更多相似推荐".to_string(),
            icon!(heart),
            card2_cover,
            (rgb(0x3b1120), rgb(0x701a38)),
            view,
            cx,
            move |this, cx| {
                if let Some(track) = card2_track.clone() {
                    this.play_online_remote_track(card2_route.clone(), track, cx);
                } else {
                    this.refresh_online_recommendations(cx);
                }
            },
            move |this, pos, cx| {
                if let Some(track) = card2_track_rc.clone() {
                    this.open_context_menu(
                        pos,
                        track.title.clone(),
                        crate::ui::components::modal::ContextMenuTarget::OnlineTrack {
                            route: card2_route_rc.clone(),
                            track,
                        },
                        cx,
                    );
                }
            },
        ))
        .child(feature_card(
            app,
            2,
            false,
            "私人雷达",
            card3_subtitle,
            icon!(radio),
            card3_cover,
            (rgb(0x23193d), rgb(0x43286e)),
            view,
            cx,
            move |this, cx| {
                if let Some(col) = card3_collection.clone() {
                    this.load_and_play_online_playlist(
                        card3_route.clone(),
                        col,
                        card3_title.clone(),
                        cx,
                    );
                } else {
                    this.refresh_online_recommendations(cx);
                }
            },
            move |this, pos, cx| {
                if let Some(col) = card3_col_rc.clone() {
                    this.open_context_menu(
                        pos,
                        card3_title_rc.clone(),
                        crate::ui::components::modal::ContextMenuTarget::OnlinePlaylist {
                            route: card3_route_rc.clone(),
                            collection: col,
                            title: card3_title_rc.clone(),
                            subtitle: card3_sub_rc.clone(),
                            cover_url: card3_cov_rc.clone(),
                        },
                        cx,
                    );
                }
            },
        ))
        .child(feature_card(
            app,
            3,
            true,
            "私人漫游",
            "开启无限漫游随心听".to_string(),
            icon!(compass),
            card4_cover,
            (rgb(0x13283d), rgb(0x1e486b)),
            view,
            cx,
            move |this, cx| {
                if let Some(track) = card4_track.clone() {
                    this.play_online_remote_track(card4_route.clone(), track, cx);
                } else {
                    this.refresh_online_recommendations(cx);
                }
            },
            move |this, pos, cx| {
                if let Some(track) = card4_track_rc.clone() {
                    this.open_context_menu(
                        pos,
                        track.title.clone(),
                        crate::ui::components::modal::ContextMenuTarget::OnlineTrack {
                            route: card4_route_rc.clone(),
                            track,
                        },
                        cx,
                    );
                }
            },
        ))
        .child(feature_card(
            app,
            4,
            true,
            "新歌速递",
            card5_subtitle,
            icon!(sparkles),
            card5_cover,
            (rgb(0x3a2912), rgb(0x6e4819)),
            view,
            cx,
            move |this, cx| {
                if let Some(track) = card5_track.clone() {
                    this.play_online_remote_track(card5_route.clone(), track, cx);
                } else {
                    this.refresh_online_recommendations(cx);
                }
            },
            move |this, pos, cx| {
                if let Some(track) = card5_track_rc.clone() {
                    this.open_context_menu(
                        pos,
                        track.title.clone(),
                        crate::ui::components::modal::ContextMenuTarget::OnlineTrack {
                            route: card5_route_rc.clone(),
                            track,
                        },
                        cx,
                    );
                }
            },
        ))
        .child(feature_card(
            app,
            5,
            true,
            "精选歌单",
            card6_subtitle,
            icon!(list_music),
            card6_cover,
            (rgb(0x123227), rgb(0x1d5c47)),
            view,
            cx,
            move |this, cx| {
                if let Some(col) = card6_collection.clone() {
                    this.load_and_play_online_playlist(
                        card6_route.clone(),
                        col,
                        card6_title.clone(),
                        cx,
                    );
                } else {
                    this.refresh_online_recommendations(cx);
                }
            },
            move |this, pos, cx| {
                if let Some(col) = card6_col_rc.clone() {
                    this.open_context_menu(
                        pos,
                        card6_title_rc.clone(),
                        crate::ui::components::modal::ContextMenuTarget::OnlinePlaylist {
                            route: card6_route_rc.clone(),
                            collection: col,
                            title: card6_title_rc.clone(),
                            subtitle: card6_sub_rc.clone(),
                            cover_url: card6_cov_rc.clone(),
                        },
                        cx,
                    );
                }
            },
        ));

    const CARD_STEP: f32 = 184.0;
    const VISIBLE_CARDS: usize = 4;
    let max_index = FEATURE_CARD_COUNT.saturating_sub(VISIBLE_CARDS);
    let current = app.home_carousel_index.min(max_index);
    let previous = app.home_carousel_previous_index.min(max_index);
    let animation = Animation::new(Duration::from_millis(320)).with_property(
        AnimationProperty::translation_opacity(
            point(px(-(previous as f32) * CARD_STEP), px(0.0)),
            point(px(-(current as f32) * CARD_STEP), px(0.0)),
            1.0,
            1.0,
        ),
    );
    let track = cards.with_animation(
        ElementId::named_usize("home-feature-track", current),
        animation,
        |element, _| element,
    );

    let left_arrow = (app.home_carousel_hovered && current > 0).then(|| {
        carousel_arrow(
            "home-feature-prev",
            icon!(chevron_left),
            false,
            max_index,
            view,
        )
    });
    let right_arrow = (app.home_carousel_hovered && current < max_index).then(|| {
        carousel_arrow(
            "home-feature-next",
            icon!(chevron_right),
            true,
            max_index,
            view,
        )
    });

    div()
        .id("discover-feature-carousel")
        .relative()
        .w_full()
        .h(px(200.0))
        .flex_none()
        .overflow_hidden()
        .on_hover(app_listener(view, |this, hovered: &bool, _, cx| {
            if this.home_carousel_hovered != *hovered {
                this.home_carousel_hovered = *hovered;
                if !*hovered {
                    this.home_feature_hovered = None;
                }
                cx.notify();
            }
        }))
        .child(track)
        .children(left_arrow)
        .children(right_arrow)
}

fn carousel_arrow(
    id: &'static str,
    icon_path: &'static str,
    forward: bool,
    max_index: usize,
    view: &WeakEntity<MusicApp>,
) -> gpui::AnyElement {
    let view = view.clone();
    div()
        .id(id)
        .absolute()
        .top(px(84.0))
        .when(forward, |element| element.right(px(8.0)))
        .when(!forward, |element| element.left(px(8.0)))
        .size(px(32.0))
        .rounded_full()
        .bg(dark::scrim(0.62))
        .border_1()
        .border_color(dark::white(0.16))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .occlude()
        .hover(|style| style.bg(dark::scrim(0.82)))
        .transition(press_transition())
        .child(themed_icon(icon_path, 18.0, TEXT_WHITE.into()))
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(&view, move |this, _, _, cx| {
                cx.stop_propagation();
                this.home_carousel_previous_index = this.home_carousel_index.min(max_index);
                this.home_carousel_index = if forward {
                    (this.home_carousel_index + 1).min(max_index)
                } else {
                    this.home_carousel_index.saturating_sub(1)
                };
                cx.notify();
            }),
        )
        .with_animation(
            ElementId::from(id),
            Animation::new(Duration::from_millis(150)).with_property(
                AnimationProperty::scale_opacity(
                    0.82,
                    1.0,
                    0.0,
                    1.0,
                    TransformOrigin::new(0.5, 0.5),
                ),
            ),
            |element, _| element,
        )
        .into_any_element()
}

fn feature_card<V, F, R>(
    app: &MusicApp,
    index: usize,
    expand_left: bool,
    title: &'static str,
    subtitle: String,
    badge_icon: &'static str,
    cover_url: Option<&str>,
    fallback_gradient: (gpui::Rgba, gpui::Rgba),
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
    on_click: F,
    on_right_click: R,
) -> impl IntoElement
where
    V: 'static,
    F: Fn(&mut MusicApp, &mut Context<MusicApp>) + 'static,
    R: Fn(&mut MusicApp, gpui::Point<gpui::Pixels>, &mut Context<MusicApp>) + 'static,
{
    let bg_element = if let Some(url) = cover_url {
        image_cache::render_remote_cover_fill(Some(url), 0.0, cx)
    } else {
        div()
            .absolute()
            .inset_0()
            .bg(linear_gradient(
                135.0,
                linear_color_stop(fallback_gradient.0, 0.0),
                linear_color_stop(fallback_gradient.1, 1.0),
            ))
            .into_any_element()
    };
    let hovered = app.home_feature_hovered == Some(index);
    let route = app
        .online_route
        .clone()
        .unwrap_or_else(|| fallback_online_route(app));
    let mut preview_tracks = match index {
        0 | 1 | 3 => app
            .online_daily_tracks
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>(),
        4 => app
            .online_new_tracks
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    if preview_tracks.is_empty()
        && let Some(tracks) = app.feature_preview(index)
    {
        preview_tracks = tracks.to_vec();
    }
    let preview_collection = match index {
        2 => app.online_playlists.first(),
        5 => app.online_playlists.get(1),
        _ => None,
    }
    .map(|item| item.collection.source.clone());
    let preview_route = route.clone();

    let mut card = div()
        .id(ElementId::named_usize("home-feature-card", index))
        .relative()
        .flex_none()
        .w(px(168.0))
        .h(px(200.0))
        .cursor_pointer()
        .transition(press_transition())
        .on_hover(app_listener(view, move |this, hovered: &bool, _, cx| {
            let next = if *hovered {
                Some(index)
            } else if this.home_feature_hovered == Some(index) {
                None
            } else {
                return;
            };
            if this.home_feature_hovered != next {
                this.home_feature_hovered = next;
                if next == Some(index)
                    && let Some(collection) = preview_collection.clone()
                {
                    this.ensure_feature_preview(index, preview_route.clone(), collection, cx);
                }
                cx.notify();
            }
        }))
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(view, move |this, _, _, cx| {
                on_click(this, cx);
            }),
        )
        .on_mouse_down(
            gpui::MouseButton::Right,
            app_listener(view, move |this, _, window, cx| {
                let pos = window.mouse_position();
                on_right_click(this, pos, cx);
            }),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(theme::RADIUS_XL))
                .overflow_hidden()
                .border_1()
                .border_color(border_card())
                .child(bg_element)
                .child(div().absolute().inset_0().bg(dark::scrim(0.25)))
                .child(
                    div()
                        .absolute()
                        .top_3()
                        .left_3()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_2p5()
                        .py_1()
                        .rounded_lg()
                        .bg(dark::scrim(0.55))
                        .child(themed_icon(badge_icon, 13.0, TEXT_WHITE.into()))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(TEXT_WHITE)
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .p_2p5()
                        .bg(dark::scrim(0.65))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(TEXT_WHITE)
                                .line_clamp(2)
                                .child(subtitle.clone()),
                        ),
                ),
        );

    if hovered {
        let mut overlay = div()
            .absolute()
            .top(px(0.0))
            .w(px(300.0))
            .h(px(200.0))
            .rounded(px(theme::RADIUS_XL))
            .overflow_hidden()
            .border_1()
            .border_color(ACCENT_RED)
            .bg(theme::bg_card())
            .shadow_lg();
        overlay = if expand_left {
            overlay.right(px(0.0))
        } else {
            overlay.left(px(0.0))
        };
        if let Some(url) = cover_url {
            overlay = overlay.child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(0.34)
                    .child(image_cache::render_remote_cover_fill(Some(url), 0.0, cx)),
            );
        }
        let mut content = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(TEXT_WHITE)
                    .line_clamp(1)
                    .child(title),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(dark::white(0.68))
                    .line_clamp(1)
                    .child(subtitle),
            );
        for track in preview_tracks {
            let play_route = route.clone();
            let play_track = track.clone();
            content = content.child(
                div()
                    .id(SharedString::from(format!(
                        "home-feature-preview-{}-{}",
                        index, track.source.source_id
                    )))
                    .mt_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .bg(dark::scrim(0.35))
                    .hover(|style| style.bg(dark::scrim(0.55)))
                    .transition(press_transition())
                    .child(themed_icon(icon!(play), 12.0, TEXT_WHITE.into()))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_xs()
                            .text_color(TEXT_WHITE)
                            .line_clamp(1)
                            .child(track.title.clone()),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        app_listener(view, move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.play_online_remote_track(
                                play_route.clone(),
                                play_track.clone(),
                                cx,
                            );
                        }),
                    ),
            );
        }
        let overlay = overlay.child(content);
        let overlay = overlay.with_animation(
            ElementId::named_usize("home-feature-expand", index),
            Animation::new(Duration::from_millis(180)).with_property(
                AnimationProperty::scale_opacity(
                    0.96,
                    1.0,
                    0.0,
                    1.0,
                    TransformOrigin::new(0.5, 0.5),
                ),
            ),
            |element, _| element,
        );
        card = card.child(deferred(overlay).with_priority(10));
    }

    card
}

fn recommended_playlists_section<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
) -> Option<gpui::AnyElement> {
    let provider_labels = crate::plugin::management::provider_display_labels();
    if app.online_playlists.is_empty() && !app.online_recommendations_loading {
        return None;
    }

    let route = app
        .online_route
        .clone()
        .unwrap_or_else(|| fallback_online_route(app));

    let mut grid = div().flex().flex_none().gap_4();

    if app.online_playlists.is_empty() && app.online_recommendations_loading {
        for _ in 0..8 {
            grid = grid.child(
                div()
                    .w(px(150.0))
                    .h(px(190.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .size(px(150.0))
                            .rounded_xl()
                            .bg(theme::bg_canvas())
                            .border_1()
                            .border_color(border_card())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(themed_icon(icon!(music), 24.0, text_tertiary().into())),
                    )
                    .child(
                        div()
                            .h(px(14.0))
                            .w(px(110.0))
                            .rounded_md()
                            .bg(theme::bg_canvas()),
                    ),
            );
        }
    } else {
        for item in app.online_playlists.iter().take(8) {
            let collection_ref = item.collection.source.clone();
            let route_clone = route.clone();
            let cover_url = item.collection.artwork_url.as_deref();
            let title = item.collection.title.clone();
            let subtitle = item
                .collection
                .subtitle
                .clone()
                .unwrap_or_else(|| "网易云音乐".to_string());
            let score_str = format_play_count(item.score);

            let title_play = title.clone();
            let title_menu = title.clone();
            let sub_menu = subtitle.clone();
            let cov_menu = cover_url.map(String::from);
            let col_menu = collection_ref.clone();
            let route_menu = route_clone.clone();

            let source_label = crate::ui::components::source_chip::provider_label_for(
                &provider_labels,
                &item.collection.source.provider_id,
            );
            grid = grid.child(
                div()
                    .w(px(150.0))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .hover(|s| s.scale(theme::HOVER_SCALE))
                    .transition(press_transition())
                    .child(
                        div()
                            .size(px(150.0))
                            .rounded_xl()
                            .relative()
                            .overflow_hidden()
                            .border_1()
                            .border_color(border_card())
                            .child(image_cache::render_remote_cover(
                                cover_url, 150.0, 150.0, 12.0, cx,
                            ))
                            .child(
                                div()
                                    .absolute()
                                    .top_2()
                                    .right_2()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(dark::scrim(0.55))
                                    .child(themed_icon(icon!(headphones), 11.0, TEXT_WHITE.into()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(TEXT_WHITE)
                                            .child(score_str),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .mt_2()
                            .w(px(150.0))
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(text_primary())
                                    .line_clamp(2)
                                    .child(title),
                            )
                            .children(
                                source_label
                                    .map(|label| crate::ui::components::source_chip(&label)),
                            ),
                    )
                    .child(
                        div()
                            .mt_0p5()
                            .w(px(150.0))
                            .text_xs()
                            .text_color(text_tertiary())
                            .truncate()
                            .child(subtitle),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        app_listener(view, move |this, _, _, cx| {
                            this.load_and_play_online_playlist(
                                route_clone.clone(),
                                collection_ref.clone(),
                                title_play.clone(),
                                cx,
                            );
                        }),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        app_listener(view, move |this, _, window, cx| {
                            let mouse_pos = window.mouse_position();
                            this.open_context_menu(
                                mouse_pos,
                                title_menu.clone(),
                                crate::ui::components::modal::ContextMenuTarget::OnlinePlaylist {
                                    route: route_menu.clone(),
                                    collection: col_menu.clone(),
                                    title: title_menu.clone(),
                                    subtitle: sub_menu.clone(),
                                    cover_url: cov_menu.clone(),
                                },
                                cx,
                            );
                        }),
                    ),
            );
        }
    }

    Some(
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(text_primary())
                                    .child("推荐歌单"),
                            )
                            .child(themed_icon(icon!(chevron_right), 18.0, text_primary().into())),
                    )
                    .child(
                        div()
                            .size(px(28.0))
                            .rounded_full()
                            .hover(|s| s.bg(theme::bg_hover()))
                            .transition(theme::hover_transition())
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .child(themed_icon(icon!(refresh_cw), 15.0, text_secondary().into()))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                app_listener(view, |this, _, _, cx| {
                                    this.refresh_online_recommendations(cx);
                                }),
                            ),
                    ),
            )
            .child(playlist_carousel(app, view, grid))
            .into_any_element(),
    )
}

fn playlist_carousel(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    cards: gpui::Div,
) -> gpui::AnyElement {
    const CARD_STEP: f32 = 166.0;
    const VISIBLE_CARDS: usize = 4;
    let count = if app.online_playlists.is_empty() && app.online_recommendations_loading {
        8
    } else {
        app.online_playlists.len().min(8)
    };
    let max_index = count.saturating_sub(VISIBLE_CARDS);
    let current = app.home_playlist_index.min(max_index);
    let previous = app.home_playlist_previous_index.min(max_index);
    let animation = Animation::new(Duration::from_millis(320)).with_property(
        AnimationProperty::translation_opacity(
            point(px(-(previous as f32) * CARD_STEP), px(0.0)),
            point(px(-(current as f32) * CARD_STEP), px(0.0)),
            1.0,
            1.0,
        ),
    );
    let track = cards.with_animation(
        ElementId::named_usize("home-playlist-carousel-track", current),
        animation,
        |element, _| element,
    );
    let left_arrow = (app.home_playlist_hovered && current > 0).then(|| {
        playlist_carousel_arrow(
            "home-playlist-prev",
            icon!(chevron_left),
            false,
            max_index,
            view,
        )
    });
    let right_arrow = (app.home_playlist_hovered && current < max_index).then(|| {
        playlist_carousel_arrow(
            "home-playlist-next",
            icon!(chevron_right),
            true,
            max_index,
            view,
        )
    });
    div()
        .id("home-playlist-carousel")
        .relative()
        .w_full()
        .h(px(232.0))
        .flex_none()
        .overflow_hidden()
        .on_hover(app_listener(view, |this, hovered: &bool, _, cx| {
            if this.home_playlist_hovered != *hovered {
                this.home_playlist_hovered = *hovered;
                cx.notify();
            }
        }))
        .child(track)
        .children(left_arrow)
        .children(right_arrow)
        .into_any_element()
}

fn playlist_carousel_arrow(
    id: &'static str,
    icon_path: &'static str,
    forward: bool,
    max_index: usize,
    view: &WeakEntity<MusicApp>,
) -> gpui::AnyElement {
    let view = view.clone();
    div()
        .id(id)
        .absolute()
        .top(px(72.0))
        .when(forward, |element| element.right(px(8.0)))
        .when(!forward, |element| element.left(px(8.0)))
        .size(px(30.0))
        .rounded_full()
        .bg(dark::scrim(0.55))
        .border_1()
        .border_color(dark::white(0.14))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .occlude()
        .hover(|style| style.bg(dark::scrim(0.78)))
        .transition(press_transition())
        .child(themed_icon(icon_path, 16.0, TEXT_WHITE.into()))
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(&view, move |this, _, _, cx| {
                cx.stop_propagation();
                this.home_playlist_previous_index = this.home_playlist_index.min(max_index);
                this.home_playlist_index = if forward {
                    (this.home_playlist_index + 1).min(max_index)
                } else {
                    this.home_playlist_index.saturating_sub(1)
                };
                cx.notify();
            }),
        )
        .into_any_element()
}

fn daily_recommended_tracks_section<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
) -> Option<gpui::AnyElement> {
    if app.online_daily_tracks.is_empty() && !app.online_recommendations_loading {
        return None;
    }

    let route = app
        .online_route
        .clone()
        .unwrap_or_else(|| fallback_online_route(app));

    let mut track_grid = div().w_full().flex().flex_wrap().gap_3();

    if app.online_daily_tracks.is_empty() && app.online_recommendations_loading {
        for _ in 0..6 {
            track_grid = track_grid.child(
                div()
                    .flex_1()
                    .min_w(px(320.0))
                    .max_w(px(460.0))
                    .h(px(60.0))
                    .flex()
                    .items_center()
                    .px_3()
                    .py_2()
                    .rounded_xl()
                    .bg(theme::bg_card())
                    .border_1()
                    .border_color(border_card())
                    .gap_3()
                    .child(div().size(px(44.0)).rounded_lg().bg(theme::bg_canvas()))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .h(px(14.0))
                                    .w(px(120.0))
                                    .rounded_md()
                                    .bg(theme::bg_canvas()),
                            )
                            .child(
                                div()
                                    .h(px(11.0))
                                    .w(px(80.0))
                                    .rounded_md()
                                    .bg(theme::bg_canvas()),
                            ),
                    ),
            );
        }
    }

    for track in app.online_daily_tracks.iter().take(12) {
        let remote_track = track.clone();
        let route_clone = route.clone();
        let cover_url = track.cover_url.as_deref();
        let title = track.title.clone();
        let artist_line = if !track.album.is_empty() {
            format!("{} · {}", track.artists.join("/"), track.album)
        } else {
            track.artists.join("/")
        };
        let duration = format_time(track.duration_ms.unwrap_or(0));

        let track_for_menu = remote_track.clone();
        let track_route_menu = route_clone.clone();
        let track_title_menu = title.clone();

        track_grid = track_grid.child(
            div()
                .flex_1()
                .min_w(px(320.0))
                .max_w(px(460.0))
                .h(px(60.0))
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .py_2()
                .rounded_xl()
                .bg(theme::bg_card())
                .border_1()
                .border_color(border_card())
                .hover(|s| s.bg(theme::bg_hover()).border_color(ACCENT_RED))
                .transition(press_transition())
                .cursor_pointer()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(image_cache::render_remote_cover(
                            cover_url, 44.0, 44.0, 8.0, cx,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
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
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(text_secondary())
                                        .truncate()
                                        .child(artist_line),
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
                                .size(px(26.0))
                                .rounded_full()
                                .bg(theme::accent_red_muted())
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(themed_icon(icon!(play), 13.0, ACCENT_RED.into())),
                        )
                        .child(div().text_xs().text_color(text_tertiary()).child(duration)),
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    app_listener(view, move |this, _, _, cx| {
                        this.play_online_remote_track(
                            route_clone.clone(),
                            remote_track.clone(),
                            cx,
                        );
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    app_listener(view, move |this, _, window, cx| {
                        let pos = window.mouse_position();
                        this.open_context_menu(
                            pos,
                            track_title_menu.clone(),
                            crate::ui::components::modal::ContextMenuTarget::OnlineTrack {
                                route: track_route_menu.clone(),
                                track: track_for_menu.clone(),
                            },
                            cx,
                        );
                    }),
                ),
        );
    }

    let first_track = app.online_daily_tracks.first().cloned();
    let play_all_route = route.clone();

    Some(
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(text_primary())
                                    .child("每日推荐歌曲"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(text_secondary())
                                    .child("基于你的音乐品味每日更新 · 精选高保真原声"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("home-play-all-daily")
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
                                    .child(themed_icon(icon!(play), 14.0, TEXT_WHITE.into()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .child("播放全部"),
                                    )
                                    .on_mouse_down(
                                        gpui::MouseButton::Left,
                                        app_listener(view, move |this, _, _, cx| {
                                            if let Some(track) = first_track.clone() {
                                                this.play_online_remote_track(
                                                    play_all_route.clone(),
                                                    track,
                                                    cx,
                                                );
                                            }
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("home-view-all-daily")
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_full()
                                    .bg(theme::bg_canvas())
                                    .border_1()
                                    .border_color(border_card())
                                    .text_color(text_primary())
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme::bg_hover()))
                                    .transition(press_transition())
                                    .child(themed_icon(icon!(eye), 13.0, text_secondary().into()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .child("查看列表"),
                                    )
                                    .on_mouse_down(
                                        gpui::MouseButton::Left,
                                        app_listener(view, |this, _, _, cx| {
                                            this.show_daily_recommendations_playlist(cx);
                                        }),
                                    ),
                            ),
                    ),
            )
            .child(track_grid)
            .into_any_element(),
    )
}

fn stats_overview(catalog: &HomeLibrarySummary) -> impl IntoElement {
    let track_count = catalog.track_count;
    let album_count = catalog.album_count;
    let artist_count = catalog.artist_count;

    div()
        .flex()
        .items_center()
        .gap_4()
        .child(stat_badge(
            "歌曲总计",
            format!("{track_count} 首"),
            icon!(music),
        ))
        .child(stat_badge(
            "已收录专辑",
            format!("{album_count} 张"),
            icon!(disc_3),
        ))
        .child(stat_badge(
            "艺术家",
            format!("{artist_count} 位"),
            icon!(users_round),
        ))
}

fn stat_badge(label: &'static str, val: String, icon: &'static str) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_3()
        .px_4()
        .py_2p5()
        .rounded_xl()
        .bg(theme::bg_card())
        .border_1()
        .border_color(border_card())
        .child(
            div()
                .size(px(32.0))
                .rounded_lg()
                .bg(theme::accent_red_muted())
                .flex()
                .items_center()
                .justify_center()
                .child(themed_icon(icon, 16.0, ACCENT_RED.into())),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .child(div().text_xs().text_color(text_tertiary()).child(label))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(text_primary())
                        .child(val),
                ),
        )
}

fn featured_albums_section(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    catalog: &HomeLibrarySummary,
) -> impl IntoElement {
    let mut grid = div().flex().flex_wrap().gap_5();
    for track_index in catalog.featured_indices.into_iter().flatten() {
        if let Some(track) = app.tracks.get(track_index) {
            grid = grid.child(album_card(track, app, view));
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_lg()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(text_primary())
                        .child("精选与专辑推荐"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(text_tertiary())
                        .child("点击卡片畅享整张专辑"),
                ),
        )
        .child(grid)
}

fn album_card(track: &Track, app: &MusicApp, view: &WeakEntity<MusicApp>) -> impl IntoElement {
    let track_id = track.id;
    let artwork = app.artwork_display_bytes(track_id);

    let cover = if let Some(bytes) = artwork {
        img(image_cache::encoded_png(bytes))
            .render_to_bounds()
            .size(px(150.0))
            .rounded_xl()
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    } else {
        let (c1, c2) = elegant_gradient_for(track_id);
        div()
            .size(px(150.0))
            .rounded_xl()
            .bg(linear_gradient(
                135.0,
                linear_color_stop(c1, 0.0),
                linear_color_stop(c2, 1.0),
            ))
            .flex()
            .items_center()
            .justify_center()
            .child(themed_icon(icon!(disc_3), 42.0, dark::white(0.80)))
            .into_any_element()
    };

    div()
        .id(SharedString::from(format!("home-album-card-{track_id}")))
        .w(px(150.0))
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
                .size(px(150.0))
                .rounded_xl()
                .overflow_hidden()
                .relative()
                .child(cover)
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_xl()
                        .bg(dark::scrim(0.20))
                        .opacity(0.0)
                        .hover(|s| s.opacity(1.0))
                        .transition(press_transition())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .size(px(40.0))
                                .rounded_full()
                                .bg(ACCENT_RED)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(themed_icon(icon!(play), 20.0, dark::white(1.0))),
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
                        .child(track.album.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(text_secondary())
                        .truncate()
                        .child(track.artist.clone()),
                ),
        )
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(view, move |this, _, _, cx| this.play_track(track_id, cx)),
        )
}

fn recent_tracks_section(app: &MusicApp, view: &WeakEntity<MusicApp>) -> impl IntoElement {
    let mut list = div().flex().flex_col().gap_1p5();

    for track in app.tracks.iter().take(8) {
        list = list.child(track_row(track, app, view));
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_lg()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(text_primary())
                        .child("最近收录歌曲"),
                )
                .child(
                    div()
                        .id("home-see-all-btn")
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(ACCENT_RED)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.80))
                        .child("查看全部歌曲 →")
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            app_listener(view, |this, _, _, cx| {
                                this.show_library_tab(crate::model::LibraryTab::Songs, cx);
                            }),
                        ),
                ),
        )
        .child(list)
}

pub(super) fn track_row(
    track: &Track,
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
) -> impl IntoElement {
    let track_id = track.id;
    let is_current = app
        .snapshot
        .current_track
        .as_ref()
        .is_some_and(|t| t.id == track_id);
    let is_playing = is_current && app.snapshot.state == crate::model::PlaybackState::Playing;
    let artwork = app.artwork_display_bytes(track_id);

    let cover = if let Some(bytes) = artwork {
        img(image_cache::encoded_png(bytes))
            .render_to_bounds()
            .size(px(42.0))
            .rounded_md()
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    } else {
        let (c1, c2) = elegant_gradient_for(track_id);
        div()
            .size(px(42.0))
            .rounded_md()
            .bg(linear_gradient(
                135.0,
                linear_color_stop(c1, 0.0),
                linear_color_stop(c2, 1.0),
            ))
            .flex()
            .items_center()
            .justify_center()
            .child(themed_icon(icon!(music), 18.0, dark::white(0.85)))
            .into_any_element()
    };

    div()
        .id(SharedString::from(format!("home-track-{track_id}")))
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .px_3()
        .py_2()
        .rounded_xl()
        .cursor_pointer()
        .bg(if is_current {
            theme::accent_red_muted()
        } else {
            theme::TEXT_WHITE.into()
        })
        .border_1()
        .border_color(if is_current {
            theme::accent_red_border()
        } else {
            border_card().into()
        })
        .hover(|s| s.bg(theme::bg_hover()))
        .transition(press_transition())
        .active(|s| s.scale(theme::PRESS_SUBTLE))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .flex_1()
                .min_w(px(0.0))
                .child(cover)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(1.0))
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
                                .child(format!("{} · {}", track.artist, track.album)),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_4()
                .child_if(is_playing, || {
                    themed_icon(icon!(play), 13.0, ACCENT_RED.into())
                })
                .child(
                    div()
                        .id(SharedString::from(format!("home-add-queue-{track_id}")))
                        .size(px(26.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .hover(|s| s.bg(theme::bg_active()))
                        .child(themed_icon(icon!(plus), 14.0, theme::text_tertiary().into()))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            app_listener(view, move |this, _, _, cx| {
                                this.add_to_queue(track_id, cx);
                            }),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(text_tertiary())
                        .child(format_time(track.duration_ms)),
                ),
        )
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(view, move |this, _, _, cx| this.play_track(track_id, cx)),
        )
}

fn empty_state(_app: &MusicApp, view: &WeakEntity<MusicApp>) -> impl IntoElement {
    div()
        .w_full()
        .p_12()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_4()
        .rounded_2xl()
        .bg(theme::bg_card())
        .border_1()
        .border_color(border_card())
        .child(
            div()
                .size(px(56.0))
                .rounded_full()
                .bg(theme::accent_red_muted())
                .flex()
                .items_center()
                .justify_center()
                .child(themed_icon(icon!(folder_open), 28.0, ACCENT_RED.into())),
        )
        .child(
            div()
                .text_lg()
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(text_primary())
                .child("尚未添加本地歌曲"),
        )
        .child(
            div()
                .text_sm()
                .text_color(text_secondary())
                .child("选择一个包含音频的文件夹，音栖岛会自动提取元数据并建立本地音乐索引库"),
        )
        .child(
            div()
                .id("empty-add-folder")
                .flex()
                .items_center()
                .gap_2()
                .px_5()
                .py_2p5()
                .rounded_full()
                .cursor_pointer()
                .bg(ACCENT_RED)
                .text_color(TEXT_WHITE)
                .hover(|s| s.opacity(0.90))
                .transition(press_transition())
                .active(|s| s.scale(theme::PRESS_STANDARD))
                .child(themed_icon(icon!(folder_plus), 16.0, dark::white(1.0)))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("立即选择音乐目录"),
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    app_listener(view, |this, _, _, cx| this.choose_folder(cx)),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(text_tertiary())
                .child("全面支持 FLAC、WAV、APE、ALAC、MP3、M4A、AAC、OGG 等高保真无损格式"),
        )
}

fn current_time_greeting() -> &'static str {
    use std::time::SystemTime;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let hour = ((now + 8 * 3600) % 86400) / 3600;
    if hour < 12 {
        "早上好，开启今日动听旋律"
    } else if hour < 18 {
        "下午好，来一段惬意音乐时光"
    } else {
        "晚上好，让音乐为你卸下疲惫"
    }
}

#[cfg(test)]
mod catalog_cache_tests {
    use super::HomeLibrarySummary;

    #[test]
    fn catalog_summary_deduplicates_album_and_artist_in_one_pass() {
        let stats = HomeLibrarySummary::from_catalog([
            ("Album A", "Artist 1"),
            ("Album A", "Artist 2"),
            ("Album B", "Artist 1"),
            ("Album C", "Artist 1"),
        ]);
        assert_eq!(stats.track_count, 4);
        assert_eq!(stats.album_count, 3);
        assert_eq!(stats.artist_count, 2);
        assert_eq!(
            stats.featured_indices[0..4],
            [Some(0), Some(2), Some(3), None]
        );
    }
}
