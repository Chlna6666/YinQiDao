pub(super) mod discovery;

use std::{cell::{Cell, RefCell}, collections::HashSet};

use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt as _, AnimationProperty, AnimationSpec, Context, Easing,
    ElementId, IntoElement, ObjectFit, SharedString, WeakEntity, div, img, linear_color_stop,
    linear_gradient, point, prelude::*, px,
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

/// Account-scoped startup presentation only. No saved playlists, credentials,
/// playable streams, or authorization flags are taken from the snapshot.
pub(crate) struct CachedHomePreview {
    daily: std::sync::Arc<[crate::plugin::abi::RemoteTrack]>,
    playlists: Vec<crate::plugin::abi::CollectionRecommendationItem>,
    new_tracks: Vec<crate::plugin::abi::RemoteTrack>,
}

impl CachedHomePreview {
    pub(super) fn from_catalog(catalog: crate::online_cache::WarmCatalog) -> Option<Self> {
        if catalog.daily_tracks.is_empty()
            && catalog.recommended_playlists.is_empty()
            && catalog.new_tracks.is_empty()
        {
            return None;
        }
        Some(Self {
            daily: catalog.daily_tracks.into(),
            playlists: catalog.recommended_playlists,
            new_tracks: catalog.new_tracks,
        })
    }

    pub(super) fn cover_urls(&self) -> Vec<String> {
        let urls = self.daily.iter().take(6).filter_map(|track| track.cover_url.as_ref())
            .chain(self.playlists.iter().take(5).filter_map(|entry| entry.collection.artwork_url.as_ref()))
            .chain(self.new_tracks.first().and_then(|track| track.cover_url.as_ref()));
        let mut unique = HashSet::new();
        urls.filter(|url| !url.is_empty() && unique.insert(*url)).cloned().collect()
    }
}

impl MusicApp {
    fn home_daily_tracks(&self) -> &std::sync::Arc<[crate::plugin::abi::RemoteTrack]> {
        self.home_cache_preview.as_ref()
            .map_or(&self.online_daily_tracks, |preview| &preview.daily)
    }

    fn home_playlists(&self) -> &[crate::plugin::abi::CollectionRecommendationItem] {
        self.home_cache_preview.as_ref()
            .map_or(self.online_playlists.as_slice(), |preview| &preview.playlists)
    }

    fn home_new_tracks(&self) -> &[crate::plugin::abi::RemoteTrack] {
        self.home_cache_preview.as_ref()
            .map_or(self.online_new_tracks.as_slice(), |preview| &preview.new_tracks)
    }

    fn home_catalog_controls_ready(&self) -> bool {
        self.online_authenticated && self.home_cache_preview.is_none()
    }

}

#[derive(Default)]
pub(super) struct CoverFades {
    slots: RefCell<[Option<(String, Instant)>; FEATURE_CARD_COUNT]>,
    active: Cell<bool>,
}

impl CoverFades {
    fn opacity(&self, index: usize, url: &str, now: Instant, reduced: bool) -> f32 {
        let mut slots = self.slots.borrow_mut();
        let slot = &mut slots[index];
        if slot.as_ref().is_none_or(|(current, _)| current != url) {
            *slot = Some((url.to_owned(), if reduced { now - theme::DURATION_STANDARD } else { now }));
        }
        let Some((_, started)) = slot else { return 1.0 };
        if reduced {
            *started = now - theme::DURATION_STANDARD;
            return 1.0;
        }
        let progress = now.saturating_duration_since(*started).as_secs_f32()
            / theme::DURATION_STANDARD.as_secs_f32();
        if progress < 1.0 {
            self.active.set(true);
        }
        theme::ease_out_cubic(progress.clamp(0.0, 1.0))
    }

    pub(super) fn take_active(&self) -> bool {
        self.active.replace(false)
    }
}
const CAROUSEL_CARD_WIDTH: f32 = 168.0;
const FEATURE_CARD_HEIGHT: f32 = 200.0;
const FEATURE_CAPTION_HEIGHT: f32 = 76.0;
const PLAYLIST_CAPTION_HEIGHT: f32 = 64.0;
const CAROUSEL_GAP: f32 = 16.0;
const CAROUSEL_GUTTER: f32 = 36.0;
const CAROUSEL_MOTION: Duration = Duration::from_millis(260);

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CarouselMotion {
    from: f32,
    to: f32,
    started: Option<Instant>,
}

impl CarouselMotion {
    fn sample(self, now: Instant) -> f32 {
        let Some(started) = self.started else { return self.to; };
        let p = (now.saturating_duration_since(started).as_secs_f32()
            / CAROUSEL_MOTION.as_secs_f32()).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * theme::ease_out_cubic(p)
    }

    fn retarget(&mut self, to: usize, now: Instant, reduce_motion: bool) {
        let current = self.sample(now);
        self.to = to as f32;
        self.from = current;
        self.started = (!reduce_motion && (current - self.to).abs() > 0.001).then_some(now);
    }

    pub(super) fn animates(self, now: Instant) -> bool {
        self.started.is_some_and(|start| now.saturating_duration_since(start) <= CAROUSEL_MOTION)
    }
}

struct CarouselGeometry {
    card: f32,
    step: f32,
    viewport: f32,
    last: usize,
}

impl CarouselGeometry {
    fn new(width: f32, card: f32, count: usize) -> Self {
        if cfg!(target_os = "android") {
            let card = card.min((width * 0.46).max(1.0));
            return Self { card, step: card + CAROUSEL_GAP, viewport: width.max(1.0), last: 0 };
        }
        let viewport = (width - 2.0 * CAROUSEL_GUTTER).max(0.0);
        let fit = ((viewport + CAROUSEL_GAP) / (card + CAROUSEL_GAP)).floor() as usize;
        // Show whole cards only, rather than inviting interaction with a sliver.
        let visible = fit.max(1).min(count.max(1));
        let card = card.min(viewport.max(1.0));
        let step = card + CAROUSEL_GAP;
        let viewport = (step * visible as f32 - CAROUSEL_GAP).min(viewport);
        Self { card, step, viewport, last: count.saturating_sub(visible) }
    }

    fn track(&self, id: &'static str, height: f32, cards: gpui::Stateful<gpui::Div>,
             motion: CarouselMotion, now: Instant) -> impl IntoElement {
        div().id(id).relative().flex_none().w(px(self.viewport)).h(px(height))
            .overflow_hidden()
            .child(cards.absolute().top_0().left(px(-motion.sample(now).clamp(0.0, self.last as f32) * self.step)))
    }
}

fn lock_android_scroll_axis<E: gpui::Styled>(mut element: E) -> E {
    if cfg!(target_os = "android") {
        element.style().restrict_scroll_to_axis = Some(true);
    }
    element
}

pub(super) fn render<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
    catalog: &HomeLibrarySummary,
    cover_fades: &CoverFades,
    page_width: f32,
    now: Instant,
) -> gpui::AnyElement {
    let has_online_plugin = app.has_online_plugins;
    let is_authenticated = app.online_authenticated;
    let restoring = app.home_restoring_provider.is_some() && !is_authenticated;
    let padding = if cfg!(target_os = "android") { 16.0 } else { 32.0 };
    let width = (page_width - 2.0 * padding).max(0.0);
    let mut home = lock_android_scroll_axis(div()
        .id("home-scroll")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(&app.home_scroll)
        .flex()
        .flex_col()
        .p(px(padding))
        .gap_8()
        .when(cfg!(target_os = "android"), |content| content.pt(px(8.0)).gap_5())
        .children((!cfg!(target_os = "android") || app.home_restoring_provider.is_some()
            || app.home_sources.len() >= 2 || (has_online_plugin && !is_authenticated))
            .then(|| header(app, view))));

    if cfg!(target_os = "android") && !app.tracks.is_empty() && app.home_source_filter.is_none() {
        home = home.child(mobile_recent_section(app, view));
    }

    if has_online_plugin && (is_authenticated || restoring) {
        let feed = discovery::HomeFeed::new(app);
        home = home
            .children(discover_feature_cards(app, view, cx, cover_fades, &feed, width, now))
            .children(recommended_playlists_section(app, view, cx, width, now, &feed))
            .children(daily_recommended_tracks_section(app, view, cx, &feed));

        if app.home_source_filter.is_none() && !app.tracks.is_empty() {
            home = home.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_8()
                    .children((!cfg!(target_os = "android")).then(|| stats_overview(catalog)))
                    .child(featured_albums_section(app, view, catalog, width))
                    .children((!cfg!(target_os = "android")).then(|| recent_tracks_section(app, view))),
            );
        } else if !feed.has_content() && !feed.loading {
            let message = if app.online_recommendations_failed && app.home_source_filter.is_none() {
                crate::i18n::text("home-source-refresh-failed", "推荐加载失败，稍后可以重试。")
            } else {
                crate::i18n::text("home-source-empty", "此来源暂无推荐。")
            };
            let weak = view.clone();
            home = home.child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h(px(180.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .text_center()
                    .child(themed_icon(icon!(list_music), 32.0, text_tertiary().into()))
                    .child(div().text_sm().text_color(text_secondary()).child(message))
                    .child(
                        div()
                            .id("retry-home-recommendations")
                            .cursor_pointer()
                            .min_h(px(44.0))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .text_color(ACCENT_RED)
                            .child(themed_icon(icon!(refresh_cw), 14.0, ACCENT_RED.into()))
                            .child(crate::i18n::text("home-source-retry", "重新加载"))
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |app, cx| app.refresh_discovery(true, cx));
                            }),
                    ),
            );
        }
    } else if has_online_plugin && !is_authenticated {
        // 在线服务可用但未登录：提供登录引导卡片与本地音乐展示
        if !cfg!(target_os = "android") {
            home = home.child(login_invitation_card(view));
        }

        if !app.tracks.is_empty() {
            home = home.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_8()
                    .children((!cfg!(target_os = "android")).then(|| stats_overview(catalog)))
                    .child(featured_albums_section(app, view, catalog, width))
                    .children((!cfg!(target_os = "android")).then(|| recent_tracks_section(app, view))),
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
                    .children((!cfg!(target_os = "android")).then(|| stats_overview(catalog)))
                    .child(featured_albums_section(app, view, catalog, width))
                    .children((!cfg!(target_os = "android")).then(|| recent_tracks_section(app, view))),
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
        .child(home.when(cfg!(target_os = "android"), |content| {
            // Keep the final item reachable above the overlaid transport.
            content.child(div().flex_none().h(px(super::control_glass::MOBILE_CAPSULE_RESERVE)))
        }))
        .children((!cfg!(target_os = "android")).then(|| home_scrollbar(app, view)))
        .children(app.home_source_menu.then(|| source_menu(app, view)))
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
        .when(cfg!(target_os = "android"), |el| el.p_4())
        .when(!cfg!(target_os = "android"), |el| el.p_6())
        .rounded_2xl()
        .bg(theme::bg_card())
        .border_1()
        .border_color(border_card())
        .flex()
        .items_center()
        .justify_between()
        .gap_6()
        .when(cfg!(target_os = "android"), |el| el.flex_col().items_start().gap_3())
        .child(
            div()
                .min_w(px(0.0))
                .when(cfg!(target_os = "android"), |el| el.w_full())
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
                        .min_w(px(0.0))
                        .when(cfg!(target_os = "android"), |el| el.flex_1())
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
        .children((!cfg!(target_os = "android")).then(|| {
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
                )
        }))
        .into_any_element()
}

fn home_online_loading(app: &MusicApp) -> bool {
    app.online_recommendations_loading || app.home_restoring_provider.is_some()
}

fn header(app: &MusicApp, view: &WeakEntity<MusicApp>) -> impl IntoElement {
    let greeting = crate::i18n::text("home-source-discover-title", "发现音乐");
    div()
        .when(cfg!(target_os = "android"), |row| row.w_full().min_w(px(0.0)).justify_end())
        .flex()
        .items_center()
        .when(!cfg!(target_os = "android") || app.home_restoring_provider.is_some(), |row| row.justify_between())
        .gap_4()
        .children((!cfg!(target_os = "android") || app.home_restoring_provider.is_some()).then(||
            div()
                .when(cfg!(target_os = "android"), |title| title.flex_1().min_w(px(0.0)))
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
                    if let Some(provider) = &app.home_restoring_provider {
                        crate::i18n::format_dynamic(
                            if app.home_cache_preview.is_some() {
                                "home-cached-provider"
                            } else {
                                "home-restoring-provider"
                            },
                            &egpui::MessageArguments::new().with("provider", provider.as_str()),
                            || if app.home_cache_preview.is_some() {
                                format!("{provider} · 上次推荐")
                            } else {
                                format!("正在恢复{provider}会话…")
                            },
                        )
                    } else if app.has_online_plugins && app.online_authenticated {
                         crate::i18n::text("home-source-discover-subtitle", "探索为你推荐的音乐").to_owned()
                    } else if app.scan_in_progress {
                        "正在高速扫描音乐目录元数据…".to_string()
                    } else if app.has_online_plugins {
                        "畅享海量云端曲库与本地离线音乐库".to_string()
                    } else {
                        "本地音乐库 · 离线畅享高品质音乐".to_string()
                    },
                )),
        ))
        .child(
            div()
                .when(cfg!(target_os = "android"), |actions| actions.flex_none())
                .flex()
                .items_center()
                .gap_3()
                .children(platform_switcher(app, view))
                .children(
                    (app.has_online_plugins && !app.online_authenticated && app.home_restoring_provider.is_none()).then(|| {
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
#[derive(Clone, PartialEq, Eq)]
pub(super) struct PlatformSource {
    pub route: PluginRoute,
    pub label: String,
}

pub(super) fn route_identity(route: &PluginRoute) -> (String, String, String) {
    (route.plugin_id.clone(), route.provider_id.clone(), route.account_id.clone())
}

impl PlatformSource {
    pub(super) fn key(&self) -> (String, String) {
        (self.route.plugin_id.clone(), self.route.provider_id.clone())
    }

    pub(super) fn matches(&self, route: &PluginRoute) -> bool {
        self.route.plugin_id == route.plugin_id
            && self.route.provider_id == route.provider_id
            && self.route.account_id == route.account_id
    }
}

pub(super) fn platform_sources(
    services: &[crate::plugin::accounts::PluginServiceSummary],
    primary: Option<&PluginRoute>,
) -> Vec<PlatformSource> {
    use crate::plugin::accounts::PluginAccountSessionStatus as State;
    let mut routes = Vec::new();
    for service in services.iter().filter(|service| service.enabled) {
        for provider in &service.providers {
            let account = provider.accounts.iter().filter(|account| account.state == State::Authenticated)
                .max_by_key(|account| {
                    let primary = primary.is_some_and(|r| r.plugin_id == service.plugin_id &&
                        r.provider_id == provider.provider_id && r.account_id == account.account_id);
                    (primary, account.is_default, account.priority)
                });
            if let Some(account) = account {
                routes.push(PlatformSource {
                    route: PluginRoute {
                        plugin_id: service.plugin_id.clone(),
                        provider_id: provider.provider_id.clone(),
                        account_id: account.account_id.clone(),
                        priority: account.priority,
                        is_default: account.is_default,
                    },
                    label: provider.display_name.clone(),
                });
            }
        }
    }
    routes.sort_by(|a,b| a.label.cmp(&b.label));
    routes
}

fn platform_switcher(app: &MusicApp, view: &WeakEntity<MusicApp>) -> Option<gpui::AnyElement> {
    if app.home_sources.len() < 2 {
        return None;
    }
    let label = app.home_sources.iter()
        .find(|source| app.home_source_filter.as_ref().is_some_and(|key| *key == source.key()))
        .map(|source| source.label.clone())
        .unwrap_or_else(|| crate::i18n::text("home-source-all", "全部").to_owned());
    Some(div()
        .id("home-source-selector")
        .flex().flex_none().items_center().gap_2()
        .h(px(32.0)).px_3().rounded_lg()
        .cursor_pointer().border_1().border_color(border_card())
        .text_sm().text_color(text_primary()).bg(theme::bg_card())
        .transition(press_transition())
        .hover(|s| s.bg(theme::bg_hover()))
        .active(|s| s.scale(theme::PRESS_STANDARD))
        .child(label)
        .child(themed_icon(icon!(chevron_down), 14.0, text_secondary().into()))
        .on_click(app_listener(view, |app, _, _, cx| {
            cx.stop_propagation();
            app.toggle_home_sources(cx);
        }))
        .into_any_element())
}

fn source_menu(app: &MusicApp, view: &WeakEntity<MusicApp>) -> impl IntoElement {
    let options = std::iter::once((None, crate::i18n::text("home-source-all", "全部").to_owned()))
        .chain(app.home_sources.iter().map(|source| (Some(source.key()), source.label.clone())));
    let top = (80.0 + f32::from(app.home_scroll.offset().y)).max(8.0);
    let options = div().id("home-source-options").w(px(168.0)).max_h(px(240.0)).overflow_y_scroll()
        .flex().flex_col().gap_1().p_1p5().rounded_xl().when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_lg())
        .bg(theme::bg_card()).border_1().border_color(border_card())
        .children(options.enumerate().map(|(index, (key, label))| {
            let selected = key == app.home_source_filter;
            div().id(("home-source-option", index)).flex().flex_none().items_center().justify_between()
                .h(px(32.0)).px_2p5().rounded_md().cursor_pointer().text_sm()
                .text_color(if selected { ACCENT_RED } else { text_primary() })
                .hover(|style| style.bg(theme::bg_hover()))
                .child(label)
                .children(selected.then(|| themed_icon(icon!(check), 14.0, ACCENT_RED.into())))
                .on_click(app_listener(view, move |app, _, _, cx| {
                    cx.stop_propagation();
                    app.select_home_source(key.clone(), cx);
                }))
        }));
    let options = if theme::prefers_reduced_motion() {
        options.into_any_element()
    } else {
        options.with_animation(
            ElementId::NamedInteger(SharedString::new_static("home-filter-reveal"), app.home_source_menu_epoch),
            Animation::from_spec(AnimationSpec::new(theme::DURATION_POPOVER).ease(Easing::OutCubic))
                .with_property(AnimationProperty::opacity(0.0, 1.0)),
            |element, _| element,
        ).into_any_element()
    };
    div()
        .absolute().inset_0()
        .child(div().id("home-source-dismiss").absolute().inset_0().occlude()
            .on_mouse_down(gpui::MouseButton::Left, app_listener(view, |app, _, _, cx| {
                cx.stop_propagation();
                app.toggle_home_sources(cx);
            })))
        .child(div().id("home-source-menu").absolute().top(px(top)).right(px(32.0)).occlude().child(options))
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
    cover_fades: &CoverFades,
    feed: &discovery::HomeFeed<'_>,
    width: f32,
    now: Instant,
) -> Option<gpui::AnyElement> {
    use discovery::FeatureContent;
    let features = feed.features();
    if features.is_empty() && !feed.loading {
        return None;
    }
    let loading = features.is_empty();
    let count = if loading { FEATURE_CARD_COUNT } else { features.len() };
    let geometry = CarouselGeometry::new(width, CAROUSEL_CARD_WIDTH, count);
    let mut cards = div().id("discover-feature-cards").flex().flex_none().gap_4();
    if loading {
        for _ in 0..count {
            cards = cards.child(div().flex_none().w(px(geometry.card)).h(px(FEATURE_CARD_HEIGHT))
                .rounded(px(theme::RADIUS_XL)).bg(theme::bg_card()));
        }
    }
    for (index, feature) in features {
        let (title, badge) = match index {
            0 => (crate::i18n::text("home-feature-daily", "每日推荐"), icon!(calendar_heart)),
            1 | 3 => (crate::i18n::text("home-feature-song", "为你推荐"), icon!(music)),
            2 | 5 => (crate::i18n::text("home-source-playlists", "推荐歌单"), icon!(list_music)),
            _ => (crate::i18n::text("home-feature-new", "新歌速递"), icon!(sparkles)),
        };
        let (name, artwork, preview, collection) = match feature.content {
            FeatureContent::Daily(tracks) => (&tracks[0].title, tracks[0].cover_url.as_deref(), tracks, None),
            FeatureContent::Song { track, preview } => (&track.title, track.cover_url.as_deref(), preview, None),
            FeatureContent::Playlist(item) => (
                &item.collection.title,
                item.collection.artwork_url.as_deref(),
                &[][..],
                Some(&item.collection.source),
            ),
        };
        let route = feature.feed.route.as_ref().clone();
        let action = match feature.content {
            FeatureContent::Daily(tracks) => FeatureAction::Daily(
                if std::ptr::eq(tracks, app.home_daily_tracks().as_ref()) {
                    app.home_daily_tracks().clone()
                } else {
                    tracks.to_vec().into()
                },
            ),
            FeatureContent::Song { track, .. } => FeatureAction::Song(track.clone()),
            FeatureContent::Playlist(item) => FeatureAction::Playlist(item.collection.source.clone()),
        };
        let menu_action = action.clone();
        let menu_route = route.clone();
        let play_route = route.clone();
        let play_name = name.clone();
        let menu_name = name.clone();
        let menu_cover = artwork.map(str::to_owned);
        let label = feed.mixed.then(|| feature.feed.label.to_owned());
        let menu_label = label.clone().unwrap_or_default();
        let fallback = (theme::bg_card(), theme::bg_canvas());
        cards = cards.child(feature_card(
            app, cover_fades, index, geometry.card, now, title, name.clone(), label,
            badge, artwork, fallback, route, preview, collection, view, cx,
            move |this, cx| match &action {
                FeatureAction::Daily(tracks) => this.play_online_playlist_track_shared(
                    play_route.clone(), title.into(), tracks.clone(), 0, cx,
                ),
                FeatureAction::Song(track) => this.play_online_remote_track(
                    play_route.clone(), track.clone(), cx,
                ),
                FeatureAction::Playlist(collection) => this.load_and_play_online_playlist(
                    play_route.clone(), collection.clone(), play_name.clone(), cx,
                ),
            },
            move |this, pos, cx| {
                use crate::ui::components::modal::ContextMenuTarget;
                let target = match &menu_action {
                    FeatureAction::Daily(tracks) => ContextMenuTarget::DailyRecommendations {
                        route: menu_route.clone(),
                        tracks: tracks.clone(),
                    },
                    FeatureAction::Song(track) => ContextMenuTarget::OnlineTrack {
                        route: menu_route.clone(),
                        track: track.clone(),
                    },
                    FeatureAction::Playlist(collection) => ContextMenuTarget::OnlinePlaylist {
                        route: menu_route.clone(),
                        collection: collection.clone(),
                        title: menu_name.clone(),
                        subtitle: menu_label.clone(),
                        cover_url: menu_cover.clone(),
                    },
                };
                this.open_context_menu(pos, menu_name.clone(), target, cx);
            },
        ));
    }
    Some(render_carousel(app, view, &geometry, cards, now, false))
}

#[derive(Clone)]
enum FeatureAction {
    Daily(std::sync::Arc<[crate::plugin::abi::RemoteTrack]>),
    Song(crate::plugin::abi::RemoteTrack),
    Playlist(crate::plugin::abi::MediaCollectionRef),
}

fn carousel_slot(
    enabled: bool,
    id: &'static str,
    forward: bool,
    max_index: usize,
    artwork_height: f32,
    playlists: bool,
    view: &WeakEntity<MusicApp>,
) -> impl IntoElement {
    let parent = view.clone();
    div()
        .w(px(CAROUSEL_GUTTER))
        .h(px(artwork_height))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id(id)
                .size(px(28.0))
                .rounded_full()
                .border_1()
                .border_color(border_card())
                .bg(theme::bg_card())
                .flex()
                .items_center()
                .justify_center()
                .opacity(if enabled { 1.0 } else { 0.30 })
                .child(themed_icon(
                    if forward { icon!(chevron_right) } else { icon!(chevron_left) },
                    16.0, text_primary().into(),
                ))
                .when(enabled, |button| {
                    button.focusable().tab_stop(true).cursor_pointer()
                        .hover(|style| style.bg(theme::bg_hover()))
                        .on_click(app_listener(&parent, move |this, _, _, cx| {
                            cx.stop_propagation();
                            let now = Instant::now();
                            let reduce_motion = theme::prefers_reduced_motion();
                            let (index, motion) = if playlists {
                                (&mut this.home_playlist_index, &mut this.home_playlist_motion)
                            } else {
                                (&mut this.home_carousel_index, &mut this.home_carousel_motion)
                            };
                            let current = (*index).min(max_index);
                            *index = if forward {
                                (current + 1).min(max_index)
                            } else {
                                current.saturating_sub(1)
                            };
                            motion.retarget(*index, now, reduce_motion);
                            this.set_home_feature_hover(None);
                            cx.notify();
                        }))
                }),
        )
}

fn feature_artwork<V: 'static>(
    url: &str,
    index: usize,
    fades: &CoverFades,
    now: Instant,
    allow_fetch: bool,
    cx: &gpui::Context<V>,
) -> Option<gpui::AnyElement> {
    if url.trim().is_empty() {
        return None;
    }
    let Some(bytes) = image_cache::get_cached(url) else {
        if allow_fetch {
            image_cache::request_remote_image(url, cx.weak_entity(), cx);
        }
        return None;
    };
    // Use the page-owned clock, not an element mount. Unrelated recommendation
    // updates may recreate the subtree, but must never replay this fade.
    // Mobile does not repaint the feed on a per-cover fade clock while swiping.
    let mobile = cfg!(target_os = "android");
    let alpha = fades.opacity(index, url, now, mobile || theme::prefers_reduced_motion());
    let art = img(image_cache::encoded_png(bytes))
        .absolute()
        .inset_0()
        .size_full()
        .object_fit(ObjectFit::Cover)
        .opacity(alpha);
    Some(if mobile {
        art.render_to_bounds().id("home-feature-artwork").into_any_element()
    } else {
        art.into_any_element()
    })
}

fn feature_card<V, F, R>(
    app: &MusicApp,
    cover_fades: &CoverFades,
    index: usize,
    card_width: f32,
    now: Instant,
    title: &'static str,
    subtitle: String,
    source_label: Option<String>,
    badge_icon: &'static str,
    cover_url: Option<&str>,
    fallback_gradient: (gpui::Rgba, gpui::Rgba),
    route: PluginRoute,
    preview: &[crate::plugin::abi::RemoteTrack],
    collection: Option<&crate::plugin::abi::MediaCollectionRef>,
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
    let interactive = app.home_catalog_controls_ready();
    let bg_element = div()
        .absolute()
        .inset_0()
        .bg(linear_gradient(
            135.0,
            linear_color_stop(fallback_gradient.0, 0.0),
            linear_color_stop(fallback_gradient.1, 1.0),
        ))
        .children(cover_url.and_then(|url| feature_artwork(url, index, cover_fades, now, interactive, cx)));
    let hovered = app.home_feature_hovered == Some(index);
    let face = app.home_feature_motion[index].sample(now).clamp(0.0, 1.0);
    // Only one text face is visible at a time; the photo never moves.
    let base_alpha = (1.0 - 2.0 * face).clamp(0.0, 1.0);
    let preview_alpha = (2.0 * face - 1.0).clamp(0.0, 1.0);
    let preview_collection = collection.cloned();
    let preview_tracks = if let Some(collection) = collection {
        app.feature_preview(&route, collection).unwrap_or_default()
    } else {
        preview
    };
    let preview_route = route.clone();

    let mut card = div()
        .id(ElementId::named_usize("home-feature-card", index))
        .relative()
        .flex_none()
        .w(px(card_width))
        .h(px(FEATURE_CARD_HEIGHT))
        .rounded(px(theme::RADIUS_XL))
        .overflow_hidden()
        .when(interactive, |card| card.cursor_pointer())
        .transition(press_transition())
        .on_hover(app_listener(view, move |this, hovered: &bool, _, cx| {
            // Android touch must never open the desktop hover preview mid-pan.
            if cfg!(target_os = "android") || !interactive || !this.home_catalog_controls_ready() {
                return;
            }
            let next = if *hovered {
                Some(index)
            } else if this.home_feature_hovered == Some(index) {
                None
            } else {
                return;
            };
            if this.set_home_feature_hover(next) {
                if next == Some(index)
                    && let Some(collection) = preview_collection.clone()
                {
                    this.ensure_feature_preview(preview_route.clone(), collection, cx);
                }
                cx.notify();
            }
        }))
        .on_click(app_listener(view, move |this, _, _, cx| {
            if interactive && this.home_catalog_controls_ready() {
                on_click(this, cx);
            }
        }))
        .on_mouse_down(
            gpui::MouseButton::Right,
            app_listener(view, move |this, _, window, cx| {
                if interactive && this.home_catalog_controls_ready() {
                    let pos = window.mouse_position();
                    on_right_click(this, pos, cx);
                }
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
                        .opacity(base_alpha)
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
                        .opacity(base_alpha)
                        .h(px(FEATURE_CAPTION_HEIGHT))
                        .overflow_hidden()
                        .flex().flex_col().gap_0p5()
                        .p_2p5()
                        .bg(dark::scrim(0.65))
                        .children(source_label.map(|label|
                            div().text_size(px(11.0)).text_color(dark::white(0.72)).truncate().child(label)
                        ))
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

    if hovered || preview_alpha > 0.0 {
        let overlay = div()
            .absolute()
            .inset_0()
            .rounded(px(theme::RADIUS_XL))
            .overflow_hidden()
            .border_1()
            .border_color(ACCENT_RED)
            .bg(dark::scrim(0.64))
            .opacity(preview_alpha);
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
        for track in preview_tracks.iter().take(3) {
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
        card = card.child(overlay.child(content));
    }

    card.when(interactive, |card| {
        card.children(super::touch_feedback::layer(
            ("home-feature", index), theme::RADIUS_XL, dark::scrim(0.18),
        ))
    })
}

fn recommended_playlists_section<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
    width: f32,
    now: Instant,
    feed: &discovery::HomeFeed<'_>,
) -> Option<gpui::AnyElement> {
    let items = feed.playlists(8);
    let loading = feed.loading;
    if items.is_empty() && !loading {
        return None;
    }
    let count = if items.is_empty() { 8 } else { items.len() };
    let geometry = CarouselGeometry::new(width, CAROUSEL_CARD_WIDTH, count);

    let mut grid = div().flex().flex_none().gap_4();
    let interactive = app.home_catalog_controls_ready();

    if items.is_empty() && loading {
        for _ in 0..8 {
            grid = grid.child(
                div()
                    .w(px(geometry.card))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .size(px(geometry.card))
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
        for (index, (source, item)) in items.into_iter().enumerate() {
            let collection_ref = item.collection.source.clone();
            let route_clone = source.route.as_ref().clone();
            let cover_url = item.collection.artwork_url.as_deref();
            let title = item.collection.title.clone();
            let subtitle = item
                .collection
                .subtitle
                .clone()
                .unwrap_or_else(|| source.label.to_owned());
            let score_str = format_play_count(item.score);

            let title_play = title.clone();
            let title_menu = title.clone();
            let sub_menu = subtitle.clone();
            let cov_menu = cover_url.map(String::from);
            let col_menu = collection_ref.clone();
            let route_menu = route_clone.clone();

            let source_label = feed.mixed.then_some(source.label);
            grid = grid.child(
                div()
                    .id(("home-recommended-playlist", index))
                    .w(px(geometry.card))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .when(!cfg!(target_os = "android"), |card| {
                        card.hover(|s| s.scale(theme::HOVER_SCALE))
                    })
                    .transition(press_transition())
                    .child(
                        div()
                            .size(px(geometry.card))
                            .rounded_xl()
                            .relative()
                            .overflow_hidden()
                            .border_1()
                            .border_color(border_card())
                            .child(image_cache::render_remote_cover_scoped(
                                cover_url, geometry.card, geometry.card, 12.0, interactive,
                                Some("home-playlist-artwork"), cx,
                            ))
                            .when(interactive, |cover| cover.children(super::touch_feedback::layer(
                                ("home-playlist", index), 12.0, dark::scrim(0.18),
                            )))
                            .children(item.score.filter(|score| score.is_finite() && *score > 0.0).map(|_| div()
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
                                    ))),
                    )
                    .child(
                        div()
                            .mt_2()
                            .w(px(geometry.card))
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(text_primary())
                                    .h(px(34.0))
                                    .line_clamp(2)
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .mt_0p5()
                            .w(px(geometry.card))
                            .text_xs()
                            .text_color(text_tertiary())
                            .truncate()
                            .child(source_label.map_or(subtitle, str::to_owned)),
                    )
                    .on_click(app_listener(view, move |this, _, _, cx| {
                        if !interactive || !this.home_catalog_controls_ready() { return; }
                        this.load_and_play_online_playlist(
                            route_clone.clone(), collection_ref.clone(), title_play.clone(), cx,
                        );
                    }))
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        app_listener(view, move |this, _, window, cx| {
                            if !interactive || !this.home_catalog_controls_ready() { return; }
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

    Some(div().w_full().flex().flex_col().gap_3()
        .child(div().pl(px(CAROUSEL_GUTTER)).child(section_title(crate::i18n::text("home-source-playlists", "推荐歌单"))))
        .child(render_carousel(app, view, &geometry, grid.id("home-playlist-cards"), now, true))
        .into_any_element())
}

fn section_title(label: &'static str) -> impl IntoElement {
    div().text_size(px(17.0)).font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(text_primary()).child(label)
}

fn render_carousel(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    geometry: &CarouselGeometry,
    cards: gpui::Stateful<gpui::Div>,
    now: Instant,
    playlist: bool,
) -> gpui::AnyElement {
    let artwork_height = if playlist { geometry.card } else { FEATURE_CARD_HEIGHT };
    let height = artwork_height + if playlist { PLAYLIST_CAPTION_HEIGHT } else { 0.0 };
    let (id, viewport, prev, next, index, motion) = if playlist {
        ("home-playlist-carousel", "home-playlist-viewport", "home-playlist-prev",
            "home-playlist-next", app.home_playlist_index, app.home_playlist_motion)
    } else {
        ("discover-feature-carousel", "home-feature-viewport", "home-feature-prev",
            "home-feature-next", app.home_carousel_index, app.home_carousel_motion)
    };
    if cfg!(target_os = "android") {
        return lock_android_scroll_axis(div().id(viewport)
            .w_full().h(px(height)).flex_none().flex().overflow_x_scroll().child(cards))
            .into_any_element();
    }
    let current = index.min(geometry.last);
    div().id(id).w_full().flex_none().flex().items_start()
        .child(carousel_slot(current > 0, prev, false, geometry.last, artwork_height, playlist, view))
        .child(geometry.track(viewport, height, cards, motion, now))
        .child(carousel_slot(current < geometry.last, next, true, geometry.last, artwork_height, playlist, view))
        .into_any_element()
}

fn daily_recommended_tracks_section<V: 'static>(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    cx: &gpui::Context<V>,
    feed: &discovery::HomeFeed<'_>,
) -> Option<gpui::AnyElement> {
    let tracks = feed.tracks(12);
    let loading = feed.loading;
    if tracks.is_empty() && !loading {
        return None;
    }

    let mut track_grid = div().w_full().flex().flex_wrap().gap_3();
    let interactive = app.home_catalog_controls_ready();

    if tracks.is_empty() && loading {
        for _ in 0..6 {
            track_grid = track_grid.child(
                div()
                    .flex_1()
                    .min_w(px(248.0))
                    .max_w(px(460.0))
                    .h(px(60.0))
                    .flex()
                    .items_center()
                    .px_3()
                    .py_2()
                    .rounded_xl()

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

    for (index, (source, track)) in tracks.into_iter().enumerate() {
        let remote_track = track.clone();
        let route_clone = source.route.as_ref().clone();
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
                .id(("home-recommended-track", index))
                .relative()
                .flex_1()
                .min_w(px(248.0))
                .max_w(px(460.0))
                .h(px(60.0))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .rounded_xl()
                .when(!cfg!(target_os = "android"), |row| row.hover(|style| style.bg(theme::bg_hover())))
                .transition(press_transition())
                .when(interactive, |row| row.children(super::touch_feedback::layer(
                    ("home-recommended-track", index), theme::RADIUS_XL, theme::bg_hover(),
                )))
                .cursor_pointer()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(image_cache::render_remote_cover_scoped(
                            cover_url, 44.0, 44.0, 8.0, interactive,
                            Some("home-track-artwork"), cx,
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
                                        .w_full()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(text_primary())
                                        .truncate()
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .text_xs()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .text_color(text_secondary())
                                                .truncate()
                                                .child(artist_line),
                                        )
                                        .children(feed.mixed.then(|| {
                                            div()
                                                .flex_none()
                                                .max_w(px(64.0))
                                                .truncate()
                                                .text_size(px(11.0))
                                                .text_color(text_tertiary())
                                                .child(source.label.to_owned())
                                        })),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_none()
                        .gap_1p5()
                        .child(themed_icon(icon!(play), 13.0, text_secondary().into()))
                        .child(div().w(px(34.0)).text_right().text_xs().text_color(text_tertiary()).child(duration)),
                )
                .on_click(app_listener(view, move |this, _, _, cx| {
                    if !interactive || !this.home_catalog_controls_ready() { return; }
                    this.play_online_remote_track(route_clone.clone(), remote_track.clone(), cx);
                }))
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    app_listener(view, move |this, _, window, cx| {
                        if !interactive || !this.home_catalog_controls_ready() { return; }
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

    Some(div().w_full().flex().flex_col().gap_3()
        .child(section_title(crate::i18n::text("home-source-tracks", "推荐歌曲")))
        .child(track_grid)
        .into_any_element())
}

fn stats_overview(catalog: &HomeLibrarySummary) -> impl IntoElement {
    div().w_full().flex().justify_center().child(
        div()
            .w_full()
            .max_w(px(720.0))
            .flex()
            .gap_3()
            .child(stat_badge("歌曲总计", format!("{} 首", catalog.track_count), icon!(music)))
            .child(stat_badge("已收录专辑", format!("{} 张", catalog.album_count), icon!(disc_3)))
            .child(stat_badge("艺术家", format!("{} 位", catalog.artist_count), icon!(users_round))),
    )
}

fn stat_badge(label: &'static str, value: String, icon: &'static str) -> impl IntoElement {
    div()
        .flex_1()
        .min_w(px(0.0))
        .h(px(76.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_1()
        .rounded_xl()
        .bg(theme::bg_card())
        .border_1()
        .border_color(border_card())
        .child(
            div()
                .max_w_full()
                .px_2()
                .flex()
                .items_center()
                .justify_center()
                .gap_1p5()
                .child(themed_icon(icon, 14.0, ACCENT_RED.into()))
                .child(div().min_w(px(0.0)).truncate().text_xs().text_color(text_secondary()).child(label)),
        )
        .child(
            div()
                .max_w_full()
                .px_2()
                .truncate()
                .text_lg()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(text_primary())
                .child(value),
        )
}

fn album_grid_geometry(width: f32) -> (f32, f32) {
    const MIN_CARD: f32 = 132.0;
    const MAX_CARD: f32 = 188.0;
    let columns = (((width + CAROUSEL_GAP) / (MIN_CARD + CAROUSEL_GAP)) as usize).clamp(1, 4);
    let gaps = CAROUSEL_GAP * (columns - 1) as f32;
    // Whole logical pixels leave no fractional overflow at a column breakpoint.
    let card = ((width - gaps) / columns as f32).floor().clamp(1.0, MAX_CARD);
    (card * columns as f32 + gaps, card)
}

fn featured_albums_section(
    app: &MusicApp,
    view: &WeakEntity<MusicApp>,
    catalog: &HomeLibrarySummary,
    width: f32,
) -> impl IntoElement {
    let (grid_width, card_size) = if cfg!(target_os = "android") {
        (width, (width * 0.44).clamp(1.0, 202.0))
    } else {
        album_grid_geometry(width)
    };
    let mut grid = lock_android_scroll_axis(div()
        .id("home-local-album-rail")
        .w_full().flex()
        .when(cfg!(target_os = "android"), |rail| rail.overflow_x_scroll())
        .when(!cfg!(target_os = "android"), |grid| grid.flex_wrap().justify_center())
        .gap(px(CAROUSEL_GAP)));
    for track_index in catalog.featured_indices.into_iter().flatten() {
        if let Some(track) = app.tracks.get(track_index) {
            grid = grid.child(album_card(track, app, view, card_size));
        }
    }

    div().w_full().flex().justify_center().child(
        div()
            .w(px(grid_width))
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
            .child(grid),
    )
}

fn album_card(track: &Track, app: &MusicApp, view: &WeakEntity<MusicApp>, size: f32) -> impl IntoElement {
    let track_id = track.id;
    let artwork = app.artwork_display_bytes(track_id);

    let cover = if let Some(bytes) = artwork {
        img(image_cache::encoded_png(bytes))
            .render_to_bounds()
            .size(px(size))
            .rounded_xl()
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    } else {
        let (c1, c2) = elegant_gradient_for(track_id);
        div()
            .size(px(size))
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
        .w(px(size))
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
                .size(px(size))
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

fn mobile_recent_section(app: &MusicApp, view: &WeakEntity<MusicApp>) -> impl IntoElement {
    let recent: Vec<_> = app.recent_plays.iter()
        .filter_map(|id| app.tracks.iter().find(|track| track.id == *id))
        .take(3)
        .collect();
    let mut list = div().flex().flex_col().gap_1p5();
    if recent.is_empty() {
        for track in app.tracks.iter().take(3) {
            list = list.child(track_row(track, app, view));
        }
        list
    } else {
        for track in recent {
            list = list.child(track_row(track, app, view));
        }
        div().flex().flex_col().gap_2()
            .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD)
                .child(crate::i18n::text("ui-recently-played-c35040", "最近播放")))
            .child(list)
    }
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
        .when(!cfg!(target_os = "android"), |row| row.hover(|style| style.bg(theme::bg_hover())))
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
                        .size(px(if cfg!(target_os = "android") { 44.0 } else { 26.0 }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .hover(|s| s.bg(theme::bg_active()))
                        .child(themed_icon(icon!(plus), 14.0, theme::text_tertiary().into()))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            app_listener(view, move |this, _, _, cx| {
                                if cfg!(target_os = "android") {
                                    cx.stop_propagation();
                                }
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
    if cfg!(target_os = "android") {
        return div().w_full().py_4().text_sm().text_color(text_secondary())
            .child(crate::i18n::text("mobile-discover-empty", "本地歌曲在「我的」里管理。"))
            .into_any_element();
    }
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
                .child(if cfg!(target_os = "android") {
                    "从系统文件选择器添加音频，音栖岛会把选中的文件收录到本地歌库。"
                } else {
                    "选择一个包含音频的文件夹，音栖岛会自动提取元数据并建立本地音乐索引库"
                }),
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
                        .child(if cfg!(target_os = "android") { "选择音频文件" } else { "立即选择音乐目录" }),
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
        .into_any_element()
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

#[cfg(test)]
mod carousel_tests {
    use super::*;

    #[test]
    fn viewport_keeps_room_for_both_arrows_and_only_full_cards() {
        let wide = CarouselGeometry::new(820.0, 168.0, 6);
        assert_eq!((wide.last, wide.viewport), (2, 720.0));
        assert!(wide.viewport + 2.0 * CAROUSEL_GUTTER <= 820.0);
        let narrow = CarouselGeometry::new(520.0, 168.0, 6);
        assert_eq!((narrow.last, narrow.viewport), (4, 352.0));
        let small = CarouselGeometry::new(124.0, 168.0, 2);
        assert_eq!((small.card, small.last, small.viewport), (52.0, 1, 52.0));
    }

    #[test]
    fn retargeting_keeps_carousel_position_continuous() {
        let start = Instant::now();
        let mut track = CarouselMotion::default();
        track.retarget(1, start, false);
        let interruption = start + Duration::from_millis(95);
        let previous = track.sample(interruption);
        assert!(previous > 0.0 && previous < 1.0);
        track.retarget(0, interruption, false);
        assert_eq!(track.sample(interruption), previous);
        assert_eq!(track.sample(interruption + CAROUSEL_MOTION), 0.0);
        track.retarget(2, interruption, true);
        assert_eq!(track.sample(interruption), 2.0);
        assert!(!track.animates(interruption));
    }
}
