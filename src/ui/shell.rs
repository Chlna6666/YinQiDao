#[cfg(target_os = "android")]
mod android;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{Receiver, Sender},
    },
    time::Duration,
};

use anyhow::{Result, anyhow};
use gpui::{
    Animation, AnimationExt as _, AnimationProperty, AnimationSpec, AnyView, App, AppContext,
    Bounds, CompositeLayerExt as _, Context, Easing, ElementId, Entity, Focusable, IntoElement,
    KeyDownEvent, Render, SharedString, Subscription, Timer, WeakEntity, Window, WindowBounds,
    WindowOptions, WindowVisibility, div, point, prelude::*, px, size,
};
use gpui_tokio::Tokio;
use lucide_gpui::icon;

use crate::lyrics::LyricsDocument;
use crate::{
    artwork::ArtworkCache,
    audio::{AudioEngine, EqPreset, PlayerCommand},
    library::{Library, ScanReport},
    model::{AppPage, LibraryTab, PlaybackState, PlayerSnapshot, RepeatMode, Track, TrackId},
    playback_cache::PlaybackAssetCache,
    settings::{AppConfig, ConfigStore, SidebarMyModule},
};

use super::{
    app_runtime_events, app_ui_events,
    components::{
        scrollbar::{scrollbar_geometry_with_thumb_limit, scrollbar_progress_for_pointer},
        sortable_header::SortState,
        toast::{ToastAction, ToastKind, ToastStack},
    },
    home, library as library_page, mini_player_view,
    online_playlist::{ONLINE_PLAYLIST_FIRST_TRACK_ITEM, OnlinePlaylistSortKey},
    player,
    player::NowPlaying,
    player_stage, queue_drawer,
    route::{self, AppRoute},
    settings as settings_page, stage_chrome, stage_controls, stage_lyrics, theme,
};

const MAX_LYRICS_MEMORY_ENTRIES: usize = 64;
/// 封面位图（png + blur）驻留内存的条目上限。超出按 FIFO 驱逐，之后可从磁盘
/// 缓存按需补载；没有它，整库封面会在启动后全部常驻（大曲库下 GB 级增长）。
const MAX_ARTWORK_MEMORY_ENTRIES: usize = 256;
/// 封面补载需求记录/队列的上限，防止极端滚动下无界增长。
const MAX_ARTWORK_RELOAD_QUEUE: usize = 128;
/// 单批补载/喂入的封面数量（沿用原批量喂入的 40 张节奏）。
const ARTWORK_LOAD_BATCH: usize = 40;
// Remote playback creates a fresh negative TrackId for each activation. Without
// eviction the metadata, artwork and lyric tracking sets grow for the whole
// process lifetime despite the bounded stream and image byte caches.
const MAX_ONLINE_TRACK_METADATA: usize = 192;
const ONLINE_TRACK_METADATA_TRIM_TARGET: usize = 128;

/// 渲染路径（可能只有 `&MusicApp`）发现的封面缺失记录；由
/// `MusicApp::drain_artwork_wanted` 在下一轮渲染收口为补载任务。
static ARTWORK_WANTED: OnceLock<Mutex<Vec<TrackId>>> = OnceLock::new();

fn record_artwork_wanted(track_id: TrackId) {
    let wanted = ARTWORK_WANTED.get_or_init(|| Mutex::new(Vec::new()));
    let Ok(mut wanted) = wanted.lock() else {
        return;
    };
    if wanted.len() < MAX_ARTWORK_RELOAD_QUEUE && !wanted.contains(&track_id) {
        wanted.push(track_id);
    }
}

/// FIFO 驱逐 `map`/`order` 直到 `order.len() <= cap`。供按条目计费的缓存
/// （封面位图、在线歌单视图）复用；`order` 必须与 `map` 的键集同步维护。
#[cfg(test)]
fn evict_fifo_map<K: Eq + std::hash::Hash, V>(
    map: &mut HashMap<K, V>,
    order: &mut VecDeque<K>,
    cap: usize,
) {
    while order.len() > cap {
        let Some(oldest) = order.pop_front() else {
            break;
        };
        map.remove(&oldest);
    }
}

/// 封面位图 FIFO 驱逐；`current`（正在播放的曲目）受保护不被驱逐，保证
/// 舞台/侧栏封面不闪占位图。调色板刻意不参与驱逐（每条仅数十字节，重
/// derive 渐变的 CPU 成本不值）。
fn evict_artwork_maps<V>(
    order: &mut VecDeque<TrackId>,
    artworks: &mut HashMap<TrackId, V>,
    cap: usize,
    current: Option<TrackId>,
) {
    let mut current_rotated = false;
    while order.len() > cap {
        let Some(candidate) = order.pop_front() else {
            break;
        };
        if Some(candidate) == current {
            if current_rotated {
                break;
            }
            current_rotated = true;
            order.push_back(candidate);
            continue;
        }
        artworks.remove(&candidate);
    }
}

const ONLINE_ASSET_LOOKAHEAD: usize = 2;
// Small navigation debounce without postponing preload until eight seconds.
const ONLINE_AUDIO_PRELOAD_DELAY: Duration = Duration::from_millis(500);
const ONLINE_SEARCH_DEBOUNCE_DELAY: Duration = Duration::from_millis(250);
/// Coalesces library filter rebuilds while typing; fast typists see one rebuild per pause.
/// Window that batches held-arrow-key repeats into one Seek command.
const SEEK_KEY_COALESCE_DELAY: Duration = Duration::from_millis(220);
const STAGE_TRANSITION_DURATION: Duration = Duration::from_millis(220);
// Hidden Stage preparation must never compete with the transport's startup window. The audible
// playback timing is intentionally unchanged; only the offscreen immersive UI work is deferred.
const STAGE_BACKGROUND_PREWARM_DELAY: Duration = Duration::from_millis(2_000);

async fn load_online_lyrics_cached_or_remote(
    playback_cache: Option<PlaybackAssetCache>,
    route: crate::plugin::abi::PluginRoute,
    source: crate::plugin::abi::SourceTrackRef,
) -> Result<Option<LyricsDocument>> {
    if let Some(cache) = playback_cache.clone() {
        let source_for_cache = source.clone();
        match tokio::task::spawn_blocking(move || cache.load_lyrics(&source_for_cache)).await {
            Ok(Ok(Some(document))) => return Ok(Some(document)),
            Ok(Ok(None)) => {}
            Ok(Err(error)) => {
                tracing::debug!(error = %error, "读取在线歌词缓存失败，回退插件请求");
            }
            Err(error) => {
                tracing::debug!(error = %error, "在线歌词缓存读取任务异常，回退插件请求");
            }
        }
    }

    let frontend =
        crate::plugin::frontend::global().ok_or_else(|| anyhow!(crate::i18n::text("ui-plugin-frontend-is-not-initialized-134bdd", "插件前端尚未初始化")))?;
    let result = frontend.lyrics_for_route(&route, &source).await?;
    let Some(document) = result.value else {
        return Ok(None);
    };
    let Some(document) = crate::plugin::frontend::plugin_lyrics_to_player(
        document,
        &format!("插件 {}", route.provider_id),
    )?
    else {
        return Ok(None);
    };

    if let Some(cache) = playback_cache {
        let source_for_store = source.clone();
        let document_for_store = document.clone();
        match tokio::task::spawn_blocking(move || {
            cache.store_lyrics(&source_for_store, &document_for_store)
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::debug!(error = %error, "写入在线歌词缓存失败");
            }
            Err(error) => {
                tracing::debug!(error = %error, "在线歌词缓存写入任务异常");
            }
        }
    }

    Ok(Some(document))
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DragTarget {
    Progress,
    Volume,
}

#[derive(Clone, Debug)]
pub struct OnlinePlaylistViewData {
    pub title: String,
    pub subtitle: String,
    pub cover_url: Option<String>,
    pub tracks: Vec<crate::plugin::abi::RemoteTrack>,
    pub loading: bool,
    pub route: crate::plugin::abi::PluginRoute,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum SearchScope {
    #[default]
    Online,
    Local,
    Platform(String),
}

use crate::online_cache::{CatalogPatch, DiscoveryRefresh, SearchTracks, WarmCatalog, WarmSearch, now_secs, saved_age, SEARCH_FRESHNESS, SEARCH_MAX_AGE};

fn reusable_search(entry: &WarmSearch, query: &str, routes: &[crate::plugin::abi::PluginRoute]) -> bool {
    entry.query == query
        && !routes.is_empty()
        && routes.iter().all(|route| entry.routes.contains(route))
}

const MAX_WARM_SEARCHES: usize = 8;

#[derive(Clone, Debug)]
pub(crate) struct OnlinePlaylistQueue {
    pub route: crate::plugin::abi::PluginRoute,
    pub playlist_title: String,
    pub tracks: Arc<[crate::plugin::abi::RemoteTrack]>,
    pub current_index: usize,
}

struct NavigationSnapshot {
    page: AppPage,
    tab: LibraryTab,
    query: String,
    search_scope: SearchScope,
    workspace: settings_page::SettingsWorkspace,
    home_offset: gpui::Point<gpui::Pixels>,
    playlist: Option<OnlinePlaylistViewData>,
    playlist_request: u64,
}

pub struct MusicApp {
    pub(crate) config_store: ConfigStore,
    pub(crate) config: AppConfig,
    online_cache: crate::online_cache::OnlineCache,
    startup_online_cache: Option<tokio::sync::oneshot::Receiver<crate::online_cache::OnlineCache>>,
    startup_cache_loading: bool,
    pub(crate) library: Option<Library>,
    pub(crate) engine: Option<Arc<AudioEngine>>,
    pub(crate) tracks: Vec<Track>,
    library_track_ids: Arc<Vec<TrackId>>,
    pub(crate) track_index_by_id: Arc<HashMap<TrackId, usize>>,
    pub(crate) output_devices: Option<Vec<crate::audio::OutputDeviceInfo>>,
    output_devices_requested: bool,
    pub(crate) startup_reveal: super::startup_reveal::StartupReveal,
    pub(crate) page: AppPage,
    navigation_history: route::BackStack<NavigationSnapshot>,
    pub(crate) library_tab: LibraryTab,
    pub(crate) search: String,
    pub(crate) search_active: bool,
    /// Volume captured when muting so unmuting restores the previous level.
    pre_mute_volume: Option<f32>,
    /// Arrow-key repeat coalescing: the not-yet-flushed seek target and its timer flag.
    pending_seek_target_ms: Option<u64>,
    seek_flush_pending: bool,
    pub(crate) status: String,
    /// Lazily created stack component for transient, non-blocking feedback.
    /// Keeping it optional avoids constructing a UI entity for apps/tests that
    /// never raise a toast.
    toast_stack: Option<Entity<ToastStack>>,
    pub(crate) scan_in_progress: bool,
    pub(super) onboarding: Option<super::onboarding::Session>,
    appearance_subscription: Option<gpui::Subscription>,
    pub(crate) last_scan: Option<ScanReport>,
    pub(crate) position_ms: u64,
    pub(crate) snapshot: PlayerSnapshot,
    playback_progress: Option<gpui::Entity<player::PlaybackProgress>>,
    #[cfg(target_os = "android")]
    mobile_capsule_progress: Option<gpui::Entity<android::MobileCapsuleProgress>>,
    #[cfg(target_os = "android")]
    mobile_menu_open: bool,
    #[cfg(target_os = "android")]
    mobile_auth_open: bool,
    #[cfg(target_os = "android")]
    pub(crate) mobile_auth_password: bool,
    #[cfg(target_os = "android")]
    pub(crate) mobile_auth_platform: Option<(String, String)>,
    #[cfg(target_os = "android")]
    pub(crate) mobile_auth_platform_menu: bool,
    playback_time: Option<gpui::Entity<player::PlaybackTime>>,
    pub(crate) artworks: HashMap<TrackId, Arc<[u8]>>,
    pub(crate) artwork_palettes: HashMap<TrackId, crate::artwork::ArtworkPalette>,
    /// 封面位图驻留顺序（FIFO 驱逐依据），与 artworks 同步维护。
    artwork_order: VecDeque<TrackId>,
    /// 本会话已处理过（加载成功或确认缺失）的封面；终止整库批量喂入，
    /// 使上限驱逐不会诱发无限重载。
    artwork_ready: HashSet<TrackId>,
    /// 可见界面请求补载的封面 id 队列，优先于整库喂入。
    artwork_reload_queue: VecDeque<TrackId>,
    /// 批量封面加载任务在途标志（同一时间至多一个）。
    artwork_loader_active: bool,
    pub(crate) lyrics: HashMap<TrackId, LyricsDocument>,
    pub(crate) lyrics_order: VecDeque<TrackId>,
    watchers: Vec<notify::RecommendedWatcher>,
    library_update_rx: Receiver<()>,
    library_update_tx: Sender<()>,
    system_media: Option<crate::media_controls::SystemMediaBridge>,
    media_event_rx: Receiver<crate::media_controls::SystemMediaEvent>,
    media_event_tx: Sender<crate::media_controls::SystemMediaEvent>,
    system_media_init_attempts: usize,
    system_media_init_in_flight: bool,
    system_media_update_in_flight: bool,
    system_media_sync_dirty: bool,
    last_system_media_track_id: Option<TrackId>,
    last_system_media_metadata_fingerprint: Option<u64>,
    last_system_media_state: Option<PlaybackState>,
    last_system_media_position_sec: u64,
    pub(crate) artwork_cache: Option<ArtworkCache>,
    playback_cache: Option<PlaybackAssetCache>,
    artwork_loading: HashSet<TrackId>,
    pub(crate) artwork_missing: HashSet<TrackId>,
    pub(crate) enrichment_loading: HashSet<TrackId>,
    pub(crate) enrichment_done: HashSet<TrackId>,
    pub(crate) acoustid_key_active: bool,
    pub(crate) seeking: bool,
    pub(crate) volume_dragging: bool,
    pub(crate) drag_target: Option<DragTarget>,
    pub(crate) drag_progress_ratio: Option<f32>,
    pub(crate) drag_volume_ratio: Option<f32>,
    pub(crate) pending_volume_ratio: Option<f32>,
    lyrics_checked: HashSet<TrackId>,
    last_polled_track_id: Option<TrackId>,
    pub(crate) queue_drawer_open: bool,
    pub(crate) queue_drawer_motion: theme::SampledMotion,
    pub(crate) queue_drawer_epoch: u64,
    queue_drawer_focus: Option<(gpui::FocusHandle, Option<gpui::FocusHandle>)>,
    /// Hovered artwork index; only cover enter/leave changes it (no per-frame polling).
    pub(crate) queue_drawer_hovered_cover: Option<usize>,
    /// Dedicated persistent scroll positions for each queue source. The drawer
    /// never resets these in Render; opening it applies a one-shot focus.
    pub(crate) queue_drawer_online_scroll: gpui::UniformListScrollHandle,
    pub(crate) queue_drawer_local_scroll: gpui::UniformListScrollHandle,
    /// Variable-height list for the playlist page so the large playlist header
    /// scrolls together with the rows while the back bar stays fixed.
    pub(crate) online_playlist_list: gpui::ListState,
    /// Identity of the playlist currently bound to `online_playlist_list`.
    online_playlist_list_identity: Option<(String, String, String, String)>,
    /// Pointer offset inside the playlist scrollbar thumb captured on press.
    pub(crate) online_playlist_scroll_grab: Option<f32>,
    /// Sidebar navigation scroll position; the hover rail reads this handle
    /// for thumb geometry and writes it while dragging.
    pub(crate) sidebar_scroll: gpui::ScrollHandle,
    /// Pointer offset inside the scrollbar thumb captured on press, so
    /// grabbing the thumb does not snap it under the pointer center.
    sidebar_scroll_grab: Option<f32>,
    sidebar_collapsed: bool,
    sidebar_motion: theme::SampledMotion,
    pub(crate) home_scroll: gpui::ScrollHandle,
    pub(crate) track_info_scroll: gpui::ScrollHandle,
    pub(crate) stage_settings_tab: super::stage_settings_panel::StageSettingsTab,
    pub(crate) home_scroll_grab: Option<f32>,
    /// Temporary expand/collapse state for the "我的" sidebar section.
    pub(crate) sidebar_my_expanded: bool,
    /// Draft edited by the "编辑我的模块" modal; committed only on 完成.
    pub(crate) sidebar_modules_draft: Option<super::components::modal::SidebarModulesDraft>,
    pub(crate) online_playlist_sort: Option<SortState<OnlinePlaylistSortKey>>,
    online_playlist_view_revision: u64,
    pub(crate) stage_open: bool,
    pub(crate) stage_progress: f32,
    pub(crate) stage_animating: bool,
    stage_transition_epoch: u64,
    stage_transition_from: f32,
    stage_transition_to: f32,
    stage_transition_started_at: Option<std::time::Instant>,
    stage_transition_duration: Duration,
    stage_transition_start_armed: bool,
    /// One-shot lifecycle callbacks, not per-frame background polling.
    stage_activation_subscription: Option<Subscription>,
    stage_visibility_subscription: Option<Subscription>,
    stage_prepared: bool,
    stage_prewarm_after: Option<std::time::Instant>,
    pub(crate) stage_last_user_activity: std::time::Instant,
    pub(crate) stage_last_mouse_pos: Option<gpui::Point<gpui::Pixels>>,
    pub(crate) stage_controls_hovered: bool,
    pub(crate) stage_suppress_wake_until: Option<std::time::Instant>,
    /// Shared chrome transition, copied into each retained stage child.
    pub(crate) stage_chrome_motion: theme::SampledMotion,
    pub(crate) stage_chrome_epoch: u64,
    // Transport buttons update their retained controls optimistically. Defer the heavy MusicApp
    // root repaint until AudioEngine ACK arrives so mouse-down never competes with a full-window
    // layout generation frame.
    transport_root_notify_pending: bool,
    // Track switches update retained surfaces immediately, but delay the expensive shell/titlebar
    // rebuild until the audio worker confirms the new track.
    track_root_notify_pending: bool,
    /// Pending audio-worker ACK for the most recently accepted track switch.
    /// Reject intermediate snapshots of the previous decoder, even if they
    /// arrive after optimistic new-track metadata has already been painted.
    pending_track_ack_id: Option<TrackId>,
    pub(crate) fluid_background: Option<Entity<crate::gpu::AppleFluidView>>,
    pub(crate) artwork_online_fallback_requested: HashSet<TrackId>,
    pub(crate) library_scroll_handle: gpui::UniformListScrollHandle,
    previous_page: AppPage,
    background_started: bool,
    library_refresh_request: u64,
    queue_matches_tracks: bool,
    runtime_events_started: bool,
    last_saved_position_ms: u64,
    last_saved_at: std::time::Instant,
    config_save_dirty: bool,
    storage_picker_pending: bool,
    pub(crate) active_cache_root: PathBuf,
    last_config_save_at: std::time::Instant,
    ui_content_revision: u64,
    sessions_restored: bool,
    pub(crate) home_restoring_provider: Option<String>,
    home_startup_account: Option<crate::plugin::host::sessions::PluginAccountKey>,
    pub(crate) home_cache_preview: Option<home::CachedHomePreview>,
    pub(super) home_sources: Vec<home::PlatformSource>,
    pub(super) home_source_filter: Option<(String, String)>,
    pub(super) home_source_menu: bool,
    pub(super) home_source_menu_epoch: u64,
    home_sources_revision: u64,
    pub(super) home_mix_seed: u64,
    pub(super) home_source_catalogs: Vec<WarmCatalog>,
    home_source_attempts: HashSet<(String, String, String)>,
    pub(super) home_source_pending: HashSet<(String, String, String)>,
    pub(crate) has_online_plugins: bool,
    pub(crate) online_authenticated: bool,
    pub(crate) online_daily_tracks: Arc<[crate::plugin::abi::RemoteTrack]>,
    pub(crate) online_playlists: Vec<crate::plugin::abi::CollectionRecommendationItem>,
    online_playlist_accounts: Vec<crate::plugin::abi::PluginRoute>,
    online_playlist_sync_generation: u64,
    pub(crate) online_user_playlists: Vec<(
        crate::plugin::abi::PluginRoute,
        crate::plugin::abi::PlaylistDescriptor,
    )>,
    pub(crate) online_new_tracks: Vec<crate::plugin::abi::RemoteTrack>,
    pub(crate) online_route: Option<crate::plugin::abi::PluginRoute>,
    pub(crate) online_recommendations_loading: bool,
    pub(crate) online_recommendations_failed: bool,
    online_recommendation_generation: u64,
    pub(crate) home_carousel_index: usize,
    pub(super) home_carousel_motion: home::CarouselMotion,
    pub(crate) home_feature_hovered: Option<usize>,
    pub(crate) home_feature_motion: [theme::SampledMotion; home::FEATURE_CARD_COUNT],
    pub(crate) home_carousel_preview: bool,
    pub(crate) home_playlist_index: usize,
    pub(super) home_playlist_motion: home::CarouselMotion,
    home_feature_previews: HashMap<home::discovery::PreviewKey, Vec<crate::plugin::abi::RemoteTrack>>,
    home_feature_preview_loading: HashSet<home::discovery::PreviewKey>,
    pub(crate) online_search_results: SearchTracks,
    warm_searches: VecDeque<WarmSearch>,
    pub(crate) online_search_loading: bool,
    pub(crate) search_scope: SearchScope,
    pub(crate) search_scope_dropdown_open: bool,
    pub(crate) online_search_failed: bool,
    pub(crate) online_search_failed_providers: HashSet<String>,
    pub(crate) online_search_generation: u64,
    pub(crate) recent_plays: Vec<TrackId>,
    pub(crate) online_playback_meta: HashMap<
        TrackId,
        (
            crate::plugin::abi::PluginRoute,
            crate::plugin::abi::SourceTrackRef,
            Option<String>,
        ),
    >,
    pub(crate) online_track_buffering: Option<String>,
    /// URL provenance for decoded remote artwork; TrackId alone is not enough
    /// when a provider enriches/replaces metadata while a request is in flight.
    online_artwork_loaded_urls: HashMap<TrackId, String>,
    online_artwork_requests: HashMap<TrackId, String>,
    online_play_request_generation: u64,
    online_play_task: Option<gpui::Task<()>>,
    online_preload_generation: u64,
    online_audio_preload_task: Option<gpui::Task<()>>,
    online_asset_preload_task: Option<gpui::Task<()>>,
    /// Shared bounded memory index over the Host's persistent stream cache.
    online_audio_cache: Arc<super::online_audio_cache::OnlineAudioCache>,
    pending_quality_resume: Option<(u64, u64)>,
    liked_sync_pending: HashSet<crate::settings::SavedLikedSource>,
    /// In-flight optimistic heart states. Kept separate from persisted config so
    /// an unrelated `save_config` cannot persist an unconfirmed provider write.
    online_like_optimistic: HashMap<crate::settings::SavedLikedSource, bool>,
    /// Provider-owned like/comment counters for online tracks. Keyed by the
    /// exact account/source so an old async result cannot overwrite another track.
    online_engagement:
        HashMap<crate::settings::SavedLikedSource, crate::plugin::abi::TrackEngagement>,
    online_engagement_loading: HashSet<crate::settings::SavedLikedSource>,
    online_engagement_generation: u64,
    online_like_loaded_accounts: HashSet<super::favorite_sync::LikeScope>,
    online_like_loading_accounts: HashSet<super::favorite_sync::LikeScope>,
    online_like_session_generation: u64,
    online_playlist_request_generation: u64,
    pub(crate) online_track_cache: HashMap<TrackId, Track>,
    pub(crate) online_remote_tracks: HashMap<
        TrackId,
        (
            crate::plugin::abi::PluginRoute,
            crate::plugin::abi::RemoteTrack,
        ),
    >,
    home_page: Option<Entity<HomePage>>,
    library_page: Option<Entity<LibraryPage>>,
    online_playlist_page: Option<Entity<OnlinePlaylistPage>>,
    pub(crate) active_modal: Option<super::components::modal::GlobalModal>,
    pub(crate) active_online_playlist: Option<OnlinePlaylistViewData>,
    pub(crate) online_playlist_queue: Option<OnlinePlaylistQueue>,
    // The pending selection is not yet audible. Preserve the last confirmed
    // queue so a failed cross-playlist request cannot make Next/Previous jump
    // through a song that never started.
    online_playlist_rollback: Option<OnlinePlaylistQueue>,
    pub(super) service_account_details: super::service_account_details::AccountDetails,
    pub(super) service_account_switch: super::service_account_switch::AccountSwitch,
    pub(crate) sidebar_created_playlists_collapsed: bool,
    pub(crate) sidebar_collected_playlists_collapsed: bool,
    pub(crate) search_input: Option<Entity<crate::ui::components::input::HostTextInput>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct HomePageRenderKey {
    active: bool,
    sidebar_collapsed: bool,
    floating_transport: bool,
    content_revision: u64,
    scan_in_progress: bool,
    has_online_plugins: bool,
    online_authenticated: bool,
    restoring_provider: bool,
    recommendation_state: (bool, bool),
    source_menu: bool,
    sources_revision: u64,
    carousel: [usize; 2],
    feature_hovered: Option<usize>,
    current_track: Option<TrackId>,
}

fn initial_online_home(
    services: &[crate::plugin::accounts::PluginServiceSummary],
    last_route: Option<&crate::plugin::abi::PluginRoute>,
) -> (bool, Option<(String, crate::plugin::host::sessions::PluginAccountKey)>) {
    use crate::plugin::accounts::PluginAccountSessionStatus as State;
    use crate::plugin::host::sessions::PluginAccountKey;

    let mut has_enabled_provider = false;
    let mut first_restorable = None;
    for service in services.iter().filter(|service| service.enabled) {
        has_enabled_provider |= !service.providers.is_empty();
        for provider in &service.providers {
            for account in &provider.accounts {
                if !matches!(account.state, State::PendingValidation | State::Authenticated) {
                    continue;
                }
                let candidate = || (
                    provider.display_name.clone(),
                    PluginAccountKey::new(&service.plugin_id, &provider.provider_id, &account.account_id),
                );
                if last_route.is_some_and(|route| {
                    route.plugin_id == service.plugin_id
                        && route.provider_id == provider.provider_id
                        && route.account_id == account.account_id
                }) {
                    return (true, Some(candidate()));
                }
                first_restorable.get_or_insert_with(candidate);
            }
        }
    }
    (has_enabled_provider, first_restorable)
}

fn startup_home_snapshot(
    cache: &crate::online_cache::OnlineCache,
    route: Option<&crate::plugin::abi::PluginRoute>,
) -> (
    bool,
    Option<String>,
    Option<crate::plugin::host::sessions::PluginAccountKey>,
    Option<home::CachedHomePreview>,
) {
    let services = if cfg!(test) {
        Vec::new()
    } else {
        crate::plugin::accounts::service_summaries().unwrap_or_default()
    };
    let (has_plugins, account) = initial_online_home(&services, route);
    let (label, key) = account.map(|(label, key)| (Some(label), Some(key))).unwrap_or_default();
    let preview = route.zip(key.as_ref())
        .filter(|(route, key)| {
            route.plugin_id == key.plugin_id
                && route.provider_id == key.provider_id
                && route.account_id == key.account_id
        })
        .and_then(|(route, _)| cache.catalog_for(route))
        .and_then(home::CachedHomePreview::from_catalog);
    (has_plugins, label, key, preview)
}

fn log_startup_home_snapshot(has_online_plugins: bool, restoring_provider: Option<&str>, cached_home_preview: bool) {
    tracing::debug!(has_online_plugins, restoring_provider, cached_home_preview, "音栖岛首屏服务状态");
}

fn log_discovery_failure(section: &str, route: &crate::plugin::abi::PluginRoute, error: &str) {
    // Plugin errors may contain raw upstream text; log only a category and numeric status.
    let (category, code) = [
        ("code=", "platform"),
        ("HTTP 状态异常: ", "http"),
    ]
    .into_iter()
    .find_map(|(prefix, category)| {
        let value = error.split_once(prefix)?.1;
        let end = value.find(|ch: char| !ch.is_ascii_digit() && ch != '-').unwrap_or(value.len());
        Some((category, Some(value[..end].parse::<i32>().ok()?)))
    })
    .unwrap_or_else(|| {
        let category = if error.contains("DNS") {
            "dns"
        } else if error.contains("并发") || error.contains("路由") {
            "route"
        } else if error.contains("HTTP") {
            "transport"
        } else if error.contains("secret") || error.contains("凭据") {
            "credential"
        } else if error.contains("解析") {
            "response"
        } else {
            "plugin"
        };
        (category, None)
    });
    tracing::warn!(section, provider = %route.provider_id, category, code, "discovery request failed");
}

async fn fetch_home_catalog(
    route: &crate::plugin::abi::PluginRoute,
    refresh: DiscoveryRefresh,
) -> CatalogPatch {
    let Some(frontend) = crate::plugin::frontend::global() else {
        return CatalogPatch::default();
    };
    use crate::plugin::abi::{
        CollectionRecommendationRequest, CollectionRecommendationSurface,
        MediaCollectionKind, RecommendationRequest, RecommendationSurface, RoutingPolicy,
    };

    let started = std::time::Instant::now();
    let policy = RoutingPolicy::default();
    let daily = RecommendationRequest {
        surface: RecommendationSurface::DailyMix,
        limit: 30,
        seed: None,
        exclude: vec![],
    };
    let home = RecommendationRequest {
        surface: RecommendationSurface::Home,
        limit: 12,
        seed: None,
        exclude: vec![],
    };
    let collections = CollectionRecommendationRequest {
        kind: MediaCollectionKind::Playlist,
        surface: CollectionRecommendationSurface::Daily,
        limit: 8,
        seed: None,
        exclude: vec![],
    };

    let result_tracks = |result: anyhow::Result<crate::plugin::recommendations::PluginRecommendationFanout>| {
        let data = match result {
            Ok(data) => data,
            Err(error) => {
                log_discovery_failure("tracks", route, &format!("{error:#}"));
                return None;
            }
        };
        for failure in &data.failures {
            log_discovery_failure("tracks", route, &failure.error);
        }
        if !data.client_ready || data.plan.eligible_routes.is_empty() || !data.task_errors.is_empty() {
            tracing::warn!(
                provider = %route.provider_id,
                ready = data.client_ready,
                eligible = data.plan.eligible_routes.len(),
                task_errors = data.task_errors.len(),
                "discovery track dispatch unavailable"
            );
        }
        if !data.client_ready || data.plan.eligible_routes.is_empty()
            || !data.failures.is_empty() || !data.task_errors.is_empty()
        {
            return None;
        }
        Some(data.batches.into_iter().flat_map(|batch| batch.items)
            .map(|item| item.track).collect::<Vec<_>>())
    };
    // A missing/stale section is independent of the other two. Limit this
    // feature to two calls at once; the transport is still route-budgeted.
    let tracks = async {
        let daily_res = if refresh.daily {
            result_tracks(frontend.recommendations_for_route(&daily, &policy, Some(&route)).await)
        } else { None };
        let home_res = if refresh.new {
            result_tracks(frontend.recommendations_for_route(&home, &policy, Some(&route)).await)
        } else { None };
        (daily_res, home_res)
    };
    let featured = async {
        if refresh.featured {
            match frontend.collection_recommendations(route, &collections).await {
                Ok(items) => Some(items),
                Err(error) => {
                    log_discovery_failure("playlists", route, &format!("{error:#}"));
                    None
                }
            }
        } else { None }
    };
    let ((daily_tracks, new_tracks), playlists) = tokio::join!(tracks, featured);
    tracing::debug!(
        target: "yinqidao_plugin_perf",
        provider = %route.provider_id,
        elapsed_us = started.elapsed().as_micros() as u64,
        daily = daily_tracks.as_ref().map(Vec::len),
        featured = playlists.as_ref().map(Vec::len),
        new = new_tracks.as_ref().map(Vec::len),
        "discovery refresh"
    );

    CatalogPatch { daily: daily_tracks, featured: playlists, new: new_tracks }
}

fn home_page_render_key(app: &MusicApp) -> HomePageRenderKey {
    HomePageRenderKey {
        active: app.page == AppPage::Home,
        sidebar_collapsed: app.sidebar_collapsed,
        floating_transport: app.config.player_chrome.floating_transport,
        content_revision: app.ui_content_revision,
        scan_in_progress: app.scan_in_progress,
        has_online_plugins: app.has_online_plugins,
        online_authenticated: app.online_authenticated,
        restoring_provider: app.home_restoring_provider.is_some(),
        recommendation_state: (app.online_recommendations_loading, app.online_recommendations_failed),
        source_menu: app.home_source_menu,
        sources_revision: app.home_sources_revision,
        carousel: [
            app.home_carousel_index,
            app.home_playlist_index,
        ],
        feature_hovered: app.home_feature_hovered,
        current_track: app.snapshot.current_track.as_ref().map(|track| track.id),
    }
}

#[inline]
fn text_fingerprint(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Mount the immersive surface only for an explicit open/close transition.
#[inline]
fn stage_drawer_needs_surface(progress: f32, animating: bool) -> bool {
    animating || progress > 0.001
}

#[inline]
fn stale_track_snapshot(pending: Option<TrackId>, observed: Option<TrackId>) -> bool {
    pending.is_some_and(|expected| Some(expected) != observed)
}

/// Pure queue-index policy shared by both the online playlist queue and the
/// local config.queue. `None` means "no target"; the transport must not turn
/// that into an implicit Stop unless the track ended naturally.
fn next_queue_index(current: Option<usize>, len: usize, repeat: RepeatMode) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let Some(position) = current.filter(|position| *position < len) else {
        return Some(0);
    };
    match repeat {
        RepeatMode::One => Some(position),
        RepeatMode::All => Some((position + 1) % len),
        RepeatMode::Off => (position + 1 < len).then_some(position + 1),
    }
}

/// Local natural-end target that the engine can auto-open itself. Remote ids and
/// shuffle are excluded because those still require the UI materializer.
fn natural_end_local_target(
    queue: &[TrackId],
    current: Option<TrackId>,
    repeat: RepeatMode,
    shuffle: bool,
) -> Option<TrackId> {
    if shuffle || queue.is_empty() {
        return None;
    }
    let current = current.and_then(|id| queue.iter().position(|candidate| *candidate == id));
    next_queue_index(current, queue.len(), repeat)
        .and_then(|index| queue.get(index).copied())
        .filter(|id| *id >= 0)
}

fn previous_queue_index(current: Option<usize>, len: usize, repeat: RepeatMode) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let Some(position) = current.filter(|position| *position < len) else {
        return Some(0);
    };
    match repeat {
        RepeatMode::One => Some(position),
        RepeatMode::All => Some(if position > 0 { position - 1 } else { len - 1 }),
        RepeatMode::Off => {
            if position > 0 {
                Some(position - 1)
            } else {
                None
            }
        }
    }
}

/// Map an engine transitioned online source back to its playlist row. A
/// crossfade can advance the engine before the UI-owned queue index moves, so
/// this keeps Next/Previous and persisted queue state aligned without playing.
fn online_queue_index_for_source(
    queue: &OnlinePlaylistQueue,
    route: &crate::plugin::abi::PluginRoute,
    source: &crate::plugin::abi::SourceTrackRef,
) -> Option<usize> {
    if !same_online_route(route, &queue.route) {
        return None;
    }
    queue
        .tracks
        .iter()
        .position(|track| &track.source == source)
}

/// Build a queue for a clicked search row only when the whole result list
/// belongs to the same provider route. Mixed-provider results must fall back to
/// single-track playback instead of putting foreign tracks behind one route.
fn online_search_queue_tracks(
    results: &[(
        crate::plugin::abi::PluginRoute,
        crate::plugin::abi::RemoteTrack,
    )],
    route: &crate::plugin::abi::PluginRoute,
) -> Option<Arc<[crate::plugin::abi::RemoteTrack]>> {
    let tracks: Vec<_> = results.iter()
        .filter(|(candidate, _)| same_online_route(candidate, route))
        .map(|(_, track)| track.clone())
        .collect();
    (tracks.len() >= 2).then(|| tracks.into())
}

fn same_online_route(
    left: &crate::plugin::abi::PluginRoute,
    right: &crate::plugin::abi::PluginRoute,
) -> bool {
    left.plugin_id == right.plugin_id
        && left.provider_id == right.provider_id
        && left.account_id == right.account_id
}

fn stage_transition_easing(target: f32) -> Easing {
    if target >= 0.5 {
        Easing::OutCubic
    } else {
        Easing::InOutCubic
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LibraryPageRenderKey {
    active: bool,
    sidebar_collapsed: bool,
    floating_transport: bool,
    content_revision: u64,
    status_fingerprint: u64,
    search_fingerprint: u64,
    tab: LibraryTab,
    search_active: bool,
    scan_in_progress: bool,
    current_track: Option<TrackId>,
}

fn library_page_render_key(app: &MusicApp) -> LibraryPageRenderKey {
    LibraryPageRenderKey {
        active: matches!(app.page, AppPage::Library | AppPage::Search),
        sidebar_collapsed: app.sidebar_collapsed,
        floating_transport: app.config.player_chrome.floating_transport,
        content_revision: app.ui_content_revision,
        status_fingerprint: text_fingerprint(&app.status),
        search_fingerprint: text_fingerprint(&app.search),
        tab: app.library_tab,
        search_active: app.search_active,
        scan_in_progress: app.scan_in_progress,
        current_track: app.snapshot.current_track.as_ref().map(|track| track.id),
    }
}

struct HomePage {
    parent: WeakEntity<MusicApp>,
    last_key: HomePageRenderKey,
    refresh_pending: bool,
    /// Rebuild catalog aggregates only after a library content revision.
    /// GPUI layout invalidation of other widgets must not rescan all tracks.
    catalog_cache: Option<((u64, usize), home::HomeLibrarySummary)>,
    cover_fades: home::CoverFades,
    last_viewport_width: Option<gpui::Pixels>,
    bounds_subscription: Option<Subscription>,
    _subscription: Subscription,
    _ui_subscription: Subscription,
}

impl HomePage {
    fn new(
        parent: Entity<MusicApp>,
        initial_key: HomePageRenderKey,
        ui_events: Entity<app_ui_events::AppUiEventBridge>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&parent, |this, parent, cx| {
            if this.refresh_pending {
                return;
            }
            this.refresh_pending = true;
            let this_entity = cx.weak_entity();
            cx.defer(move |cx| {
                let next_key = home_page_render_key(parent.read(cx));
                let _ = this_entity.update(cx, |this, cx| {
                    this.refresh_pending = false;
                    if next_key != this.last_key {
                        this.last_key = next_key;
                        if next_key.active {
                            cx.notify();
                        }
                    }
                });
            });
        });
        let ui_subscription = cx.subscribe(&ui_events, |this, _bridge, event, cx| {
            if matches!(*event, app_ui_events::AppUiEvent::PlaybackStateChanged(_))
                && this.last_key.active
            {
                cx.notify();
            }
        });
        Self {
            parent: parent.downgrade(),
            last_key: initial_key,
            refresh_pending: false,
            catalog_cache: None,
            cover_fades: Default::default(),
            last_viewport_width: None,
            bounds_subscription: None,
            _subscription: subscription,
            _ui_subscription: ui_subscription,
        }
    }
}

const SIDEBAR_MAX_WIDTH: f32 = 236.0;
const HEADER_BRAND_MIN_WIDTH: f32 = 104.0;

fn sidebar_full_width(viewport_width: f32) -> f32 {
    (viewport_width * 0.215).round().clamp(192.0, SIDEBAR_MAX_WIDTH)
}

fn sidebar_visible_width(app: &MusicApp, viewport_width: f32, now: std::time::Instant) -> f32 {
    if cfg!(target_os = "android") {
        return 0.0;
    }
    (sidebar_full_width(viewport_width) * app.sidebar_motion.sample(now)).round()
}

fn header_brand_icon() -> std::sync::Arc<[u8]> {
    static ICON: std::sync::OnceLock<std::sync::Arc<[u8]>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| std::sync::Arc::from(&include_bytes!("../../assets/brand/app-icon.png")[..]))
        .clone()
}

fn header_brand_width(sidebar_width: f32) -> f32 {
    sidebar_width.max(HEADER_BRAND_MIN_WIDTH)
}
pub(super) const APP_HEADER_HEIGHT: f32 = 56.0;
// Share one visual axis without growing the title bar or shrinking its drag region.
pub(super) const APP_HEADER_TOP_PADDING: f32 = 8.0;
pub(super) const APP_HEADER_CAPTION_SIZE: f32 = 30.0;
const APP_HEADER_SEARCH_INSET: f32 = 24.0;
const APP_HEADER_BACK_WIDTH: f32 = 32.0;
const APP_HEADER_CONTROL_GAP: f32 = 8.0;
const APP_HEADER_SEARCH_MAX: f32 = 216.0;

fn header_search_width(viewport_width: f32, brand_width: f32) -> f32 {
    let preferred = (viewport_width * 0.175).clamp(144.0, APP_HEADER_SEARCH_MAX);
    let available = viewport_width - brand_width - APP_HEADER_SEARCH_INSET
        - APP_HEADER_BACK_WIDTH - APP_HEADER_CONTROL_GAP - 252.0;
    preferred.min(available.max(112.0)).round()
}

impl Render for HomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_viewport_width = Some(window.viewport_size().width);
        if self.bounds_subscription.is_none() {
            self.bounds_subscription =
                Some(cx.observe_window_bounds(window, |this, window, cx| {
                    if this.last_key.active
                        && this.last_viewport_width != Some(window.viewport_size().width)
                    {
                        cx.notify();
                    }
                }));
        }
        let Some(parent) = self.parent.upgrade() else {
            return div().into_any_element();
        };
        let app = parent.read(cx);
        let catalog_revision = (app.ui_content_revision, app.tracks.len());
        if self
            .catalog_cache
            .as_ref()
            .is_none_or(|(revision, _)| *revision != catalog_revision)
        {
            self.catalog_cache = Some((
                catalog_revision,
                home::HomeLibrarySummary::from_tracks(&app.tracks),
            ));
        }
        let catalog = &self
            .catalog_cache
            .as_ref()
            .expect("HomePage catalog cache must be populated")
            .1;
        let now = std::time::Instant::now();
        if self.last_key.active && app.sidebar_motion.deadline().is_some_and(|end| now < end) {
            window.request_animation_frame();
        }
        if self.last_key.active
            && app
                .home_feature_motion
                .iter()
                .any(|motion| motion.deadline().is_some_and(|deadline| now < deadline))
        {
            window.request_animation_frame();
        }
        if self.last_key.active && (app.home_carousel_motion.animates(now) || app.home_playlist_motion.animates(now)) {
            window.request_animation_frame();
        }
        let viewport_width = f32::from(window.viewport_size().width);
        let page_width = viewport_width - sidebar_visible_width(app, viewport_width, now);
        let page = home::render(app, &self.parent, cx, catalog, &self.cover_fades, page_width, now);
        if self.cover_fades.take_active() && self.last_key.active {
            window.request_animation_frame();
        }
        page
    }
}

struct LibraryPage {
    parent: WeakEntity<MusicApp>,
    last_key: LibraryPageRenderKey,
    refresh_pending: bool,
    last_viewport_width: Option<gpui::Pixels>,
    bounds_subscription: Option<Subscription>,
    _subscription: Subscription,
}

impl LibraryPage {
    fn new(
        parent: Entity<MusicApp>,
        initial_key: LibraryPageRenderKey,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&parent, |this, parent, cx| {
            if this.refresh_pending {
                return;
            }
            this.refresh_pending = true;
            let this_entity = cx.weak_entity();
            cx.defer(move |cx| {
                let next_key = library_page_render_key(parent.read(cx));
                let _ = this_entity.update(cx, |this, cx| {
                    this.refresh_pending = false;
                    if next_key != this.last_key {
                        this.last_key = next_key;
                        if next_key.active {
                            cx.notify();
                        }
                    }
                });
            });
        });
        Self {
            parent: parent.downgrade(),
            last_key: initial_key,
            refresh_pending: false,
            last_viewport_width: None,
            bounds_subscription: None,
            _subscription: subscription,
        }
    }
}

impl Render for LibraryPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_viewport_width = Some(window.viewport_size().width);
        if self.bounds_subscription.is_none() {
            self.bounds_subscription = Some(cx.observe_window_bounds(window, |this, window, cx| {
                if this.last_key.active && this.last_viewport_width != Some(window.viewport_size().width) {
                    cx.notify();
                }
            }));
        }
        let Some(parent) = self.parent.upgrade() else {
            return div().into_any_element();
        };
        let viewport_width = f32::from(window.viewport_size().width);
        let app = parent.read(cx);
        let content_width = if app.page == AppPage::Search
            || matches!(app.library_tab, LibraryTab::Albums | LibraryTab::Artists | LibraryTab::Recent) {
            let now = std::time::Instant::now();
            let animating = app.sidebar_motion.deadline().is_some_and(|deadline| {
                if deadline <= now {
                    return false;
                }
                window.request_invalidation_for(cx.entity_id(), deadline, cx);
                true
            });
            // Keep virtual grid rows stable while the sidebar moves. Change
            // the number of columns once, not on every intermediate frame.
            viewport_width - if !app.sidebar_collapsed || animating {
                sidebar_full_width(viewport_width)
            } else {
                0.0
            }
        } else {
            viewport_width
        };
        library_page::render(app, &self.parent, cx.weak_entity(), content_width)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct OnlinePlaylistRenderKey {
    active: bool,
    floating_transport: bool,
    playlist_title: Option<String>,
    tracks_count: usize,
    loading: bool,
    view_revision: u64,
    buffering_track: Option<String>,
    current_track: Option<TrackId>,
    sort: Option<SortState<OnlinePlaylistSortKey>>,
}

fn online_playlist_render_key(app: &MusicApp) -> OnlinePlaylistRenderKey {
    OnlinePlaylistRenderKey {
        active: app.page == AppPage::OnlinePlaylist,
        floating_transport: app.config.player_chrome.floating_transport,
        playlist_title: app.active_online_playlist.as_ref().map(|p| p.title.clone()),
        tracks_count: app
            .active_online_playlist
            .as_ref()
            .map_or(0, |p| p.tracks.len()),
        loading: app
            .active_online_playlist
            .as_ref()
            .is_some_and(|p| p.loading),
        view_revision: app.online_playlist_view_revision,
        buffering_track: app.online_track_buffering.clone(),
        current_track: app.snapshot.current_track.as_ref().map(|track| track.id),
        sort: app.online_playlist_sort,
    }
}

struct OnlinePlaylistPage {
    parent: WeakEntity<MusicApp>,
    last_key: OnlinePlaylistRenderKey,
    refresh_pending: bool,
    last_viewport_width: Option<gpui::Pixels>,
    bounds_subscription: Option<Subscription>,
    _subscription: Subscription,
}

impl OnlinePlaylistPage {
    fn new(
        parent: Entity<MusicApp>,
        initial_key: OnlinePlaylistRenderKey,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&parent, |this, parent, cx| {
            if this.refresh_pending {
                return;
            }
            this.refresh_pending = true;
            let this_entity = cx.weak_entity();
            cx.defer(move |cx| {
                let next_key = online_playlist_render_key(parent.read(cx));
                let _ = this_entity.update(cx, |this, cx| {
                    this.refresh_pending = false;
                    if next_key != this.last_key {
                        let is_active = next_key.active;
                        this.last_key = next_key;
                        if is_active {
                            cx.notify();
                        }
                    }
                });
            });
        });
        Self {
            parent: parent.downgrade(),
            last_key: initial_key,
            refresh_pending: false,
            last_viewport_width: None,
            bounds_subscription: None,
            _subscription: subscription,
        }
    }
}

impl Render for OnlinePlaylistPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_viewport_width = Some(window.viewport_size().width);
        if self.bounds_subscription.is_none() {
            self.bounds_subscription = Some(cx.observe_window_bounds(window, |page, window, cx| {
                if page.last_key.active && page.last_viewport_width != Some(window.viewport_size().width) {
                    cx.notify();
                }
            }));
        }
        let Some(parent) = self.parent.upgrade() else {
            return div().into_any_element();
        };
        let app = parent.read(cx);
        super::online_playlist::render(app, &self.parent, f32::from(window.viewport_size().width), cx)
    }
}

pub(super) fn app_listener<E: ?Sized>(
    view: &WeakEntity<MusicApp>,
    listener: impl Fn(&mut MusicApp, &E, &mut Window, &mut Context<MusicApp>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let view = view.clone();
    move |event, window, cx| {
        let _ = view.update(cx, |app, cx| listener(app, event, window, cx));
    }
}

impl MusicApp {
    pub fn new(async_ready: bool) -> Self {
        let config_store = ConfigStore::discover()
            .unwrap_or_else(|_| ConfigStore::from_path(PathBuf::from("config.toml")));
        let base = config_store.path().parent().unwrap_or_else(|| std::path::Path::new("."));
        let cache_root = config_store.load().unwrap_or_default().storage.active_cache_root(base);
        Self::from_config_store(async_ready, config_store, cache_root, None)
    }

    pub(crate) fn from_config_store(
        async_ready: bool,
        config_store: ConfigStore,
        active_cache_root: PathBuf,
        mut startup_online_cache: Option<tokio::sync::oneshot::Receiver<crate::online_cache::OnlineCache>>,
    ) -> Self {
        let config = config_store.load().unwrap_or_default();
        let cache = active_cache_root.join("app");
        let artwork_cache = ArtworkCache::new(cache.join("artwork")).ok();
        let playback_cache = PlaybackAssetCache::new(cache.join("playback")).ok();
        let library = config_store
            .path()
            .parent()
            .map(|parent| parent.join("library.sqlite3"))
            .and_then(|path| Library::new(path).ok());
        let tracks = library
            .as_ref()
            .and_then(|library| library.tracks(None).ok())
            .unwrap_or_default();
        let library_track_ids = Arc::new(tracks.iter().map(|track| track.id).collect::<Vec<_>>());
        let track_index_by_id = Arc::new(
            tracks
                .iter()
                .enumerate()
                .map(|(index, track)| (track.id, index))
                .collect::<HashMap<_, _>>(),
        );
        // Render-key/state unit tests must not create native audio endpoints or
        // register OS media callbacks. On Windows CI these can outlive their
        // test owners and crash the process with STATUS_ACCESS_VIOLATION.
        // AudioEngine has its own dedicated engine tests.
        let (library_update_tx, library_update_rx) = std::sync::mpsc::channel();
        let (media_event_tx, media_event_rx) = std::sync::mpsc::channel();
        let system_media = if cfg!(test) {
            None
        } else {
            crate::media_controls::SystemMediaBridge::new(media_event_tx.clone())
        };
        let engine = if cfg!(test) {
            None
        } else {
            AudioEngine::new_with_device(
                config.output_device.as_deref(),
                config.volume,
                config.eq.clone(),
                config.spatial.clone(),
            )
            .or_else(|_| AudioEngine::new(config.volume, config.eq.clone(), config.spatial.clone()))
            .ok()
            .map(Arc::new)
        };

        let mut initial_track = config
            .current_track
            .and_then(|id| tracks.iter().find(|t| t.id == id).cloned());
        if initial_track.is_none() {
            if let Some(saved) = &config.last_played_track {
                initial_track = Some(Track::from(saved.clone()));
            }
        }
        if let Some(floor) = config
            .queue
            .iter()
            .copied()
            .chain(config.current_track)
            .filter(|id| *id < 0)
            .min()
        {
            crate::plugin::streaming::reserve_remote_track_ids_below(floor);
        }
        let mut initial_online_cache = HashMap::new();
        let mut initial_online_playback_meta = HashMap::new();
        let mut initial_online_remote_tracks = HashMap::new();
        let mut initial_lyrics = HashMap::new();
        let mut initial_lyrics_order = VecDeque::new();
        let mut initial_artworks = HashMap::new();
        let mut initial_artwork_palettes = HashMap::new();
        let mut initial_online_artwork_urls = HashMap::new();

        if let Some(track) = &initial_track
            && track.id < 0
        {
            initial_online_cache.insert(track.id, track.clone());

            // Restore the last plugin track's semantic provenance and presentation assets before the
            // first window frame. The cache contains no stream URL or auth secret; it only reconnects
            // the saved TrackId to provider/source plus already-persisted lyrics/artwork.
            if let Some(cached) = playback_cache
                .as_ref()
                .and_then(|cache| cache.load_last(track.id).ok().flatten())
            {
                let cover_url = cached
                    .cover_url
                    .clone()
                    .or_else(|| cached.remote.cover_url.clone());
                initial_online_playback_meta.insert(
                    track.id,
                    (
                        cached.route.clone(),
                        cached.source.clone(),
                        cover_url.clone(),
                    ),
                );
                initial_online_remote_tracks
                    .insert(track.id, (cached.route.clone(), cached.remote.clone()));

                if let Some(lyrics) = cached.lyrics {
                    initial_lyrics.insert(track.id, lyrics);
                    initial_lyrics_order.push_back(track.id);
                }

                if let Some(url) = cover_url
                    && let Some(cache) = artwork_cache.as_ref()
                    && let Ok(Some(artwork)) = cache.load_key(&url)
                {
                    initial_artworks.insert(track.id, artwork.png.into());
                    initial_online_artwork_urls.insert(track.id, url.clone());
                    initial_artwork_palettes.insert(track.id, artwork.palette);
                }
            }
        }

        let initial_duration = initial_track.as_ref().map_or(0, |t| t.duration_ms);
        let initial_position = if initial_duration > 0 {
            config.position_ms.min(initial_duration)
        } else {
            config.position_ms
        };
        let queue_matches_tracks = config.queue.len() == library_track_ids.len()
            && config
                .queue
                .iter()
                .copied()
                .eq(library_track_ids.iter().copied());

        // Rehydrate the online playlist context independently of ephemeral
        // negative TrackId mappings. A plugin can resolve the next SourceTrackRef
        // after the account session has been restored.
        let restored_online_playlist_queue =
            config.online_playlist_queue.as_ref().and_then(|saved| {
                (!saved.tracks.is_empty()
                    && saved.current_index < saved.tracks.len()
                    && saved.tracks.len() <= 2000)
                    .then(|| OnlinePlaylistQueue {
                        route: saved.route.clone(),
                        playlist_title: saved.playlist_title.clone(),
                        tracks: saved.tracks.clone(),
                        current_index: saved.current_index,
                    })
            });

        let initial_snapshot = PlayerSnapshot {
            state: PlaybackState::Paused,
            position_ms: initial_position,
            duration_ms: initial_duration,
            current_track: initial_track.clone(),
            volume: config.volume,
            queue: config.queue.clone(),
            repeat: config.repeat,
            shuffle: config.shuffle,
            error: None,
        };

        if let Some(engine) = &engine {
            engine.register_tracks(tracks.clone());
            engine.try_send(PlayerCommand::SetQueue(config.queue.clone()));
            engine.try_send(PlayerCommand::SetRepeat(config.repeat));
            engine.try_send(PlayerCommand::SetShuffle(config.shuffle));
            if let Some(track) = &initial_track {
                if track.id < 0 {
                    engine.try_play_transient_track(track.clone());
                    engine.try_send(PlayerCommand::Pause);
                    engine.try_send(PlayerCommand::Seek(Duration::from_millis(initial_position)));
                } else {
                    engine.try_send(PlayerCommand::RestoreTrack {
                        track_id: track.id,
                        position: Duration::from_millis(initial_position),
                        play: false,
                    });
                }
            }
        }
        // By now the worker has had the whole native/window/audio preparation
        // window. If still pending, render without blocking and adopt it later.
        let online_cache = if let Some(receiver) = &mut startup_online_cache {
            match receiver.try_recv() {
                Ok(cache) => {
                    startup_online_cache = None;
                    cache
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    crate::online_cache::OnlineCache::disabled()
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    startup_online_cache = None;
                    crate::online_cache::OnlineCache::disabled()
                }
            }
        } else if cfg!(test) {
            crate::online_cache::OnlineCache::disabled()
        } else {
            config_store.path().parent()
                .map(crate::online_cache::OnlineCache::load)
                .unwrap_or_else(crate::online_cache::OnlineCache::disabled)
        };
        let cached_online = online_cache.state();
        let (has_online_plugins, home_restoring_provider, home_startup_account, home_cache_preview) =
            startup_home_snapshot(&online_cache, cached_online.route.as_ref());
        log_startup_home_snapshot(has_online_plugins, home_restoring_provider.as_deref(), home_cache_preview.is_some());
        let cached_recent = cached_online.recent.clone();
        let onboarding = (config.onboarding == crate::settings::OnboardingStatus::Pending)
            .then(super::onboarding::Session::default);
        let mut app = Self {
            onboarding,
            appearance_subscription: None,
            config_store,
            config,
            online_cache,
            startup_online_cache,
            startup_cache_loading: false,
            library,
            engine,
            tracks,
            library_track_ids,
            track_index_by_id,
            output_devices: cfg!(test).then(Vec::new),
            output_devices_requested: false,
            startup_reveal: Default::default(),
            page: AppPage::Home,
            navigation_history: route::BackStack::default(),
            library_tab: LibraryTab::Songs,
            search: String::new(),
            search_active: false,
            pre_mute_volume: None,
            pending_seek_target_ms: None,
            seek_flush_pending: false,
            status: if async_ready {
                "异步运行时已就绪".into()
            } else {
                "异步运行时未初始化".into()
            },
            scan_in_progress: false,
            last_scan: None,
            position_ms: initial_position,
            snapshot: initial_snapshot,
            playback_progress: None,
            #[cfg(target_os = "android")]
            mobile_capsule_progress: None,
            #[cfg(target_os = "android")]
            mobile_menu_open: false,
            #[cfg(target_os = "android")]
            mobile_auth_open: false,
            #[cfg(target_os = "android")]
            mobile_auth_password: false,
            #[cfg(target_os = "android")]
            mobile_auth_platform: None,
            #[cfg(target_os = "android")]
            mobile_auth_platform_menu: false,
            playback_time: None,
            artwork_order: initial_artworks.keys().copied().collect(),
            artwork_ready: HashSet::new(),
            artwork_reload_queue: VecDeque::new(),
            artwork_loader_active: false,
            artworks: initial_artworks,
            artwork_palettes: initial_artwork_palettes,
            lyrics: initial_lyrics,
            lyrics_order: initial_lyrics_order,
            watchers: Vec::new(),
            library_update_rx,
            library_update_tx,
            system_media,
            media_event_rx,
            media_event_tx,
            system_media_init_attempts: 0,
            system_media_init_in_flight: false,
            system_media_update_in_flight: false,
            system_media_sync_dirty: true,
            last_system_media_track_id: None,
            last_system_media_metadata_fingerprint: None,
            last_system_media_state: None,
            last_system_media_position_sec: 0,
            artwork_cache,
            playback_cache,
            artwork_loading: HashSet::new(),
            artwork_missing: HashSet::new(),
            enrichment_loading: HashSet::new(),
            enrichment_done: HashSet::new(),
            acoustid_key_active: false,
            seeking: false,
            volume_dragging: false,
            drag_target: None,
            drag_progress_ratio: None,
            drag_volume_ratio: None,
            pending_volume_ratio: None,
            lyrics_checked: HashSet::new(),
            last_polled_track_id: None,
            queue_drawer_open: false,
            queue_drawer_motion: theme::SampledMotion::new(
                Duration::from_millis(260),
                theme::ease_out_cubic,
                false,
            ),
            queue_drawer_epoch: 0,
            queue_drawer_focus: None,
            queue_drawer_hovered_cover: None,
            queue_drawer_online_scroll: gpui::UniformListScrollHandle::new(),
            queue_drawer_local_scroll: gpui::UniformListScrollHandle::new(),
            online_playlist_list: gpui::ListState::new(0, gpui::ListAlignment::Top, px(400.0))
                .measure_all(),
            online_playlist_list_identity: None,
            online_playlist_scroll_grab: None,
            sidebar_scroll: gpui::ScrollHandle::new(),
            sidebar_collapsed: false,
            sidebar_motion: theme::SampledMotion::new(
                Duration::from_millis(220), theme::ease_out_cubic, true,
            ),
            sidebar_scroll_grab: None,
            home_scroll: gpui::ScrollHandle::new(),
            track_info_scroll: gpui::ScrollHandle::new(),
            stage_settings_tab: super::stage_settings_panel::StageSettingsTab::Lyrics,
            home_scroll_grab: None,
            sidebar_my_expanded: false,
            sidebar_modules_draft: None,
            online_playlist_sort: None,
            online_playlist_view_revision: 0,
            stage_open: false,
            stage_progress: 0.0,
            stage_animating: false,
            stage_transition_epoch: 0,
            stage_transition_from: 0.0,
            stage_transition_to: 0.0,
            stage_transition_started_at: None,
            stage_transition_duration: STAGE_TRANSITION_DURATION,
            stage_transition_start_armed: false,
            stage_activation_subscription: None,
            stage_visibility_subscription: None,
            stage_prepared: false,
            stage_prewarm_after: Some(std::time::Instant::now() + STAGE_BACKGROUND_PREWARM_DELAY),
            stage_last_user_activity: std::time::Instant::now(),
            stage_last_mouse_pos: None,
            stage_controls_hovered: false,
            stage_suppress_wake_until: None,
            stage_chrome_motion: stage_chrome::fade_motion(false),
            stage_chrome_epoch: 0,
            transport_root_notify_pending: false,
            track_root_notify_pending: false,
            pending_track_ack_id: None,
            fluid_background: None,
            artwork_online_fallback_requested: HashSet::new(),
            library_scroll_handle: gpui::UniformListScrollHandle::new(),
            previous_page: AppPage::Home,
            background_started: false,
            library_refresh_request: 0,
            queue_matches_tracks,
            runtime_events_started: false,
            last_saved_position_ms: initial_position,
            last_saved_at: std::time::Instant::now(),
            config_save_dirty: false,
            storage_picker_pending: false,
            active_cache_root,
            last_config_save_at: std::time::Instant::now() - Duration::from_secs(1),
            ui_content_revision: 0,
            sessions_restored: false,
            has_online_plugins,
            home_restoring_provider,
            home_startup_account,
            home_cache_preview,
            home_sources: Vec::new(),
            home_source_filter: None,
            home_source_menu: false,
            home_source_menu_epoch: 0,
            home_sources_revision: 0,
            home_mix_seed: {
                use std::hash::BuildHasher;
                std::collections::hash_map::RandomState::new().hash_one("home-discovery")
            },
            home_source_catalogs: Vec::new(),
            home_source_attempts: HashSet::new(),
            home_source_pending: HashSet::new(),
            online_authenticated: false,
            online_daily_tracks: Vec::new().into(),
            online_playlists: Vec::new(),
            online_user_playlists: Vec::new(),
            online_playlist_accounts: Vec::new(),
            online_playlist_sync_generation: 0,
            online_new_tracks: Vec::new(),
            online_route: cached_online.route.clone(),
            online_recommendations_loading: false,
            online_recommendations_failed: false,
            online_recommendation_generation: 0,
            home_carousel_index: 0,
            home_carousel_motion: home::CarouselMotion::default(),
            home_feature_hovered: None,
            home_feature_motion: std::array::from_fn(|_| {
                theme::SampledMotion::new(theme::DURATION_FACE, theme::ease_out_cubic, false)
            }),
            home_carousel_preview: false,
            home_playlist_index: 0,
            home_playlist_motion: home::CarouselMotion::default(),
            home_feature_previews: HashMap::new(),
            home_feature_preview_loading: HashSet::new(),
            online_search_results: Vec::new(),
            warm_searches: cached_online.searches.clone().into(),
            online_search_loading: false,
            search_scope: SearchScope::Online,
            search_scope_dropdown_open: false,
            online_search_failed: false,
            online_search_failed_providers: HashSet::new(),
            online_search_generation: 0,
            recent_plays: Vec::new(),
            online_playback_meta: initial_online_playback_meta,
            online_track_buffering: None,
            online_artwork_loaded_urls: initial_online_artwork_urls,
            online_artwork_requests: HashMap::new(),
            online_play_request_generation: 0,
            online_play_task: None,
            online_preload_generation: 0,
            online_audio_preload_task: None,
            online_asset_preload_task: None,
            online_audio_cache: super::online_audio_cache::OnlineAudioCache::new(),
            pending_quality_resume: None,
            liked_sync_pending: HashSet::new(),
            online_like_optimistic: HashMap::new(),
            online_engagement: HashMap::new(),
            online_engagement_loading: HashSet::new(),
            online_engagement_generation: 0,
            online_like_loaded_accounts: HashSet::new(),
            online_like_loading_accounts: HashSet::new(),
            online_like_session_generation: 0,
            toast_stack: None,
            online_playlist_request_generation: 0,
            online_track_cache: initial_online_cache,
            online_remote_tracks: initial_online_remote_tracks,
            home_page: None,
            library_page: None,
            online_playlist_page: None,
            active_modal: None,
            active_online_playlist: None,
            online_playlist_queue: restored_online_playlist_queue,
            online_playlist_rollback: None,
            service_account_details: Default::default(),
            service_account_switch: Default::default(),
            sidebar_created_playlists_collapsed: false,
            sidebar_collected_playlists_collapsed: false,
            search_input: None,
        };
        app.hydrate_recent_cache(cached_recent);
        app
    }

    fn hydrate_recent_cache(&mut self, recent: Vec<crate::online_cache::CachedRecentTrack>) {
        // Cached entries are newest-first; push_recent_id inserts at the head.
        for entry in recent.into_iter().rev() {
            match entry {
                crate::online_cache::CachedRecentTrack::Local(saved) => {
                    if let Some(track) = self
                        .tracks
                        .iter()
                        .find(|track| {
                            track.id == saved.id || track.path.to_string_lossy() == saved.path
                        })
                        .cloned()
                    {
                        self.push_recent_id(track.id);
                    }
                }
                crate::online_cache::CachedRecentTrack::Online { route, remote } => {
                    let track = self.ensure_track_for_remote(&route, &remote);
                    self.push_recent_id(track.id);
                }
            }
        }
    }

    fn push_recent_id(&mut self, track_id: TrackId) {
        self.recent_plays.retain(|id| *id != track_id);
        self.recent_plays.insert(0, track_id);
        self.recent_plays.truncate(100);
    }

    pub(crate) fn has_enabled_online_plugins(&self) -> bool {
        if let Ok(services) = crate::plugin::accounts::service_summaries() {
            services
                .iter()
                .any(|s| s.enabled && !s.providers.is_empty())
        } else {
            false
        }
    }

    pub(crate) fn check_online_authenticated(&self) -> bool {
        if let Ok(services) = crate::plugin::accounts::service_summaries() {
            services.iter().any(|s| {
                s.enabled
                    && s.providers.iter().any(|p| {
                        p.accounts
                            .iter()
                            .any(|a| a.state == crate::plugin::accounts::PluginAccountSessionStatus::Authenticated)
                    })
            })
        } else {
            false
        }
    }

    pub(crate) fn sync_online_service_state(&mut self, cx: &mut Context<Self>) {
        // The startup snapshot is display-only. Switch to the authoritative
        // account view at synchronization, never reuse it for another account.
        self.home_cache_preview = None;
        let has_plugins = self.has_enabled_online_plugins();
        let is_auth = if has_plugins {
            self.check_online_authenticated()
        } else {
            false
        };
        let was_authenticated = self.online_authenticated;
        if let Ok(services) = crate::plugin::accounts::service_summaries() {
            use crate::plugin::accounts::PluginAccountSessionStatus as State;
            let mut allowed = Vec::new();
            let mut verified = Vec::new();
            let mut playlist_verified = Vec::new();
            let mut known = Vec::new();
            for service in &services {
                for provider in &service.providers {
                    for account in &provider.accounts {
                        let route = crate::plugin::abi::PluginRoute {
                            plugin_id: service.plugin_id.clone(),
                            provider_id: provider.provider_id.clone(),
                            account_id: account.account_id.clone(),
                            priority: account.priority,
                            is_default: account.is_default,
                        };
                        if account.state != State::LoggedOut {
                            known.push(route.clone());
                        }
                        if !service.enabled {
                            continue;
                        }
                        if account.state == State::Authenticated {
                            verified.push(route.clone());
                            if account.capabilities.contains(&crate::plugin::abi::PluginCapability::Playlists) {
                                playlist_verified.push(route.clone());
                            }
                        }
                        if matches!(account.state, State::Authenticated | State::PendingValidation) {
                            allowed.push(route);
                        }
                    }
                }
            }
            self.online_cache.retain_accounts(&allowed);
            let permitted = |route: &crate::plugin::abi::PluginRoute| {
                allowed.iter().any(|candidate| same_online_route(candidate, route))
            };
            for entry in self.navigation_history.iter_mut() {
                if entry.playlist.as_ref().is_some_and(|data| !permitted(&data.route)) {
                    entry.playlist = None;
                }
            }
            if self.active_online_playlist.as_ref().is_some_and(|data| !permitted(&data.route)) {
                self.active_online_playlist = None;
                self.online_playlist_request_generation = self.online_playlist_request_generation.wrapping_add(1);
                self.online_playlist_view_revision = self.online_playlist_view_revision.wrapping_add(1);
            }
            self.warm_searches.retain(|entry| entry.routes.iter().all(|route| {
                allowed.iter().any(|candidate| same_online_route(candidate, route))
            }));
            let active = self.online_route.as_ref().and_then(|route| verified.iter()
                .find(|candidate| same_online_route(candidate, route)).cloned());
            if active.is_none() || self.online_daily_tracks.is_empty() {
                self.online_route = active.or_else(|| verified.first().cloned());
                let catalog = self.online_route.as_ref().and_then(|route| self.online_cache.catalog_for(route));
                self.apply_warm_catalog(catalog);
            }
            self.sync_home_sources(&services);
            self.online_cache.retain_saved_playlist_accounts(&known);
            if self.online_playlist_accounts != playlist_verified {
                self.online_playlist_accounts = playlist_verified;
                self.online_user_playlists = self.online_cache.saved_playlists(&self.online_playlist_accounts);
                self.refresh_saved_online_playlists(false, cx);
            }
        }
        self.online_like_session_generation = self.online_like_session_generation.wrapping_add(1);
        self.online_like_loaded_accounts.clear();
        self.online_like_loading_accounts.clear();
        self.online_like_optimistic.clear();
        self.online_engagement.clear();
        self.online_engagement_loading.clear();
        self.online_engagement_generation = self.online_engagement_generation.wrapping_add(1);
        self.liked_sync_pending.clear();
        self.has_online_plugins = has_plugins;
        self.online_authenticated = is_auth;
        // Previously authenticated media must not stay in the in-memory
        // immediate-play cache after the account is revoked or logged out.
        if was_authenticated && !is_auth {
            self.cancel_online_preload_tasks();
            self.online_audio_cache.clear();
        }

        if !has_plugins {
            self.online_cache.clear();
            self.cancel_online_play_request();
            self.cancel_online_preload_tasks();
            self.online_audio_cache.clear();
            self.online_daily_tracks = Vec::new().into();
            self.online_playlists.clear();
            self.online_user_playlists.clear();
            self.online_new_tracks.clear();
            self.online_route = None;
            self.online_playlist_queue = None;
            if self.page == AppPage::OnlinePlaylist {
                self.show_page(AppPage::Library, cx);
            }
        }
        if self.page == AppPage::Search {
            self.trigger_online_search(self.search.clone(), cx);
        } else {
            self.online_search_generation = self.online_search_generation.wrapping_add(1);
        }
        if self.page == AppPage::Home && is_auth {
            self.refresh_home_other_sources(cx);
        }
        self.bump_ui_content_revision();
        cx.notify();
    }

    pub fn open_modal(
        &mut self,
        modal: super::components::modal::GlobalModal,
        cx: &mut Context<Self>,
    ) {
        if matches!(modal, super::components::modal::GlobalModal::TrackInfo) {
            self.track_info_scroll = gpui::ScrollHandle::new();
        }
        #[cfg(target_os = "android")]
        if matches!(modal, super::components::modal::GlobalModal::ServiceAuth) {
            self.open_mobile_auth(cx);
            return;
        }
        self.active_modal = Some(modal);
        cx.notify();
    }

    pub(crate) fn open_stage_background_settings(&mut self, cx: &mut Context<Self>) {
        self.stage_settings_tab = super::stage_settings_panel::StageSettingsTab::Background;
        self.open_modal(super::components::modal::GlobalModal::StageSettings, cx);
    }

    pub fn close_modal(&mut self, cx: &mut Context<Self>) {
        self.active_modal = None;
        cx.notify();
    }

    pub(crate) fn open_sidebar_modules_editor(&mut self, cx: &mut Context<Self>) {
        let (pinned, collapsed) = sanitized_sidebar_modules(
            &self.config.sidebar_my_pinned,
            &self.config.sidebar_my_collapsed,
            &SIDEBAR_MY_MODULES,
        );
        self.sidebar_modules_draft = Some(super::components::modal::SidebarModulesDraft::new(
            pinned, collapsed,
        ));
        self.open_modal(super::components::modal::GlobalModal::SidebarModules, cx);
    }

    pub(crate) fn cancel_sidebar_modules_editor(&mut self, cx: &mut Context<Self>) {
        self.sidebar_modules_draft = None;
        self.close_modal(cx);
    }

    pub(crate) fn commit_sidebar_modules_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(draft) = self.sidebar_modules_draft.take() {
            self.config.sidebar_my_pinned = draft.pinned;
            self.config.sidebar_my_collapsed = draft.collapsed;
            self.save_config();
        }
        self.close_modal(cx);
    }

    #[inline]
    pub(crate) fn bump_ui_content_revision(&mut self) {
        self.ui_content_revision = self.ui_content_revision.wrapping_add(1);
    }

    /// Push one transient, non-blocking message into the reusable toast
    /// stack. The stack owns stacking, hover expansion and dismissal timing.
    pub(crate) fn show_toast(
        &mut self,
        kind: ToastKind,
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.show_toast_with_action(kind, title, message, None, cx);
    }

    pub(crate) fn show_toast_with_action(
        &mut self,
        kind: ToastKind,
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
        action: Option<ToastAction>,
        cx: &mut Context<Self>,
    ) {
        let stack = self.toast_stack.clone().unwrap_or_else(|| {
            let stack = cx.new(|_| ToastStack::new());
            self.toast_stack = Some(stack.clone());
            stack
        });
        stack.update(cx, |stack, cx| stack.push(kind, title, message, action, cx));
        // The first toast creates the stack entity, so the root must re-render
        // to mount it. Later pushes can rely on the child notification alone,
        // but one cheap root notify keeps the path uniform.
        cx.notify();
    }

    fn ensure_home_page(&mut self, cx: &mut Context<Self>) -> Entity<HomePage> {
        if let Some(page) = &self.home_page {
            return page.clone();
        }
        let initial_key = home_page_render_key(self);
        let parent = cx.entity();
        let ui_events = app_ui_events::bridge(cx);
        let page = cx.new(move |cx| HomePage::new(parent, initial_key, ui_events, cx));
        self.home_page = Some(page.clone());
        page
    }

    fn ensure_library_page(&mut self, cx: &mut Context<Self>) -> Entity<LibraryPage> {
        if let Some(page) = &self.library_page {
            return page.clone();
        }
        let initial_key = library_page_render_key(self);
        let parent = cx.entity();
        let page = cx.new(move |cx| LibraryPage::new(parent, initial_key, cx));
        self.library_page = Some(page.clone());
        page
    }

    fn ensure_online_playlist_page(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<OnlinePlaylistPage> {
        if let Some(page) = &self.online_playlist_page {
            return page.clone();
        }
        let initial_key = online_playlist_render_key(self);
        let parent = cx.entity();
        let page = cx.new(move |cx| OnlinePlaylistPage::new(parent, initial_key, cx));
        self.online_playlist_page = Some(page.clone());
        page
    }

    fn ensure_fluid_background(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<crate::gpu::AppleFluidView> {
        if let Some(view) = &self.fluid_background {
            return view.clone();
        }
        let view = cx.new(|_| crate::gpu::AppleFluidView::new());
        self.fluid_background = Some(view.clone());
        view
    }

    fn sample_stage_progress_at(&self, now: std::time::Instant) -> f32 {
        if !self.stage_animating {
            return self.stage_progress;
        }
        let Some(started_at) = self.stage_transition_started_at else {
            return self.stage_progress;
        };
        if self.stage_transition_duration.is_zero() {
            return self.stage_transition_to;
        }
        let linear = now.saturating_duration_since(started_at).as_secs_f32()
            / self.stage_transition_duration.as_secs_f32();
        let eased = stage_transition_easing(self.stage_transition_to).sample(linear);
        self.stage_transition_from + (self.stage_transition_to - self.stage_transition_from) * eased
    }

    fn finalize_stage_close_route(&mut self, cx: &mut Context<Self>) {
        // Complete the retained lyrics lifecycle before the Stage subtree disappears. Exit keeps
        // stage_open || stage_animating true until this point, so without this final sync the lyrics
        // entity never observes stage_active = false and can reuse stale ListState on re-entry.
        stage_lyrics::sync_if_created(self, cx);

        let return_page = if self.previous_page == AppPage::Player {
            AppPage::Home
        } else {
            self.previous_page
        };
        self.page = return_page;
        route::navigate_to(cx, return_page);
    }

    fn begin_stage_transition(&mut self, open: bool, cx: &mut Context<Self>) {
        let target = if open { 1.0 } else { 0.0 };
        if self.stage_animating && (self.stage_transition_to - target).abs() <= 0.001 {
            return;
        }

        let now = std::time::Instant::now();
        let current = self.sample_stage_progress_at(now).clamp(0.0, 1.0);
        if !self.stage_animating && (current - target).abs() <= 0.001 {
            self.stage_open = open;
            self.stage_progress = target;
            if !open {
                self.finalize_stage_close_route(cx);
            }
            return;
        }

        self.stage_transition_epoch = self.stage_transition_epoch.wrapping_add(1);
        self.stage_open = open;
        self.stage_progress = current;
        self.stage_transition_from = current;
        self.stage_transition_to = target;
        self.stage_transition_started_at = None;
        self.stage_transition_start_armed = false;

        let distance = (target - current).abs();
        if distance <= 0.001 || theme::prefers_reduced_motion() {
            self.stage_progress = target;
            self.stage_animating = false;
            if !open {
                self.finalize_stage_close_route(cx);
            }
            cx.notify();
            return;
        }
        self.stage_transition_duration = Duration::from_secs_f32(
            (STAGE_TRANSITION_DURATION.as_secs_f32() * distance).max(0.001),
        );
        self.stage_animating = true;

        // The renderer-owned animation is armed from `render` after the sampled start frame has
        // actually been presented. Do not begin a wall-clock timer here: on a cold first open the
        // stage may still be compiling its shader pipeline, uploading artwork, shaping text or
        // materializing retained layers. Starting the clock before those operations finish makes
        // the visible animation jump directly into its middle.
        cx.notify();
    }

    fn finish_stage_transition_if_due(&mut self, now: std::time::Instant, cx: &mut Context<Self>) {
        if !self.stage_animating {
            return;
        }
        let Some(started_at) = self.stage_transition_started_at else {
            return;
        };
        if now.saturating_duration_since(started_at) < self.stage_transition_duration {
            return;
        }

        self.stage_progress = self.stage_transition_to;
        self.stage_animating = false;
        self.stage_transition_start_armed = false;
        if self.stage_progress <= 0.001 {
            self.stage_transition_started_at = None;
            self.finalize_stage_close_route(cx);
        }
    }

    fn schedule_stage_transition_deadline(&self, window: &Window, cx: &mut Context<Self>) {
        if !self.stage_animating {
            return;
        }
        let Some(started_at) = self.stage_transition_started_at else {
            return;
        };
        let deadline = started_at + self.stage_transition_duration;
        if deadline > std::time::Instant::now() {
            window.request_invalidation_for(cx.entity_id(), deadline, cx);
        }
    }

    fn arm_stage_transition_after_present(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.stage_animating
            || self.stage_transition_started_at.is_some()
            || self.stage_transition_start_armed
        {
            return;
        }

        self.stage_transition_start_armed = true;
        let epoch = self.stage_transition_epoch;
        let entity = cx.entity();
        window.on_next_frame(move |window, cx| {
            let started = entity.update(cx, |this, cx| {
                if this.stage_transition_epoch != epoch
                    || !this.stage_animating
                    || this.stage_transition_started_at.is_some()
                {
                    if this.stage_transition_epoch == epoch {
                        this.stage_transition_start_armed = false;
                    }
                    return None;
                }

                this.stage_transition_start_armed = false;
                let started_at = std::time::Instant::now();
                this.stage_transition_started_at = Some(started_at);
                cx.notify();
                Some((started_at, this.stage_transition_duration))
            });

            let Some((started_at, duration)) = started else {
                return;
            };

            // GPUI owns the completion wake-up as well. The logical Stage state is finalized from
            // the render turn triggered by this entity-scoped deadline, so renderer animation,
            // hit-testing and route teardown cannot race a detached Timer task.
            window.request_invalidation_for(entity.entity_id(), started_at + duration, cx);
        });
    }

    /// Reverses the current animation from its sampled presentation value.
    /// No route change or content width animation is involved.
    pub(crate) fn begin_queue_drawer_transition(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.queue_drawer_open == open {
            return;
        }
        self.queue_drawer_open = open;
        self.queue_drawer_hovered_cover = None;
        if self.stage_open {
            self.stage_last_user_activity = std::time::Instant::now();
        }
        if open {
            self.focus_queue_drawer_on_current();
        }
        if theme::prefers_reduced_motion() {
            self.queue_drawer_motion.jump_to(open);
            self.queue_drawer_epoch = self.queue_drawer_epoch.wrapping_add(1);
        } else if self.queue_drawer_motion.set_target(open) {
            self.queue_drawer_epoch = self.queue_drawer_epoch.wrapping_add(1);
        }
        cx.notify();
    }

    /// Focus the actual playing source when the drawer opens. The current
    /// online index may already point at the next *pending* source while the
    /// previous song is still audible, so resolve from the AudioEngine
    /// snapshot first. Neither this method nor Render polls/forces scrolling.
    pub(crate) fn online_quality_for_route(
        &self,
        route: &crate::plugin::abi::PluginRoute,
    ) -> Option<&str> {
        self.config
            .online_quality_preferences
            .iter()
            .find(|pref| {
                pref.plugin_id == route.plugin_id
                    && pref.provider_id == route.provider_id
                    && pref.account_id == route.account_id
            })
            .map(|pref| pref.quality.as_str())
    }

    pub(crate) fn set_current_online_quality(
        &mut self,
        quality: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(track_id) = self.snapshot.current_track.as_ref().map(|track| track.id) else {
            return;
        };
        let Some((route, remote)) = self.online_remote_tracks.get(&track_id).cloned() else {
            self.status = "当前曲目不是可切换音质的在线歌曲".into();
            cx.notify();
            return;
        };
        let supported =
            crate::plugin::management::quality_profiles_for(&route.plugin_id, &route.provider_id);
        if let Some(selected) = quality.as_deref()
            && !supported.iter().any(|profile| profile.id == selected)
        {
            self.status = "当前来源未声明该音质档位".into();
            cx.notify();
            return;
        }
        if self.online_quality_for_route(&route) == quality.as_deref() {
            return;
        }

        self.config.online_quality_preferences.retain(|preference| {
            !(preference.plugin_id == route.plugin_id
                && preference.provider_id == route.provider_id
                && preference.account_id == route.account_id)
        });
        if let Some(quality) = quality.clone() {
            self.config.online_quality_preferences.push(
                crate::settings::SavedOnlineQualityPreference {
                    plugin_id: route.plugin_id.clone(),
                    provider_id: route.provider_id.clone(),
                    account_id: route.account_id.clone(),
                    quality,
                },
            );
        }
        self.save_config();
        let position_ms = self.snapshot.position_ms;
        self.pending_quality_resume = Some((
            self.online_play_request_generation.wrapping_add(1),
            position_ms,
        ));
        self.play_online_remote_track(route, remote, cx);
        self.status = "正在切换音质，并恢复原播放位置".into();
        cx.notify();
    }

    /// Player-owned local favorites: filesystem path, not ephemeral database ID.
    pub(crate) fn is_local_track_liked(&self, track: &Track) -> bool {
        self.config.local_liked_paths.contains(&track.path)
            || self.config.local_liked_tracks.contains(&track.id)
    }

    fn accept_verified_online_likes(
        &mut self,
        route: &crate::plugin::abi::PluginRoute,
        tracks: Vec<crate::plugin::abi::RemoteTrack>,
        cx: &mut Context<Self>,
    ) {
        let (added, removed) =
            super::favorite_sync::replace_verified(&mut self.config, route, tracks.clone());
        self.online_like_loaded_accounts
            .insert(super::favorite_sync::scope(route));
        if let Some(playlist) = self.active_online_playlist.as_mut()
            && same_online_route(&playlist.route, route)
        {
            if playlist.title == crate::i18n::text("ui-liked-songs-ce676b","我喜欢的音乐") {
                playlist.tracks = tracks;
                playlist.subtitle = format!("平台当前收藏 {} 首歌曲", playlist.tracks.len());
                playlist.loading = false;
            }
            // Invalidate the retained playlist surface even when its track
            // count is unchanged: red hearts must update after Host reads.
            self.online_playlist_view_revision = self.online_playlist_view_revision.wrapping_add(1);
        }
        tracing::debug!(
            plugin = %route.plugin_id,
            provider = %route.provider_id,
            imported = added,
            removed,
            "远端收藏快照已验证并替换缓存"
        );
        self.bump_ui_content_revision();
        self.save_config();
        self.notify_online_playlist_surface(cx);
    }

    fn refresh_online_likes_for_route(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let scope = super::favorite_sync::scope(&route);
        if !force && self.online_like_loaded_accounts.contains(&scope) {
            return;
        }
        if !self.online_like_loading_accounts.insert(scope.clone()) {
            return;
        }
        let epoch = self.online_like_session_generation;
        let task = Tokio::spawn_result(cx, async move {
            let tracks = super::favorite_sync::read_complete(&route).await?;
            Ok((route, tracks))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                if epoch != app.online_like_session_generation {
                    return;
                }
                app.online_like_loading_accounts.remove(&scope);
                match result {
                    Ok((route, tracks)) => {
                        app.accept_verified_online_likes(&route, tracks, cx);
                    }
                    Err(error) => {
                        app.status = format!("读取平台喜欢状态失败：{error:#}");
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn platform_likes_ready(&self, route: &crate::plugin::abi::PluginRoute) -> bool {
        self.online_like_loaded_accounts
            .contains(&super::favorite_sync::scope(route))
    }

    pub(crate) fn is_online_track_liked(
        &self,
        route: &crate::plugin::abi::PluginRoute,
        source: &crate::plugin::abi::SourceTrackRef,
    ) -> bool {
        let key = super::favorite_sync::key(route, &source.source_id);
        if let Some(liked) = self.online_like_optimistic.get(&key) {
            return *liked;
        }
        self.config.online_liked_sources.contains(&key)
    }

    /// Visible liked source ids for one account, including in-flight optimistic
    /// writes. Callers rendering a list must use this instead of reading the
    /// persisted cache directly.
    pub(crate) fn online_liked_source_ids(
        &self,
        route: &crate::plugin::abi::PluginRoute,
    ) -> HashSet<String> {
        let mut ids: HashSet<String> = self
            .config
            .online_liked_sources
            .iter()
            .filter(|key| {
                key.plugin_id == route.plugin_id
                    && key.provider_id == route.provider_id
                    && key.account_id == route.account_id
            })
            .map(|key| key.source_id.clone())
            .collect();
        for (key, liked) in &self.online_like_optimistic {
            if key.plugin_id == route.plugin_id
                && key.provider_id == route.provider_id
                && key.account_id == route.account_id
            {
                if *liked {
                    ids.insert(key.source_id.clone());
                } else {
                    ids.remove(&key.source_id);
                }
            }
        }
        ids
    }

    pub(crate) fn track_liked_state(&self, track: &Track) -> Option<bool> {
        if let Some((route, source, _)) = self.online_playback_meta.get(&track.id) {
            return Some(self.is_online_track_liked(route, source));
        }
        if let Some((route, remote)) = self.online_remote_tracks.get(&track.id) {
            return Some(self.is_online_track_liked(route, &remote.source));
        }
        (track.id >= 0).then(|| self.is_local_track_liked(track))
    }

    fn current_online_route_source(
        &self,
    ) -> Option<(
        &crate::plugin::abi::PluginRoute,
        &crate::plugin::abi::SourceTrackRef,
    )> {
        let track = self.snapshot.current_track.as_ref()?;
        if let Some((route, source, _)) = self.online_playback_meta.get(&track.id) {
            return Some((route, source));
        }
        self.online_remote_tracks
            .get(&track.id)
            .map(|(route, remote)| (route, &remote.source))
    }

    pub(crate) fn current_engagement(&self) -> Option<crate::plugin::abi::TrackEngagement> {
        let (route, source) = self.current_online_route_source()?;
        let key = super::favorite_sync::key(route, &source.source_id);
        self.online_engagement.get(&key).copied()
    }

    /// Fetch optional like/comment counters off the UI thread. Results are
    /// keyed by provider/account/source, so a late response for a previous
    /// track can never replace the current track's counters.
    fn refresh_current_engagement(&mut self, cx: &mut Context<Self>) {
        let Some((route, source)) = self.current_online_route_source() else {
            return;
        };
        let route = route.clone();
        let source = source.clone();
        let key = super::favorite_sync::key(&route, &source.source_id);
        if self.online_engagement.contains_key(&key)
            || !self.online_engagement_loading.insert(key.clone())
        {
            return;
        }
        let epoch = self.online_engagement_generation;
        let task = Tokio::spawn_result(cx, async move {
            let frontend = crate::plugin::frontend::global()
                .ok_or_else(|| anyhow::anyhow!(crate::i18n::text("ui-plugin-frontend-is-not-initialized-134bdd", "插件前端尚未初始化")))?;
            frontend.track_engagement_for_route(&route, &source).await
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                if epoch != app.online_engagement_generation {
                    return;
                }
                app.online_engagement_loading.remove(&key);
                match result {
                    Ok(stats) => {
                        if app.online_engagement.len() >= 128 {
                            app.online_engagement.clear();
                        }
                        app.online_engagement.insert(key, stats);
                        app.sync_transport_control_surfaces(cx);
                        app.notify_current_content_surface(cx);
                    }
                    Err(error) => {
                        tracing::debug!(%error, "读取在线歌曲互动数据失败");
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn current_liked_state(&self) -> Option<bool> {
        let track = self.snapshot.current_track.as_ref()?;
        self.track_liked_state(track)
    }

    /// A remote heart can only be changed by its owning provider's write capability.
    pub(crate) fn can_toggle_current_liked(&self) -> bool {
        let Some(track) = self.snapshot.current_track.as_ref() else {
            return false;
        };
        let route = self
            .online_playback_meta
            .get(&track.id)
            .map(|(route, _, _)| route)
            .or_else(|| {
                self.online_remote_tracks
                    .get(&track.id)
                    .map(|(route, _)| route)
            });
        match route {
            Some(route) => {
                crate::plugin::management::supports_like_sync(&route.plugin_id, &route.provider_id)
            }
            None => track.id >= 0,
        }
    }

    pub(crate) fn toggle_local_track_liked(&mut self, track_id: TrackId, cx: &mut Context<Self>) {
        let path = self
            .track_index_by_id
            .get(&track_id)
            .and_then(|index| self.tracks.get(*index))
            .or_else(|| {
                self.snapshot
                    .current_track
                    .as_ref()
                    .filter(|track| track.id == track_id)
            })
            .map(|track| track.path.clone());
        let Some(path) = path.filter(|_| track_id >= 0) else {
            return;
        };
        let liked = self.config.local_liked_paths.contains(&path)
            || self.config.local_liked_tracks.contains(&track_id);
        if liked {
            self.config.local_liked_paths.remove(&path);
            self.config.local_liked_tracks.remove(&track_id);
            self.status = crate::i18n::text("ui-removed-from-local-favorites-d35574","已从本地收藏移除").into();
        } else {
            self.config.local_liked_paths.insert(path);
            self.config.local_liked_tracks.remove(&track_id);
            self.status = crate::i18n::text("ui-added-to-local-favorites-62550c","已加入本地收藏").into();
        }
        self.bump_ui_content_revision();
        self.save_config();
        cx.notify();
    }

    /// Paint the requested heart state immediately. This only touches the
    /// in-memory provider-account cache; nothing is persisted until the exact
    /// account read-back confirms the write.
    fn set_online_like_optimistic(
        &mut self,
        route: &crate::plugin::abi::PluginRoute,
        source_id: &str,
        liked: bool,
    ) {
        let key = super::favorite_sync::key(route, source_id);
        self.online_like_optimistic.insert(key, liked);
        self.note_online_like_visible_change();
    }

    fn clear_online_like_optimistic(
        &mut self,
        route: &crate::plugin::abi::PluginRoute,
        source_id: &str,
    ) {
        let key = super::favorite_sync::key(route, source_id);
        self.online_like_optimistic.remove(&key);
        self.note_online_like_visible_change();
    }

    fn note_online_like_visible_change(&mut self) {
        self.online_playlist_view_revision = self.online_playlist_view_revision.wrapping_add(1);
        self.bump_ui_content_revision();
    }

    /// Online hearts only write to the song's own provider account. The
    /// player's local-file favorites are never changed by this code path.
    pub(crate) fn toggle_online_track_liked(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        remote: crate::plugin::abi::RemoteTrack,
        cx: &mut Context<Self>,
    ) {
        if route.provider_id != remote.source.provider_id {
            self.status = "收藏失败：歌曲与音乐平台来源不一致".into();
            cx.notify();
            return;
        }
        if !crate::plugin::management::supports_like_sync(&route.plugin_id, &route.provider_id) {
            self.status = format!(
                "{} 暂未实现账号红心写入，未修改任何本地或平台收藏",
                route.provider_id
            );
            cx.notify();
            return;
        }
        let scope = super::favorite_sync::scope(&route);
        if !self.online_like_loaded_accounts.contains(&scope) {
            self.status = "正在从平台读取真实红心状态，请完成读取后再点击".into();
            self.refresh_online_likes_for_route(route, false, cx);
            cx.notify();
            return;
        }
        if self.online_like_loading_accounts.contains(&scope) {
            self.status = "平台红心状态正在刷新，请稍后再操作".into();
            cx.notify();
            return;
        }
        let source = remote.source.clone();
        let retry_remote = remote.clone();
        let key = super::favorite_sync::key(&route, &source.source_id);
        if !self.liked_sync_pending.insert(key.clone()) {
            self.status = "这首歌的红心写入尚未完成".into();
            cx.notify();
            return;
        }
        let previous_liked = self.is_online_track_liked(&route, &source);
        let wanted = !previous_liked;
        // Optimistic UI: fill the heart now. Persistence still waits for the
        // provider's write and the authoritative account read.
        self.set_online_like_optimistic(&route, &source.source_id, wanted);
        self.notify_online_playlist_surface(cx);
        cx.notify();
        let rollback_route = route.clone();
        let rollback_source_id = source.source_id.clone();
        let epoch = self.online_like_session_generation;
        self.status = if wanted {
            crate::i18n::text("ui-favorited-syncing-with-the-music-service-2d4f1d", "已标记喜欢，正在向原音乐平台同步…").into()
        } else {
            crate::i18n::text("ui-favorite-removed-syncing-with-the-music-serv-47de70", "已取消喜欢，正在向原音乐平台同步…").into()
        };
        let task = Tokio::spawn_result(cx, async move {
            let frontend =
                crate::plugin::frontend::global().ok_or_else(|| anyhow!(crate::i18n::text("ui-plugin-frontend-is-not-initialized-60badd", "插件前端未初始化")))?;
            let accepted = frontend
                .set_liked_for_route(&route, &source, wanted)
                .await?;
            if !accepted {
                return Ok((route, wanted, false, None));
            }
            let mut tracks = super::favorite_sync::read_complete(&route).await?;
            let mut confirmed = tracks.iter().any(|entry| entry.source == source) == wanted;
            if !confirmed {
                // Some provider collection indexes are eventually consistent.
                tokio::time::sleep(Duration::from_millis(400)).await;
                tracks = super::favorite_sync::read_complete(&route).await?;
                confirmed = tracks.iter().any(|entry| entry.source == source) == wanted;
            }
            Ok((route, wanted, confirmed, Some(tracks)))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                app.liked_sync_pending.remove(&key);
                if epoch != app.online_like_session_generation {
                    return;
                }
                match result {
                    Ok((route, wanted, true, Some(tracks))) => {
                        app.clear_online_like_optimistic(&rollback_route, &rollback_source_id);
                        app.accept_verified_online_likes(&route, tracks, cx);
                        app.status = if wanted {
                            crate::i18n::text("ui-favorited-and-verified-with-the-music-servic-5358d7", "已在原音乐平台收藏，并通过账号读取复查").into()
                        } else {
                            crate::i18n::text("ui-favorite-removed-and-verified-with-the-music-2cfd4d", "已取消原音乐平台收藏，并通过账号读取复查").into()
                        };
                    }
                    Ok((route, _, false, Some(tracks))) => {
                        // The provider accepted the write but the account read
                        // disagrees. The read is authoritative for the visible
                        // state; keep the optimistic frame only until it lands.
                        app.clear_online_like_optimistic(&rollback_route, &rollback_source_id);
                        app.accept_verified_online_likes(&route, tracks, cx);
                        app.show_toast(
                            ToastKind::Info,
                            crate::i18n::text("ui-favorite-status-is-unconfirmed-35f783", "红心状态未确认"),
                            crate::i18n::text("ui-synced-with-the-account-290f78", "已按账号读取结果同步"),
                            cx,
                        );
                        app.status =
                            crate::i18n::text("ui-the-service-accepted-the-change-but-returned-ed187a", "平台写入已接受，但再次读取的红心状态不一致；已按读取结果同步").into();
                    }
                    Ok((_, _, false, None)) => {
                        app.clear_online_like_optimistic(&rollback_route, &rollback_source_id);
                        let parent = cx.entity().downgrade();
                        let retry_route = rollback_route.clone();
                        let retry_remote = retry_remote.clone();
                        let action = ToastAction {
                            label: crate::i18n::text("ui-retry-b8784c","重试").into(),
                            handler: std::rc::Rc::new(move |_, cx| {
                                let _ = parent.update(cx, |app, cx| {
                                    app.toggle_online_track_liked(
                                        retry_route.clone(),
                                        retry_remote.clone(),
                                        cx,
                                    );
                                });
                            }),
                        };
                        app.show_toast_with_action(
                            ToastKind::Error,
                            crate::i18n::text("ui-the-music-service-rejected-the-favorite-chan-ce3d84", "平台未接受红心写入"),
                            crate::i18n::text("ui-previous-state-restored-85c9e1","已恢复原状态"),
                            Some(action),
                            cx,
                        );
                        app.status = "原音乐平台拒绝红心写入；已恢复原状态".into();
                    }
                    Err(error) => {
                        // The provider may have applied the write before a
                        // timeout. Hide the uncertain result again instead of
                        // inventing success; the next account read reconciles.
                        app.clear_online_like_optimistic(&rollback_route, &rollback_source_id);
                        let parent = cx.entity().downgrade();
                        let retry_route = rollback_route.clone();
                        let retry_remote = retry_remote.clone();
                        let action = ToastAction {
                            label: crate::i18n::text("ui-retry-b8784c","重试").into(),
                            handler: std::rc::Rc::new(move |_, cx| {
                                let _ = parent.update(cx, |app, cx| {
                                    app.toggle_online_track_liked(
                                        retry_route.clone(),
                                        retry_remote.clone(),
                                        cx,
                                    );
                                });
                            }),
                        };
                        app.show_toast_with_action(
                            ToastKind::Error,
                            crate::i18n::text("ui-could-not-update-favorite-f990c3", "红心写入失败"),
                            crate::i18n::text("ui-previous-state-restored-85c9e1","已恢复原状态"),
                            Some(action),
                            cx,
                        );
                        app.status = format!("平台红心写入或复查失败：{error:#}");
                    }
                    _ => unreachable!(),
                }
                app.bump_ui_content_revision();
                app.notify_online_playlist_surface(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn toggle_track_liked_by_id(&mut self, track_id: TrackId, cx: &mut Context<Self>) {
        if let Some((route, remote)) = self.online_remote_tracks.get(&track_id).cloned() {
            self.toggle_online_track_liked(route, remote, cx);
        } else if let Some((route, source, _)) = self.online_playback_meta.get(&track_id).cloned() {
            if let Some(track) = self
                .snapshot
                .current_track
                .as_ref()
                .filter(|track| track.id == track_id)
            {
                self.toggle_online_track_liked(
                    route,
                    crate::plugin::abi::RemoteTrack {
                        source,
                        title: track.title.clone(),
                        artists: vec![track.artist.clone()],
                        album: track.album.clone(),
                        duration_ms: Some(track.duration_ms),
                        ..Default::default()
                    },
                    cx,
                );
            }
        } else {
            self.toggle_local_track_liked(track_id, cx);
        }
    }

    pub(crate) fn toggle_current_liked(&mut self, cx: &mut Context<Self>) {
        if let Some(track_id) = self.snapshot.current_track.as_ref().map(|track| track.id) {
            self.toggle_track_liked_by_id(track_id, cx);
        }
    }

    pub(crate) fn current_online_source_for_route(
        &self,
        route: &crate::plugin::abi::PluginRoute,
    ) -> Option<&crate::plugin::abi::SourceTrackRef> {
        let track_id = self.snapshot.current_track.as_ref()?.id;
        self.online_playback_meta
            .get(&track_id)
            .filter(|(active_route, _, _)| same_online_route(active_route, route))
            .map(|(_, source, _)| source)
            .or_else(|| {
                self.online_remote_tracks
                    .get(&track_id)
                    .filter(|(active_route, _)| same_online_route(active_route, route))
                    .map(|(_, remote)| &remote.source)
            })
    }

    fn focus_queue_drawer_on_current(&self) {
        if let Some(queue) = self
            .online_playlist_queue
            .as_ref()
            .filter(|q| !q.tracks.is_empty())
        {
            let source = self
                .current_online_source_for_route(&queue.route)
                .map(|source| source.source_id.as_str());
            if let Some(selected) = queue_drawer::focus_source_index(
                queue
                    .tracks
                    .iter()
                    .map(|track| track.source.source_id.as_str()),
                source,
                self.online_track_buffering.as_deref(),
                queue.current_index,
            ) {
                self.queue_drawer_online_scroll
                    .scroll_to_item_strict(selected, gpui::ScrollStrategy::Center);
            }
        } else if let Some(current_id) = self
            .snapshot
            .current_track
            .as_ref()
            .map(|track| track.id)
            .or(self.config.current_track)
            && let Some(index) = self.config.queue.iter().position(|id| *id == current_id)
        {
            self.queue_drawer_local_scroll
                .scroll_to_item_strict(index, gpui::ScrollStrategy::Center);
        }
    }

    /// Reveal the current song once at navigation/refresh time, not on every
    /// render. The display order includes the user's active column sort.
    fn focus_online_playlist_on_current(&self, data: &OnlinePlaylistViewData) {
        let original: Arc<[crate::plugin::abi::RemoteTrack]> = data.tracks.clone().into();
        let display =
            super::online_playlist::sorted_online_playlist_tracks(self, &data.route, &original);
        let index = self
            .current_online_source_for_route(&data.route)
            .and_then(|source| display.iter().position(|track| &track.source == source))
            .map(|index| index + ONLINE_PLAYLIST_FIRST_TRACK_ITEM)
            .filter(|index| *index < self.online_playlist_list.item_count());
        if let Some(index) = index {
            self.online_playlist_list.scroll_to_reveal_item(index);
        } else {
            self.online_playlist_list
                .scroll_to(gpui::ListOffset::default());
        }
    }

    pub(crate) fn toggle_queue_drawer(&mut self, cx: &mut Context<Self>) {
        let open = !self.queue_drawer_open;
        self.begin_queue_drawer_transition(open, cx);
    }

    fn base_page(&self) -> AppPage {
        if self.page == AppPage::Player {
            self.previous_page
        } else {
            self.page
        }
    }

    fn remember_navigation(&mut self) {
        let page = self.base_page();
        self.navigation_history.push(NavigationSnapshot {
            page,
            tab: self.library_tab,
            query: self.search.clone(),
            search_scope: self.search_scope.clone(),
            workspace: settings_page::workspace(),
            home_offset: self.home_scroll.offset(),
            playlist: (page == AppPage::OnlinePlaylist)
                .then(|| self.active_online_playlist.clone())
                .flatten(),
            playlist_request: self.online_playlist_request_generation,
        });
    }

    fn display_base_page(&mut self, page: AppPage, cx: &mut Context<Self>) {
        if self.base_page() == AppPage::Search && page != AppPage::Search {
            self.search_scope_dropdown_open = false;
            self.online_search_generation = self.online_search_generation.wrapping_add(1);
            self.online_search_loading = false;
        }
        if page != AppPage::Home {
            self.home_source_menu = false;
        }
        self.previous_page = page;
        self.page = page;
        if self.stage_open || self.stage_animating {
            self.close_stage(cx);
        }
        route::navigate_to(cx, page);
        cx.notify();
    }

    pub(super) fn toggle_home_sources(&mut self, cx: &mut Context<Self>) {
        self.home_source_menu = !self.home_source_menu;
        if self.home_source_menu {
            self.home_source_menu_epoch = self.home_source_menu_epoch.wrapping_add(1);
        }
        cx.notify();
    }

    pub(super) fn select_home_source(&mut self, filter: Option<(String, String)>, cx: &mut Context<Self>) {
        self.home_source_menu = false;
        if self.home_source_filter != filter {
            self.home_source_filter = filter;
            self.home_carousel_index = 0;
            self.home_carousel_motion = home::CarouselMotion::default();
            self.home_playlist_index = 0;
            self.home_playlist_motion = home::CarouselMotion::default();
            self.set_home_feature_hover(None);
            self.home_feature_motion = std::array::from_fn(|_| {
                theme::SampledMotion::new(theme::DURATION_FACE, theme::ease_out_cubic, false)
            });
            self.home_sources_revision = self.home_sources_revision.wrapping_add(1);
            self.home_scroll.set_offset(gpui::Point::default());
        }
        self.refresh_home_other_sources(cx);
        cx.notify();
    }

    fn sync_home_sources(&mut self, services: &[crate::plugin::accounts::PluginServiceSummary]) {
        let sources = home::platform_sources(services, self.online_route.as_ref());
        if self.home_sources != sources {
            self.home_sources = sources;
            if self.home_sources.len() < 2 {
                self.home_source_filter = None;
                self.home_source_menu = false;
            }
            let valid = self.home_sources.iter().map(|source| home::route_identity(&source.route)).collect::<HashSet<_>>();
            self.home_source_attempts.retain(|key| valid.contains(key));
            self.home_source_pending.retain(|key| valid.contains(key));
            self.home_source_catalogs.retain(|catalog| valid.contains(&home::route_identity(&catalog.route)));
            if self.home_source_filter.as_ref().is_some_and(|filter|
                !self.home_sources.iter().any(|source| &source.key() == filter))
            {
                self.home_source_filter = None;
            }
            self.home_sources_revision = self.home_sources_revision.wrapping_add(1);
        }
    }

    fn refresh_home_other_sources(&mut self, cx: &mut Context<Self>) {
        // Only one account per provider belongs in the discovery feed. Display the
        // exact cached scope and load secondary feeds without changing the playback route.
        let mut queue = Vec::new();
        for source in &self.home_sources {
            let route = &source.route;
            if self.online_route.as_ref().is_some_and(|primary| same_online_route(primary, route)) {
                continue;
            }
            let key = home::route_identity(route);
            if !self.home_source_attempts.insert(key.clone()) {
                continue;
            }
            let cached = self.online_cache.catalog_for(route);
            let refresh = DiscoveryRefresh::for_catalog(cached.as_ref(), false);
            if let Some(cached) = cached {
                self.home_source_catalogs.retain(|old| !same_online_route(&old.route, route));
                self.home_source_catalogs.push(cached);
            }
            if refresh.any() {
                self.home_source_pending.insert(key);
                queue.push((route.clone(), refresh));
            }
            self.home_sources_revision = self.home_sources_revision.wrapping_add(1);
        }
        if queue.is_empty() {
            return;
        }
        let task = Tokio::spawn_result(cx, async move {
            let mut results = Vec::with_capacity(queue.len());
            for (route, refresh) in queue {
                let patch = fetch_home_catalog(&route, refresh).await;
                results.push((route, patch));
            }
            Ok::<_, anyhow::Error>(results)
        });
        cx.spawn(async move |this, cx| {
            if let Ok(results) = task.await {
                let _ = this.update(cx, |app, cx| {
                    for (route, patch) in results {
                        if !app.home_source_pending.remove(&home::route_identity(&route))
                            || !app.home_sources.iter().any(|source| same_online_route(&source.route, &route))
                        {
                            continue;
                        }
                        if let Some((catalog, _)) = app.online_cache.update_catalog(&route, patch) {
                            app.home_source_catalogs.retain(|old| !same_online_route(&old.route, &route));
                            app.home_source_catalogs.push(catalog);
                        }
                    }
                    app.home_sources_revision = app.home_sources_revision.wrapping_add(1);
                    cx.notify();
                });
            }
        }).detach();
    }

    pub(crate) fn show_page(&mut self, page: AppPage, cx: &mut Context<Self>) {
        if page == AppPage::Player {
            self.open_stage(cx);
            return;
        }
        if self.base_page() != page {
            self.remember_navigation();
        }
        self.home_source_menu = false;
        self.display_base_page(page, cx);
        if page == AppPage::Home && self.online_authenticated {
            self.refresh_home_other_sources(cx);
        }
    }

    pub(crate) fn show_settings_workspace(
        &mut self,
        workspace: settings_page::SettingsWorkspace,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "android")]
        if workspace == settings_page::SettingsWorkspace::Authentication {
            self.open_mobile_auth(cx);
            return;
        }
        if self.base_page() != AppPage::Settings || settings_page::workspace() != workspace {
            self.remember_navigation();
        }
        settings_page::set_workspace(workspace);
        self.display_base_page(AppPage::Settings, cx);
    }

    fn navigate_back(&mut self, cx: &mut Context<Self>) {
        if self.stage_open {
            self.close_stage(cx);
            return;
        }
        let Some(previous) = self.navigation_history.pop() else {
            return;
        };
        self.library_tab = previous.tab;
        settings_page::set_workspace(previous.workspace);
        if previous.page == AppPage::Home {
            self.home_scroll.set_offset(previous.home_offset);
        }
        self.search = previous.query;
        self.search_scope = previous.search_scope;
        self.search_scope_dropdown_open = false;
        if let Some(input) = &self.search_input {
            input.update(cx, |input, cx| input.set_value(self.search.clone(), cx));
        }
        if previous.page == AppPage::OnlinePlaylist {
            // If the same request continued behind another page, retain its live result.
            if self.online_playlist_request_generation != previous.playlist_request {
                self.active_online_playlist = previous.playlist;
                if let Some(data) = self.active_online_playlist.as_mut() {
                    data.loading = false;
                }
                // Invalidate future writes for the playlist we're leaving.
                self.online_playlist_request_generation =
                    self.online_playlist_request_generation.wrapping_add(1);
            }
            self.online_playlist_list_identity = None;
            self.online_playlist_list.reset(0);
            self.online_playlist_scroll_grab = None;
            self.online_playlist_view_revision = self.online_playlist_view_revision.wrapping_add(1);
        }
        self.display_base_page(previous.page, cx);
        if previous.page == AppPage::Search {
            self.trigger_online_search(self.search.clone(), cx);
        }
        self.notify_library_surface(cx);
    }

    pub(crate) fn open_stage(&mut self, cx: &mut Context<Self>) {
        if self.queue_drawer_open {
            self.begin_queue_drawer_transition(false, cx);
        }
        if self.page != AppPage::Player {
            self.previous_page = self.page;
        }
        // A visible Stage render supersedes any delayed hidden prewarm.
        self.stage_prewarm_after = None;
        self.stage_prepared = true;
        self.begin_stage_transition(true, cx);
        self.stage_last_user_activity = std::time::Instant::now();
        self.stage_last_mouse_pos = None;
        self.stage_suppress_wake_until = None;
        self.page = AppPage::Player;
        route::navigate_to(cx, AppPage::Player);
        cx.notify();
    }

    pub(crate) fn close_stage(&mut self, cx: &mut Context<Self>) {
        self.begin_queue_drawer_transition(false, cx);
        // Closing the stage during a pressed scrub cancels its preview rather
        // than leaving seeking=true across the next stage/session.
        if self.seeking {
            self.seeking = false;
            app_ui_events::emit_music(
                cx,
                app_ui_events::AppUiEvent::ProgressChanged {
                    position_ms: self.snapshot.position_ms,
                    ratio: None,
                },
            );
        }
        self.begin_stage_transition(false, cx);
        crate::audio::visualizer::set_enabled(false);
        crate::audio::visualizer::set_fluid_enabled(false);
        crate::audio::visualizer::set_mechanical_enabled(false);
        self.stage_last_mouse_pos = None;
        self.stage_suppress_wake_until = None;
        cx.notify();
    }

    fn update_stage_settings(&mut self, cx: &mut Context<Self>) {
        self.save_config();
        self.refresh_stage_visual_config(cx);
        self.stage_last_user_activity = std::time::Instant::now();
        cx.notify();
    }

    pub(crate) fn adjust_stage_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.stage.lyrics.font_size =
            (self.config.stage.lyrics.font_size + delta).clamp(20.0, 44.0);
        self.update_stage_settings(cx);
    }

    pub(crate) fn toggle_stage_translation(&mut self, cx: &mut Context<Self>) {
        self.config.stage.lyrics.show_translation = !self.config.stage.lyrics.show_translation;
        // Update the lyric entity now; let the parent render refresh its capsule
        // after this child's input dispatch has unwound.
        stage_lyrics::sync_if_created(self, cx);
        self.stage_last_user_activity = std::time::Instant::now();
        self.save_config();
        cx.notify();
    }

    pub(crate) fn set_stage_alignment(
        &mut self,
        alignment: crate::settings::StageLyricAlignment,
        cx: &mut Context<Self>,
    ) {
        self.config.stage.lyrics.alignment = alignment;
        self.update_stage_settings(cx);
    }

    pub(crate) fn set_stage_motion(
        &mut self,
        motion: crate::settings::StageLyricMotion,
        cx: &mut Context<Self>,
    ) {
        self.config.stage.lyrics.motion = motion;
        self.update_stage_settings(cx);
    }

    pub(crate) fn toggle_stage_lyric_effect(
        &mut self,
        effect: crate::settings::StageLyricEffect,
        cx: &mut Context<Self>,
    ) {
        self.config.stage.lyrics.effects.toggle(effect);
        stage_lyrics::sync_if_created(self, cx);
        self.stage_last_user_activity = std::time::Instant::now();
        self.save_config();
        cx.notify();
    }

    pub(crate) fn toggle_floating_transport(&mut self, cx: &mut Context<Self>) {
        self.config.player_chrome.floating_transport =
            !self.config.player_chrome.floating_transport;
        self.refresh_player_materials(cx);
    }

    pub(crate) fn toggle_player_liquid_glass(&mut self, cx: &mut Context<Self>) {
        self.config.player_chrome.liquid_glass = !self.config.player_chrome.liquid_glass;
        self.refresh_player_materials(cx);
    }

    pub(crate) fn update_floating_corner(
        &mut self,
        ratio: f32,
        commit: bool,
        cx: &mut Context<Self>,
    ) {
        let radius = crate::settings::PlayerChromeSettings::floating_radius_from_slider(ratio);
        if self.config.player_chrome.floating_corner_radius != radius {
            self.config.player_chrome.floating_corner_radius = radius;
            // The mini player render key already includes these settings; no stage invalidation.
            cx.notify();
        }
        if commit {
            self.save_config();
        }
    }

    pub(crate) fn adjust_floating_width(&mut self, delta: i8, cx: &mut Context<Self>) {
        let old = self.config.player_chrome.floating_width_percent();
        let new = old.saturating_add_signed(delta).clamp(60, 100);
        if old != new {
            self.config.player_chrome.floating_width_percent = new;
            self.refresh_player_materials(cx);
        }
    }

    pub(crate) fn adjust_player_glass_blur(
        &mut self,
        liquid: bool,
        delta: i8,
        cx: &mut Context<Self>,
    ) {
        let chrome = &mut self.config.player_chrome;
        let old = chrome.blur(liquid);
        let new = old
            .saturating_add_signed(delta)
            .min(crate::settings::PlayerChromeSettings::MAX_BLUR);
        if new == old {
            return;
        }
        if liquid {
            chrome.liquid_blur = new;
        } else {
            chrome.frosted_blur = new;
        }
        self.refresh_player_materials(cx);
    }

    pub(crate) fn refresh_player_materials(&mut self, cx: &mut Context<Self>) {
        self.save_config();
        cx.notify();
    }

    pub(crate) fn set_stage_cover_breath(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.config.stage.cover_breath = enabled;
        self.update_stage_settings(cx);
    }

    pub(crate) fn set_stage_bottom_spectrum(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.config.stage.bottom_spectrum = enabled;
        self.update_stage_settings(cx);
    }

    pub(crate) fn set_stage_color(
        &mut self,
        target: super::stage_settings_panel::StageColorTarget,
        color: Option<[u8; 3]>,
        cx: &mut Context<Self>,
    ) {
        match target {
            super::stage_settings_panel::StageColorTarget::Fluid => {
                self.config.stage.fluid_color = color;
            }
            super::stage_settings_panel::StageColorTarget::Breath => {
                self.config.stage.cover_breath_color = color;
            }
            super::stage_settings_panel::StageColorTarget::Spectrum => {
                self.config.stage.spectrum_color = color;
            }
            super::stage_settings_panel::StageColorTarget::Glow => {
                self.config.stage.bottom_glow_color = color;
            }
        }
        self.update_stage_settings(cx);
    }

    pub(crate) fn adjust_stage_effect_strength(
        &mut self,
        effect: crate::settings::StageEffect,
        delta: f32,
        cx: &mut Context<Self>,
    ) {
        let stage = &mut self.config.stage;
        let previous = stage.effect_strength(effect);
        let next = crate::settings::normalize_stage_effect_strength(
            ((previous + delta) * 100.0).round() / 100.0,
        );
        if next != previous {
            stage.set_effect_strength(effect, next);
            self.update_stage_settings(cx);
        }
    }

    pub(crate) fn adjust_stage_spectrum_height(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.stage.spectrum_height =
            (self.config.stage.spectrum_height + delta).clamp(48.0, 220.0);
        self.update_stage_settings(cx);
    }

    pub(crate) fn set_stage_settings_tab(
        &mut self,
        tab: super::stage_settings_panel::StageSettingsTab,
        cx: &mut Context<Self>,
    ) {
        if self.stage_settings_tab != tab {
            self.stage_settings_tab = tab;
            cx.notify();
        }
    }

    pub(crate) fn set_stage_spectrum_style(
        &mut self,
        style: crate::settings::SpectrumStyle,
        cx: &mut Context<Self>,
    ) {
        self.config.stage.spectrum_style = style;
        self.update_stage_settings(cx);
    }

    pub(crate) fn set_stage_spectrum_alignment(
        &mut self,
        alignment: crate::settings::SpectrumAlignment,
        cx: &mut Context<Self>,
    ) {
        self.config.stage.spectrum_alignment = alignment;
        self.update_stage_settings(cx);
    }

    pub(crate) fn adjust_stage_spectrum_bar_width(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.stage.spectrum_bar_width =
            (self.config.stage.spectrum_bar_width + delta).clamp(2.0, 64.0);
        self.update_stage_settings(cx);
    }

    pub(crate) fn adjust_stage_spectrum_bands(&mut self, delta: i32, cx: &mut Context<Self>) {
        let bands = i64::from(self.config.stage.spectrum_bands) + i64::from(delta);
        self.config.stage.spectrum_bands = bands.clamp(16, 64) as u32;
        self.update_stage_settings(cx);
    }

    pub(crate) fn set_stage_bottom_glow(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.config.stage.bottom_glow = enabled;
        self.update_stage_settings(cx);
    }

    pub(crate) fn adjust_stage_glow_height(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.stage.glow_height = (self.config.stage.glow_height + delta).clamp(72.0, 220.0);
        self.update_stage_settings(cx);
    }

    pub(crate) fn adjust_stage_brightness(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.stage.background_brightness =
            (self.config.stage.background_brightness + delta).clamp(0.4, 1.0);
        self.update_stage_settings(cx);
    }

    #[allow(dead_code)]
    pub(crate) fn toggle_stage(&mut self, cx: &mut Context<Self>) {
        if self.stage_open {
            self.close_stage(cx);
        } else {
            self.open_stage(cx);
        }
    }

    fn sync_stage_chrome_motion(&mut self) {
        let visible = stage_chrome::target_visible(self);
        stage_chrome::retarget_motion(
            &mut self.stage_chrome_motion,
            &mut self.stage_chrome_epoch,
            visible,
        );
    }

    fn sync_stage_chrome_surfaces(&mut self, cx: &mut Context<Self>) {
        self.sync_stage_chrome_motion();
        if self.stage_prepared || self.stage_open || self.stage_animating {
            player_stage::sync_chrome_if_created(self, cx);
            let _ = stage_controls::view(self, cx);
            let _ = stage_controls::titlebar_view(self, cx);
        }
    }

    pub(crate) fn wake_stage_controls(&mut self, _cx: &mut Context<Self>) {
        // Scroll and passive pointer activity must never reveal an already
        // hidden immersive UI; only the dedicated click-to-wake layer does.
        if stage_chrome::pointer_motion_may_refresh_activity(self) {
            self.stage_last_user_activity = std::time::Instant::now();
        }
    }

    /// The hidden stage has one full-surface transparent hit target. Its first
    /// click only reveals chrome and never seeks/plays through to descendants.
    /// Notify the shell instead of synchronously updating child entities from
    /// within an input handler (avoids GPUI prepaint/update reentrancy).
    fn reveal_stage_controls_from_click(&mut self, cx: &mut Context<Self>) {
        if self.active_modal.is_some()
            || !self.stage_open
            || !stage_chrome::needs_wake_surface(self)
        {
            return;
        }
        self.stage_suppress_wake_until = None;
        self.stage_controls_hovered = false;
        self.stage_last_user_activity = std::time::Instant::now();
        cx.notify();
    }

    pub(crate) fn wake_stage_controls_immediately(&mut self, cx: &mut Context<Self>) {
        let needs_sync = stage_chrome::needs_wake_surface(self);
        self.stage_suppress_wake_until = None;
        self.stage_last_user_activity = std::time::Instant::now();
        if needs_sync {
            self.sync_stage_chrome_surfaces(cx);
        }
    }

    pub(crate) fn hide_stage_controls_immediately(
        &mut self,
        pointer_pos: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let needs_notify = stage_chrome::target_visible(self);
        let now = std::time::Instant::now();
        self.stage_last_user_activity = now
            .checked_sub(stage_chrome::IDLE_TIMEOUT + Duration::from_secs(1))
            .unwrap_or(now);
        self.stage_controls_hovered = false;
        self.stage_last_mouse_pos = Some(pointer_pos);
        self.stage_suppress_wake_until = Some(now);
        if needs_notify {
            // This event is emitted by StageTitlebarView itself. Synchronously
            // calling sync_stage_chrome_surfaces would update the same titlebar
            // and its sibling entity from inside their own mouse dispatch,
            // repeatedly descending into the retained Stage tree on the UI
            // thread (observed as STATUS_STACK_OVERFLOW on quick-hide).
            // Invalidate only the app shell here; its next render synchronizes
            // the cached Stage children after event dispatch has completed.
            cx.notify();
        }
    }

    pub(crate) fn handle_stage_mouse_move(
        &mut self,
        pos: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.active_modal.is_some() {
            self.stage_last_mouse_pos = Some(pos);
            return;
        }
        // Retain the pointer position even when hidden, but NEVER clear manual
        // suppression or reset the 20-second idle deadline from mouse motion.
        // Otherwise drifting the pointer over lyrics reopens the controls.
        if !stage_chrome::pointer_motion_may_refresh_activity(self) {
            self.stage_last_mouse_pos = Some(pos);
            return;
        }
        let moved = self.stage_last_mouse_pos.is_none_or(|last| {
            let dx = f32::from(pos.x - last.x).abs();
            let dy = f32::from(pos.y - last.y).abs();
            dx >= 2.0 || dy >= 2.0
        });
        if moved {
            self.stage_last_mouse_pos = Some(pos);
            self.wake_stage_controls(cx);
        }
    }

    pub(crate) fn show_library_tab(&mut self, tab: LibraryTab, cx: &mut Context<Self>) {
        if self.base_page() != AppPage::Library || self.library_tab != tab {
            self.remember_navigation();
        }
        self.library_tab = tab;
        self.display_base_page(AppPage::Library, cx);
    }

    pub(crate) fn ensure_queue(&mut self) {
        if self.config.queue.is_empty() && !self.library_track_ids.is_empty() {
            // The projection is prepared when the library is loaded/refreshed. Playback controls
            // only clone the Arc, so a click never walks the full library.
            let queue = self.library_track_ids.clone();
            self.config.queue = queue.clone();
            self.bump_ui_content_revision();
            self.send(PlayerCommand::SetQueue(queue));
            self.queue_matches_tracks = true;
            self.save_config();
        }
    }

    pub(crate) fn set_artwork_parts(
        &mut self,
        track_id: TrackId,
        png: Vec<u8>,
        palette: Option<crate::artwork::ArtworkPalette>,
    ) {
        self.artworks.insert(track_id, png.into());
        if let Some(palette) = palette {
            self.artwork_palettes.insert(track_id, palette);
        }
        // 记录「已处理」并按 FIFO 驱逐超限条目：被驱逐的封面不会让整库喂入
        // 重启（artwork_ready 已覆盖），需要时经磁盘缓存按需补载。
        self.artwork_ready.insert(track_id);
        if !self.artwork_order.contains(&track_id) {
            self.artwork_order.push_back(track_id);
        }
        let current_id = self.snapshot.current_track.as_ref().map(|track| track.id);
        evict_artwork_maps(
            &mut self.artwork_order,
            &mut self.artworks,
            MAX_ARTWORK_MEMORY_ENTRIES,
            current_id,
        );
        self.bump_ui_content_revision();
    }

    /// 渲染路径的封面读取：命中返回字节；未命中时记录补载需求（不改自身
    /// 状态），由 `drain_artwork_wanted` 在下一轮渲染收口。永不阻塞渲染线程。
    pub(crate) fn artwork_display_bytes(&self, track_id: TrackId) -> Option<Arc<[u8]>> {
        if let Some(bytes) = self.artworks.get(&track_id) {
            return Some(bytes.clone());
        }
        if !self.artwork_missing.contains(&track_id) && !self.artwork_loading.contains(&track_id) {
            record_artwork_wanted(track_id);
        }
        None
    }

    fn cache_online_playlist_view(&self, key: String, data: &OnlinePlaylistViewData) {
        self.online_cache.cache_playlist_view(
            key,
            crate::online_cache::CachedPlaylistView {
                title: data.title.clone(),
                subtitle: data.subtitle.clone(),
                cover_url: data.cover_url.clone(),
                tracks: data.tracks.clone(),
                route: data.route.clone(),
            },
        );
    }

    pub(crate) fn cache_lyrics(&mut self, track_id: TrackId, lyrics: LyricsDocument) {
        self.lyrics.insert(track_id, lyrics);
        self.lyrics_order.retain(|id| *id != track_id);
        self.lyrics_order.push_back(track_id);
        let current_id = self.snapshot.current_track.as_ref().map(|track| track.id);
        while self.lyrics_order.len() > MAX_LYRICS_MEMORY_ENTRIES {
            let Some(candidate) = self.lyrics_order.pop_front() else {
                break;
            };
            if Some(candidate) == current_id && !self.lyrics_order.is_empty() {
                self.lyrics_order.push_back(candidate);
                continue;
            }
            self.lyrics.remove(&candidate);
        }
    }

    pub(crate) fn sync_lyrics_surfaces(&mut self, track_id: TrackId, cx: &mut Context<Self>) {
        let is_current = self
            .snapshot
            .current_track
            .as_ref()
            .is_some_and(|track| track.id == track_id);
        if !is_current {
            return;
        }

        stage_lyrics::sync_if_created(self, cx);
        if self.config.desktop_lyrics.visible {
            self.refresh_desktop_lyrics_content(cx);
        }
    }

    fn cancel_online_play_request(&mut self) {
        self.online_play_request_generation = self.online_play_request_generation.wrapping_add(1);
        self.online_track_buffering = None;
        // gpui_tokio::Tokio::spawn_result is cancellation-safe: dropping the owning GPUI task
        // cancels the Tokio request as well, so superseded stream materializations do not keep
        // consuming bandwidth in the background.
        self.online_play_task.take();
    }

    fn cancel_online_preload_tasks(&mut self) {
        self.online_preload_generation = self.online_preload_generation.wrapping_add(1);
        self.online_audio_preload_task.take();
        self.online_asset_preload_task.take();
    }

    fn online_playlist_lookahead(
        &self,
        max_items: usize,
    ) -> Option<(
        crate::plugin::abi::PluginRoute,
        Vec<crate::plugin::abi::RemoteTrack>,
    )> {
        let queue = self.online_playlist_queue.as_ref()?;
        if queue.tracks.len() <= 1 || self.config.repeat == RepeatMode::One {
            return None;
        }

        let mut tracks = Vec::with_capacity(max_items.min(queue.tracks.len().saturating_sub(1)));
        for step in 1..=max_items {
            let raw_index = queue.current_index.saturating_add(step);
            let index = if raw_index < queue.tracks.len() {
                raw_index
            } else if self.config.repeat == RepeatMode::All {
                raw_index % queue.tracks.len()
            } else {
                break;
            };
            if index == queue.current_index {
                break;
            }
            tracks.push(queue.tracks[index].clone());
        }
        // At the end of a Repeat Off playlist there is no next track;
        // Previous must still be warmed for a quick backward navigation.
        if tracks.is_empty() && queue.current_index > 0 {
            tracks.push(queue.tracks[queue.current_index - 1].clone());
        }
        (!tracks.is_empty()).then(|| (queue.route.clone(), tracks))
    }

    fn schedule_online_playlist_prefetch(&mut self, cx: &mut Context<Self>) {
        // Cancelling UI scheduling does not cancel completed/in-flight Host
        // materializations, so fast switching does not discard downloaded audio.
        self.cancel_online_preload_tasks();

        let Some((route, mut candidates)) = self.online_playlist_lookahead(ONLINE_ASSET_LOOKAHEAD)
        else {
            return;
        };
        // Priority: next, previous, then next-next. Include wraparound
        // previous under Repeat All, matching the transport implementation.
        if let Some(queue) = self.online_playlist_queue.as_ref()
            && queue.tracks.len() > 1
        {
            let previous_index = if queue.current_index > 0 {
                Some(queue.current_index - 1)
            } else if self.config.repeat == RepeatMode::All {
                Some(queue.tracks.len() - 1)
            } else {
                None
            };
            if let Some(index) = previous_index {
                let previous = queue.tracks[index].clone();
                if !candidates.iter().any(|item| item.source == previous.source) {
                    candidates.insert(candidates.len().min(1), previous);
                }
            }
        }
        let generation = self.online_preload_generation;
        let quality = self.online_quality_for_route(&route).map(str::to_owned);

        // Artwork is tiny after image_cache normalization and already deduplicated by URL. Warm at
        // most two covers so the next rows/stage never wait for network.
        for remote in &candidates {
            if let Some(url) = remote.cover_url.as_deref() {
                crate::ui::image_cache::fetch_detached(url);
            }
        }

        // Lyrics are also bounded to the next two tracks. Run them concurrently, persist only the
        // canonical Host document, and never allocate future TrackIds merely to cache lyrics.
        let asset_route = route.clone();
        let asset_candidates = candidates.clone();
        let playback_cache = self.playback_cache.clone();
        let asset_task = Tokio::spawn_result(cx, async move {
            let mut joins = tokio::task::JoinSet::new();

            for remote in asset_candidates {
                let route = asset_route.clone();
                let cache = playback_cache.clone();
                joins.spawn(async move {
                    let _ =
                        load_online_lyrics_cached_or_remote(cache, route, remote.source).await?;
                    Ok::<(), anyhow::Error>(())
                });
            }

            while let Some(result) = joins.join_next().await {
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        tracing::debug!(error = %error, "在线歌词预加载失败");
                    }
                    Err(error) => {
                        tracing::debug!(error = %error, "在线歌词预加载任务异常退出");
                    }
                }
            }
            Ok(())
        });
        self.online_asset_preload_task = Some(cx.spawn(async move |_this, _cx| {
            let _ = asset_task.await;
        }));

        // Detached prefetch workers remain available across transport changes,
        // while this lightweight scheduling task is safe to cancel.
        let audio_cache = Arc::clone(&self.online_audio_cache);
        self.online_audio_preload_task = Some(cx.spawn(async move |this, cx| {
            Timer::after(ONLINE_AUDIO_PRELOAD_DELAY).await;
            let should_start = this
                .update(cx, |app, _| {
                    app.online_preload_generation == generation
                        && matches!(
                            app.snapshot.state,
                            PlaybackState::Loading | PlaybackState::Playing
                        )
                })
                .unwrap_or(false);
            if !should_start {
                return;
            }
            for remote in candidates {
                audio_cache.prefetch(route.clone(), remote, quality.clone());
            }
        }));
    }

    pub(crate) fn toggle_play(&mut self, cx: &mut Context<Self>) {
        // Pause/resume is an O(1) UI command path. A transport click also supersedes any unresolved
        // online switch immediately instead of waiting for its network/materialization task.
        let cancelled_pending_online = self.online_track_buffering.is_some();
        let cancelled_source = self.online_playlist_queue.as_ref().and_then(|queue| {
            let buffering = self.online_track_buffering.as_deref()?;
            queue
                .tracks
                .get(queue.current_index)
                .filter(|track| track.source.source_id == buffering)
                .map(|track| (queue.route.clone(), track.source.clone()))
        });
        if cancelled_pending_online {
            self.cancel_online_play_request();
            if let Some((route, source)) = cancelled_source {
                self.restore_online_playlist_after_failed_play(&route, &source);
            }
            if self.snapshot.current_track.is_none() {
                self.cancel_online_preload_tasks();
                self.snapshot.state = PlaybackState::Stopped;
                app_ui_events::emit_music(
                    cx,
                    app_ui_events::AppUiEvent::PlaybackStateChanged(PlaybackState::Stopped),
                );
                self.notify_current_content_surface(cx);
                return;
            }
        }
        if self.snapshot.current_track.is_none() {
            self.ensure_queue();
            if let Some(first_id) = self
                .config
                .queue
                .first()
                .copied()
                .or_else(|| self.library_track_ids.first().copied())
            {
                self.play_track(first_id, cx);
                return;
            }
        }

        let previous_state = self.snapshot.state;
        let (next_state, command) = match previous_state {
            PlaybackState::Playing | PlaybackState::Loading | PlaybackState::Buffering => {
                (PlaybackState::Paused, PlayerCommand::Pause)
            }
            PlaybackState::Paused | PlaybackState::Stopped | PlaybackState::Error => {
                (PlaybackState::Playing, PlayerCommand::Play)
            }
        };

        // React on the foreground turn. AudioEngine mirrors the intent through its atomic
        // optimistic state; the existing audible startup/delay path remains unchanged.
        self.snapshot.state = next_state;
        app_ui_events::emit_music(
            cx,
            app_ui_events::AppUiEvent::PlaybackStateChanged(next_state),
        );
        if matches!(
            previous_state,
            PlaybackState::Playing | PlaybackState::Loading | PlaybackState::Buffering
        ) {
            self.cancel_online_preload_tasks();
        }

        // The optimistic state was broadcast to retained GPUI entities above. This marker only
        // recognizes the worker ACK; it no longer asks every transport surface to resync manually.
        self.transport_root_notify_pending = true;

        if self.send(command) {
            self.save_config();
            if next_state == PlaybackState::Playing {
                self.schedule_online_playlist_prefetch(cx);
            }
        } else {
            self.transport_root_notify_pending = false;
            self.snapshot.state = previous_state;
            app_ui_events::emit_music(
                cx,
                app_ui_events::AppUiEvent::PlaybackStateChanged(previous_state),
            );
            self.status = crate::i18n::text("ui-audio-output-unavailable-check-your-default-98d5f2","音频输出不可用，请检查默认音频设备").into();
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) {
        self.pending_track_ack_id = None;
        self.cancel_online_play_request();
        self.cancel_online_preload_tasks();
        self.snapshot.state = PlaybackState::Stopped;
        self.snapshot.position_ms = 0;
        self.position_ms = 0;
        self.set_persistent_position(0);
        app_ui_events::emit_music(
            cx,
            app_ui_events::AppUiEvent::PlaybackStateChanged(PlaybackState::Stopped),
        );
        app_ui_events::emit_music(
            cx,
            app_ui_events::AppUiEvent::ProgressChanged {
                position_ms: 0,
                ratio: None,
            },
        );

        if self.send(PlayerCommand::Stop) {
            self.save_config();
        } else {
            self.status = crate::i18n::text("ui-audio-output-unavailable-check-your-default-98d5f2","音频输出不可用，请检查默认音频设备").into();
            self.notify_current_content_surface(cx);
        }
    }

    fn reset_progress_for_track_switch(&mut self) {
        if self.drag_target == Some(DragTarget::Progress) {
            self.drag_target = None;
            self.drag_progress_ratio = None;
        }
        // StageProgressView owns its own pointer gesture, so drag_target is None
        // while the fullscreen progress rail is pressed. Cancel both lifecycles.
        self.seeking = false;
        self.snapshot.position_ms = 0;
        self.position_ms = 0;
        self.set_persistent_position(0);
    }

    pub(crate) fn record_recent_play(&mut self, track: &Track) {
        let track_id = track.id;
        let title_lower = track.title.trim().to_lowercase();
        let artist_lower = track.artist.trim().to_lowercase();
        let tracks = &self.tracks;
        let track_index_by_id = &self.track_index_by_id;
        let online_track_cache = &self.online_track_cache;
        self.recent_plays.retain(|id| {
            if *id == track_id {
                return false;
            }
            let local = track_index_by_id
                .get(id)
                .and_then(|index| tracks.get(*index));
            if let Some(t) = local.or_else(|| online_track_cache.get(id))
                && !title_lower.is_empty()
                && t.title.trim().to_lowercase() == title_lower
                && t.artist.trim().to_lowercase() == artist_lower
            {
                return false;
            }
            true
        });
        self.recent_plays.insert(0, track_id);
        self.recent_plays.truncate(100);
        self.online_cache.record_local(track);
    }

    pub(crate) fn handle_track_ended(&mut self, cx: &mut Context<Self>) {
        if let Some(queue) = &mut self.online_playlist_queue {
            if !queue.tracks.is_empty() {
                let next_idx = match self.config.repeat {
                    RepeatMode::One => Some(queue.current_index),
                    RepeatMode::All => Some((queue.current_index + 1) % queue.tracks.len()),
                    RepeatMode::Off => {
                        if queue.current_index + 1 < queue.tracks.len() {
                            Some(queue.current_index + 1)
                        } else {
                            None
                        }
                    }
                };
                if let Some(idx) = next_idx {
                    queue.current_index = idx;
                    let track = queue.tracks[idx].clone();
                    let route = queue.route.clone();
                    self.play_online_remote_track(route, track, cx);
                    return;
                }
            }
        }

        // Non-crossfade natural end is already advanced inside the engine. If
        // the live snapshot names the same next track, only align UI state;
        // sending PlayTrack here would flush the incoming ring and discard the
        // tail that the engine deliberately preserved.
        if let Some(engine) = self.engine.as_ref()
            && let Some(target_id) = natural_end_local_target(
                &self.config.queue,
                self.config.current_track,
                self.config.repeat,
                self.config.shuffle,
            )
        {
            let live = engine.snapshot();
            if live
                .current_track
                .as_ref()
                .is_some_and(|track| track.id == target_id)
                && matches!(
                    live.state,
                    PlaybackState::Loading
                        | PlaybackState::Playing
                        | PlaybackState::Paused
                        | PlaybackState::Buffering
                )
            {
                engine.sync_snapshot(&mut self.snapshot);
                self.config.current_track = Some(target_id);
                self.position_ms = self.snapshot.position_ms;
                self.pending_track_ack_id = None;
                if let Some(track) = self.snapshot.current_track.clone() {
                    self.record_recent_play(&track);
                }
                self.bump_ui_content_revision();
                self.notify_current_content_surface(cx);
                return;
            }
        }

        if !self.can_next() {
            self.stop(cx);
            return;
        }
        self.next(cx);
    }

    /// Crossfade completion is engine-owned: the next decoder is already
    /// audible at the handoff position. Align UI-owned queue indices, but never
    /// send another PlayTrack (that restarted the incoming track at 0.0). The
    /// facade sends a SnapshotChanged immediately after this event, which
    /// applies the new track and audible position.
    pub(crate) fn handle_track_transitioned(&mut self, track_id: TrackId, cx: &mut Context<Self>) {
        // The UI auto-next path normally records the incoming track. Crossfade
        // skips that path, so keep recents and render keys coherent here.
        if let Some(track) = self
            .track_index_by_id
            .get(&track_id)
            .and_then(|index| self.tracks.get(*index))
            .cloned()
            .or_else(|| self.online_track_cache.get(&track_id).cloned())
        {
            self.record_recent_play(&track);
            self.bump_ui_content_revision();
        }
        let transitioned_source = self
            .online_playback_meta
            .get(&track_id)
            .map(|(route, source, _)| (route.clone(), source.clone()));
        let mut advanced_index = None;
        if let Some((route, source)) = transitioned_source
            && let Some(queue) = self.online_playlist_queue.as_mut()
            && let Some(index) = online_queue_index_for_source(queue, &route, &source)
            && queue.current_index != index
        {
            queue.current_index = index;
            advanced_index = Some(index);
        }
        if let Some(index) = advanced_index {
            self.config.online_playlist_queue = self.online_playlist_queue.as_ref().map(|queue| {
                crate::settings::SavedOnlinePlaylistQueue {
                    route: queue.route.clone(),
                    playlist_title: queue.playlist_title.clone(),
                    tracks: queue.tracks.clone(),
                    current_index: queue.current_index,
                }
            });
            self.save_config();
            if self.queue_drawer_open {
                self.queue_drawer_online_scroll
                    .scroll_to_item_strict(index, gpui::ScrollStrategy::Center);
            }
            self.schedule_online_playlist_prefetch(cx);
        }
    }

    fn active_queue_position(&self) -> (Option<usize>, usize) {
        if let Some(queue) = self.online_playlist_queue.as_ref()
            && !queue.tracks.is_empty()
        {
            let current = (queue.current_index < queue.tracks.len()).then_some(queue.current_index);
            return (current, queue.tracks.len());
        }
        let queue = &self.config.queue;
        let current = self
            .config
            .current_track
            .and_then(|track| queue.iter().position(|id| *id == track));
        (current, queue.len())
    }

    pub(crate) fn can_next(&self) -> bool {
        let (current, len) = self.active_queue_position();
        next_queue_index(current, len, self.config.repeat).is_some()
    }

    pub(crate) fn can_previous(&self) -> bool {
        let (current, len) = self.active_queue_position();
        previous_queue_index(current, len, self.config.repeat).is_some()
            || (self.snapshot.position_ms >= 3_000 && current.is_some())
    }

    pub(crate) fn next(&mut self, cx: &mut Context<Self>) {
        if self
            .online_playlist_queue
            .as_ref()
            .is_some_and(|queue| !queue.tracks.is_empty())
        {
            let next = {
                let queue = self
                    .online_playlist_queue
                    .as_mut()
                    .expect("online playlist queue checked above");
                let next_idx = next_queue_index(
                    Some(queue.current_index),
                    queue.tracks.len(),
                    self.config.repeat,
                );
                next_idx.map(|next_idx| {
                    queue.current_index = next_idx;
                    (queue.route.clone(), queue.tracks[next_idx].clone())
                })
            };

            if let Some((route, next_track)) = next {
                self.play_online_remote_track(route, next_track, cx);
            }
            // End of queue with repeat off: the user's Next command is a
            // no-op (the button is disabled), not an implicit stop.
            return;
        }

        self.ensure_queue();
        let queue = self.config.queue.clone();
        if queue.is_empty() {
            return;
        }

        let curr_idx = self
            .config
            .current_track
            .and_then(|curr| queue.iter().position(|id| *id == curr));

        let next_idx = next_queue_index(curr_idx, queue.len(), self.config.repeat);

        let Some(target_idx) = next_idx else {
            return;
        };

        let target_id = queue[target_idx];
        if target_id < 0 {
            if let Some((route, remote)) = self.online_remote_tracks.get(&target_id).cloned() {
                self.play_online_remote_track(route, remote, cx);
                return;
            } else if let Some(track) = self.online_track_cache.get(&target_id).cloned() {
                self.play_prepared_remote_track(track, cx);
                return;
            }
        }

        self.play_track(target_id, cx);
    }

    pub(crate) fn previous(&mut self, cx: &mut Context<Self>) {
        if let Some(queue) = &mut self.online_playlist_queue {
            if !queue.tracks.is_empty() {
                let prev_idx = previous_queue_index(
                    Some(queue.current_index),
                    queue.tracks.len(),
                    self.config.repeat,
                );
                let Some(prev_idx) = prev_idx else {
                    // No earlier queue entry: the first-track behaviour is a
                    // restart only after the usual 3-second threshold.
                    if self.snapshot.position_ms >= 3_000 {
                        self.seek_to_ms(0, cx);
                    }
                    return;
                };
                queue.current_index = prev_idx;
                let prev_track = queue.tracks[prev_idx].clone();
                let route = queue.route.clone();
                self.play_online_remote_track(route, prev_track, cx);
                return;
            }
        }

        self.ensure_queue();
        let queue = self.config.queue.clone();
        if queue.is_empty() {
            if self.snapshot.position_ms >= 3_000 && self.snapshot.current_track.is_some() {
                self.seek_to_ms(0, cx);
            }
            return;
        }

        let curr_idx = self
            .config
            .current_track
            .and_then(|curr| queue.iter().position(|id| *id == curr));

        let prev_idx = previous_queue_index(curr_idx, queue.len(), self.config.repeat);

        let Some(target_idx) = prev_idx else {
            if self.snapshot.position_ms >= 3_000 {
                self.seek_to_ms(0, cx);
            }
            return;
        };

        let target_id = queue[target_idx];
        if target_id < 0 {
            if let Some((route, remote)) = self.online_remote_tracks.get(&target_id).cloned() {
                self.play_online_remote_track(route, remote, cx);
                return;
            } else if let Some(track) = self.online_track_cache.get(&target_id).cloned() {
                self.play_prepared_remote_track(track, cx);
                return;
            }
        }

        self.play_track(target_id, cx);
    }

    pub(crate) fn play_track(&mut self, track_id: TrackId, cx: &mut Context<Self>) {
        self.cancel_online_play_request();
        self.cancel_online_preload_tasks();
        self.online_playlist_queue = None;
        self.config.online_playlist_queue = None;
        let Some(engine) = self.engine.clone() else {
            self.status = crate::i18n::text("ui-audio-output-unavailable-check-your-default-98d5f2","音频输出不可用，请检查默认音频设备").into();
            cx.notify();
            return;
        };

        if track_id < 0 {
            if let Some((route, remote)) = self.online_remote_tracks.get(&track_id).cloned() {
                self.play_online_remote_track(route, remote, cx);
                return;
            }
            if let Some(track) = self.online_track_cache.get(&track_id).cloned() {
                self.play_prepared_remote_track(track, cx);
                return;
            }
        }

        if !self.queue_matches_tracks {
            let queue = self.library_track_ids.clone();
            if !engine.try_send(PlayerCommand::SetQueue(queue.clone())) {
                self.status = crate::i18n::text("ui-the-audio-engine-is-busy-try-again-shortly-da5b26","音频命令队列繁忙，请稍后重试").into();
                cx.notify();
                return;
            }
            self.config.queue = queue;
            self.bump_ui_content_revision();
            self.queue_matches_tracks = true;
        }

        if engine.try_send(PlayerCommand::PlayTrack(track_id)) {
            self.pending_track_ack_id = Some(track_id);
            self.reset_progress_for_track_switch();
            self.config.current_track = Some(track_id);
            if let Some(track) = self
                .track_index_by_id
                .get(&track_id)
                .and_then(|index| self.tracks.get(*index))
                .cloned()
            {
                // Present selected metadata immediately. Decoder/startup timing is deliberately
                // untouched; only the UI no longer waits for a structural engine snapshot.
                self.snapshot.current_track = Some(track.clone());
                self.snapshot.duration_ms = track.duration_ms;
                self.snapshot.state = PlaybackState::Loading;
                app_ui_events::emit_music(
                    cx,
                    app_ui_events::AppUiEvent::PlaybackStateChanged(PlaybackState::Loading),
                );
                self.record_recent_play(&track);
                if self.queue_drawer_open {
                    if let Some(index) = self.config.queue.iter().position(|id| *id == track_id) {
                        self.queue_drawer_local_scroll
                            .scroll_to_item_strict(index, gpui::ScrollStrategy::Center);
                    }
                }
            } else {
                self.recent_plays.retain(|id| *id != track_id);
                self.recent_plays.insert(0, track_id);
                self.recent_plays.truncate(100);
            }
            self.bump_ui_content_revision();
            self.status = crate::i18n::text("ui-preparing-playback-3023d4","正在准备播放").into();
            self.save_config();
            self.track_root_notify_pending = true;
            self.sync_track_visual_surfaces(cx);
        } else {
            self.status = crate::i18n::text("ui-the-audio-engine-is-busy-try-again-shortly-da5b26","音频命令队列繁忙，请稍后重试").into();
            self.notify_current_content_surface(cx);
        }
    }

    pub(crate) fn add_to_queue(&mut self, track_id: TrackId, cx: &mut Context<Self>) {
        if !self.config.queue.contains(&track_id) {
            Arc::make_mut(&mut self.config.queue).push(track_id);
            self.bump_ui_content_revision();
            self.queue_matches_tracks = false;
            self.send(PlayerCommand::SetQueue(self.config.queue.clone()));
            self.save_config();
            self.status = crate::i18n::text("ui-added-to-the-queue-51a4e2","已加入播放队列").into();
        }
        self.notify_current_content_surface(cx);
    }

    pub(crate) fn insert_next_in_queue(&mut self, track_id: TrackId, cx: &mut Context<Self>) {
        let queue = Arc::make_mut(&mut self.config.queue);
        queue.retain(|id| *id != track_id);
        let insert_pos = if let Some(curr) = self.config.current_track {
            queue
                .iter()
                .position(|id| *id == curr)
                .map(|idx| idx + 1)
                .unwrap_or(0)
        } else {
            0
        };
        if insert_pos <= queue.len() {
            queue.insert(insert_pos, track_id);
        } else {
            queue.push(track_id);
        }
        self.bump_ui_content_revision();
        self.queue_matches_tracks = false;
        self.send(PlayerCommand::SetQueue(self.config.queue.clone()));
        self.save_config();
        self.notify_current_content_surface(cx);
    }

    /// Evict metadata from old, unreferenced remote activations. Preserve the
    /// audible/pending song, user queue and recent-play history; their negative
    /// IDs are still referenced by interaction/transport surfaces.
    fn prune_online_track_metadata(&mut self) {
        let count = self
            .online_track_cache
            .len()
            .max(self.online_playback_meta.len())
            .max(self.online_remote_tracks.len());
        if count <= MAX_ONLINE_TRACK_METADATA {
            return;
        }

        let mut keep: HashSet<TrackId> = self
            .config
            .queue
            .iter()
            .copied()
            .filter(|id| *id < 0)
            .collect();
        keep.extend(self.recent_plays.iter().copied().filter(|id| *id < 0));
        keep.extend(
            self.snapshot
                .current_track
                .as_ref()
                .map(|track| track.id)
                .filter(|id| *id < 0),
        );
        keep.extend(self.pending_track_ack_id.filter(|id| *id < 0));
        keep.extend(self.last_polled_track_id.filter(|id| *id < 0));

        // Allocator hands out descending negative IDs; process oldest first.
        let mut candidates: Vec<TrackId> = self
            .online_track_cache
            .keys()
            .chain(self.online_playback_meta.keys())
            .chain(self.online_remote_tracks.keys())
            .copied()
            .filter(|id| *id < 0)
            .collect();
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        candidates.dedup();

        let mut excess = candidates
            .len()
            .saturating_sub(ONLINE_TRACK_METADATA_TRIM_TARGET);
        let mut removed = 0;
        for id in candidates {
            if excess == 0 {
                break;
            }
            if keep.contains(&id) {
                continue;
            }
            self.online_track_cache.remove(&id);
            self.online_playback_meta.remove(&id);
            self.online_remote_tracks.remove(&id);
            self.online_artwork_loaded_urls.remove(&id);
            // In-flight requests retain their own URL/provenance; a late reply
            // cannot resurrect an evicted song's artwork.
            self.online_artwork_requests.remove(&id);
            self.artworks.remove(&id);
            self.artwork_palettes.remove(&id);
            self.artwork_ready.remove(&id);
            self.artwork_missing.remove(&id);
            self.artwork_loading.remove(&id);
            self.enrichment_done.remove(&id);
            self.enrichment_loading.remove(&id);
            self.artwork_online_fallback_requested.remove(&id);
            self.lyrics.remove(&id);
            self.lyrics_checked.remove(&id);
            self.artwork_order.retain(|candidate| *candidate != id);
            self.lyrics_order.retain(|candidate| *candidate != id);
            excess -= 1;
            removed += 1;
        }
        if removed > 0 {
            tracing::debug!(
                removed,
                metadata_entries = self.online_playback_meta.len(),
                "已驱逐不再引用的旧在线播放元数据"
            );
        }
    }

    pub(crate) fn ensure_track_for_remote(
        &mut self,
        route: &crate::plugin::abi::PluginRoute,
        remote: &crate::plugin::abi::RemoteTrack,
    ) -> Track {
        for (id, (r, s, _)) in &self.online_playback_meta {
            if same_online_route(r, route) && s == &remote.source {
                if let Some(track) = self.online_track_cache.get(id).cloned() {
                    self.online_remote_tracks
                        .insert(*id, (route.clone(), remote.clone()));
                    return track;
                }
            }
        }

        let track_id = crate::plugin::streaming::allocate_remote_track_id().unwrap_or(-100_000);
        let track = Track::new(crate::model::TrackData {
            id: track_id,
            path: std::path::PathBuf::from(format!(
                "remote://{}/{}",
                route.provider_id, remote.source.source_id
            )),
            title: remote.title.clone(),
            artist: if remote.artists.is_empty() {
                crate::i18n::text("ui-unknown-artist-6755a3","未知艺术家").into()
            } else {
                remote.artists.join("/")
            },
            album: if remote.album.is_empty() {
                crate::i18n::text("ui-unknown-album-a3ef1e","未知专辑").into()
            } else {
                remote.album.clone()
            },
            year: None,
            genre: None,
            duration_ms: remote.duration_ms.unwrap_or(0),
            codec: "remote".into(),
            sample_rate: 44_100,
            channels: 2,
            artwork_key: None,
        });

        self.online_playback_meta.insert(
            track_id,
            (
                route.clone(),
                remote.source.clone(),
                remote.cover_url.clone(),
            ),
        );
        self.online_track_cache.insert(track_id, track.clone());
        self.online_remote_tracks
            .insert(track_id, (route.clone(), remote.clone()));
        self.prune_online_track_metadata();

        if let Some(url) = &remote.cover_url {
            crate::ui::image_cache::fetch_detached(url);
        }

        track
    }

    pub(crate) fn remove_from_queue(&mut self, track_id: TrackId, cx: &mut Context<Self>) {
        let old_len = self.config.queue.len();
        Arc::make_mut(&mut self.config.queue).retain(|id| *id != track_id);
        if self.config.queue.len() != old_len {
            self.bump_ui_content_revision();
        }
        self.queue_matches_tracks = false;
        self.send(PlayerCommand::SetQueue(self.config.queue.clone()));
        self.save_config();
        self.notify_current_content_surface(cx);
    }

    pub(crate) fn clear_queue(&mut self, cx: &mut Context<Self>) {
        if !self.config.queue.is_empty() {
            Arc::make_mut(&mut self.config.queue).clear();
            self.bump_ui_content_revision();
        }
        self.queue_matches_tracks = self.tracks.is_empty();
        self.send(PlayerCommand::SetQueue(self.config.queue.clone()));
        self.save_config();
        self.status = crate::i18n::text("ui-queue-cleared-c7117f","播放队列已清空").into();
        self.notify_current_content_surface(cx);
    }

    /// Arrow-key seek with key-repeat coalescing: the first press seeks immediately so audio
    /// feedback is instant, held-key repeats scrub the optimistic position and flush at most
    /// one Seek command per 220ms window instead of flooding the command queue.
    pub(crate) fn seek_relative(&mut self, delta_ms: i64, cx: &mut Context<Self>) {
        let duration = self.snapshot.duration_ms as i64;
        match self.pending_seek_target_ms {
            None => {
                let next =
                    (self.snapshot.position_ms as i64 + delta_ms).clamp(0, duration.max(0)) as u64;
                self.snapshot.position_ms = next;
                self.position_ms = next;
                self.set_persistent_position(next);
                self.send(PlayerCommand::Seek(Duration::from_millis(next)));
                self.pending_seek_target_ms = Some(next);
                self.schedule_seek_flush(cx);
                self.notify_transport_position_surfaces(cx);
            }
            Some(base) => {
                let base = base as i64;
                let next = (base + delta_ms).clamp(0, duration.max(0)) as u64;
                self.pending_seek_target_ms = Some(next);
                self.snapshot.position_ms = next;
                self.position_ms = next;
                self.set_persistent_position(next);
                self.notify_transport_position_surfaces(cx);
            }
        }
    }

    fn schedule_seek_flush(&mut self, cx: &mut Context<Self>) {
        if self.seek_flush_pending {
            return;
        }
        self.seek_flush_pending = true;
        cx.spawn(async move |this, cx| -> Result<()> {
            Timer::after(SEEK_KEY_COALESCE_DELAY).await;
            this.update(cx, |this, _cx| {
                this.seek_flush_pending = false;
                if let Some(target) = this.pending_seek_target_ms.take() {
                    this.send(PlayerCommand::Seek(Duration::from_millis(target)));
                }
            })?;
            Ok(())
        })
        .detach();
    }

    pub(crate) fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        self.config.repeat = match self.config.repeat {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        };
        self.snapshot.repeat = self.config.repeat;
        self.send(PlayerCommand::SetRepeat(self.config.repeat));
        self.save_config();
        self.sync_transport_control_surfaces(cx);
    }

    pub(crate) fn toggle_shuffle(&mut self, cx: &mut Context<Self>) {
        self.config.shuffle = !self.config.shuffle;
        self.snapshot.shuffle = self.config.shuffle;
        self.send(PlayerCommand::SetShuffle(self.config.shuffle));
        self.save_config();
        self.sync_transport_control_surfaces(cx);
    }

    pub(crate) fn adjust_volume(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.volume = (self.config.volume + delta).clamp(0.0, 1.0);
        self.pending_volume_ratio = Some(self.config.volume);
        self.send(PlayerCommand::SetVolume(self.config.volume));
        self.save_config();
        self.sync_transport_control_surfaces(cx);
    }

    pub(crate) fn apply_eq(&mut self, preset: EqPreset, cx: &mut Context<Self>) {
        self.config.eq = preset.settings();
        self.send(PlayerCommand::SetEq(self.config.eq.clone()));
        self.save_config();
        self.status = format!("EQ 已切换为 {preset:?}");
        cx.notify();
    }

    pub(crate) fn toggle_eq(&mut self, cx: &mut Context<Self>) {
        self.config.eq.enabled = !self.config.eq.enabled;
        self.send(PlayerCommand::SetEq(self.config.eq.clone()));
        self.save_config();
        cx.notify();
    }

    pub(crate) fn adjust_eq(&mut self, index: usize, delta: f32, cx: &mut Context<Self>) {
        if let Some(band) = self.config.eq.bands_db.get_mut(index) {
            *band += delta;
            self.config.eq = crate::audio::clamp_eq(self.config.eq.clone());
            self.send(PlayerCommand::SetEq(self.config.eq.clone()));
            self.save_config();
        }
        cx.notify();
    }

    pub(crate) fn toggle_spatial(&mut self, cx: &mut Context<Self>) {
        self.config.spatial.enabled = !self.config.spatial.enabled;
        self.send(PlayerCommand::SetSpatial(self.config.spatial.clone()));
        self.save_config();
        cx.notify();
    }

    pub(crate) fn adjust_spatial(&mut self, index: u8, delta: f32, cx: &mut Context<Self>) {
        match index {
            0 => self.config.spatial.width += delta,
            1 => self.config.spatial.depth += delta,
            2 => self.config.spatial.distance += delta,
            3 => self.config.spatial.mix += delta,
            _ => return,
        }
        self.config.spatial = crate::audio::clamp_spatial(self.config.spatial.clone());
        self.send(PlayerCommand::SetSpatial(self.config.spatial.clone()));
        self.save_config();
        cx.notify();
    }

    fn refresh_stage_visual_config(&mut self, cx: &mut Context<Self>) {
        let Some(fluid) = self.fluid_background.clone() else {
            return;
        };
        let track_id = self
            .snapshot
            .current_track
            .as_ref()
            .map_or(0, |track| track.id);
        let palette = self.artwork_palettes.get(&track_id).cloned();
        let stage_visible = (self.stage_open || self.stage_progress > 0.001)
            && self.config.stage.background == crate::settings::StageBackground::Fluid;
        let dynamic = self.config.dynamic_blur;
        let blur_radius = self.config.blur_radius;
        let fluid_color = self.config.stage.fluid_color;
        let audio_intensity = self.config.stage.effect_strength(crate::settings::StageEffect::FluidPulse);
        fluid.update(cx, |view, cx| {
            view.sync(
                track_id,
                palette,
                dynamic,
                blur_radius,
                fluid_color,
                audio_intensity,
                stage_visible,
                cx,
            );
        });
    }

    pub(crate) fn set_stage_background(
        &mut self,
        background: crate::settings::StageBackground,
        cx: &mut Context<Self>,
    ) {
        if self.config.stage.background != background {
            self.config.stage.background = background;
            if background == crate::settings::StageBackground::Mechanical {
                crate::audio::visualizer::set_fluid_enabled(false);
                crate::audio::visualizer::set_enabled(false);
            } else {
                crate::audio::visualizer::set_mechanical_enabled(false);
            }
            self.update_stage_settings(cx);
        }
    }

    pub(crate) fn toggle_blur(&mut self, cx: &mut Context<Self>) {
        self.config.dynamic_blur = !self.config.dynamic_blur;
        if self.config.dynamic_blur
            && (!self.config.blur_radius.is_finite()
                || self.config.blur_radius < crate::settings::MIN_BLUR_RADIUS)
        {
            self.config.blur_radius = 16.0;
        }
        self.save_config();
        self.refresh_stage_visual_config(cx);
        cx.notify();
    }

    pub(crate) fn set_blur_radius(&mut self, radius: f32, cx: &mut Context<Self>) {
        self.config.blur_radius = if radius.is_finite() {
            radius.clamp(
                crate::settings::MIN_BLUR_RADIUS,
                crate::settings::MAX_BLUR_RADIUS,
            )
        } else {
            16.0
        };
        self.save_config();
        self.refresh_stage_visual_config(cx);
        cx.notify();
    }

    pub(crate) fn adjust_blur_radius(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.set_blur_radius(self.config.blur_radius + delta, cx);
    }

    fn request_output_devices(&mut self, cx: &mut Context<Self>) {
        if self.output_devices.is_some() || self.output_devices_requested {
            return;
        }
        self.output_devices_requested = true;
        let task = Tokio::spawn_result(cx, async {
            tokio::task::spawn_blocking(AudioEngine::output_devices).await?
        });
        cx.spawn(async move |this, cx| {
            let devices = task.await.unwrap_or_else(|error| {
                tracing::warn!(%error, "音频输出设备列表读取失败");
                Vec::new()
            });
            let _ = this.update(cx, |app, cx| {
                app.output_devices = Some(devices);
                app.output_devices_requested = false;
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn set_output_device(&mut self, device: String, cx: &mut Context<Self>) {
        let volume = self.config.volume;
        let eq = self.config.eq.clone();
        let spatial = self.config.spatial.clone();
        let queue = self.config.queue.clone();
        let tracks = self.tracks.clone();
        let current_track = self.snapshot.current_track.as_ref().map(|track| track.id);
        let current_position = self.snapshot.position_ms;
        let resume_playback = matches!(
            self.snapshot.state,
            PlaybackState::Playing | PlaybackState::Paused | PlaybackState::Buffering
        );
        let pause_after_open = self.snapshot.state == PlaybackState::Paused;
        self.status = format!("正在切换输出设备：{device}");
        let target_device = device.clone();
        let task = Tokio::spawn_result(cx, async move {
            let requested_device = target_device.clone();
            tokio::task::spawn_blocking(move || {
                let engine =
                    AudioEngine::new_with_device(Some(&requested_device), volume, eq, spatial)?;
                engine.register_tracks(tracks);
                engine.try_send(PlayerCommand::SetQueue(queue));
                if resume_playback && let Some(track_id) = current_track {
                    engine.try_send(PlayerCommand::PlayTrack(track_id));
                    if current_position > 0 {
                        engine
                            .try_send(PlayerCommand::Seek(Duration::from_millis(current_position)));
                    }
                    if pause_after_open {
                        engine.try_send(PlayerCommand::Pause);
                    }
                }
                Ok::<_, anyhow::Error>(Arc::new(engine))
            })
            .await
            .map_err(|_| anyhow::anyhow!("音频设备切换任务异常退出"))?
        });
        cx.spawn(async move |this, cx| -> Result<()> {
            let result = task.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(engine) => {
                        this.engine = Some(engine);
                        this.config.output_device = Some(device.clone());
                        this.status = format!("输出设备已切换为 {device}");
                        this.save_config();
                    }
                    Err(error) => this.status = format!("音频设备切换失败：{error:#}"),
                }
                cx.notify();
            })?;
            Ok(())
        })
        .detach();
    }

    pub(crate) fn storage_directory(&self, kind: crate::settings::StorageDirectory) -> PathBuf {
        use crate::settings::StorageDirectory;
        let base = self.config_store.path().parent().unwrap_or_else(|| std::path::Path::new("."));
        match kind {
            StorageDirectory::Downloads => self.config.storage.download_root(base),
            StorageDirectory::Cache => self.config.storage.cache_root(base),
        }
    }

    #[cfg(target_os = "android")]
    pub(crate) fn choose_storage_directory(
        &mut self, _: crate::settings::StorageDirectory, cx: &mut Context<Self>,
    ) {
        self.status = "Android 使用应用私有目录管理缓存和下载".into();
        cx.notify();
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn choose_storage_directory(
        &mut self,
        kind: crate::settings::StorageDirectory,
        cx: &mut Context<Self>,
    ) {
        use crate::settings::{StorageDirectory, StorageSettings};
        if self.storage_picker_pending {
            return;
        }
        self.storage_picker_pending = true;
        let current = self.storage_directory(kind);
        let dialog_home = current.clone();
        let default_cache = self.config_store.path().parent()
            .unwrap_or_else(|| std::path::Path::new(".")).join("cache");
        let task = Tokio::spawn_result(cx, async move {
            let initial = tokio::task::spawn_blocking(move || {
                if dialog_home.is_dir() {
                    Some(dialog_home)
                } else {
                    dialog_home.parent().filter(|parent| parent.is_dir()).map(std::path::Path::to_owned)
                }
            }).await?;
            let mut dialog = rfd::AsyncFileDialog::new();
            if let Some(initial) = initial {
                dialog = dialog.set_directory(initial);
            }
            let Some(folder) = dialog.pick_folder().await else {
                return Ok(None);
            };
            let folder = folder.path().to_path_buf();
            let selected = tokio::task::spawn_blocking({
                let default_cache = default_cache.clone();
                move || StorageSettings::resolve_selection(kind, folder, &default_cache)
            }).await??;
            Ok(Some((selected, default_cache)))
        });
        cx.spawn(async move |this, cx| {
            let selected = task.await;
            let _ = this.update(cx, |app, cx| match selected {
                Ok(Some((path, default_cache))) if path != current => {
                    let previous = app.config.storage.clone();
                    app.config.storage.set_directory(kind, path, &default_cache);
                    let store = app.config_store.clone();
                    let config = app.config_save_snapshot();
                    let ticket = store.reserve_write();
                    let task = Tokio::spawn_result(cx, async move {
                        tokio::task::spawn_blocking(move || store.save_reserved(&config, ticket)).await?
                    });
                    cx.spawn(async move |this, cx| {
                        let saved = task.await;
                        let _ = this.update(cx, |app, cx| {
                            app.storage_picker_pending = false;
                            if let Err(error) = saved {
                                app.config.storage = previous;
                                app.save_config();
                                app.show_toast(ToastKind::Error,
                                    crate::i18n::text("storage-save-error", "目录更改未保存"),
                                    format!("{error:#}"), cx);
                                return;
                            }
                            let message = match kind {
                                StorageDirectory::Downloads => crate::i18n::text("storage-download-saved", "已保存下载目录。"),
                                StorageDirectory::Cache if app.storage_directory(kind) != app.active_cache_root => crate::i18n::text("storage-cache-restart", "重启后启用新缓存目录，旧文件不会移动或删除。"),
                                StorageDirectory::Cache => crate::i18n::text("storage-cache-saved", "当前缓存目录已保存。"),
                            };
                            app.show_toast(ToastKind::Success,
                                crate::i18n::text("storage-saved", "目录已保存"), message, cx);
                        });
                    }).detach();
                }
                Ok(_) => app.storage_picker_pending = false,
                Err(error) => {
                    app.storage_picker_pending = false;
                    app.show_toast(ToastKind::Error,
                        crate::i18n::text("storage-folder-error", "无法使用该目录"),
                        format!("{error:#}"), cx);
                }
            });
        }).detach();
    }

    #[cfg(target_os = "android")]
    pub(crate) fn choose_folder(&mut self, cx: &mut Context<Self>) {
        self.choose_audio_files(cx);
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn choose_folder(&mut self, cx: &mut Context<Self>) {
        if self.scan_in_progress {
            return;
        }
        let Some(library) = self.library.clone() else {
            self.status = crate::i18n::text("ui-the-library-database-is-unavailable-fd974d", "歌库数据库不可用").into();
            return;
        };
        let signal = self.library_update_tx.clone();
        let task = Tokio::spawn_result(cx, async move {
            let picked = rfd::AsyncFileDialog::new()
                .pick_folder()
                .await
                .map(|folder| folder.path().to_path_buf());
            let Some(path) = picked else {
                return Ok(None);
            };
            let scan_result = tokio::task::spawn_blocking(move || -> Result<_> {
                library.add_root(&path)?;
                let report = library.scan_root(&path)?;
                let watcher = library
                    .start_watching_with_signal(&report.root, signal)
                    .ok();
                Ok((report, watcher))
            })
            .await
            .map_err(|_| anyhow::anyhow!("扫描任务异常退出"))??;
            Ok(Some(scan_result))
        });
        self.scan_in_progress = true;
        self.last_scan = None;
        self.status = crate::i18n::text("ui-waiting-for-a-music-folder-98aca6","等待选择音乐目录…").into();
        cx.spawn(async move |this, cx| -> Result<()> {
            let scan_result = task.await;
            this.update(cx, |this, cx| {
                let scan_result = match scan_result {
                    Ok(result) => result,
                    Err(error) => {
                        this.scan_in_progress = false;
                        this.status = if crate::i18n::locale_tag() == "en" {
                            format!("Could not import this folder: {error:#}")
                        } else {
                            format!("无法导入目录：{error:#}")
                        };
                        cx.notify();
                        return;
                    }
                };
                if let Some((report, watcher)) = scan_result {
                    if !this.config.music_dirs.contains(&report.root) {
                        this.config.music_dirs.push(report.root.clone());
                    }
                    if let Some(watcher) = watcher {
                        this.watchers.push(watcher);
                    }
                    this.apply_scan(report, cx);
                    this.save_config();
                } else {
                    this.scan_in_progress = false;
                    this.status = crate::i18n::text("ui-folder-selection-canceled-29ac1d","已取消添加目录").into();
                }
                cx.notify();
            })?;
            Ok(())
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn choose_audio_files(&mut self, cx: &mut Context<Self>) {
        if self.scan_in_progress {
            return;
        }
        let Some(library) = self.library.clone() else {
            self.status = crate::i18n::text("ui-the-library-database-is-unavailable-fd974d", "歌库数据库不可用").into();
            cx.notify();
            return;
        };
        let english = crate::i18n::locale_tag() == "en";
        self.scan_in_progress = true;
        self.last_scan = None;
        self.status = if english { "Choose audio files…" } else { "等待选择音频文件…" }.into();
        let import = super::local_import::pick_audio_files(cx, library);
        let task = Tokio::spawn_result(cx, import);
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let english = crate::i18n::locale_tag() == "en";
                this.scan_in_progress = false;
                match result {
                    Ok(Some(report)) => {
                        let unchanged = report.discovered.saturating_sub(report.imported + report.failed);
                        let mut status = if english {
                            format!("Imported {} · Already in library {} · Failed {}", report.imported, unchanged, report.failed)
                        } else {
                            format!("导入 {} 首 · 已收录 {} 首 · 失败 {} 首", report.imported, unchanged, report.failed)
                        };
                        if let Some(error) = report.errors.first() {
                            status.push_str(" · ");
                            status.push_str(error);
                        }
                        this.apply_scan(report, cx);
                        this.status = status;
                        if cfg!(target_os = "android") {
                            let kind = if this.last_scan.as_ref().is_some_and(|scan| scan.failed > 0) {
                                ToastKind::Error
                            } else {
                                ToastKind::Success
                            };
                            this.show_toast(kind, crate::i18n::text("mobile-import-audio", "导入歌曲"), this.status.clone(), cx);
                        }
                    }
                    Ok(None) => this.status = if english { "File selection canceled" } else { "已取消选择文件" }.into(),
                    Err(error) => {
                        this.status = if english { format!("Import failed: {error:#}") } else { format!("导入失败：{error:#}") };
                        if cfg!(target_os = "android") {
                            this.show_toast(ToastKind::Error,
                                crate::i18n::text("mobile-import-audio", "导入歌曲"), this.status.clone(), cx);
                        }
                    }
                }
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    pub(crate) fn rescan(&mut self, cx: &mut Context<Self>) {
        if self.scan_in_progress {
            return;
        }
        let Some(library) = self.library.clone() else {
            return;
        };
        let roots = self.config.music_dirs.clone();
        self.scan_in_progress = true;
        self.status = crate::i18n::text("ui-scanning-music-folders-b5c4cd","正在扫描音乐目录…").into();
        let task = Tokio::spawn_result(cx, async move {
            tokio::task::spawn_blocking(move || library.scan_all(&roots))
                .await
                .map_err(|_| anyhow::anyhow!("扫描任务异常退出"))?
        });
        cx.spawn(async move |this, cx| -> Result<()> {
            let result = task.await?;
            this.update(cx, |this, cx| {
                for report in result {
                    this.apply_scan(report, cx);
                }
                this.scan_in_progress = false;
                this.status = crate::i18n::text("ui-scan-complete-cb460f","扫描完成").into();
                cx.notify();
            })?;
            Ok(())
        })
        .detach();
        cx.notify();
    }

    fn apply_scan(&mut self, report: ScanReport, cx: &mut Context<MusicApp>) {
        if report.failed > 0 {
            let summary = format!(
                "扫描完成：导入 {} 首，{} 首失败",
                report.imported, report.failed
            );
            self.status = if let Some(error) = report.errors.first() {
                format!("{summary} · {error}")
            } else {
                summary
            };
        } else {
            self.status = format!("扫描完成：已导入 {} 首", report.imported);
        }
        self.last_scan = Some(report);
        self.scan_in_progress = false;
        self.artwork_missing.clear();
        self.refresh_tracks_async(cx, None);
    }

    pub(crate) fn refresh_tracks_async(
        &mut self,
        cx: &mut Context<MusicApp>,
        status: Option<String>,
    ) {
        let Some(library) = self.library.clone() else {
            return;
        };
        self.library_refresh_request = self.library_refresh_request.wrapping_add(1);
        let request = self.library_refresh_request;
        let task = Tokio::spawn_result(cx, async move {
            let (tracks, engine_tracks, library_track_ids, track_index_by_id) =
                tokio::task::spawn_blocking(move || {
                    let tracks = library.tracks(None)?;
                    let library_track_ids =
                        Arc::new(tracks.iter().map(|track| track.id).collect::<Vec<_>>());
                    let track_index_by_id = Arc::new(
                        tracks
                            .iter()
                            .enumerate()
                            .map(|(index, track)| (track.id, index))
                            .collect::<HashMap<_, _>>(),
                    );
                    let engine_tracks = tracks.clone();
                    Ok::<_, anyhow::Error>((
                        tracks,
                        engine_tracks,
                        library_track_ids,
                        track_index_by_id,
                    ))
                })
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))??;
            Ok::<_, anyhow::Error>((tracks, engine_tracks, library_track_ids, track_index_by_id))
        });
        cx.spawn(async move |this, cx| -> Result<()> {
            let query_result = task.await;
            this.update(cx, |this, cx| {
                if request != this.library_refresh_request {
                    return;
                }
                match query_result {
                    Ok((tracks, engine_tracks, library_track_ids, track_index_by_id)) => {
                        this.tracks = tracks;
                        this.library_track_ids = library_track_ids;
                        this.track_index_by_id = track_index_by_id;
                        this.bump_ui_content_revision();
                        this.queue_matches_tracks = false;
                        if let Some(engine) = &this.engine {
                            engine.register_tracks(engine_tracks);
                        }
                        if let Some(status) = status {
                            this.status = status;
                        }
                        this.kick_artwork_loader(cx);
                        this.request_current_artwork(cx);
                    }
                    Err(error) => this.status = format!("刷新歌库失败：{error:#}"),
                }
                cx.notify();
            })?;
            Ok(())
        })
        .detach();
    }

    pub(crate) fn send(&self, command: PlayerCommand) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|engine| engine.try_send(command))
    }

    pub(crate) fn save_config(&mut self) {
        // Keep UI interactions allocation-light. The 2 s maintenance loop coalesces changes and
        // performs the snapshot clone/disk handoff later; Drop still flushes a dirty configuration.
        self.config_save_dirty = true;
    }

    fn flush_config_save_if_due(&mut self) {
        if self.config_save_dirty
            && self.last_config_save_at.elapsed() >= Duration::from_millis(250)
        {
            self.flush_config_save();
        }
    }

    fn uses_persistent_track(&self) -> bool {
        #[cfg(target_os = "android")]
        if self.snapshot.current_track.as_ref().is_some_and(|track| android::is_external_audio(track.id)) {
            return false;
        }
        true
    }

    fn set_persistent_position(&mut self, position_ms: u64) {
        if self.uses_persistent_track() {
            self.config.position_ms = position_ms;
        }
    }

    fn config_save_snapshot(&self) -> crate::settings::AppConfig {
        let mut config = self.config.clone();
        if !self.uses_persistent_track() {
            return config;
        }
        config.position_ms = self.position_ms;
        if let Some(track) = &self.snapshot.current_track {
            config.current_track = Some(track.id);
            config.last_played_track = Some(crate::settings::SavedTrackInfo::from(track));
        }
        config
    }

    fn flush_config_save(&mut self) {
        let store = self.config_store.clone();
        let config = self.config_save_snapshot();
        let ticket = store.reserve_write();
        self.config_save_dirty = false;
        self.last_config_save_at = std::time::Instant::now();
        let _ = crate::runtime::spawn_blocking(move || {
            let _ = store.save_reserved(&config, ticket);
        });
    }

    fn start_runtime_events(&mut self, cx: &mut Context<Self>) {
        if self.runtime_events_started {
            return;
        }
        self.runtime_events_started = true;

        let (_discard_library_tx, discard_library_rx) = std::sync::mpsc::channel();
        let library_events = std::mem::replace(&mut self.library_update_rx, discard_library_rx);
        let (_discard_media_tx, discard_media_rx) = std::sync::mpsc::channel();
        let media_events = std::mem::replace(&mut self.media_event_rx, discard_media_rx);
        app_runtime_events::attach_root_sources(self, library_events, media_events, cx);
        self.ensure_system_media_async(cx);
        self.update_system_media_async(cx);
    }

    fn ensure_plugin_sessions_restored(&mut self, cx: &mut Context<Self>) {
        if self.startup_cache_loading {
            return;
        }
        if let Some(receiver) = self.startup_online_cache.take() {
            self.startup_cache_loading = true;
            cx.spawn(async move |this, cx| {
                let loaded = receiver.await;
                let _ = this.update(cx, |app, cx| {
                    app.startup_cache_loading = false;
                    if let Ok(cache) = loaded {
                        cache.merge_recent_during_startup(app.online_cache.state().recent);
                        let data = cache.state();
                        app.online_cache = cache;
                        app.hydrate_recent_cache(data.recent);
                        // A manual login/route change while reading the cache
                        // takes priority over the last-run preference.
                        if !app.online_authenticated && !app.home_carousel_preview {
                            let (has_plugins, label, account, preview) =
                                startup_home_snapshot(&app.online_cache, data.route.as_ref());
                            app.has_online_plugins = has_plugins;
                            app.online_route = data.route;
                            app.warm_searches = data.searches.into();
                            app.home_restoring_provider = label;
                            app.home_startup_account = account;
                            app.home_cache_preview = preview;
                            log_startup_home_snapshot(has_plugins, app.home_restoring_provider.as_deref(), app.home_cache_preview.is_some());
                        }
                        app.bump_ui_content_revision();
                        cx.notify();
                    }
                    app.ensure_plugin_sessions_restored(cx);
                });
            }).detach();
            return;
        }
        if self.sessions_restored || self.home_carousel_preview {
            return;
        }
        self.sessions_restored = true;

        if let Some(preview) = &self.home_cache_preview {
            let urls = preview.cover_urls();
            if !urls.is_empty() {
                let warm = Tokio::spawn_result(cx, async move {
                    Ok(tokio::task::spawn_blocking(move || {
                        urls.iter().filter(|url| super::image_cache::load_disk_cached(url).is_some()).count()
                    }).await?)
                });
                cx.spawn(async move |this, cx| {
                    if warm.await.unwrap_or(0) > 0 {
                        let _ = this.update(cx, |app, cx| {
                            app.bump_ui_content_revision();
                            cx.notify();
                        });
                    }
                }).detach();
            }
        }
        let preferred = self.home_startup_account.take();
        let mut waiting_for_preferred = preferred.is_some();
        let (send, mut recv) = tokio::sync::mpsc::channel(4);
        let startup = Tokio::spawn_result(cx, async move {
            if let Some(frontend) = crate::plugin::frontend::global() {
                frontend.restore_startup_accounts(preferred, send).await;
            }
            Ok(())
        });
        cx.spawn(async move |this, cx| {
            let elapsed = std::time::Instant::now();
            let mut any_validated = false;
            let mut home_published = false;
            let mut unpublished_success = false;
            while let Some(outcome) = recv.recv().await {
                if outcome.preferred {
                    waiting_for_preferred = false;
                    if !outcome.validated && !home_published {
                        let _ = this.update(cx, |app, cx| {
                            if app.home_cache_preview.take().is_some() {
                                app.bump_ui_content_revision();
                                cx.notify();
                            }
                        });
                    }
                }
                any_validated |= outcome.validated;
                unpublished_success |= outcome.validated;
                if !home_published && !waiting_for_preferred && any_validated {
                    let updated = this.update(cx, |app, cx| {
                        if app.home_carousel_preview {
                            return false;
                        }
                        app.home_restoring_provider = None;
                        app.sync_online_service_state(cx);
                        if app.online_authenticated {
                            tracing::debug!(
                                target: "yinqidao_plugin_perf",
                                elapsed_ms = elapsed.elapsed().as_millis() as u64,
                                "startup home account ready"
                            );
                            app.refresh_online_recommendations(cx);
                        }
                        app.online_authenticated
                    });
                    let Ok(published) = updated else { return };
                    home_published = published;
                    unpublished_success = false;
                }
            }
            let _ = startup.await;
            let _ = this.update(cx, |app, cx| {
                if app.home_carousel_preview {
                    return;
                }
                if !home_published || unpublished_success {
                    app.home_restoring_provider = None;
                    app.sync_online_service_state(cx);
                    if !home_published && app.online_authenticated {
                        app.refresh_online_recommendations(cx);
                    }
                }
                tracing::debug!(
                    authenticated = app.online_authenticated,
                    elapsed_ms = elapsed.elapsed().as_millis() as u64,
                    "音栖岛首屏会话恢复结束"
                );
            });
        })
        .detach();
    }

    fn persist_online_playback_assets(
        &mut self,
        track: &Track,
        route: &crate::plugin::abi::PluginRoute,
        source: &crate::plugin::abi::SourceTrackRef,
        remote: &crate::plugin::abi::RemoteTrack,
        cover_url: Option<&str>,
    ) {
        self.online_cache
            .record_online(route.clone(), remote.clone());
        let Some(cache) = self.playback_cache.clone() else {
            return;
        };
        let track = track.clone();
        let route = route.clone();
        let source = source.clone();
        let remote = remote.clone();
        let cover_url = cover_url.map(str::to_owned);
        let _ = crate::runtime::spawn_blocking(move || {
            if let Err(error) =
                cache.store_playback(&track, &route, &source, &remote, cover_url.as_deref())
            {
                tracing::warn!(error = %error, "持久化在线播放资源元数据失败");
            }
        });
    }

    pub(crate) fn play_prepared_remote_track(
        &mut self,
        track: Track,
        cx: &mut Context<Self>,
    ) -> bool {
        let track_id = track.id;
        let accepted = self
            .engine
            .as_ref()
            .is_some_and(|engine| engine.try_play_transient_track(track.clone()));
        if !accepted {
            self.status = crate::i18n::text("ui-the-audio-engine-is-busy-try-again-shortly-da5b26","音频命令队列繁忙，请稍后重试").into();
            self.notify_current_content_surface(cx);
            return false;
        }

        // Playback already handed a backed clone to the engine/transient
        // control plane. Keep only metadata here; otherwise recent/queue UI
        // entries pin every progressive session and cache lease for the
        // process lifetime.
        self.online_track_cache
            .insert(track_id, track.without_playback_backing());
        if let Some((generation, position_ms)) = self.pending_quality_resume.take()
            && generation == self.online_play_request_generation
        {
            // Both commands go through the ordered audio bridge: the transient
            // Play is queued before Seek, preserving the audible position on
            // an on-the-fly quality change.
            let _ = self.send(PlayerCommand::Seek(Duration::from_millis(position_ms)));
        }
        self.online_playlist_rollback = None;
        self.pending_track_ack_id = Some(track_id);
        self.reset_progress_for_track_switch();
        // Keep persistence/UI identity coherent before the audio bridge posts its structural
        // SnapshotChanged event. This is metadata-only and performs no decoder/file/network work.
        self.snapshot.current_track = Some(track.clone());
        self.snapshot.duration_ms = track.duration_ms;
        self.snapshot.state = PlaybackState::Loading;
        app_ui_events::emit_music(
            cx,
            app_ui_events::AppUiEvent::PlaybackStateChanged(PlaybackState::Loading),
        );
        self.config.current_track = Some(track_id);
        self.record_recent_play(&track);
        self.bump_ui_content_revision();
        self.status = crate::i18n::text("ui-preparing-playback-3023d4","正在准备播放").into();
        self.save_config();
        self.track_root_notify_pending = true;
        self.sync_track_visual_surfaces(cx);
        true
    }

    /// A failed network/decoder preparation must not leave Next pointing past
    /// the song still audible in the engine.
    fn restore_online_playlist_after_failed_play(
        &mut self,
        route: &crate::plugin::abi::PluginRoute,
        failed_source: &crate::plugin::abi::SourceTrackRef,
    ) {
        let Some(queue) = self.online_playlist_queue.as_ref() else {
            return;
        };
        if !same_online_route(&queue.route, route)
            || !queue
                .tracks
                .get(queue.current_index)
                .is_some_and(|track| &track.source == failed_source)
        {
            return;
        }
        let current_index =
            self.current_online_source_for_route(route)
                .and_then(|audible_source| {
                    queue
                        .tracks
                        .iter()
                        .enumerate()
                        .filter(|(_, track)| &track.source == audible_source)
                        .min_by_key(|(index, _)| index.abs_diff(queue.current_index))
                        .map(|(index, _)| index)
                });
        if let Some(index) = current_index {
            let queue = self
                .online_playlist_queue
                .as_mut()
                .expect("queue checked above");
            queue.current_index = index;
        } else {
            // The previous audible song may belong to a different playlist.
            // Restore its queue rather than persisting an unplayable selection
            // and desynchronizing Next/Previous and queue drawer artwork.
            self.online_playlist_queue = self.online_playlist_rollback.take();
        }
        self.online_playlist_rollback = None;
        self.config.online_playlist_queue = self.online_playlist_queue.as_ref().map(|queue| {
            crate::settings::SavedOnlinePlaylistQueue {
                route: queue.route.clone(),
                playlist_title: queue.playlist_title.clone(),
                tracks: queue.tracks.clone(),
                current_index: queue.current_index,
            }
        });
        self.save_config();
    }

    pub(crate) fn play_online_remote_track(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        remote: crate::plugin::abi::RemoteTrack,
        cx: &mut Context<Self>,
    ) {
        self.refresh_online_likes_for_route(route.clone(), false, cx);
        let title = remote.title.clone();
        let artist = remote.artists.join("/");
        let cover_url = remote.cover_url.clone();
        let source = remote.source.clone();
        // Remember the actual playlist + current index, not only temporary
        // audio-engine IDs, which cannot identify online songs after restart.
        if let Some(queue) = self.online_playlist_queue.as_mut() {
            if let Some(index) = queue
                .tracks
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.source == source)
                .min_by_key(|(index, _)| index.abs_diff(queue.current_index))
                .map(|(index, _)| index)
            {
                queue.current_index = index;
                self.config.online_playlist_queue =
                    Some(crate::settings::SavedOnlinePlaylistQueue {
                        route: queue.route.clone(),
                        playlist_title: queue.playlist_title.clone(),
                        tracks: queue.tracks.clone(),
                        current_index: index,
                    });
            } else {
                self.online_playlist_queue = None;
                self.config.online_playlist_queue = None;
            }
        } else {
            self.config.online_playlist_queue = None;
        }
        self.save_config();
        if self.page == AppPage::OnlinePlaylist
            && let Some(data) = self.active_online_playlist.as_ref()
            && same_online_route(&data.route, &route)
        {
            let original: Arc<[crate::plugin::abi::RemoteTrack]> = data.tracks.clone().into();
            let display =
                super::online_playlist::sorted_online_playlist_tracks(self, &data.route, &original);
            if let Some(index) = display.iter().position(|track| track.source == source) {
                let item_index = index + ONLINE_PLAYLIST_FIRST_TRACK_ITEM;
                if item_index < self.online_playlist_list.item_count() {
                    self.online_playlist_list.scroll_to_reveal_item(item_index);
                }
            }
        }
        if self.queue_drawer_open {
            if let Some(queue) = self.online_playlist_queue.as_ref() {
                // The user deliberately switched tracks. Follow the target
                // once; subsequent render frames must not reset manual scroll.
                self.queue_drawer_online_scroll
                    .scroll_to_item_strict(queue.current_index, gpui::ScrollStrategy::Center);
            }
        }
        // Replay previously materialized music immediately, even when it was
        // cached several tracks earlier or was reached via Previous.
        let quality = self.online_quality_for_route(&route).map(str::to_owned);
        let preloaded = self
            .online_audio_cache
            .ready(&route, &source, quality.as_deref());
        self.cancel_online_play_request();
        self.cancel_online_preload_tasks();
        let next_generation = self.online_play_request_generation.wrapping_add(1);
        if !self
            .pending_quality_resume
            .is_some_and(|(generation, _)| generation == next_generation)
        {
            self.pending_quality_resume = None;
        }
        self.online_play_request_generation = next_generation;
        let generation = self.online_play_request_generation;
        tracing::debug!(
            plugin = %route.plugin_id,
            provider = %route.provider_id,
            source = %source.source_id,
            generation,
            cache_hit = preloaded.is_some(),
            "在线音频切换已调度"
        );

        self.online_track_buffering = Some(source.source_id.clone());
        self.status = format!("正在切换在线音频：{title} · {artist}");
        // Keep PlayerSnapshot authoritative to the currently audible AudioEngine state while the
        // next remote source is still being resolved/materialized. Buffering is a separate request
        // state, not a transport state for audio that has not been accepted yet.
        self.notify_online_playlist_surface(cx);

        if let Some(cover_url) = &cover_url {
            crate::ui::image_cache::fetch_detached(cover_url);
        }

        if let Some(track) = preloaded {
            let track_id = track.id;
            let track_for_cache = track.clone();
            self.online_track_buffering = None;
            if self.play_prepared_remote_track(track, cx) {
                self.persist_online_playback_assets(
                    &track_for_cache,
                    &route,
                    &source,
                    &remote,
                    cover_url.as_deref(),
                );
                self.online_playback_meta
                    .insert(track_id, (route.clone(), source.clone(), cover_url.clone()));
                self.online_remote_tracks
                    .insert(track_id, (route.clone(), remote.clone()));
                self.prune_online_track_metadata();
                self.status = format!("正在播放在线音频：{title} · {artist}");
                if let Some(url) = cover_url {
                    self.fetch_online_artwork_for_track(track_id, url, cx);
                }
                self.fetch_online_lyrics_for_track(track_id, route, source, cx);
                self.schedule_online_playlist_prefetch(cx);
            } else {
                self.restore_online_playlist_after_failed_play(&route, &source);
            }
            return;
        }

        let route_for_prep = route.clone();
        let remote_for_prep = remote.clone();
        let remote_for_cache = remote.clone();
        let audio_cache = Arc::clone(&self.online_audio_cache);
        let audio_task = Tokio::spawn_result(cx, async move {
            audio_cache
                .prepare(route_for_prep, remote_for_prep, quality)
                .await
        });

        // Lyrics are independent of stream materialization. Start them at the same time instead of
        // serially waiting for a complete audio download. The task is owned by online_play_task, so
        // replacing/stopping playback cancels both requests together.
        let lyrics_route = route.clone();
        let lyrics_source = source.clone();
        let lyrics_cache = self.playback_cache.clone();
        let lyrics_task = Tokio::spawn_result(cx, async move {
            load_online_lyrics_cached_or_remote(lyrics_cache, lyrics_route, lyrics_source).await
        });

        self.online_play_task = Some(cx.spawn(async move |this, cx| {
            let played_track_id = match audio_task.await {
                Ok(track) => this
                    .update(cx, |app, cx| {
                        if app.online_play_request_generation != generation {
                            return None;
                        }
                        app.online_track_buffering = None;
                        let track_id = track.id;
                        let track_for_cache = track.clone();
                        if !app.play_prepared_remote_track(track, cx) {
                            app.restore_online_playlist_after_failed_play(&route, &source);
                            return None;
                        }

                        app.persist_online_playback_assets(
                            &track_for_cache,
                            &route,
                            &source,
                            &remote_for_cache,
                            cover_url.as_deref(),
                        );
                        app.online_playback_meta
                            .insert(track_id, (route.clone(), source.clone(), cover_url.clone()));
                        app.online_remote_tracks
                            .insert(track_id, (route.clone(), remote_for_cache.clone()));
                        app.prune_online_track_metadata();
                        app.status = format!("正在播放在线音频：{title} · {artist}");

                        if let Some(url) = cover_url.clone() {
                            app.fetch_online_artwork_for_track(track_id, url, cx);
                        }
                        app.schedule_online_playlist_prefetch(cx);
                        Some(track_id)
                    })
                    .ok()
                    .flatten(),
                Err(error) => {
                    let _ = this.update(cx, |app, cx| {
                        if app.online_play_request_generation != generation {
                            return;
                        }
                        app.online_track_buffering = None;
                        app.restore_online_playlist_after_failed_play(&route, &source);
                        tracing::warn!(
                            plugin = %route.plugin_id,
                            provider = %route.provider_id,
                            source = %source.source_id,
                            generation,
                            %error,
                            "在线音频准备失败：检查插件源解析、网络与缓存"
                        );
                        app.status = format!("播放失败：{error:#}");
                        cx.notify();
                    });
                    None
                }
            };

            let Some(track_id) = played_track_id else {
                // Dropping an unfinished gpui_tokio task cancels its Tokio future.
                drop(lyrics_task);
                return;
            };

            if let Ok(Some(document)) = lyrics_task.await {
                let _ = this.update(cx, |app, cx| {
                    if app.online_play_request_generation != generation {
                        return;
                    }
                    let same_source = app
                        .online_playback_meta
                        .get(&track_id)
                        .is_some_and(|(_, current_source, _)| current_source == &source);
                    if same_source {
                        app.cache_lyrics(track_id, document);
                        app.sync_lyrics_surfaces(track_id, cx);
                    }
                });
            }
        }));
    }

    pub(crate) fn fetch_online_artwork_for_track(
        &mut self,
        track_id: TrackId,
        url: String,
        cx: &mut Context<Self>,
    ) {
        if self.artworks.contains_key(&track_id)
            && self.online_artwork_loaded_urls.get(&track_id) == Some(&url)
        {
            return;
        }
        if self.online_artwork_requests.get(&track_id) == Some(&url) {
            // One in-flight URL per track, not one task per render.
            return;
        }
        self.online_artwork_requests.insert(track_id, url.clone());
        if self.artworks.remove(&track_id).is_some() {
            // Never display a previous cover for this ID while a replacement
            // URL is loading. The UI should show its neutral artwork fallback.
            self.artwork_palettes.remove(&track_id);
            self.artwork_ready.remove(&track_id);
            self.online_artwork_loaded_urls.remove(&track_id);
            if self
                .snapshot
                .current_track
                .as_ref()
                .is_some_and(|track| track.id == track_id)
            {
                self.sync_track_visual_surfaces(cx);
            }
        }
        let artwork_cache = self.artwork_cache.clone();
        let target_url = url.clone();
        let task = Tokio::spawn_result(cx, async move {
            if let Some(cache) = artwork_cache.clone() {
                let key = target_url.clone();
                let cached = tokio::task::spawn_blocking(move || cache.load_key(&key))
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))??;
                if let Some(art) = cached {
                    return Ok((art.png, art.palette));
                }
            }

            let cached_url = target_url.clone();
            let cached_bytes = tokio::task::spawn_blocking(move || {
                crate::ui::image_cache::load_disk_cached(&cached_url)
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
            if let Some(bytes) = cached_bytes {
                if let Some(cache) = artwork_cache.clone() {
                    let key = target_url.clone();
                    let cache_bytes = bytes.clone();
                    let art = tokio::task::spawn_blocking(move || {
                        cache.store(&key, cache_bytes.as_ref())
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))??;
                    return Ok((art.png, art.palette));
                }

                return tokio::task::spawn_blocking(move || {
                    let img = image::load_from_memory(bytes.as_ref())?;
                    let small = img.thumbnail(img.width().min(768), img.height().min(768));
                    let mut png_buf = Vec::new();
                    small.write_to(
                        &mut std::io::Cursor::new(&mut png_buf),
                        image::ImageFormat::Png,
                    )?;
                    let pal = crate::artwork::extract_palette(&small);
                    Ok::<_, anyhow::Error>((png_buf, pal))
                })
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            }

            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?;
            let bytes = client
                .get(&target_url)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await?
                .to_vec();

            if let Some(cache) = artwork_cache {
                let key = target_url;
                let art = tokio::task::spawn_blocking(move || cache.store(&key, &bytes))
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))??;
                Ok((art.png, art.palette))
            } else {
                tokio::task::spawn_blocking(move || {
                    let img = image::load_from_memory(&bytes)?;
                    let small = img.thumbnail(img.width().min(768), img.height().min(768));
                    let mut png_buf = Vec::new();
                    small.write_to(
                        &mut std::io::Cursor::new(&mut png_buf),
                        image::ImageFormat::Png,
                    )?;
                    let pal = crate::artwork::extract_palette(&small);
                    Ok::<_, anyhow::Error>((png_buf, pal))
                })
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?
            }
        });

        cx.spawn(async move |this, cx| -> Result<()> {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                // A rapid Next/Previous or provider metadata refresh can
                // finish an older HTTP request after the new song is selected.
                // An immutable TrackId must NEVER authorize stale URL bytes.
                if app.online_artwork_requests.get(&track_id) != Some(&url) {
                    return;
                }
                app.online_artwork_requests.remove(&track_id);
                let expected = app
                    .online_playback_meta
                    .get(&track_id)
                    .and_then(|(_, _, cover)| cover.as_deref())
                    .or_else(|| {
                        app.online_remote_tracks
                            .get(&track_id)
                            .and_then(|(_, remote)| remote.cover_url.as_deref())
                    });
                if expected != Some(url.as_str()) {
                    return;
                }
                match result {
                    Ok((png, pal)) => {
                        app.set_artwork_parts(track_id, png, Some(pal));
                        app.online_artwork_loaded_urls.insert(track_id, url.clone());
                        if app
                            .snapshot
                            .current_track
                            .as_ref()
                            .is_some_and(|track| track.id == track_id)
                        {
                            app.sync_track_visual_surfaces(cx);
                        } else {
                            cx.notify();
                        }
                    }
                    Err(error) => {
                        tracing::debug!(track_id, %error, "Remote artwork fetch failed");
                    }
                }
            });
            Ok(())
        })
        .detach();
    }

    pub(crate) fn fetch_online_lyrics_for_track(
        &mut self,
        track_id: TrackId,
        route: crate::plugin::abi::PluginRoute,
        source: crate::plugin::abi::SourceTrackRef,
        cx: &mut Context<Self>,
    ) {
        if self.lyrics.contains_key(&track_id) {
            return;
        }
        let playback_cache = self.playback_cache.clone();
        let task = Tokio::spawn_result(cx, async move {
            load_online_lyrics_cached_or_remote(playback_cache, route, source).await
        });

        cx.spawn(async move |this, cx| -> Result<()> {
            if let Ok(Some(document)) = task.await {
                let _ = this.update(cx, |app, cx| {
                    app.cache_lyrics(track_id, document);
                    app.sync_lyrics_surfaces(track_id, cx);
                });
            }
            Ok(())
        })
        .detach();
    }

    pub(crate) fn load_and_play_online_playlist(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        collection: crate::plugin::abi::MediaCollectionRef,
        playlist_title: String,
        cx: &mut Context<Self>,
    ) {
        self.status = crate::i18n::text("ui-loading-playlist-tracks-fe60ab","正在加载歌单歌曲...").into();
        cx.notify();

        let task = Tokio::spawn_result(cx, async move {
            let frontend =
                crate::plugin::frontend::global().ok_or_else(|| anyhow!(crate::i18n::text("ui-plugin-frontend-is-not-initialized-134bdd", "插件前端尚未初始化")))?;
            let tracks = frontend
                .collection_tracks(&route, &collection, 0, 50)
                .await?;
            Ok((route, tracks))
        });

        cx.spawn(async move |this, cx| match task.await {
            Ok((route, tracks)) => {
                if let Some(first) = tracks.first() {
                    let first_title = first.title.clone();
                    let _ = this.update(cx, |app, cx| {
                        app.status = format!("正在播放歌单，首曲：{first_title}");
                        app.play_online_playlist_track(route, playlist_title, tracks, 0, cx);
                    });
                }
            }
            Err(err) => {
                let _ = this.update(cx, |app, cx| {
                    app.status = format!("加载歌单失败：{err:#}");
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn prefetch_online_playlist_images(data: &OnlinePlaylistViewData, cx: &mut Context<Self>) {
        let mut urls = Vec::with_capacity(data.tracks.len().saturating_add(1));
        if let Some(url) = data.cover_url.as_ref().filter(|url| !url.trim().is_empty()) {
            urls.push(url.clone());
        }
        urls.extend(
            data.tracks
                .iter()
                .filter_map(|track| track.cover_url.as_ref())
                .filter(|url| !url.trim().is_empty())
                .cloned(),
        );
        crate::ui::image_cache::prefetch_urls(urls, cx);
    }

    pub(crate) fn notify_home_surface(&mut self, cx: &mut Context<Self>) {
        if self.page == AppPage::Home
            && let Some(page) = self.home_page.clone()
        {
            page.update(cx, |_, page_cx| page_cx.notify());
        }
    }

    pub(crate) fn notify_library_surface(&mut self, cx: &mut Context<Self>) {
        if matches!(self.page, AppPage::Library | AppPage::Search)
            && let Some(page) = self.library_page.clone()
        {
            page.update(cx, |_, page_cx| page_cx.notify());
        }
    }

    fn notify_current_content_surface(&mut self, cx: &mut Context<Self>) {
        if self.queue_drawer_open {
            cx.notify();
        }
        match self.page {
            AppPage::Home => self.notify_home_surface(cx),
            AppPage::Library | AppPage::Search => self.notify_library_surface(cx),
            AppPage::OnlinePlaylist => self.notify_online_playlist_surface(cx),
            _ => {}
        }
    }

    pub(crate) fn notify_online_playlist_surface(&mut self, cx: &mut Context<Self>) {
        if self.page == AppPage::OnlinePlaylist
            && let Some(page) = self.online_playlist_page.clone()
        {
            page.update(cx, |_, page_cx| page_cx.notify());
            return;
        }
        // The page entity is materialized by the root. Fall back only during the first navigation
        // frame; steady-state playlist interactions stay isolated to OnlinePlaylistPage.
        cx.notify();
    }

    pub(crate) fn show_online_playlist_detail(
        &mut self,
        data: OnlinePlaylistViewData,
        cx: &mut Context<Self>,
    ) {
        let same_playlist = self.base_page() == AppPage::OnlinePlaylist
            && self.active_online_playlist.as_ref().is_some_and(|current| {
                current.title == data.title && same_online_route(&current.route, &data.route)
            });
        if !same_playlist {
            self.remember_navigation();
        }
        Self::prefetch_online_playlist_images(&data, cx);
        let identity = (
            data.route.plugin_id.clone(),
            data.route.provider_id.clone(),
            data.route.account_id.clone(),
            data.title.clone(),
        );
        if self.online_playlist_list_identity.as_ref() != Some(&identity) {
            self.online_playlist_list_identity = Some(identity);
            self.online_playlist_list.reset(0);
            self.online_playlist_scroll_grab = None;
        }
        let liked_route = data.route.clone();
        let is_liked_placeholder = data.title == crate::i18n::text("ui-liked-songs-ce676b","我喜欢的音乐") && data.loading;
        self.active_online_playlist = Some(data);
        if !is_liked_placeholder {
            self.refresh_online_likes_for_route(liked_route, false, cx);
        }
        self.online_playlist_request_generation =
            self.online_playlist_request_generation.wrapping_add(1);
        self.online_playlist_view_revision = self.online_playlist_view_revision.wrapping_add(1);
        self.display_base_page(AppPage::OnlinePlaylist, cx);
    }

    pub(crate) fn toggle_online_playlist_sort(
        &mut self,
        key: OnlinePlaylistSortKey,
        cx: &mut Context<Self>,
    ) {
        self.online_playlist_sort = Some(SortState::next_with_initial(
            self.online_playlist_sort,
            key,
            key.initial_direction(),
        ));
        self.online_playlist_list
            .scroll_to(gpui::ListOffset::default());
        self.notify_online_playlist_surface(cx);
    }


    pub(crate) fn load_and_show_online_playlist(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        collection: crate::plugin::abi::MediaCollectionRef,
        title: String,
        subtitle: String,
        cover_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let cache_key = crate::online_cache::scoped_playlist_key(
            "collection",
            &route,
            &format!("{:?}:{}", collection.kind, collection.source_id),
        );
        let placeholder = OnlinePlaylistViewData {
            title,
            subtitle,
            cover_url,
            tracks: Vec::new(),
            loading: true,
            route,
        };
        let mut fresh = placeholder.clone();
        self.load_cached_online_playlist(
            cache_key,
            placeholder,
            async move {
                let frontend = crate::plugin::frontend::global()
                    .ok_or_else(|| anyhow!("plugin frontend unavailable"))?;
                fresh.tracks = frontend
                    .collection_tracks(&fresh.route, &collection, 0, 100)
                    .await?;
                fresh.loading = false;
                Ok(fresh)
            },
            cx,
        );
    }

    fn load_cached_online_playlist(
        &mut self,
        cache_key: String,
        placeholder: OnlinePlaylistViewData,
        fetch: impl Future<Output = Result<OnlinePlaylistViewData>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let route = placeholder.route.clone();
        self.show_online_playlist_detail(placeholder, cx);
        let generation = self.online_playlist_request_generation;
        let reader = self.online_cache.playlist_views();
        cx.spawn(async move |this, cx| -> Result<()> {
            if let Some(reader) = reader {
                let key = cache_key.clone();
                let cached = Tokio::spawn_result(cx, async move {
                    tokio::task::spawn_blocking(move || reader.read(&key, &route)).await?
                })
                .await;
                match cached {
                    Ok(Some((view, fresh))) => {
                        let still_active = this.update(cx, |app, cx| {
                            app.apply_online_playlist_result(
                                generation,
                                OnlinePlaylistViewData {
                                    title: view.title,
                                    subtitle: view.subtitle,
                                    cover_url: view.cover_url,
                                    tracks: view.tracks,
                                    loading: false,
                                    route: view.route,
                                },
                                cx,
                            )
                        })?;
                        if fresh || !still_active {
                            return Ok(());
                        }
                    }
                    Err(error) => tracing::debug!(%error, "在线歌单缓存不可用"),
                    Ok(None) => {}
                }
            }
            if !this.update(cx, |app, _| {
                app.online_playlist_request_generation == generation
            })? {
                return Ok(());
            }
            let result = Tokio::spawn_result(cx, fetch).await;
            this.update(cx, |app, cx| {
                if app.online_playlist_request_generation != generation {
                    return;
                }
                match result {
                    Ok(data) => {
                        app.cache_online_playlist_view(cache_key, &data);
                        app.apply_online_playlist_result(generation, data, cx);
                    }
                    Err(error) => {
                        if let Some(data) = &mut app.active_online_playlist {
                            data.loading = false;
                        }
                        app.status = format!("加载歌单失败：{error:#}");
                        app.notify_online_playlist_surface(cx);
                    }
                }
            })?;
            Ok(())
        })
        .detach();
    }

    fn apply_online_playlist_result(
        &mut self,
        generation: u64,
        data: OnlinePlaylistViewData,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.online_playlist_request_generation != generation {
            return false;
        }
        if self.active_online_playlist.as_ref().is_some_and(|active| {
            !active.loading
                && active.title == data.title
                && active.subtitle == data.subtitle
                && active.cover_url == data.cover_url
                && active.tracks == data.tracks
                && same_online_route(&active.route, &data.route)
        }) {
            return true;
        }
        for entry in self.navigation_history.iter_mut() {
            if entry.page == AppPage::OnlinePlaylist && entry.playlist_request == generation {
                entry.playlist = Some(data.clone());
            }
        }
        Self::prefetch_online_playlist_images(&data, cx);
        if self
            .active_online_playlist
            .as_ref()
            .is_some_and(|active| active.loading && active.tracks.is_empty())
        {
            self.focus_online_playlist_on_current(&data);
        }
        self.active_online_playlist = Some(data);
        self.online_playlist_view_revision = self.online_playlist_view_revision.wrapping_add(1);
        self.notify_online_playlist_surface(cx);
        true
    }

    fn show_daily_recommendations_playlist(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        tracks: &[crate::plugin::abi::RemoteTrack],
        cx: &mut Context<Self>,
    ) {
        self.show_online_playlist_detail(
            OnlinePlaylistViewData {
                title: crate::i18n::text("ui-daily-mix-b6e237", "每日歌曲推荐").into(),
                subtitle: String::new(),
                cover_url: tracks.first().and_then(|track| track.cover_url.clone()),
                tracks: tracks.to_vec(),
                loading: false,
                route,
            },
            cx,
        );
    }

    pub(crate) fn load_and_show_user_favorite_playlist(&mut self, cx: &mut Context<Self>) {
        if !self.online_authenticated {
            self.status = crate::i18n::text("ui-sign-in-to-the-music-service-to-see-the-acco-0ba84f", "请先登录相应音乐平台以查看该账号的喜欢歌曲").into();
            self.open_modal(super::components::modal::GlobalModal::ServiceAuth, cx);
            return;
        }

        let route = self
            .online_route
            .clone()
            .unwrap_or_else(|| crate::ui::home::fallback_online_route(self));
        let cached_tracks = self
            .config
            .online_liked_tracks
            .iter()
            .filter(|saved| same_online_route(&saved.route, &route))
            .map(|saved| saved.track.clone())
            .collect::<Vec<_>>();
        self.show_online_playlist_detail(
            OnlinePlaylistViewData {
                title: crate::i18n::text("ui-liked-songs-ce676b","我喜欢的音乐").into(),
                subtitle: format!("{} 平台账号收藏", route.provider_id),
                cover_url: cached_tracks
                    .first()
                    .and_then(|track| track.cover_url.clone()),
                tracks: cached_tracks,
                loading: true,
                route: route.clone(),
            },
            cx,
        );

        // Never guess that the first user playlist is a "liked songs"
        // collection: the host calls the provider's exact liked_tracks API.
        let epoch = self.online_like_session_generation;
        let request_generation = self.online_playlist_request_generation;
        let failed_route = route.clone();
        let task = Tokio::spawn_result(cx, async move {
            let tracks = super::favorite_sync::read_complete(&route).await?;
            Ok((route, tracks))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                if epoch != app.online_like_session_generation
                    || request_generation != app.online_playlist_request_generation
                {
                    return;
                }
                match result {
                    Ok((route, tracks)) => {
                        app.accept_verified_online_likes(&route, tracks, cx);
                        if let Some(view) = app.active_online_playlist.as_ref().filter(|view| {
                            same_online_route(&view.route, &route) && view.title == crate::i18n::text("ui-liked-songs-ce676b","我喜欢的音乐")
                        }) {
                            app.focus_online_playlist_on_current(view);
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        if let Some(view) = app.active_online_playlist.as_mut()
                            && same_online_route(&view.route, &failed_route)
                            && view.title == crate::i18n::text("ui-liked-songs-ce676b","我喜欢的音乐")
                        {
                            view.loading = false;
                        }
                        app.status = format!("读取当前平台账号红心失败：{error:#}");
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn load_and_show_cloud_library(&mut self, cx: &mut Context<Self>) {
        if !self.online_authenticated {
            self.status = crate::i18n::text(
                "ui-sign-in-to-netease-to-view-your-cloud-librar-b4c751",
                "请先登录网易云音乐以查看云盘",
            )
            .into();
            self.open_modal(super::components::modal::GlobalModal::ServiceAuth, cx);
            return;
        }
        let Some(route) = crate::plugin::frontend::global()
            .and_then(|frontend| {
                frontend
                    .plan(
                        crate::plugin::abi::ServiceKind::CloudLibrary,
                        &Default::default(),
                    )
                    .ok()
            })
            .and_then(|plan| {
                self.online_route
                    .as_ref()
                    .and_then(|selected| {
                        plan.eligible_routes
                            .iter()
                            .find(|route| same_online_route(route, selected))
                            .cloned()
                    })
                    .or_else(|| plan.eligible_routes.into_iter().next())
            })
        else {
            self.status = crate::i18n::text(
                "ui-sign-in-to-netease-to-view-your-cloud-librar-b4c751",
                "请先登录网易云音乐以查看云盘",
            )
            .into();
            cx.notify();
            return;
        };
        let cache_key = crate::online_cache::scoped_playlist_key("cloud", &route, "library");
        let placeholder = OnlinePlaylistViewData {
            title: crate::i18n::text("ui-my-music-cloud-6abf4a", "我的音乐网盘").into(),
            subtitle: crate::i18n::text(
                "ui-netease-cloud-music-cloud-tracks-e1683b",
                "网易云音乐云盘曲目",
            )
            .into(),
            cover_url: None,
            tracks: Vec::new(),
            loading: true,
            route,
        };
        let mut fresh = placeholder.clone();
        self.load_cached_online_playlist(
            cache_key,
            placeholder,
            async move {
                let frontend = crate::plugin::frontend::global()
                    .ok_or_else(|| anyhow!("plugin frontend unavailable"))?;
                fresh.tracks = frontend
                    .cloud_library_for_route(&fresh.route, 0, 100)
                    .await?;
                fresh.subtitle = format!("共收录 {} 首云盘曲目", fresh.tracks.len());
                fresh.loading = false;
                Ok(fresh)
            },
            cx,
        );
    }

    pub(crate) fn play_online_playlist_track(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        playlist_title: String,
        tracks: Vec<crate::plugin::abi::RemoteTrack>,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        self.play_online_playlist_track_shared(route, playlist_title, tracks.into(), index, cx);
    }

    /// Play a row from the online search result list with the result list as
    /// the playback queue. Without this, a search result started as a lone
    /// track and Next/Previous had no surrounding context to advance into.
    pub(crate) fn play_online_search_result(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        track: crate::plugin::abi::RemoteTrack,
        cx: &mut Context<Self>,
    ) {
        if let Some(tracks) = online_search_queue_tracks(&self.online_search_results, &route)
            && let Some(index) = tracks.iter().position(|candidate| candidate.source == track.source)
        {
            self.play_online_playlist_track_shared(route, crate::i18n::text("ui-online-search-87a211","在线搜索").into(), tracks, index, cx);
        } else {
            self.play_online_remote_track(route, track, cx);
        }
    }

    pub(crate) fn play_online_playlist_track_shared(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        playlist_title: String,
        tracks: Arc<[crate::plugin::abi::RemoteTrack]>,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(track) = tracks.get(index).cloned() {
            if self.online_track_buffering.is_none() {
                self.online_playlist_rollback =
                    self.online_playlist_queue.clone().filter(|queue| {
                        self.current_online_source_for_route(&queue.route)
                            .is_some_and(|source| {
                                queue.tracks.iter().any(|track| &track.source == source)
                            })
                    });
            }
            self.online_playlist_queue = Some(OnlinePlaylistQueue {
                route: route.clone(),
                playlist_title,
                tracks,
                current_index: index,
            });
            self.play_online_remote_track(route, track, cx);
        }
    }

    pub(crate) fn play_online_playlist_all(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        playlist_title: String,
        tracks: Arc<[crate::plugin::abi::RemoteTrack]>,
        first: crate::plugin::abi::RemoteTrack,
        cx: &mut Context<Self>,
    ) {
        let index = tracks
            .iter()
            .position(|t| t.source.source_id == first.source.source_id)
            .unwrap_or(0);
        self.play_online_playlist_track_shared(route, playlist_title, tracks, index, cx);
    }

    pub(crate) fn open_context_menu(
        &mut self,
        pos: gpui::Point<gpui::Pixels>,
        title: String,
        target: super::components::modal::ContextMenuTarget,
        cx: &mut Context<Self>,
    ) {
        use super::components::modal::{
            ContextMenuAction, ContextMenuData, ContextMenuItem, ContextMenuTarget,
        };
        let items = match &target {
            ContextMenuTarget::DailyRecommendations { .. } | ContextMenuTarget::OnlinePlaylist { .. } => {
                vec![
                    ContextMenuItem {
                        label: crate::i18n::text("ui-view-list-92d68e","查看列表").into(),
                        icon: icon!(eye),
                        action: ContextMenuAction::ViewList,
                    },
                    ContextMenuItem {
                        label: crate::i18n::text("ui-play-c33961","播放").into(),
                        icon: icon!(play),
                        action: ContextMenuAction::Play,
                    },
                    ContextMenuItem {
                        label: crate::i18n::text("ui-play-next-94ca0a","下一首播放").into(),
                        icon: icon!(list_plus),
                        action: ContextMenuAction::PlayNext,
                    },
                    ContextMenuItem {
                        label: crate::i18n::text("ui-add-to-queue-d5094c","添加到播放清单").into(),
                        icon: icon!(list_music),
                        action: ContextMenuAction::AddToQueue,
                    },
                    ContextMenuItem {
                        label: crate::i18n::text("ui-download-all-7891f1","下载全部").into(),
                        icon: icon!(download),
                        action: ContextMenuAction::DownloadAll,
                    },
                ]
            }
            ContextMenuTarget::OnlineTrack { .. } => vec![
                ContextMenuItem {
                    label: crate::i18n::text("ui-play-c33961","播放").into(),
                    icon: icon!(play),
                    action: ContextMenuAction::Play,
                },
                ContextMenuItem {
                    label: crate::i18n::text("ui-play-next-94ca0a","下一首播放").into(),
                    icon: icon!(list_plus),
                    action: ContextMenuAction::PlayNext,
                },
                ContextMenuItem {
                    label: crate::i18n::text("ui-add-to-queue-d5094c","添加到播放清单").into(),
                    icon: icon!(list_music),
                    action: ContextMenuAction::AddToQueue,
                },
                ContextMenuItem {
                    label: crate::i18n::text("ui-download-4673a2","下载").into(),
                    icon: icon!(download),
                    action: ContextMenuAction::DownloadAll,
                },
            ],
        };

        self.open_modal(
            super::components::modal::GlobalModal::ContextMenu(Box::new(ContextMenuData {
                position: pos,
                title,
                items,
                target,
            })),
            cx,
        );
    }

    pub(crate) fn execute_context_menu_action(
        &mut self,
        action: &super::components::modal::ContextMenuAction,
        target: &super::components::modal::ContextMenuTarget,
        cx: &mut Context<Self>,
    ) {
        use super::components::modal::{ContextMenuAction, ContextMenuTarget};
        match (action, target) {
            (ContextMenuAction::ViewList, ContextMenuTarget::DailyRecommendations { route, tracks }) => {
                self.show_daily_recommendations_playlist(route.clone(), tracks, cx);
            }
            (
                ContextMenuAction::ViewList,
                ContextMenuTarget::OnlinePlaylist {
                    route,
                    collection,
                    title,
                    subtitle,
                    cover_url,
                },
            ) => {
                self.load_and_show_online_playlist(
                    route.clone(),
                    collection.clone(),
                    title.clone(),
                    subtitle.clone(),
                    cover_url.clone(),
                    cx,
                );
            }
            (ContextMenuAction::Play, ContextMenuTarget::DailyRecommendations { route, tracks }) => {
                self.play_online_playlist_track_shared(
                    route.clone(),
                    crate::i18n::text("ui-daily-mix-b6e237", "每日歌曲推荐").into(),
                    tracks.clone(),
                    0,
                    cx,
                );
            }
            (
                ContextMenuAction::Play,
                ContextMenuTarget::OnlinePlaylist {
                    route,
                    collection,
                    title,
                    ..
                },
            ) => {
                self.load_and_play_online_playlist(
                    route.clone(),
                    collection.clone(),
                    title.clone(),
                    cx,
                );
            }
            (ContextMenuAction::Play, ContextMenuTarget::OnlineTrack { route, track }) => {
                self.play_online_remote_track(route.clone(), track.clone(), cx);
            }
            (ContextMenuAction::PlayNext, ContextMenuTarget::DailyRecommendations { route, tracks }) => {
                let mut added_ids = Vec::new();
                for t in tracks.iter() {
                    let prepared = self.ensure_track_for_remote(route, t);
                    added_ids.push(prepared.id);
                }
                for id in added_ids.into_iter().rev() {
                    self.insert_next_in_queue(id, cx);
                }
                self.status = "已将每日推荐添加到下一首播放".into();
                cx.notify();
            }
            (ContextMenuAction::AddToQueue, ContextMenuTarget::DailyRecommendations { route, tracks }) => {
                for t in tracks.iter() {
                    let prepared = self.ensure_track_for_remote(route, t);
                    self.add_to_queue(prepared.id, cx);
                }
                self.status = "已将每日推荐添加到播放清单".into();
                cx.notify();
            }
            (
                ContextMenuAction::PlayNext,
                ContextMenuTarget::OnlinePlaylist {
                    route,
                    collection,
                    title,
                    ..
                },
            ) => {
                let c_title = title.clone();
                let c_route = route.clone();
                let c_col = collection.clone();
                let task = Tokio::spawn_result(cx, async move {
                    let frontend = crate::plugin::frontend::global()
                        .ok_or_else(|| anyhow!(crate::i18n::text("ui-plugin-frontend-is-not-initialized-134bdd", "插件前端尚未初始化")))?;
                    let tracks = frontend.collection_tracks(&c_route, &c_col, 0, 100).await?;
                    Ok((c_route, tracks))
                });
                cx.spawn(async move |this, cx| {
                    if let Ok((r, tracks)) = task.await {
                        let _ = this.update(cx, |app, cx| {
                            let mut added_ids = Vec::new();
                            for t in &tracks {
                                let prep = app.ensure_track_for_remote(&r, t);
                                added_ids.push(prep.id);
                            }
                            for id in added_ids.into_iter().rev() {
                                app.insert_next_in_queue(id, cx);
                            }
                            app.status = format!("已将歌单《{c_title}》添加到下一首播放");
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            (
                ContextMenuAction::AddToQueue,
                ContextMenuTarget::OnlinePlaylist {
                    route,
                    collection,
                    title,
                    ..
                },
            ) => {
                let c_title = title.clone();
                let c_route = route.clone();
                let c_col = collection.clone();
                let task = Tokio::spawn_result(cx, async move {
                    let frontend = crate::plugin::frontend::global()
                        .ok_or_else(|| anyhow!(crate::i18n::text("ui-plugin-frontend-is-not-initialized-134bdd", "插件前端尚未初始化")))?;
                    let tracks = frontend.collection_tracks(&c_route, &c_col, 0, 100).await?;
                    Ok((c_route, tracks))
                });
                cx.spawn(async move |this, cx| {
                    if let Ok((r, tracks)) = task.await {
                        let _ = this.update(cx, |app, cx| {
                            for t in &tracks {
                                let prep = app.ensure_track_for_remote(&r, t);
                                app.add_to_queue(prep.id, cx);
                            }
                            app.status = format!("已将歌单《{c_title}》添加到播放清单");
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            (ContextMenuAction::PlayNext, ContextMenuTarget::OnlineTrack { route, track }) => {
                let prepared = self.ensure_track_for_remote(route, track);
                self.insert_next_in_queue(prepared.id, cx);
                self.status = format!("已将《{}》添加到下一首播放", track.title);
                cx.notify();
            }
            (ContextMenuAction::AddToQueue, ContextMenuTarget::OnlineTrack { route, track }) => {
                let prepared = self.ensure_track_for_remote(route, track);
                self.add_to_queue(prepared.id, cx);
                self.status = format!("已将《{}》添加到播放清单", track.title);
                cx.notify();
            }
            (ContextMenuAction::DownloadAll, _) => self.report_download_unavailable(cx),
            _ => {}
        }
    }

    pub(crate) fn report_download_unavailable(&mut self, cx: &mut Context<Self>) {
        self.show_toast(
            ToastKind::Info,
            crate::i18n::text("storage-download-unavailable", "暂不支持下载"),
            crate::i18n::text("storage-download-unavailable-detail", "此来源没有提供可保存的下载文件。在线播放缓存不会导出到下载目录。"),
            cx,
        );
    }

    pub(crate) fn ensure_search_input(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<crate::ui::components::input::HostTextInput> {
        if let Some(input) = &self.search_input {
            return input.clone();
        }
        crate::ui::components::input::ensure_initialized(cx);
        let parent = cx.entity().downgrade();
        let parent_commit = parent.clone();
        let commit: crate::ui::components::input::HostTextInputCommitHandler =
            std::rc::Rc::new(move |val: String, _window, cx| {
                // Enter runs inside the input entity's update. Applying the query
                // can set the input value; defer until GPUI releases that entity.
                let parent = parent_commit.clone();
                cx.defer(move |cx| {
                    let _ = parent.update(cx, |this, cx| this.apply_search_query(val, cx));
                });
            });
        let on_change: crate::ui::components::input::HostTextInputCommitHandler =
            std::rc::Rc::new(move |val: String, _window, cx| {
                let _ = parent.update(cx, |this, cx| this.set_search_query(val, cx));
            });
        let initial_val = self.search.clone();
        let input = cx.new(move |cx| {
            crate::ui::components::input::HostTextInput::new(
                cx,
                initial_val,
                crate::i18n::text("ui-search-music-09cb1b","搜索音乐"),
                false,
                commit,
            )
            .with_on_change(on_change)
            .with_toolbar_search()
        });
        self.search_input = Some(input.clone());
        input
    }

    fn remember_search(&mut self, query: &str) {
        let query = query.trim();
        if query.is_empty() || query.len() > 256 {
            return;
        }
        self.config
            .search_history
            .retain(|existing| !existing.eq_ignore_ascii_case(query));
        self.config.search_history.insert(0, query.to_string());
        self.config.search_history.truncate(20);
        for entry in self.warm_searches.iter().filter(|entry| entry.query == query) {
            self.online_cache.remember_search(entry.clone());
        }
        self.save_config();
    }

    fn set_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        let open_search = self.base_page() != AppPage::Search && !query.trim().is_empty();
        let changed = self.search != query;
        if open_search {
            self.remember_navigation();
            self.search_scope = SearchScope::Online;
        }
        self.search = query.clone();
        if open_search {
            self.display_base_page(AppPage::Search, cx);
        }
        if changed || open_search {
            self.trigger_online_search(query, cx);
        }
    }

    pub(crate) fn apply_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        let retry = self.page == AppPage::Search && self.search == query && !self.online_search_loading
            && (self.online_search_failed || !self.online_search_failed_providers.is_empty());
        self.set_search_query(query.clone(), cx);
        if retry {
            self.trigger_online_search(query.clone(), cx);
        }
        if let Some(input) = &self.search_input {
            input.update(cx, |input, cx| {
                if input.value() != query {
                    input.set_value(query.clone(), cx);
                }
            });
        }
        self.remember_search(&query);
        cx.notify();
    }

    pub(crate) fn toggle_search_scope_menu(&mut self, cx: &mut Context<Self>) {
        self.search_scope_dropdown_open = !self.search_scope_dropdown_open;
        self.notify_library_surface(cx);
    }

    pub(crate) fn select_search_scope(&mut self, scope: SearchScope, cx: &mut Context<Self>) {
        let changed = self.search_scope != scope;
        self.search_scope = scope;
        self.search_scope_dropdown_open = false;
        if changed {
            self.trigger_online_search(self.search.clone(), cx);
        } else {
            self.notify_library_surface(cx);
        }
    }

    pub(crate) fn clear_search_history(&mut self, cx: &mut Context<Self>) {
        self.config.search_history.clear();
        self.online_cache.clear_searches();
        self.warm_searches.clear();
        self.online_search_generation = self.online_search_generation.wrapping_add(1);
        self.online_search_loading = false;
        self.save_config();
        cx.notify();
    }

    pub(crate) fn clear_search(&mut self, cx: &mut Context<Self>) {
        if self.base_page() == AppPage::Search && self.navigation_history.has_previous() {
            self.navigate_back(cx);
            return;
        }
        self.set_search_query(String::new(), cx);
        self.search_active = false;
        self.search_scope_dropdown_open = false;
        if let Some(input) = &self.search_input {
            input.update(cx, |this, cx| this.set_value("", cx));
        }
        cx.notify();
    }

    /// Whether a text input (search box, plugin fields) currently holds window focus. Global
    /// transport shortcuts must yield to caret keys while typing.
    fn typing_in_text_input(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.search_input.as_ref().is_some_and(|input| {
            let handle = input.read(cx).focus_handle(cx);
            handle.contains_focused(window, cx)
        })
    }

    fn apply_warm_catalog(&mut self, catalog: Option<WarmCatalog>) {
        if let Some(catalog) = catalog {
            self.online_daily_tracks = catalog.daily_tracks.into();
            self.online_playlists = catalog.recommended_playlists;
            self.online_new_tracks = catalog.new_tracks;
            tracing::debug!(target: "yinqidao_plugin_perf", "discovery cache hit");
        } else {
            self.online_daily_tracks = Vec::new().into();
            self.online_playlists.clear();
            self.online_new_tracks.clear();
        }
    }

    pub(crate) fn switch_online_route(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        cx: &mut Context<Self>,
    ) {
        if self
            .online_route
            .as_ref()
            .is_some_and(|current| same_online_route(current, &route))
        {
            return;
        }
        self.online_route = Some(route.clone());
        if let Ok(services) = crate::plugin::accounts::service_summaries() {
            self.sync_home_sources(&services);
        }
        if self.page == AppPage::Home {
            self.refresh_home_other_sources(cx);
        }
        self.online_recommendation_generation = self.online_recommendation_generation.wrapping_add(1);
        let catalog = self.online_cache.select_route(route);
        let fresh = catalog.as_ref().is_some_and(WarmCatalog::is_fresh);
        self.apply_warm_catalog(catalog);
        self.bump_ui_content_revision();
        self.home_carousel_index = 0;
        self.home_carousel_motion = home::CarouselMotion::default();
        self.home_playlist_index = 0;
        self.home_playlist_motion = home::CarouselMotion::default();
        self.set_home_feature_hover(None);
        self.home_feature_previews.clear();
        self.home_feature_preview_loading.clear();
        self.online_recommendations_loading = false;
        if self.page == AppPage::OnlinePlaylist {
            self.show_page(AppPage::Home, cx);
        }
        if !fresh {
            self.refresh_online_recommendations(cx);
        }
        cx.notify();
    }

    pub(crate) fn set_home_feature_hover(&mut self, next: Option<usize>) -> bool {
        if self.home_feature_hovered == next {
            return false;
        }
        self.home_feature_hovered = next;
        let reduced = theme::prefers_reduced_motion();
        for (index, motion) in self.home_feature_motion.iter_mut().enumerate() {
            let visible = next == Some(index);
            if reduced {
                motion.jump_to(visible);
            } else {
                motion.set_target(visible);
            }
        }
        true
    }

    pub(crate) fn ensure_feature_preview(
        &mut self,
        route: crate::plugin::abi::PluginRoute,
        collection: crate::plugin::abi::MediaCollectionRef,
        cx: &mut Context<Self>,
    ) {
        let key = home::discovery::preview_key(&route, &collection);
        if self.home_feature_previews.contains_key(&key)
            || !self.home_feature_preview_loading.insert(key.clone())
        {
            return;
        }
        let generation = self.online_recommendation_generation;
        let task = Tokio::spawn_result(cx, async move {
            let frontend = crate::plugin::frontend::global()
                .ok_or_else(|| anyhow::anyhow!(crate::i18n::text("ui-plugin-frontend-is-not-initialized-134bdd", "插件前端尚未初始化")))?;
            let tracks = frontend
                .collection_tracks(&route, &collection, 0, 3)
                .await?;
            Ok(tracks)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                if app.online_recommendation_generation != generation { return; }
                app.home_feature_preview_loading.remove(&key);
                if let Ok(tracks) = result {
                    if app.home_feature_previews.len() >= 24 {
                        app.home_feature_previews.clear();
                    }
                    app.home_feature_previews.insert(key, tracks);
                    app.home_sources_revision = app.home_sources_revision.wrapping_add(1);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn feature_preview(
        &self,
        route: &crate::plugin::abi::PluginRoute,
        collection: &crate::plugin::abi::MediaCollectionRef,
    ) -> Option<&[crate::plugin::abi::RemoteTrack]> {
        self.home_feature_previews.get(&home::discovery::preview_key(route, collection)).map(Vec::as_slice)
    }

    pub(crate) fn refresh_saved_online_playlists(&mut self, force: bool, cx: &mut Context<Self>) {
        self.online_playlist_sync_generation = self.online_playlist_sync_generation.wrapping_add(1);
        let generation = self.online_playlist_sync_generation;
        let stale = if force {
            self.online_playlist_accounts.clone()
        } else {
            self.online_cache.stale_playlist_accounts(&self.online_playlist_accounts)
        };
        if stale.is_empty() {
            return;
        }
        let task = Tokio::spawn_result(cx, async move {
            let frontend = crate::plugin::frontend::global()
                .ok_or_else(|| anyhow::anyhow!("plugin frontend unavailable"))?;
            frontend.playlists_for_routes(&Default::default(), Some(&stale)).await
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = task.await else { return; };
            let _ = this.update(cx, |app, cx| {
                if app.online_playlist_sync_generation != generation {
                    return;
                }
                tracing::debug!(
                    target: "yinqidao_plugin_perf",
                    successful_accounts = result.batches.len(),
                    failed_accounts = result.failures.len(),
                    task_errors = result.task_errors.len(),
                    "saved playlists sync"
                );
                // Each successful account commits independently. A network/validation failure
                // produces no batch; it never becomes an authoritative empty index.
                let snapshots = result.batches.into_iter().filter(|batch| {
                    app.online_playlist_accounts.iter().any(|route| same_online_route(route, &batch.route))
                }).map(|batch| (batch.route, batch.playlists)).collect();
                if !app.online_cache.replace_saved_playlists(snapshots) {
                    return;
                }
                app.online_user_playlists = app.online_cache.saved_playlists(&app.online_playlist_accounts);
                app.bump_ui_content_revision();
                cx.notify();
            });
        }).detach();
    }

    pub(crate) fn refresh_after_service_auth(&mut self, cx: &mut Context<Self>) {
        // Older discovery requests belong to the pre-login session and must not win the race.
        self.online_recommendation_generation = self.online_recommendation_generation.wrapping_add(1);
        self.online_recommendations_loading = false;
        self.sync_online_service_state(cx);
        self.refresh_discovery(true, cx);
    }

    pub(crate) fn refresh_online_recommendations(&mut self, cx: &mut Context<Self>) {
        self.refresh_discovery(false, cx);
    }

    pub(crate) fn refresh_discovery(&mut self, force: bool, cx: &mut Context<Self>) {
        if force {
            self.online_recommendations_failed = false;
        }
        if force && self.page == AppPage::Home {
            self.home_source_attempts.retain(|key| self.home_source_pending.contains(key));
            self.refresh_home_other_sources(cx);
        }
        if !self.online_authenticated {
            self.online_recommendation_generation = self.online_recommendation_generation.wrapping_add(1);
            self.online_daily_tracks = Vec::new().into();
            self.online_playlists.clear();
            self.online_new_tracks.clear();
            self.online_route = None;
            self.online_recommendations_loading = false;
            cx.notify();
            return;
        }
        if self.online_recommendations_loading {
            return;
        }
        let preferred_route = self.online_route.clone();
        let cached = preferred_route.as_ref().and_then(|route| self.online_cache.catalog_for(route));
        let refresh = DiscoveryRefresh::for_catalog(cached.as_ref(), force);
        if !refresh.any() {
            if let Some(active) = &mut self.active_online_playlist {
                active.loading = false;
            }
            return;
        }
        self.online_recommendations_failed = false;
        self.online_recommendations_loading = true;
        self.online_recommendation_generation = self.online_recommendation_generation.wrapping_add(1);
        let generation = self.online_recommendation_generation;
        cx.notify();

        let task = Tokio::spawn_result(cx, async move {
            let Some(frontend) = crate::plugin::frontend::global() else {
                return Ok(None);
            };
            let plan = frontend.plan(
                crate::plugin::abi::ServiceKind::Recommendations,
                &crate::plugin::abi::RoutingPolicy::default(),
            )?;
            if plan.eligible_routes.is_empty() {
                tracing::warn!(rejected = plan.rejected.len(), "discovery has no eligible recommendation route");
                return Ok(None);
            }
            let expected = preferred_route.clone();
            let route = match preferred_route {
                Some(preferred) => {
                    let Some(route) = plan.eligible_routes.iter()
                        .find(|candidate| same_online_route(candidate, &preferred))
                    else {
                        // A transient provider failure must not flip the user's selected platform.
                        return Ok(None);
                    };
                    route.clone()
                }
                None => plan.eligible_routes[0].clone(),
            };

            let refresh = if expected.as_ref().is_some_and(|expected| same_online_route(expected, &route)) {
                refresh
            } else {
                DiscoveryRefresh::for_catalog(None, true)
            };
            let requested = (refresh.daily, refresh.featured, refresh.new);
            let patch = fetch_home_catalog(&route, refresh).await;
            let failed = (requested.0 && patch.daily.is_none())
                || (requested.1 && patch.featured.is_none())
                || (requested.2 && patch.new.is_none());
            Ok(Some((route, patch, failed)))
        });

        cx.spawn(async move |this, cx| {
            if let Ok(Some((route, patch, failed))) = task.await {
                let _ = this.update(cx, |app, cx| {
                    if app.online_recommendation_generation != generation { return; }
                    app.online_recommendations_loading = false;
                    app.online_recommendations_failed = failed;
                    let Some((catalog, changed)) = app.online_cache.update_catalog(&route, patch) else {
                        app.notify_home_surface(cx);
                        if let Some(active) = &mut app.active_online_playlist {
                            active.loading = false;
                        }
                        cx.notify();
                        return;
                    };
                    let route_changed = !app.online_route.as_ref()
                        .is_some_and(|current| same_online_route(current, &route));
                    if !changed && !route_changed {
                        app.notify_home_surface(cx);
                        if let Some(active) = &mut app.active_online_playlist {
                            active.loading = false;
                        }
                        cx.notify();
                        return;
                    }
                    let daily_tracks = catalog.daily_tracks;
                    let playlists = catalog.recommended_playlists;
                    let new_tracks = catalog.new_tracks;
                    if route_changed {
                        app.online_cache.select_route(route.clone());
                    }
                    // Only changed sources invalidate their derived carousel/preview data.
                    if app.online_daily_tracks.as_ref() != daily_tracks.as_slice()
                        || app.online_playlists != playlists || app.online_new_tracks != new_tracks
                    {
                        app.home_feature_previews.clear();
                        app.home_feature_preview_loading.clear();
                    }
                    // Discover feature cards paint these covers on the first screen; warm them
                    // before the bulk daily-track list so the small prefetch budget (8 URLs)
                    // always covers the hero row (cards use daily[0..2], playlists[0..1],
                    // new_tracks[0]).
                    let mut urls = Vec::new();
                    let push_cover = |url: &Option<String>, urls: &mut Vec<String>| {
                        if let Some(u) = url {
                            urls.push(u.clone());
                        }
                    };
                    for t in daily_tracks.iter().take(3) {
                        push_cover(&t.cover_url, &mut urls);
                    }
                    for p in playlists.iter().take(2) {
                        push_cover(&p.collection.artwork_url, &mut urls);
                    }
                    if let Some(t) = new_tracks.first() {
                        push_cover(&t.cover_url, &mut urls);
                    }
                    for t in daily_tracks.iter() {
                        if let Some(u) = &t.cover_url {
                            urls.push(u.clone());
                        }
                    }
                    for p in &playlists {
                        if let Some(u) = &p.collection.artwork_url {
                            urls.push(u.clone());
                        }
                    }
                    for t in &new_tracks {
                        if let Some(u) = &t.cover_url {
                            urls.push(u.clone());
                        }
                    }
                    for (_, pl) in &app.online_user_playlists {
                        if let Some(u) = &pl.cover_url {
                            urls.push(u.clone());
                        }
                    }
                    crate::ui::image_cache::prefetch_urls(urls, cx);

                    app.online_route = Some(route);
                    app.online_daily_tracks = daily_tracks.into();
                    app.online_playlists = playlists;
                    app.online_new_tracks = new_tracks;
                    app.online_recommendations_loading = false;
                    if let Some(active_pl) = &mut app.active_online_playlist {
                        if active_pl.title == crate::i18n::text("ui-daily-mix-b6e237","每日歌曲推荐") {
                            active_pl.tracks = app.online_daily_tracks.to_vec();
                            active_pl.cover_url =
                                active_pl.tracks.first().and_then(|t| t.cover_url.clone());
                            active_pl.loading = false;
                            app.online_playlist_view_revision =
                                app.online_playlist_view_revision.wrapping_add(1);
                        }
                    }
                    app.bump_ui_content_revision();
                    cx.notify();
                });
            } else {
                let _ = this.update(cx, |app, cx| {
                    if app.online_recommendation_generation != generation { return; }
                    app.online_recommendations_loading = false;
                    app.online_recommendations_failed = true;
                    app.notify_home_surface(cx);
                    if let Some(active_pl) = &mut app.active_online_playlist {
                        active_pl.loading = false;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn trigger_online_search(&mut self, query: String, cx: &mut Context<Self>) {
        self.online_search_generation = self.online_search_generation.wrapping_add(1);
        let generation = self.online_search_generation;
        self.online_search_results.clear();
        self.online_search_failed = false;
        self.online_search_failed_providers.clear();
        let trimmed = query.trim().to_string();
        let platform = match &self.search_scope {
            SearchScope::Platform(provider) => Some(provider.clone()),
            _ => None,
        };
        self.online_search_loading = self.search_scope != SearchScope::Local
            && self.has_online_plugins && !trimmed.is_empty();
        if self.online_search_loading {
            self.warm_searches.retain(|entry| saved_age(entry.fetched_at_secs).is_some_and(|age| age < SEARCH_MAX_AGE));
            if let Some(mut plan) = crate::plugin::frontend::global().and_then(|frontend| {
                frontend.plan(crate::plugin::abi::ServiceKind::Search, &Default::default()).ok()
            }) {
                if let Some(provider) = platform.as_deref() {
                    plan.eligible_routes.retain(|route| route.provider_id == provider);
                }
                if !plan.eligible_routes.is_empty()
                    && let Some(index) = self.warm_searches.iter().position(|entry| {
                        reusable_search(entry, &trimmed, &plan.eligible_routes)
                    })
                    && let Some(entry) = self.warm_searches.remove(index)
                {
                    self.online_search_results = entry.tracks.iter()
                        .filter(|(route, _)| plan.eligible_routes.contains(route))
                        .cloned().collect();
                    self.online_search_loading = !saved_age(entry.fetched_at_secs).is_some_and(|age| age < SEARCH_FRESHNESS);
                    self.warm_searches.push_front(entry);
                    tracing::debug!(
                        target: "yinqidao_plugin_perf",
                        refresh = self.online_search_loading,
                        "search cache hit"
                    );
                }
            }
        }
        self.notify_library_surface(cx);
        if !self.online_search_loading {
            return;
        }

        cx.spawn(async move |this, cx| -> Result<()> {
            Timer::after(ONLINE_SEARCH_DEBOUNCE_DELAY).await;
            if !this.update(cx, |app, _| app.online_search_generation == generation)? {
                return Ok(());
            }
            let task = Tokio::spawn_result(cx, async move {
                let frontend = crate::plugin::frontend::global()
                    .ok_or_else(|| anyhow::anyhow!("search frontend unavailable"))?;
                let result = frontend.search_in_provider(
                    &trimmed, 30, &crate::plugin::abi::RoutingPolicy::default(), platform.as_deref(),
                ).await?;
                let unavailable = !result.client_ready || result.plan.eligible_routes.is_empty() || !result.task_errors.is_empty();
                let routes = result.plan.eligible_routes;
                let failures: HashSet<_> = result.failures.into_iter()
                    .map(|failure| failure.route.provider_id)
                    .collect();
                let tracks: Vec<_> = result.batches.into_iter().flat_map(|batch| {
                    let route = batch.route;
                    batch.tracks.into_iter().map(move |track| (route.clone(), track))
                }).collect();
                Ok((tracks, failures, unavailable, routes))
            });
            let result = task.await;
            this.update(cx, |app, cx| {
                if app.online_search_generation != generation {
                    return;
                }
                app.online_search_loading = false;
                match result {
                    Ok((tracks, failures, unavailable, routes)) => {
                        if !unavailable && failures.is_empty() {
                            let query = app.search.trim().to_string();
                            app.warm_searches.retain(|item| item.query != query || item.routes != routes);
                            let entry = WarmSearch {
                                query, routes, tracks: tracks.clone(), fetched_at_secs: now_secs(),
                            };
                            if app.config.search_history.iter().any(|item| item.eq_ignore_ascii_case(&entry.query)) {
                                app.online_cache.remember_search(entry.clone());
                            }
                            app.warm_searches.push_front(entry);
                            app.warm_searches.truncate(MAX_WARM_SEARCHES);
                        }
                        let mut seen = HashSet::new();
                        let like_routes: Vec<_> = tracks.iter().map(|(route, _)| route.clone())
                            .filter(|route| seen.insert(super::favorite_sync::scope(route)))
                            .collect();
                        if (!unavailable && failures.is_empty()) || !tracks.is_empty() || app.online_search_results.is_empty() {
                            app.online_search_results = tracks;
                        }
                        app.online_search_failed_providers = failures;
                        app.online_search_failed = unavailable;
                        for route in like_routes {
                            app.refresh_online_likes_for_route(route, false, cx);
                        }
                    }
                    Err(_) => app.online_search_failed = true,
                }
                app.notify_library_surface(cx);
            })?;
            Ok(())
        }).detach();
    }

    #[cfg(not(target_os = "android"))]
    fn start_background_work(&mut self, cx: &mut Context<Self>) {
        if self.background_started {
            return;
        }
        self.background_started = true;
        let Some(library) = self.library.clone() else {
            return;
        };
        let configured_roots = self.config.music_dirs.clone();
        let signal = self.library_update_tx.clone();
        let scan_library = library.clone();
        let setup_task = Tokio::spawn_result(cx, async move {
            tokio::task::spawn_blocking(move || -> Result<_> {
                let mut roots = configured_roots;
                if let Ok(stored_roots) = library.roots() {
                    for root in stored_roots {
                        if !roots.contains(&root) {
                            roots.push(root);
                        }
                    }
                }
                let mut watchers = Vec::new();
                for root in &roots {
                    library.add_root(root)?;
                    if let Ok(watcher) = library.start_watching_with_signal(root, signal.clone()) {
                        watchers.push(watcher);
                    }
                }
                let has_selected_files = library.has_imported_files()?;
                Ok((roots, watchers, has_selected_files))
            })
            .await?
        });

        cx.spawn(async move |this, cx| -> Result<()> {
            let (roots, watchers, has_selected_files) = setup_task.await?;
            let scan_roots = roots.clone();
            this.update(cx, |this, cx| {
                for root in roots {
                    if !this.config.music_dirs.contains(&root) {
                        this.config.music_dirs.push(root);
                    }
                }
                this.watchers.extend(watchers);
                if !scan_roots.is_empty() || has_selected_files {
                    this.scan_in_progress = true;
                    this.status = "增量检查音乐库中…".into();
                    cx.notify();
                }
            })?;

            if scan_roots.is_empty() && !has_selected_files {
                return Ok(());
            }

            let scan_task = Tokio::spawn_result(cx, async move {
                tokio::task::spawn_blocking(move || scan_library.scan_all(&scan_roots)).await?
            });

            let result = scan_task.await?;
            this.update(cx, |this, cx| {
                for report in result {
                    this.apply_scan(report, cx);
                }
                this.scan_in_progress = false;
                cx.notify();
            })?;
            Ok(())
        })
        .detach();
    }

    pub(crate) fn reset_library_index(&mut self, cx: &mut Context<Self>) {
        let Some(library) = self.library.clone() else {
            return;
        };
        self.scan_in_progress = true;
        self.status = "正在清空索引并全量重建...".into();
        self.artwork_missing.clear();
        cx.notify();

        let roots = self.config.music_dirs.clone();
        let scan_library = library.clone();
        let task = Tokio::spawn_result(cx, async move {
            tokio::task::spawn_blocking(move || -> Result<Vec<crate::library::ScanReport>> {
                scan_library.reset_index()?;
                library_scan_all(&scan_library, &roots)
            })
            .await?
        });

        cx.spawn(async move |this, cx| -> Result<()> {
            let result = task.await?;
            this.update(cx, |this, cx| {
                for report in result {
                    this.apply_scan(report, cx);
                }
                this.scan_in_progress = false;
                this.refresh_tracks_async(cx, Some("索引已全量重建完成".into()));
                cx.notify();
            })?;
            Ok(())
        })
        .detach();
    }

    pub(crate) fn rescan_library(&mut self, cx: &mut Context<Self>) {
        let Some(library) = self.library.clone() else {
            return;
        };
        self.scan_in_progress = true;
        self.status = "正在执行快速增量同步...".into();
        cx.notify();

        let roots = self.config.music_dirs.clone();
        let scan_library = library.clone();
        let task = Tokio::spawn_result(cx, async move {
            tokio::task::spawn_blocking(move || library_scan_all(&scan_library, &roots)).await?
        });
        cx.spawn(async move |this, cx| -> Result<()> {
            let result = task.await?;
            this.update(cx, |this, cx| {
                for report in result {
                    this.apply_scan(report, cx);
                }
                this.scan_in_progress = false;
                this.refresh_tracks_async(cx, Some("增量同步完成".into()));
                cx.notify();
            })?;
            Ok(())
        })
        .detach();
    }

    fn sync_transport_control_surfaces(&mut self, cx: &mut Context<MusicApp>) {
        if let (Some(progress), Some(time)) =
            (self.playback_progress.clone(), self.playback_time.clone())
        {
            // MiniPlayerView::view is a cached entity synchronizer. Calling it here updates only the
            // retained transport surface; it does not rebuild the MusicApp shell.
            let _ = mini_player_view::view(self, cx, progress, time);
        }

        if self.stage_prepared || self.stage_open || self.stage_animating {
            let _ = stage_controls::view(self, cx);
        }
        crate::desktop::refresh_taskbar(self, cx);
    }

    fn sync_immersive_after_visibility(&mut self, visible: bool, cx: &mut Context<Self>) {
        if !visible {
            crate::audio::visualizer::set_mechanical_enabled(false);
        }
        let Some(fluid) = self.fluid_background.clone() else {
            return;
        };
        if !visible {
            // An occluded/minimized surface must not retain a live fullscreen
            // time-dependent extension. Deactivation alone does not freeze it.
            fluid.update(cx, |view, cx| view.set_playing(false, cx));
            return;
        }

        // A retained compositor animation may have finished while the main
        // entity was inactive. A focus/visibility edge is a safe one-shot point
        // to reconcile its logical state before enabling the shader clock.
        // If the first post-present callback never ran during a hidden-window
        // transition, re-arm it on the newly visible frame. Both callbacks
        // check the same epoch and cannot start the transition twice.
        if self.stage_animating && self.stage_transition_started_at.is_none() {
            self.stage_transition_start_armed = false;
        }
        self.finish_stage_transition_if_due(std::time::Instant::now(), cx);
        let track_id = self
            .snapshot
            .current_track
            .as_ref()
            .map_or(0, |track| track.id);
        let palette = self.artwork_palettes.get(&track_id).cloned();
        // Keep the ambient field alive for as long as the Stage occupies any
        // visible progress, including drawer motion and a paused transport.
        let stage_visible = (self.stage_open || self.stage_progress > 0.001)
            && self.config.stage.background == crate::settings::StageBackground::Fluid;
        let playing = self.snapshot.state == PlaybackState::Playing;
        fluid.update(cx, |view, cx| {
            view.sync(
                track_id,
                palette,
                self.config.dynamic_blur,
                self.config.blur_radius,
                self.config.stage.fluid_color,
                self.config.stage.effect_strength(crate::settings::StageEffect::FluidPulse),
                stage_visible,
                cx,
            );
            view.set_playing(playing, cx);
        });
        if self.stage_open || self.stage_animating {
            cx.notify();
        }
    }

    fn sync_track_visual_surfaces(&mut self, cx: &mut Context<MusicApp>) {
        self.sync_transport_surfaces(cx);
        player_stage::sync_if_created(self, cx);
        stage_lyrics::sync_if_created(self, cx);
        if self.stage_prepared || self.stage_open || self.stage_animating {
            let _ = stage_controls::titlebar_view(self, cx);
        }
        // A metadata-only track change may keep the audio playback state
        // unchanged. Explicitly update the retained fullscreen shader, which
        // otherwise could continue rendering the previous cover's palette
        // until an unrelated root layout invalidation.
        if let Some(fluid) = self.fluid_background.clone() {
            let track_id = self
                .snapshot
                .current_track
                .as_ref()
                .map_or(0, |track| track.id);
            let palette = self.artwork_palettes.get(&track_id).cloned();
            let stage_visible = (self.stage_open || self.stage_progress > 0.001)
                && self.config.stage.background == crate::settings::StageBackground::Fluid;
            fluid.update(cx, |view, cx| {
                view.sync(
                    track_id,
                    palette,
                    self.config.dynamic_blur,
                    self.config.blur_radius,
                    self.config.stage.fluid_color,
                    self.config.stage.effect_strength(crate::settings::StageEffect::FluidPulse),
                    stage_visible,
                    cx,
                );
            });
        }
        self.notify_current_content_surface(cx);
    }

    fn sync_transport_surfaces(&mut self, cx: &mut Context<MusicApp>) {
        let playing = self.snapshot.state == PlaybackState::Playing;
        self.sync_transport_control_surfaces(cx);

        if let Some(time) = self.playback_time.clone() {
            time.update(cx, |_, cx| cx.notify());
        }

        if let Some(fluid) = self.fluid_background.clone() {
            fluid.update(cx, |view, cx| view.set_playing(playing, cx));
        }
    }

    fn notify_transport_position_surfaces(&mut self, cx: &mut Context<MusicApp>) {
        #[cfg(target_os = "android")]
        if let Some(progress) = &self.mobile_capsule_progress {
            progress.update(cx, |_, cx| cx.notify());
        }
        if let Some(progress) = self.playback_progress.clone() {
            progress.update(cx, |_, cx| cx.notify());
        }
        if let Some(time) = self.playback_time.clone() {
            time.update(cx, |_, cx| cx.notify());
        }
        if self.stage_prepared || self.stage_open || self.stage_animating {
            let _ = stage_controls::view(self, cx);
        }
    }

    pub(crate) fn clear_pending_track_ack_on_error(&mut self, cx: &mut Context<Self>) {
        if self.pending_track_ack_id.take().is_some() {
            // The decoder explicitly failed; do not leave stale optimistic
            // metadata on screen indefinitely.
            self.track_root_notify_pending = false;
            self.sync_audio_snapshot_event(cx);
        }
    }

    pub(crate) fn sync_audio_snapshot_event(&mut self, cx: &mut Context<MusicApp>) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let incoming = engine.snapshot();
        if stale_track_snapshot(
            self.pending_track_ack_id,
            incoming.current_track.as_ref().map(|track| track.id),
        ) {
            // TrackEnded can enqueue a SnapshotChanged for the former track
            // immediately before the next-track command is consumed. Applying
            // that snapshot would roll the artwork, colors and progress back
            // after the stage had already switched to the new track.
            return;
        }
        self.pending_track_ack_id = None;

        // Transport commands already update the foreground snapshot optimistically. Preserve enough
        // structural identity to recognize a later bridge ACK and avoid repainting the whole root
        // tree when the engine merely confirms exactly what the button already showed.
        let previous_state = self.snapshot.state;
        let previous_track = self.snapshot.current_track.clone();
        let previous_queue = self.snapshot.queue.clone();
        let previous_duration_ms = self.snapshot.duration_ms;
        let previous_volume = self.snapshot.volume;
        let previous_repeat = self.snapshot.repeat;
        let previous_shuffle = self.snapshot.shuffle;
        let previous_error = self.snapshot.error.clone();
        let transport_ack_pending = self.transport_root_notify_pending;
        self.transport_root_notify_pending = false;
        let track_ack_pending = self.track_root_notify_pending;
        self.track_root_notify_pending = false;

        self.snapshot = incoming;
        let track_changed = match (
            previous_track.as_ref(),
            self.snapshot.current_track.as_ref(),
        ) {
            (None, None) => false,
            (Some(previous), Some(current)) => !previous.ptr_eq(current),
            _ => true,
        };
        // Engine-driven automatic Next can switch songs without going through
        // reset_progress_for_track_switch. Cancel any stage seeking gesture.
        if track_changed {
            self.seeking = false;
            if self.queue_drawer_open {
                self.focus_queue_drawer_on_current();
            }
        }
        let playback_state_changed = previous_state != self.snapshot.state;
        let duration_changed = previous_duration_ms != self.snapshot.duration_ms;
        let volume_changed = (previous_volume - self.snapshot.volume).abs() > 0.0005;
        let repeat_changed = previous_repeat != self.snapshot.repeat;
        let shuffle_changed = previous_shuffle != self.snapshot.shuffle;
        let queue_changed = previous_queue.as_ref() != self.snapshot.queue.as_ref();
        let root_visible_change = track_changed
            || queue_changed
            || previous_error.as_deref() != self.snapshot.error.as_deref();

        let persistent_track = self.uses_persistent_track();
        if self.drag_target.is_none() {
            self.position_ms = self.snapshot.position_ms;
            if persistent_track {
                self.config.position_ms = self.position_ms;
            }
        }

        if let Some(ratio) = self.pending_volume_ratio
            && (self.config.volume - ratio).abs() < 0.02
        {
            self.pending_volume_ratio = None;
        }

        if persistent_track && self.snapshot.current_track.is_some() {
            self.config.current_track = self.snapshot.current_track.as_ref().map(|track| track.id);
        }

        if let Some(track) = &self.snapshot.current_track {
            let track_id = track.id;
            let track_path = track.path.clone();
            if !self.lyrics.contains_key(&track_id) && self.lyrics_checked.insert(track_id) {
                if let Some((route, source, _)) = self.online_playback_meta.get(&track_id).cloned()
                {
                    self.fetch_online_lyrics_for_track(track_id, route, source, cx);
                } else {
                    let task = Tokio::spawn_result(cx, async move {
                        tokio::task::spawn_blocking(move || crate::lyrics::read_local(&track_path))
                            .await
                            .map_err(|e| anyhow::anyhow!("{e}"))
                    });
                    cx.spawn(async move |this, cx| -> Result<()> {
                        if let Ok(Some(lrc)) = task.await {
                            this.update(cx, |this, cx| {
                                this.cache_lyrics(track_id, lrc);
                                this.sync_lyrics_surfaces(track_id, cx);
                            })?;
                        }
                        Ok(())
                    })
                    .detach();
                }
            }

            if !self.artworks.contains_key(&track_id) {
                if let Some((_, _, Some(cover_url))) =
                    self.online_playback_meta.get(&track_id).cloned()
                {
                    self.fetch_online_artwork_for_track(track_id, cover_url, cx);
                }
            }
        }

        let curr_track_id = self.snapshot.current_track.as_ref().map(|track| track.id);
        if curr_track_id != self.last_polled_track_id {
            self.last_polled_track_id = curr_track_id;
            self.request_current_artwork(cx);
            self.request_current_enrichment(cx);
            self.refresh_current_engagement(cx);
        }

        self.update_system_media_async(cx);

        // TrackEnded/Next can advance to another song without leaving Playing.
        // A root notify alone does not invalidate retained child progress,
        // artwork, lyric and fluid shader entities. Rebase them on structural
        // track/duration changes, irrespective of PlaybackState transitions.
        if track_changed || duration_changed {
            self.sync_track_visual_surfaces(cx);
        }

        if playback_state_changed || transport_ack_pending {
            app_ui_events::emit_music(
                cx,
                app_ui_events::AppUiEvent::PlaybackStateChanged(self.snapshot.state),
            );
        } else {
            if volume_changed || repeat_changed || shuffle_changed {
                self.sync_transport_control_surfaces(cx);
            }
            if duration_changed {
                self.notify_transport_position_surfaces(cx);
            }
        }
        if root_visible_change || track_ack_pending {
            cx.notify();
        }
    }

    pub(crate) fn runtime_maintenance_tick(&mut self, cx: &mut Context<MusicApp>) {
        if let Some(engine) = &self.engine {
            let (state, position_ms, duration_ms) = engine.progress();
            self.snapshot.position_ms = position_ms;
            self.snapshot.duration_ms = duration_ms;
            if self.drag_target.is_none() {
                self.position_ms = position_ms;
                self.set_persistent_position(position_ms);
            }

            if state == PlaybackState::Playing
                && self.uses_persistent_track()
                && self.last_saved_at.elapsed() >= Duration::from_secs(3)
            {
                let diff = (self.position_ms as i64 - self.last_saved_position_ms as i64).abs();
                if diff >= 1_000 {
                    self.last_saved_position_ms = self.position_ms;
                    self.last_saved_at = std::time::Instant::now();
                    self.save_config();
                }
            }
        }

        self.flush_config_save_if_due();
        self.update_system_media_async(cx);
        self.ensure_system_media_async(cx);

        // O(1) counters collected on the existing 2s maintenance turn. The
        // diagnostic logger samples atomics every 5s and never borrows MusicApp.
        crate::gpui_diagnostics::record_app_cache_sample(
            self.online_track_cache.len(),
            self.online_playback_meta.len(),
            self.online_remote_tracks.len(),
            self.artworks.len(),
            self.lyrics.len(),
            self.artwork_ready.len(),
            self.lyrics_checked.len(),
        );
    }

    fn ensure_system_media_async(&mut self, cx: &mut Context<MusicApp>) {
        if cfg!(target_os = "android")
            || self.system_media.is_some()
            || self.system_media_init_in_flight
            || self.system_media_update_in_flight
            || self.system_media_init_attempts >= 10
        {
            return;
        }

        self.system_media_init_attempts += 1;
        self.system_media_init_in_flight = true;
        let event_tx = self.media_event_tx.clone();
        let task = Tokio::spawn_result(cx, async move {
            tokio::task::spawn_blocking(move || {
                crate::media_controls::SystemMediaBridge::try_create(event_tx)
                    .map_err(anyhow::Error::msg)
            })
            .await
            .map_err(|error| anyhow::anyhow!("系统媒体初始化任务异常退出: {error}"))?
        });
        cx.spawn(async move |this, cx| -> Result<()> {
            let result = task.await;
            this.update(cx, |this, _cx| {
                this.system_media_init_in_flight = false;
                if let Ok(bridge) = result {
                    this.system_media = Some(bridge);
                    this.system_media_sync_dirty = true;
                }
            })?;
            Ok(())
        })
        .detach();
    }

    fn update_system_media_async(&mut self, cx: &mut Context<MusicApp>) {
        if self.system_media_update_in_flight {
            return;
        }
        let Some(mut bridge) = self.system_media.take() else {
            return;
        };
        let track = self.snapshot.current_track.clone();
        let state = self.snapshot.state;
        let position_ms = self.snapshot.position_ms;
        let track_id = track.as_ref().map(|track| track.id);
        #[cfg(target_os = "android")]
        let media_art = track_id.and_then(|id| self.artworks.get(&id).cloned());
        let metadata_fingerprint = crate::media_controls::metadata_fingerprint(track.as_ref());
        #[cfg(target_os = "android")]
        let metadata_fingerprint = metadata_fingerprint
            ^ media_art.as_ref().map_or(0, |cover| cover.as_ptr() as u64);
        let position_sec = position_ms / 1000;
        let needs_update = self.system_media_sync_dirty
            || self.last_system_media_track_id != track_id
            || self.last_system_media_metadata_fingerprint != Some(metadata_fingerprint)
            || self.last_system_media_state != Some(state)
            || position_sec.abs_diff(self.last_system_media_position_sec) >= 2;
        if !needs_update {
            self.system_media = Some(bridge);
            return;
        }

        self.last_system_media_track_id = track_id;
        self.last_system_media_metadata_fingerprint = Some(metadata_fingerprint);
        self.last_system_media_state = Some(state);
        self.last_system_media_position_sec = position_sec;
        self.system_media_sync_dirty = false;
        self.system_media_update_in_flight = true;

        let task = Tokio::spawn_result(cx, async move {
            tokio::task::spawn_blocking(move || {
                #[cfg(target_os = "android")]
                bridge.set_artwork(media_art);
                let metadata_synced = bridge.update_metadata(track.as_ref());
                let playback_synced = bridge.update_playback(state, position_ms);
                (bridge, metadata_synced && playback_synced)
            })
            .await
            .map_err(|error| anyhow::anyhow!("系统媒体状态更新任务异常退出: {error}"))
        });
        cx.spawn(async move |this, cx| -> Result<()> {
            let result = task.await;
            this.update(cx, |this, _cx| {
                this.system_media_update_in_flight = false;
                match result {
                    Ok((bridge, sync_ok)) => {
                        let current_track_id =
                            this.snapshot.current_track.as_ref().map(|track| track.id);
                        let current_metadata_fingerprint =
                            crate::media_controls::metadata_fingerprint(
                                this.snapshot.current_track.as_ref(),
                            );
                        #[cfg(target_os = "android")]
                        let current_metadata_fingerprint = current_metadata_fingerprint
                            ^ current_track_id.and_then(|id| this.artworks.get(&id))
                                .map_or(0, |cover| cover.as_ptr() as u64);
                        let current_position_sec = this.snapshot.position_ms / 1000;
                        this.system_media_sync_dirty = this.system_media_sync_dirty
                            || !sync_ok
                            || current_track_id != track_id
                            || current_metadata_fingerprint != metadata_fingerprint
                            || this.snapshot.state != state
                            || current_position_sec.abs_diff(position_sec) >= 2;
                        this.system_media = Some(bridge);
                    }
                    Err(_) => {
                        this.system_media_sync_dirty = true;
                    }
                }
            })?;
            Ok(())
        })
        .detach();
    }

    fn request_current_artwork(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.snapshot.current_track.clone() else {
            return;
        };
        if track.id < 0
            && let Some((_, _, Some(url))) = self.online_playback_meta.get(&track.id).cloned()
        {
            self.fetch_online_artwork_for_track(track.id, url, cx);
            return;
        }
        if self.artworks.contains_key(&track.id)
            || self.artwork_missing.contains(&track.id)
            || !self.artwork_loading.insert(track.id)
        {
            return;
        }
        let Some(cache) = self.artwork_cache.clone() else {
            self.artwork_loading.remove(&track.id);
            return;
        };
        let track_id = track.id;
        let task = Tokio::spawn_result(cx, async move {
            tokio::task::spawn_blocking(move || cache.load(&track))
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?
        });
        cx.spawn(async move |this, cx| -> Result<()> {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.artwork_loading.remove(&track_id);
                match result {
                    Ok(Some(artwork)) => {
                        this.set_artwork_parts(track_id, artwork.png, Some(artwork.palette));
                    }
                    Ok(None) => {
                        this.artwork_missing.insert(track_id);
                        if this.config.online_metadata
                            && this.artwork_online_fallback_requested.insert(track_id)
                        {
                            this.enrichment_done.remove(&track_id);
                            this.status = crate::i18n::text("ui-local-artwork-is-unavailable-looking-online-b24721", "本地封面不可用，正在尝试联网封面…").into();
                            this.request_current_enrichment(cx);
                        }
                    }
                    Err(error) => {
                        this.artwork_missing.insert(track_id);
                        if this.config.online_metadata
                            && this.artwork_online_fallback_requested.insert(track_id)
                        {
                            this.enrichment_done.remove(&track_id);
                            this.status = format!("本地封面解析失败，正在尝试联网封面：{error:#}");
                            this.request_current_enrichment(cx);
                        } else {
                            this.status = format!("封面读取失败：{error:#}");
                        }
                    }
                }
                cx.notify();
            })?;
            Ok(())
        })
        .detach();
    }

    /// 渲染期收集的封面缺失 → 补载队列，并按需启动批量加载。只在
    /// `MusicApp::render` 顶部调用（此处才有 `&mut` + cx）。
    fn drain_artwork_wanted(&mut self, cx: &mut Context<Self>) {
        let Some(wanted) = ARTWORK_WANTED.get() else {
            return;
        };
        let wanted = wanted
            .lock()
            .map(|mut wanted| std::mem::take(&mut *wanted))
            .unwrap_or_default();
        if wanted.is_empty() {
            return;
        }
        for track_id in wanted {
            if !self.artwork_reload_queue.contains(&track_id) {
                self.artwork_reload_queue.push_back(track_id);
            }
        }
        while self.artwork_reload_queue.len() > MAX_ARTWORK_RELOAD_QUEUE {
            self.artwork_reload_queue.pop_front();
        }
        self.kick_artwork_loader(cx);
    }

    /// 启动一轮封面批量加载（同一时间至多一个任务）：优先补载可见需求，
    /// 否则继续整库首次喂入。整库喂入以 artwork_ready 终止，被上限驱逐的
    /// 封面不会诱发无限重载；空闲（无需求且整库已处理）时任务自然停止。
    fn kick_artwork_loader(&mut self, cx: &mut Context<Self>) {
        if self.artwork_loader_active {
            return;
        }
        let Some(cache) = self.artwork_cache.clone() else {
            return;
        };
        let mut batch: Vec<Track> = Vec::new();
        while batch.len() < ARTWORK_LOAD_BATCH {
            let Some(track_id) = self.artwork_reload_queue.pop_front() else {
                break;
            };
            let Some(track) = self
                .track_index_by_id
                .get(&track_id)
                .and_then(|&index| self.tracks.get(index))
            else {
                continue;
            };
            if self.artworks.contains_key(&track.id) || !self.artwork_loading.insert(track.id) {
                continue;
            }
            batch.push(track.clone());
        }
        if batch.is_empty() {
            for track in &self.tracks {
                if batch.len() >= ARTWORK_LOAD_BATCH {
                    break;
                }
                if self.artwork_ready.contains(&track.id) || !self.artwork_loading.insert(track.id)
                {
                    continue;
                }
                batch.push(track.clone());
            }
        }
        if batch.is_empty() {
            return;
        }
        self.artwork_loader_active = true;
        let batch_ids: Vec<TrackId> = batch.iter().map(|track| track.id).collect();
        let task = Tokio::spawn_result(cx, async move {
            tokio::task::spawn_blocking(move || {
                let results: Vec<_> = batch
                    .into_iter()
                    .map(|track| {
                        let id = track.id;
                        match cache.load(&track) {
                            Ok(Some(artwork)) => (id, Some(artwork)),
                            _ => (id, None),
                        }
                    })
                    .collect();
                let mut loaded = Vec::new();
                let mut missing = Vec::new();
                for (id, artwork) in results {
                    if let Some(art) = artwork {
                        loaded.push((id, art));
                    } else {
                        missing.push(id);
                    }
                }
                (loaded, missing)
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
        });
        cx.spawn(async move |this, cx| -> Result<()> {
            let result = task.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok((loaded, missing)) => {
                        for id in &missing {
                            this.artwork_loading.remove(id);
                            this.artwork_missing.insert(*id);
                            this.artwork_ready.insert(*id);
                        }
                        for (id, art) in loaded {
                            this.artwork_loading.remove(&id);
                            this.set_artwork_parts(id, art.png, Some(art.palette));
                        }
                    }
                    Err(error) => {
                        // A decode/JoinError must not leave the session-wide
                        // in-flight flag stuck. Release the whole batch so a
                        // later render or maintenance tick can retry it.
                        tracing::warn!(error = %error, "封面批量加载任务异常，释放本批占位");
                        for id in &batch_ids {
                            this.artwork_loading.remove(id);
                        }
                    }
                }
                this.artwork_loader_active = false;
                // 队列仍有需求就继续下一批；无需求且整库已处理则在此停住。
                this.kick_artwork_loader(cx);
                this.notify_current_content_surface(cx);
            })?;
            Ok(())
        })
        .detach();
    }

    pub(crate) fn displayed_progress_ratio(&self) -> f32 {
        self.drag_progress_ratio.unwrap_or_else(|| {
            let duration_ms = self.snapshot.duration_ms;
            if duration_ms == 0 {
                0.0
            } else {
                (self.snapshot.position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
            }
        })
    }

    pub(crate) fn displayed_volume_ratio(&self) -> f32 {
        self.drag_volume_ratio
            .or(self.pending_volume_ratio)
            .unwrap_or_else(|| self.config.volume.clamp(0.0, 1.0))
    }

    pub(crate) fn displayed_position_ms(&self) -> u64 {
        let duration_ms = self.snapshot.duration_ms;
        if let Some(ratio) = self.drag_progress_ratio {
            (duration_ms as f32 * ratio).round() as u64
        } else {
            self.snapshot.position_ms
        }
    }

    pub(crate) fn begin_drag(&mut self, target: DragTarget, ratio: f32, cx: &mut Context<Self>) {
        let ratio = ratio.clamp(0.0, 1.0);
        self.drag_target = Some(target);
        match target {
            DragTarget::Progress => {
                self.seeking = true;
                self.drag_progress_ratio = Some(ratio);
                let position_ms = (self.snapshot.duration_ms as f32 * ratio).round() as u64;
                app_ui_events::emit_music(
                    cx,
                    app_ui_events::AppUiEvent::ProgressChanged {
                        position_ms,
                        ratio: Some(ratio),
                    },
                );
            }
            DragTarget::Volume => {
                self.volume_dragging = true;
                self.drag_volume_ratio = Some(ratio);
            }
        }
        self.stage_last_user_activity = std::time::Instant::now();
    }

    pub(crate) fn update_drag_ratio(
        &mut self,
        target: DragTarget,
        ratio: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        let ratio = ratio.clamp(0.0, 1.0);
        self.stage_last_user_activity = std::time::Instant::now();
        match target {
            DragTarget::Progress => {
                let changed = self
                    .drag_progress_ratio
                    .is_none_or(|current| (current - ratio).abs() >= 0.0015);
                if changed {
                    self.drag_progress_ratio = Some(ratio);
                    let position_ms = (self.snapshot.duration_ms as f32 * ratio).round() as u64;
                    app_ui_events::emit_music(
                        cx,
                        app_ui_events::AppUiEvent::ProgressChanged {
                            position_ms,
                            ratio: Some(ratio),
                        },
                    );
                    return true;
                }
            }
            DragTarget::Volume => {
                let changed = self
                    .drag_volume_ratio
                    .is_none_or(|current| (current - ratio).abs() >= 0.002);
                if changed {
                    self.drag_volume_ratio = Some(ratio);
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn commit_drag(&mut self, cx: &mut Context<Self>) {
        match self.drag_target {
            Some(DragTarget::Progress) => {
                if let Some(ratio) = self.drag_progress_ratio {
                    let duration_ms = self.snapshot.duration_ms;
                    let target_ms = (duration_ms as f32 * ratio).round() as u64;
                    self.seek_to_ms(target_ms, cx);
                }
            }
            Some(DragTarget::Volume) => {
                if let Some(ratio) = self.drag_volume_ratio {
                    self.pending_volume_ratio = Some(ratio);
                    self.set_app_volume(ratio, cx);
                }
            }
            None => {}
        }
        self.clear_drag(cx);
    }

    pub(crate) fn clear_drag(&mut self, cx: &mut Context<Self>) {
        let was_progress = self.drag_target == Some(DragTarget::Progress);
        self.drag_target = None;
        self.drag_progress_ratio = None;
        self.drag_volume_ratio = None;
        self.seeking = false;
        self.volume_dragging = false;
        self.sync_transport_surfaces(cx);
        if was_progress {
            stage_lyrics::cancel_scrub_if_created(self.snapshot.position_ms, cx);
            stage_lyrics::sync_if_created(self, cx);
        }
    }

    pub(crate) fn seek_to_ms(&mut self, position_ms: u64, cx: &mut Context<Self>) {
        let duration_ms = self.snapshot.duration_ms;
        let clamped = if duration_ms > 0 {
            position_ms.min(duration_ms)
        } else {
            position_ms
        };
        if self.send(PlayerCommand::Seek(Duration::from_millis(clamped))) {
            self.snapshot.position_ms = clamped;
            self.position_ms = clamped;
            self.set_persistent_position(clamped);
            stage_lyrics::commit_seek_if_created(clamped, cx);
        }
        // Even a rejected seek must close the preview phase in retained
        // transport, lyric and clock views. A committed seek also rebases
        // the compositor-driven progress animation immediately.
        app_ui_events::emit_music(
            cx,
            app_ui_events::AppUiEvent::ProgressChanged {
                position_ms: self.snapshot.position_ms,
                ratio: None,
            },
        );
    }

    #[allow(dead_code)]
    pub(crate) fn seek_to_ratio(&mut self, ratio: f32, cx: &mut Context<Self>) {
        let duration_ms = self.snapshot.duration_ms;
        if duration_ms == 0 {
            app_ui_events::emit_music(
                cx,
                app_ui_events::AppUiEvent::ProgressChanged {
                    position_ms: self.snapshot.position_ms,
                    ratio: None,
                },
            );
            return;
        }
        let ratio = ratio.clamp(0.0, 1.0);
        let position_ms = (duration_ms as f32 * ratio).round() as u64;
        self.seek_to_ms(position_ms, cx);
    }

    pub(crate) fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        if self.config.volume > 0.001 {
            // Remember the pre-mute level so unmuting restores what the user had.
            self.pre_mute_volume = Some(self.config.volume);
            self.config.volume = 0.0;
        } else {
            self.config.volume = self.pre_mute_volume.take().unwrap_or(0.8);
        }
        self.send(PlayerCommand::SetVolume(self.config.volume));
        self.save_config();
        self.system_media_sync_dirty = true;
        self.update_system_media_async(cx);
        self.sync_transport_surfaces(cx);
    }

    pub(crate) fn set_app_volume(&mut self, vol: f32, cx: &mut Context<Self>) {
        self.config.volume = vol.clamp(0.0, 1.0);
        self.send(PlayerCommand::SetVolume(self.config.volume));
        self.save_config();
        self.system_media_sync_dirty = true;
        self.update_system_media_async(cx);
        self.sync_transport_surfaces(cx);
    }

    pub(crate) fn toggle_debug_log(&mut self, cx: &mut Context<Self>) {
        if self.config.log.level == "debug" {
            self.config.log.level = "info".into();
        } else {
            self.config.log.level = "debug".into();
        }
        self.save_config();
        cx.notify();
    }

    fn ensure_playback_progress(
        &mut self,
        cx: &mut Context<Self>,
    ) -> (
        gpui::Entity<player::PlaybackProgress>,
        gpui::Entity<player::PlaybackTime>,
    ) {
        let parent = cx.entity().downgrade();
        let ui_events = app_ui_events::bridge(cx);
        if self.playback_progress.is_none() {
            let engine = self.engine.clone();
            let progress_parent = parent.clone();
            let progress_events = ui_events.clone();
            self.playback_progress = Some(cx.new(move |cx| {
                player::PlaybackProgress::new(progress_parent, engine, progress_events, cx)
            }));
        }
        if self.playback_time.is_none() {
            let engine = self.engine.clone();
            self.playback_time =
                Some(cx.new(move |cx| player::PlaybackTime::new(parent, engine, ui_events, cx)));
        }
        (
            self.playback_progress
                .as_ref()
                .expect("playback progress view must be initialized")
                .clone(),
            self.playback_time
                .as_ref()
                .expect("playback time view must be initialized")
                .clone(),
        )
    }

    #[allow(dead_code)]
    pub(crate) fn open_player(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let dynamic_blur = self.config.dynamic_blur;
        let artwork = self
            .snapshot
            .current_track
            .as_ref()
            .and_then(|track| self.artworks.get(&track.id).cloned());
        let bounds = Bounds::centered(None, size(px(1_180.0), px(760.0)), cx);
        if let Err(error) = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |_, window_cx| window_cx.new(|_| NowPlaying::new(engine, dynamic_blur, artwork)),
        ) {
            self.status = format!("打开播放页失败: {error:#}");
        }
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        let visible = !self.sidebar_collapsed;
        self.sidebar_scroll_grab = None;
        if theme::prefers_reduced_motion() {
            self.sidebar_motion.jump_to(visible);
        } else {
            self.sidebar_motion.set_target(visible);
        }
        cx.notify();
    }

    fn app_header(
        &self,
        search_input: Entity<super::components::input::HostTextInput>,
        window: &Window,
        sidebar_width: f32,
        search_width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let brand_width = header_brand_width(sidebar_width);
        // As the sidebar folds, bring its toggle alongside the logo without
        // shifting the reserved Back and Search positions or their hit areas.
        let brand_open = ((brand_width - HEADER_BRAND_MIN_WIDTH) / 60.0).clamp(0.0, 1.0);
        let toggle_right = 8.0 + (1.0 - brand_open) * 10.0;
        let maximized = window.is_maximized();
        div()
            .id("app-header")
            .w_full()
            .h(px(APP_HEADER_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .bg(theme::bg_canvas())
            .child(
                div()
                    .id("app-header-brand")
                    .relative()
                    .window_control_area(gpui::WindowControlArea::Drag)
                    .w(px(brand_width))
                    .h_full()
                    .pt(px(APP_HEADER_TOP_PADDING))
                    .flex_none()
                    .flex()
                    .items_center()
                    .pl_4()
                    .pr(px(38.0))
                    .gap_2()
                    .when(sidebar_width > 0.0, |brand| {
                        brand.bg(theme::bg_sidebar()).border_r_1().border_color(theme::border_hairline())
                    })
                    .child(
                        gpui::img(super::image_cache::encoded_png(header_brand_icon()))
                            .size(px(32.0))
                            .flex_none()
                            .object_fit(gpui::ObjectFit::Contain),
                    )
                    .child(
                        div().flex_1().min_w(px(0.0)).overflow_hidden()
                            .opacity(brand_open)
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme::text_primary())
                            .whitespace_nowrap()
                            .child(crate::i18n::text("ui-yinqidao-16a72c", "音栖岛")),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px((APP_HEADER_HEIGHT + APP_HEADER_TOP_PADDING - APP_HEADER_CAPTION_SIZE) * 0.5))
                            .right(px(toggle_right))
                            .child(caption_button(
                                "app-header-sidebar-toggle",
                                if self.sidebar_collapsed { icon!(panel_left_open) } else { icon!(panel_left_close) },
                                if self.sidebar_collapsed { crate::i18n::text("ui-expand-sidebar-eea954", "展开侧边栏") } else { crate::i18n::text("ui-collapse-sidebar-a37ec8", "折叠侧边栏") },
                                false,
                                cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)),
                            )),
                    ),
            )
            .child(
                div()
                    .id("app-header-back-slot")
                    .mt(px(APP_HEADER_TOP_PADDING))
                    .ml(px(APP_HEADER_SEARCH_INSET))
                    .w(px(APP_HEADER_BACK_WIDTH))
                    .flex_none()
                    .child(if self.navigation_history.has_previous() {
                        caption_button(
                            "app-header-back", icon!(chevron_left), "返回 (Alt+←)", false,
                            cx.listener(|this, _, _, cx| this.navigate_back(cx)),
                        ).into_any_element()
                    } else {
                        div().id("app-header-back-disabled").size(px(30.0)).flex()
                            .items_center().justify_center().opacity(0.30)
                            .window_control_area(gpui::WindowControlArea::Client)
                            .child(theme::themed_icon(icon!(chevron_left), 15.0, theme::text_secondary().into()))
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .id("app-header-search")
                    .mt(px(APP_HEADER_TOP_PADDING))
                    .ml(px(APP_HEADER_CONTROL_GAP))
                    .w(px(search_width))
                    .flex_none()
                    .relative()
                    .flex()
                    .items_center()
                    .window_control_area(gpui::WindowControlArea::Client)
                    .child(div().flex_1().min_w(px(0.0)).child(search_input))
                    .children((!self.search.is_empty()).then(|| {
                        div()
                            .id("app-header-search-clear")
                            .absolute()
                            .right(px(5.0))
                            .top(px(5.0))
                            .size(px(24.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .cursor_pointer()
                            .window_control_area(gpui::WindowControlArea::Client)
                            .hover(|style| style.bg(theme::bg_hover()))
                            .child(theme::themed_icon(icon!(x), 12.0, theme::text_secondary().into()))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.clear_search(cx);
                                }),
                            )
                    })),
            )
            .child(
                div()
                    .id("app-header-drag")
                    .window_control_area(gpui::WindowControlArea::Drag)
                    .flex_1()
                    .h_full()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|_, event: &gpui::MouseDownEvent, window, _| {
                            if event.click_count >= 2 {
                                window.titlebar_double_click();
                            }
                        }),
                    ),
            )
            .children(self.scan_in_progress.then(|| {
                div()
                    .mt(px(APP_HEADER_TOP_PADDING))
                    .mr_2()
                    .flex_none()
                    .text_xs()
                    .text_color(theme::text_tertiary())
                    .child(crate::i18n::text("ui-scanning-2e7eeb", "正在扫描"))
            }))
            .child(
                div()
                    .mt(px(APP_HEADER_TOP_PADDING))
                    .pr_3()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(caption_button(
                        "app-header-settings", icon!(settings), "设置", false,
                        cx.listener(|this, _, _, cx| {
                            this.show_settings_workspace(settings_page::SettingsWorkspace::Preferences, cx);
                        }),
                    ))
                    .child(caption_button(
                        "app-header-compact", icon!(picture_in_picture_2), "小窗口模式", false,
                        cx.listener(|this, _, window, cx| {
                            if let Err(error) = super::compact_player_window::open(window, this.engine.clone(), cx) {
                                this.status = format!("打开小窗口失败: {error:#}");
                                cx.notify();
                            }
                        }),
                    ))
                    .child(div().w(px(6.0)).flex_none())
                    .child(caption_button(
                        "window-minimize", icon!(minus), "最小化", false,
                        cx.listener(|_, _, window, _| window.minimize_window()),
                    ))
                    .child(caption_button(
                        "window-maximize", icon!(square),
                        if maximized { crate::i18n::text("ui-restore-ddde08", "还原") } else { crate::i18n::text("ui-maximize-82c4aa", "最大化") }, false,
                        cx.listener(|_, _, window, _| {
                            if window.is_maximized() {
                                window.restore_window();
                            } else {
                                window.maximize_window();
                            }
                        }),
                    ))
                    .child(caption_button(
                        "window-close", icon!(x), "关闭", true,
                        cx.listener(|_, _, window, cx| crate::desktop::close(window, cx)),
                    )),
            )
    }

}

impl Drop for MusicApp {
    fn drop(&mut self) {
        if self.config_save_dirty {
            self.flush_config_save();
        }
        self.send(PlayerCommand::Stop);
    }
}

impl MusicApp {
    pub(super) fn show_onboarding(&mut self, cx: &mut Context<Self>) {
        self.onboarding = Some(super::onboarding::Session::default());
        cx.notify();
    }

    pub(super) fn finish_onboarding(&mut self, cx: &mut Context<Self>) {
        self.onboarding = None;
        self.config.onboarding = crate::settings::OnboardingStatus::Finished;
        self.flush_config_save();
        cx.notify();
    }

    pub(super) fn set_appearance(
        &mut self,
        preference: crate::settings::AppearancePreference,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.config.appearance = preference;
        self.save_config();
        self.sync_appearance(window, cx);
        cx.notify();
    }

    fn sync_appearance(&mut self, window: &Window, cx: &mut Context<Self>) {
        use crate::settings::AppearancePreference::*;
        let dark = match self.config.appearance {
            System => matches!(window.appearance(), gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark),
            Light => false,
            Dark => true,
        };
        if super::theme::set_dark(dark) {
            cx.refresh_windows();
        }
    }
}

impl Render for MusicApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::enable_inactive_window_animations(window);
        // 渲染期收集的封面缺失在下一帧收口补载（事件驱动，无轮询定时器）。
        self.drain_artwork_wanted(cx);
        if self.stage_activation_subscription.is_none() {
            self.stage_activation_subscription =
                Some(cx.observe_window_activation(window, |app, window, cx| {
                    if window.is_window_active() {
                        app.sync_immersive_after_visibility(true, cx);
                    }
                }));
        }
        if self.stage_visibility_subscription.is_none() {
            self.stage_visibility_subscription = Some(cx.observe_window_visibility(
                window,
                |app, visibility, _window, cx| {
                    app.sync_immersive_after_visibility(
                        visibility == WindowVisibility::Visible,
                        cx,
                    );
                },
            ));
        }
        #[cfg(not(target_os = "android"))]
        self.start_background_work(cx);
        self.start_runtime_events(cx);
        self.ensure_plugin_sessions_restored(cx);
        if self.appearance_subscription.is_none() {
            self.sync_appearance(window, cx);
            self.appearance_subscription = Some(cx.observe_window_appearance(window, |this, window, cx| {
                this.sync_appearance(window, cx);
            }));
        }
        super::startup_reveal::observe(self, window, cx);
        if self.onboarding.is_some() {
            let content = div()
                .size_full()
                .relative()
                .child(super::onboarding::render(self, window, cx))
                .into_any_element();
            #[cfg(target_os = "android")]
            let content = android_inset_content(content, window, cx);
            return content;
        }

        #[cfg(target_os = "android")]
        if self.mobile_auth_open {
            let content = self.mobile_auth_screen(cx);
            return android_inset_content(content, window, cx);
        }

        let now = std::time::Instant::now();
        if self.sidebar_motion.deadline().is_some_and(|end| now < end) {
            window.request_animation_frame();
        }
        self.finish_stage_transition_if_due(now, cx);
        self.schedule_stage_transition_deadline(window, cx);
        // Compositor owns intermediate frames; one logical wakeup tears down a closed drawer.
        self.queue_drawer_motion.advance(window.animation_time());
        if let Some(deadline) = self.queue_drawer_motion.deadline()
            && deadline > now
        {
            window.request_invalidation_for(cx.entity_id(), deadline, cx);
        }

        // Route restoration may request the Stage before this frame's surface decision. Resolve it
        // first so the very same frame constructs the drawer and only then arms its presentation
        // fence; otherwise the animation clock could start one frame before the Stage exists.
        let current_route = route::current_route(cx);
        if current_route == AppRoute::Player && !self.stage_open && self.stage_progress < 0.001 {
            self.open_stage(cx);
        }
        // All retained chrome children sample exactly the same transition epoch.
        self.sync_stage_chrome_motion();

        let stage_prewarm = !self.stage_prepared
            && !self.stage_open
            && !self.stage_animating
            && self
                .stage_prewarm_after
                .is_some_and(|deadline| deadline <= now);
        if !self.stage_prepared
            && !self.stage_open
            && !self.stage_animating
            && let Some(deadline) = self.stage_prewarm_after
            && deadline > now
        {
            // Exactly one deferred invalidation; the transport interaction frame never builds the
            // hidden immersive tree.
            window.request_invalidation_at(deadline, cx);
        }
        if stage_prewarm {
            self.stage_prepared = true;
            self.stage_prewarm_after = None;

            // Prepare retained Stage entities without exposing a fullscreen
            // prewarm compositor layer over the Home page.
            let fluid_background = self.ensure_fluid_background(cx);
            let track_id = self
                .snapshot
                .current_track
                .as_ref()
                .map_or(0, |track| track.id);
            let palette = self.artwork_palettes.get(&track_id).cloned();
            let dynamic_blur = self.config.dynamic_blur;
            let blur_radius = self.config.blur_radius;
            let fluid_color = self.config.stage.fluid_color;
            let audio_intensity = self.config.stage.effect_strength(crate::settings::StageEffect::FluidPulse);
            fluid_background.update(cx, |view, cx| {
                view.sync(
                    track_id,
                    palette,
                    dynamic_blur,
                    blur_radius,
                    fluid_color,
                    audio_intensity,
                    false,
                    cx,
                );
            });
            let _ = player::render(self, cx, fluid_background);
            let _ = stage_controls::titlebar_view(self, cx);
        }

        let is_idle = !cfg!(target_os = "android") && self.stage_open
            && self.active_modal.is_none()
            && self.stage_last_user_activity.elapsed() >= stage_chrome::IDLE_TIMEOUT
            && !self.seeking
            && !self.volume_dragging
            && !self.stage_controls_hovered;

        if !cfg!(target_os = "android")
            && self.stage_open
            && self.stage_suppress_wake_until.is_none()
            && !is_idle
            && !self.seeking
            && !self.volume_dragging
            && !self.stage_controls_hovered
        {
            let deadline = self.stage_last_user_activity + stage_chrome::IDLE_TIMEOUT;
            if deadline > now {
                window.request_invalidation_at(deadline, cx);
            }
        }

        // Prewarming does not imply visibility: only the actual Stage
        // transition may mount a fullscreen composited/hit-test surface.
        let stage_surface_needed =
            stage_drawer_needs_surface(self.stage_progress, self.stage_animating);
        let fluid_background = stage_surface_needed.then(|| {
            let fluid_background = self.ensure_fluid_background(cx);
            let fluid_track_id = self
                .snapshot
                .current_track
                .as_ref()
                .map_or(0, |track| track.id);
            let fluid_palette = self.artwork_palettes.get(&fluid_track_id).cloned();
            // Keep the ambient field alive whenever any Stage progress is
            // visible. Transport state and drawer motion must not freeze it.
            let fluid_active = (self.stage_open || self.stage_progress > 0.001)
                && self.config.stage.background == crate::settings::StageBackground::Fluid;
            let fluid_dynamic = self.config.dynamic_blur;
            fluid_background.update(cx, |view, cx| {
                view.sync(
                    fluid_track_id,
                    fluid_palette,
                    fluid_dynamic,
                    self.config.blur_radius,
                    self.config.stage.fluid_color,
                    self.config.stage.effect_strength(crate::settings::StageEffect::FluidPulse),
                    fluid_active,
                    cx,
                );
            });
            fluid_background
        });

        self.arm_stage_transition_after_present(window, cx);

        let stage_fully_covering =
            self.stage_open && self.stage_progress >= 0.999 && !self.stage_animating;
        #[cfg(target_os = "android")]
        {
            crate::android::set_stage_system_bar(
                stage_fully_covering,
                self.stage_suppress_wake_until.is_some() && self.active_modal.is_none(),
            );
            super::touch_feedback::surface(if self.stage_open
                || self.stage_animating
                || self.mobile_menu_open
                || self.active_modal.is_some()
                || self.mobile_auth_is_open()
            {
                None
            } else {
                Some(self.queue_drawer_open || self.queue_drawer_motion.deadline().is_some())
            });
            use super::touch_seek::Surface as SeekSurface;
            let seek_surface = if self.active_modal.is_some()
                || self.mobile_menu_open || self.mobile_auth_is_open()
                || self.queue_drawer_open || self.queue_drawer_motion.deadline().is_some()
            {
                None
            } else if stage_fully_covering {
                Some(SeekSurface::Stage)
            } else if !self.stage_open && !self.stage_animating {
                Some(SeekSurface::Capsule)
            } else {
                None
            };
            super::touch_seek::surface(seek_surface);
            crate::android::set_home_pan_gate(
                self.page == AppPage::Home && !self.stage_open && !self.stage_animating
                    && !self.mobile_menu_open && !self.queue_drawer_open
                    && self.active_modal.is_none() && !self.mobile_auth_is_open(),
            );
        }

        // Once the immersive Stage fully covers the window, do not even synchronize/build the
        // hidden application shell. This removes sidebar/online-playlist/mini-player work from
        // transport and drag frames.
        let base_shell = if stage_fully_covering {
            // The stage can miss its first composited frame on resize or a swapchain
            // redraw. Never expose the light Home canvas under a fully open stage.
            div().size_full().bg(theme::STAGE_BG).into_any_element()
        } else {
            #[cfg(not(target_os = "android"))]
            let (playback_progress, playback_time) = self.ensure_playback_progress(cx);
            let main_page = match self.page {
                AppPage::Player => {
                    if self.previous_page == AppPage::Player {
                        AppPage::Home
                    } else {
                        self.previous_page
                    }
                }
                page => page,
            };

            let home_page = self.ensure_home_page(cx);
            let library_page = self.ensure_library_page(cx);
            let online_playlist_page = self.ensure_online_playlist_page(cx);
            let search_input = self.ensure_search_input(cx);
            let show_search_history = search_input.read(cx).focus_handle(cx).is_focused(window)
                && self.search.trim().is_empty()
                && !self.config.search_history.is_empty();
            let viewport_width = f32::from(window.viewport_size().width);
            let sidebar_width = sidebar_visible_width(self, viewport_width, now);
            let brand_width = header_brand_width(sidebar_width);
            let search_width = header_search_width(viewport_width, brand_width);
            let content = match main_page {
                AppPage::Home => home_page.clone().into_any_element(),
                AppPage::Library | AppPage::Search => library_page.into_any_element(),
                AppPage::Player => home_page.into_any_element(),
                AppPage::Settings => {
                    self.request_output_devices(cx);
                    settings_page::render(self, cx)
                },
                AppPage::OnlinePlaylist => online_playlist_page.into_any_element(),
            };

            #[cfg(target_os = "android")]
            let header = self.mobile_header(cx).into_any_element();
            #[cfg(target_os = "android")]
            let mobile_menu = self.mobile_menu_open.then(|| self.mobile_menu(window, cx));
            #[cfg(not(target_os = "android"))]
            let header = self.app_header(search_input, window, sidebar_width, search_width, cx).into_any_element();
            #[cfg(target_os = "android")]
            let transport = (!self.stage_open && !self.stage_animating).then(|| {
                let backdrop = matches!(main_page, AppPage::Home | AppPage::OnlinePlaylist);
                self.mobile_transport(backdrop, window, cx).into_any_element()
            });
            #[cfg(not(target_os = "android"))]
            let transport = player::mini_player(
                self, cx, viewport_width, playback_progress, playback_time,
            ).into_any_element();
            div()
                .id("music-app-base-shell")
                .size_full()
                .relative()
                .flex()
                .flex_col()
                .bg(theme::bg_canvas())
                .text_color(theme::text_primary())
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    let key = event.keystroke.key.as_str();
                    let modifiers = event.keystroke.modifiers;
                    if key == "escape" && this.home_source_menu {
                        cx.stop_propagation();
                        this.toggle_home_sources(cx);
                    } else if key == "escape" && this.search_scope_dropdown_open {
                        cx.stop_propagation();
                        this.toggle_search_scope_menu(cx);
                    } else if key == "escape" && this.queue_drawer_open {
                        cx.stop_propagation();
                        this.begin_queue_drawer_transition(false, cx);
                    } else if this.acoustid_key_active {
                        this.update_acoustid_key(key, cx);
                    } else if modifiers.alt && key == "left" {
                        cx.stop_propagation();
                        this.navigate_back(cx);
                    } else if modifiers.control && key.eq_ignore_ascii_case("f") {
                        this.search_active = true;
                        if this.base_page() != AppPage::Search {
                            this.remember_navigation();
                            this.display_base_page(AppPage::Search, cx);
                            this.trigger_online_search(this.search.clone(), cx);
                        }
                        if let Some(input) = &this.search_input {
                            let handle = input.read(cx).focus_handle(cx);
                            window.focus(&handle, cx);
                        }
                        cx.notify();
                    } else if this.typing_in_text_input(window, cx) {
                        // Space moves the caret inside search/plugin inputs; arrow keys there
                        // move the caret too. Never translate them into transport commands.
                    } else if key == "space" {
                        this.toggle_play(cx);
                    } else if key == "left" {
                        this.seek_relative(-10_000, cx);
                    } else if key == "right" {
                        this.seek_relative(10_000, cx);
                    }
                }))
                .child({
                    #[cfg(target_os = "android")]
                    { div().flex_none().pt(px(android_safe_bars(cx).0)).child(header) }
                    #[cfg(not(target_os = "android"))]
                    { header }
                })
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h(px(0.0))
                        .when(cfg!(target_os = "android"), |body| body.pb(px(android_safe_bars(cx).1)))
                        .children((sidebar_width > 0.0).then(|| {
                            div()
                                .w(px(sidebar_width))
                                .h_full()
                                .flex_none()
                                .overflow_hidden()
                                .bg(theme::bg_sidebar())
                                .border_r_1()
                                .border_color(theme::border_hairline())
                                .child(sidebar(self, sidebar_full_width(viewport_width), cx))
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .h_full()
                                .overflow_hidden()
                                .when(cfg!(target_os = "android")
                                    && !matches!(main_page, AppPage::Home | AppPage::OnlinePlaylist), |page| {
                                    page.pb(px(super::control_glass::MOBILE_CAPSULE_RESERVE))
                                })
                                .child(content),
                        ),
                )
                .children({
                    #[cfg(target_os = "android")]
                    { transport }
                    #[cfg(not(target_os = "android"))]
                    { Some(transport) }
                })
                .children({
                    #[cfg(target_os = "android")]
                    { mobile_menu }
                    #[cfg(not(target_os = "android"))]
                    { None::<gpui::AnyElement> }
                })
                .children((!cfg!(target_os = "android") && show_search_history).then(|| {
                    div()
                        .absolute()
                        .top(px(APP_HEADER_HEIGHT - 4.0))
                         .left(px(
                            brand_width + APP_HEADER_SEARCH_INSET + APP_HEADER_BACK_WIDTH + APP_HEADER_CONTROL_GAP,
                        ))
                        .w(px(search_width.max(232.0)))
                        .occlude()
                        .child(search_history_dropdown(self, cx))
                }))
                .into_any_element()
        };

        let stage_drawer = if stage_surface_needed {
            let fluid_background = fluid_background
                .clone()
                .expect("Stage surface requires a prepared fluid background");
            let viewport_height = f32::from(window.viewport_size().height);
            let stage_position = |progress: f32| {
                point(
                    px(0.0),
                    px(viewport_height * (1.0 - progress.clamp(0.0, 1.0))),
                )
            };
            // The immersive surface is a real bottom drawer. Keep opacity at 1.0 and move the
            // already-composited retained layer instead of cross-fading it with the application
            // shell. This avoids the translucent double-exposure visible during enter/exit and
            // preserves continuous reversal by starting from the sampled logical progress.
            let motion = AnimationProperty::translation(
                stage_position(self.stage_transition_from),
                stage_position(self.stage_transition_to),
            );
            #[cfg(target_os = "android")]
            let stage_titlebar_top = cx.global::<crate::android::ContentInsets>().stage_top;
            #[cfg(not(target_os = "android"))]
            let stage_titlebar_top = 0.0;
            let stage_titlebar = div()
                .w_full()
                .h(px(APP_HEADER_HEIGHT))
                .child(AnyView::from(stage_controls::titlebar_view(self, cx)));

            let stage_layer = div()
                .id("stage-drawer-root")
                .absolute()
                .inset_0()
                .overflow_hidden()
                .bg(theme::STAGE_BG)
                .text_color(theme::TEXT_WHITE)
                .on_mouse_move(
                    cx.listener(|this, event: &gpui::MouseMoveEvent, _window, cx| {
                        this.handle_stage_mouse_move(event.position, cx);
                    }),
                )
                // Do not install a blanket click handler on the Stage parent:
                // a dedicated topmost wake overlay (below) consumes the FIRST
                // click only while chrome is hidden, preventing click-through.
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    let key = event.keystroke.key.as_str();
                    if key == "escape" {
                        cx.stop_propagation();
                        if this.active_modal.is_some() {
                            this.close_modal(cx);
                        } else if this.queue_drawer_open {
                            this.begin_queue_drawer_transition(false, cx);
                        } else {
                            this.close_stage(cx);
                        }
                    } else if this.typing_in_text_input(window, cx) {
                        // Caret keys belong to focused text inputs even with the stage open.
                    } else if key == "space" {
                        this.toggle_play(cx);
                    } else if key == "left" {
                        this.seek_relative(-10_000, cx);
                    } else if key == "right" {
                        this.seek_relative(10_000, cx);
                    }
                }))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .overflow_hidden()
                        .child(player::render(self, cx, fluid_background.clone())),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(stage_titlebar_top))
                        .left(px(0.0))
                        .right(px(0.0))
                        .child(stage_titlebar),
                )
                // Last-painted, transparent and occluding: motion and wheel
                // never reveal chrome. The first LEFT click wakes it, is
                // stopped here, and cannot reach the underlying lyrics/seek
                // controls. The overlay disappears when chrome is visible.
                .children(
                    (self.stage_open && stage_chrome::needs_wake_surface(self)).then(|| {
                        div()
                            .id("stage-click-to-wake")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.reveal_stage_controls_from_click(cx);
                                }),
                            )
                    }),
                );

            if cfg!(target_os = "android") {
                // Translate the native scene directly; do not capture the full Stage
                // (including the animated background) into a second display-sized texture.
                let id = ElementId::NamedInteger(
                    SharedString::new_static("mobile-stage-drawer-motion"),
                    self.stage_transition_epoch,
                );
                let surface = if self.stage_transition_started_at.is_some() {
                    let animation = Animation::from_spec(
                        AnimationSpec::new(self.stage_transition_duration)
                            .ease(stage_transition_easing(self.stage_transition_to)),
                    )
                    .with_property(motion);
                    stage_layer
                        .with_visual_animation(id, animation)
                        .expect("mobile stage translation uses the presentation lane")
                        .into_any_element()
                } else if self.stage_animating {
                    stage_layer
                        .with_stable_sampled_animation(id, motion, 0.0, false)
                        .into_any_element()
                } else {
                    stage_layer.into_any_element()
                };
                Some(surface)
            } else {
            let stage_layer = stage_layer.composite_layer();
            // Keep the same element identity above the Stage from the first
            // sample through the fully open state. Removing the animation
            // wrapper at 220 ms remounts the lyric descendants and restarts
            // their longer stagger. The completed scene track rests at 0 px.
            let id = ElementId::NamedInteger(
                SharedString::new_static("stage-drawer-motion"),
                self.stage_transition_epoch,
            );
            let stage_surface = if self.stage_transition_started_at.is_some() {
                let easing = stage_transition_easing(self.stage_transition_to);
                let animation = Animation::from_spec(
                    AnimationSpec::new(self.stage_transition_duration).ease(easing),
                )
                .with_property(motion);
                stage_layer
                    .with_visual_animation(id, animation)
                    .expect("stage drawer translation uses the presentation lane")
                    .into_any_element()
            } else {
                stage_layer
                    .with_stable_sampled_animation(
                        id,
                        motion,
                        if self.stage_animating { 0.0 } else { 1.0 },
                        false,
                    )
                    .into_any_element()
            };
            Some(stage_surface)
            }
        } else {
            None
        };

        // Scope keyboard input to the same queue sheet on either surface.
        // Bind once per opening and restore the previous focus on close.
        if self.queue_drawer_open && self.queue_drawer_focus.is_none() {
            let previous = window.focused(cx);
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            self.queue_drawer_focus = Some((focus, previous));
        } else if !self.queue_drawer_open
            && let Some((focus, previous)) = self.queue_drawer_focus.take()
            && focus.is_focused(window)
        {
            if let Some(previous) = previous {
                window.focus(&previous, cx);
            } else {
                window.blur(cx);
            }
        }
        // One shared queue above the active surface and below dialogs.
        let queue_drawer = (self.queue_drawer_open || self.queue_drawer_motion.deadline().is_some())
            .then(|| {
                queue_drawer::render(
                    self,
                    self.queue_drawer_focus.as_ref().map(|(focus, _)| focus),
                    cx,
                    window,
                )
            });
        let global_modal = super::components::modal::render(self, cx);
        let content = div()
            .id("music-app-root")
            .size_full()
            .relative()
            .overflow_hidden()
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _window, cx| {
                    if this.drag_target.is_some() {
                        this.commit_drag(cx);
                    }
                }),
            )
            .child(base_shell)
            .children(stage_drawer)
            .children(queue_drawer)
            .children(global_modal)
            .children(self.toast_stack.as_ref().map(|stack| {
                div()
                    .absolute()
                    .right(px(24.0))
                    .bottom(px(92.0))
                    .child(AnyView::from(stack.clone()))
                    .into_any_element()
            }))
            .into_any_element();
        #[cfg(target_os = "android")]
        let content = android_inset_content(content, window, cx);
        content
    }
}

pub(super) fn android_safe_bars(_cx: &App) -> (f32, f32) {
    #[cfg(target_os = "android")]
    {
        let safe = _cx.global::<crate::android::ContentInsets>();
        (safe.stage_top, safe.stage_bottom)
    }
    #[cfg(not(target_os = "android"))]
    (0.0, 0.0)
}

#[cfg(target_os = "android")]
fn android_inset_content(content: gpui::AnyElement, window: &Window, cx: &App) -> gpui::AnyElement {
    let keyboard = cx.try_global::<crate::android::ContentInsets>()
        .map_or(0.0, |insets| insets.keyboard_bottom);
    if keyboard == 0.0 {
        return content;
    }
    let height = (f32::from(window.viewport_size().height) - keyboard).max(1.0);
    div().size_full().bg(theme::bg_canvas()).child(
        div().relative().w_full().h(px(height)).child(content),
    ).into_any_element()
}

const SIDEBAR_HOVER_GROUP: &str = "music-app-sidebar-hover";
const SIDEBAR_SCROLLBAR_TRACK_INSET: f32 = 6.0;
const SIDEBAR_SCROLLBAR_TRACK_WIDTH: f32 = 10.0;
const SIDEBAR_SCROLLBAR_THUMB_WIDTH: f32 = 3.0;
const SIDEBAR_SCROLLBAR_RIGHT_INSET: f32 = 0.0;
const SIDEBAR_SCROLLBAR_MIN_THUMB: f32 = 36.0;
const SIDEBAR_SCROLLBAR_MAX_THUMB: f32 = 88.0;

/// Drag payload for the custom sidebar rail. The unit struct only exists so
/// `on_drag_move` can filter to this rail; geometry comes from the shared
/// `ScrollHandle` at drag time.
#[derive(Clone)]
struct SidebarScrollDrag;

/// A real-width scroll rail revealed only while the pointer is inside the
/// sidebar. Hidden rails still occupy the right padding but never cover list
/// content, so hover reveal does not shift layout.
fn sidebar_scrollbar(app: &MusicApp, cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    let viewport = app.sidebar_scroll.bounds();
    let viewport_height = f32::from(viewport.size.height);
    let max_offset = f32::from(app.sidebar_scroll.max_offset().height);
    let offset = f32::from(app.sidebar_scroll.offset().y);
    let Some(geometry) = scrollbar_geometry_with_thumb_limit(
        viewport_height,
        max_offset,
        offset,
        SIDEBAR_SCROLLBAR_TRACK_INSET,
        SIDEBAR_SCROLLBAR_MIN_THUMB,
        SIDEBAR_SCROLLBAR_MAX_THUMB,
    ) else {
        return div().into_any_element();
    };

    let thumb = div()
        .absolute()
        .top(px(geometry.thumb_top))
        .right(px((SIDEBAR_SCROLLBAR_TRACK_WIDTH
            - SIDEBAR_SCROLLBAR_THUMB_WIDTH)
            / 2.0))
        .w(px(SIDEBAR_SCROLLBAR_THUMB_WIDTH))
        .h(px(geometry.thumb_height))
        .rounded_full()
        .opacity(0.56)
        .bg(theme::text_tertiary())
        .hover(|s| s.bg(theme::text_secondary()));

    let dragging = app.sidebar_scroll_grab.is_some();
    let mut rail = div()
        .id("sidebar-scrollbar")
        .absolute()
        .top(px(SIDEBAR_SCROLLBAR_TRACK_INSET))
        .bottom(px(SIDEBAR_SCROLLBAR_TRACK_INSET))
        .right(px(SIDEBAR_SCROLLBAR_RIGHT_INSET))
        .w(px(SIDEBAR_SCROLLBAR_TRACK_WIDTH))
        .rounded_full()
        .opacity(if dragging { 1.0 } else { 0.0 })
        .transition(theme::hover_transition());
    if !dragging {
        rail = rail.group_hover(SIDEBAR_HOVER_GROUP, |style| style.opacity(1.0));
    }
    rail.cursor_pointer()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                let viewport = this.sidebar_scroll.bounds();
                let viewport_height = f32::from(viewport.size.height);
                let max_offset = f32::from(this.sidebar_scroll.max_offset().height);
                let offset = f32::from(this.sidebar_scroll.offset().y);
                let Some(geometry) = scrollbar_geometry_with_thumb_limit(
                    viewport_height,
                    max_offset,
                    offset,
                    SIDEBAR_SCROLLBAR_TRACK_INSET,
                    SIDEBAR_SCROLLBAR_MIN_THUMB,
                    SIDEBAR_SCROLLBAR_MAX_THUMB,
                ) else {
                    return;
                };
                let local_y = f32::from(event.position.y)
                    - f32::from(viewport.top())
                    - SIDEBAR_SCROLLBAR_TRACK_INSET;
                // Grabbing the thumb must not jump its center to the pointer.
                let on_thumb = local_y >= geometry.thumb_top
                    && local_y <= geometry.thumb_top + geometry.thumb_height;
                let grab_offset = if on_thumb {
                    local_y - geometry.thumb_top
                } else {
                    geometry.thumb_height / 2.0
                };
                this.sidebar_scroll_grab = Some(grab_offset);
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
                this.sidebar_scroll
                    .set_offset(point(px(0.0), px(-progress * max_offset)));
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_mouse_up(
            gpui::MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.sidebar_scroll_grab = None;
                cx.notify();
            }),
        )
        .on_mouse_up_out(
            gpui::MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.sidebar_scroll_grab = None;
                cx.notify();
            }),
        )
        .on_drag(SidebarScrollDrag, |_, _, _, cx| cx.new(|_| gpui::Empty))
        .on_drag_move::<SidebarScrollDrag>(cx.listener(
            |this, event: &gpui::DragMoveEvent<SidebarScrollDrag>, _window, cx| {
                let viewport_height = f32::from(this.sidebar_scroll.bounds().size.height);
                let max_offset = f32::from(this.sidebar_scroll.max_offset().height);
                let offset = f32::from(this.sidebar_scroll.offset().y);
                let Some(geometry) = scrollbar_geometry_with_thumb_limit(
                    viewport_height,
                    max_offset,
                    offset,
                    SIDEBAR_SCROLLBAR_TRACK_INSET,
                    SIDEBAR_SCROLLBAR_MIN_THUMB,
                    SIDEBAR_SCROLLBAR_MAX_THUMB,
                ) else {
                    return;
                };
                let local_y = f32::from(event.event.position.y) - f32::from(event.bounds.top());
                let grab_offset = this
                    .sidebar_scroll_grab
                    .unwrap_or(geometry.thumb_height / 2.0);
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
                this.sidebar_scroll.set_offset(point(px(0.0), px(target)));
                cx.notify();
            },
        ))
        .child(thumb)
        .into_any_element()
}

fn search_history_dropdown(app: &MusicApp, cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    let history = app.config.search_history.clone();
    div()
        .w_full()
        .p_3()
        .rounded_xl()
        .bg(theme::bg_card())
        .border_1()
        .border_color(theme::border_card())
        .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_sm())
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
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme::text_tertiary())
                        .child(crate::i18n::text("ui-search-history-82fe5c", "搜索历史记录")),
                )
                .child(
                    div()
                        .id("sidebar-search-history-clear")
                        .px_1()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(theme::text_secondary())
                        .hover(|style| style.text_color(theme::text_primary()))
                        .transition(theme::press_transition())
                        .child(crate::i18n::text("ui-clear-9d2998", "清理"))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.clear_search_history(cx);
                            }),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(history.into_iter().map(|query| {
                    let apply = query.clone();
                    div()
                        .id(SharedString::from(format!(
                            "sidebar-search-history-{query}"
                        )))
                        .px_3()
                        .py_1p5()
                        .rounded_full()
                        .bg(theme::bg_hover())
                        .text_xs()
                        .text_color(theme::text_primary())
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::accent_red_muted()))
                        .transition(theme::press_transition())
                        .child(query)
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.apply_search_query(apply.clone(), cx);
                            }),
                        )
                        .into_any_element()
                })),
        )
        .into_any_element()
}

const SIDEBAR_MY_MODULES: [SidebarMyModule; 5] = [
    SidebarMyModule::OnlineLiked,
    SidebarMyModule::PlayerFavorites,
    SidebarMyModule::Recent,
    SidebarMyModule::LocalMusic,
    SidebarMyModule::CloudDrive,
];

pub(crate) fn sidebar_my_module_visual(module: SidebarMyModule) -> (&'static str, &'static str) {
    match module {
        SidebarMyModule::OnlineLiked => ("平台喜欢的音乐", icon!(heart)),
        SidebarMyModule::PlayerFavorites => ("播放器收藏", icon!(heart_handshake)),
        SidebarMyModule::Recent => ("最近播放", icon!(history)),
        SidebarMyModule::LocalMusic => ("本地音乐", icon!(music)),
        SidebarMyModule::CloudDrive => ("我的音乐网盘", icon!(cloud)),
        SidebarMyModule::Unknown => ("未知模块", icon!(settings)),
    }
}

/// Keep the user's pinned/collapsed order, drop duplicates and modules this
/// build does not support, and append newly introduced modules to the
/// collapsed group so they never push the pinned list taller unexpectedly.
fn sanitized_sidebar_modules(
    pinned: &[SidebarMyModule],
    collapsed: &[SidebarMyModule],
    available: &[SidebarMyModule],
) -> (Vec<SidebarMyModule>, Vec<SidebarMyModule>) {
    let mut seen = HashSet::new();
    let mut next_pinned = Vec::new();
    let mut next_collapsed = Vec::new();
    for module in pinned {
        if available.contains(module) && seen.insert(*module) {
            next_pinned.push(*module);
        }
    }
    for module in collapsed {
        if available.contains(module) && seen.insert(*module) {
            next_collapsed.push(*module);
        }
    }
    for module in available {
        if seen.insert(*module) {
            next_collapsed.push(*module);
        }
    }
    (next_pinned, next_collapsed)
}

fn sidebar_my_header(cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    div()
        .id("sidebar-my-header")
        .group("sidebar-my-header")
        .flex()
        .items_center()
        .justify_between()
        .px_2()
        .pt_2()
        .pb_1()
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(theme::text_tertiary())
                .child(crate::i18n::text("ui-my-music-7f1d9d", "我的")),
        )
        .child(
            div()
                .id("sidebar-my-edit")
                .p_1()
                .rounded_md()
                .cursor_pointer()
                .opacity(0.0)
                .group_hover("sidebar-my-header", |style| style.opacity(1.0))
                .hover(|style| style.bg(theme::bg_hover()))
                .transition(theme::hover_transition())
                .child(theme::themed_icon(
                    icon!(pencil_line),
                    13.0,
                    theme::text_tertiary().into(),
                ))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.open_sidebar_modules_editor(cx)),
                ),
        )
        .into_any_element()
}

fn sidebar_my_expand_toggle(expanded: bool, cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    div()
        .id("sidebar-my-toggle")
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1p5()
        .rounded_md()
        .cursor_pointer()
        .hover(|style| style.bg(theme::bg_hover()))
        .transition(theme::hover_transition())
        .child(theme::themed_icon(
            if expanded {
                icon!(chevron_up)
            } else {
                icon!(chevron_down)
            },
            13.0,
            theme::text_tertiary().into(),
        ))
        .child(
            div()
                .text_xs()
                .text_color(theme::text_tertiary())
                .child(if expanded { crate::i18n::text("ui-collapse-afd4b7", "收起") } else { crate::i18n::text("ui-more-38844b", "更多") }),
        )
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.sidebar_my_expanded = !this.sidebar_my_expanded;
                cx.notify();
            }),
        )
        .into_any_element()
}

fn sidebar_my_module_item(
    module: SidebarMyModule,
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    let (label, icon) = sidebar_my_module_visual(module);
    let active = match module {
        SidebarMyModule::OnlineLiked => {
            app.page == AppPage::OnlinePlaylist
                && app
                    .active_online_playlist
                    .as_ref()
                    .is_some_and(|playlist| playlist.title == crate::i18n::text("ui-liked-songs-ce676b","我喜欢的音乐"))
        }
        SidebarMyModule::PlayerFavorites => {
            app.page == AppPage::Library && app.library_tab == LibraryTab::Favorites
        }
        SidebarMyModule::Recent => {
            app.page == AppPage::Library && app.library_tab == LibraryTab::Recent
        }
        SidebarMyModule::LocalMusic => {
            app.page == AppPage::Library && app.library_tab == LibraryTab::Songs
        }
        SidebarMyModule::CloudDrive => {
            app.page == AppPage::OnlinePlaylist
                && app
                    .active_online_playlist
                    .as_ref()
                    .is_some_and(|playlist| playlist.title == crate::i18n::text("ui-my-music-cloud-6abf4a","我的音乐网盘"))
        }
        SidebarMyModule::Unknown => false,
    };
    match module {
        SidebarMyModule::OnlineLiked => sidebar_item(
            label,
            icon,
            active,
            cx.listener(|this, _, _, cx| {
                this.load_and_show_user_favorite_playlist(cx);
            }),
        )
        .into_any_element(),
        SidebarMyModule::PlayerFavorites => sidebar_item(
            label,
            icon,
            active,
            cx.listener(|this, _, _, cx| {
                this.show_library_tab(LibraryTab::Favorites, cx);
            }),
        )
        .into_any_element(),
        SidebarMyModule::Recent => sidebar_item(
            label,
            icon,
            active,
            cx.listener(|this, _, _, cx| {
                this.show_library_tab(LibraryTab::Recent, cx);
            }),
        )
        .into_any_element(),
        SidebarMyModule::LocalMusic => sidebar_item(
            label,
            icon,
            active,
            cx.listener(|this, _, _, cx| {
                this.show_library_tab(LibraryTab::Songs, cx);
            }),
        )
        .into_any_element(),
        SidebarMyModule::CloudDrive => sidebar_item(
            label,
            icon,
            active,
            cx.listener(|this, _, _, cx| {
                this.load_and_show_cloud_library(cx);
            }),
        )
        .into_any_element(),
        SidebarMyModule::Unknown => div().into_any_element(),
    }
}

fn sidebar(app: &MusicApp, width: f32, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let track_count = app.tracks.len();

    let (my_section, created_section, collected_section, music_library_section) = if app
        .has_online_plugins
        && app.online_authenticated
    {
        let provider_labels = crate::plugin::management::provider_display_labels();
        let multi_provider = provider_labels.len() > 1;
        let source_label = |route: &crate::plugin::abi::PluginRoute| {
            multi_provider
                .then(|| provider_labels.get(&route.provider_id))
                .flatten()
                .cloned()
        };
        let mut created_playlists = Vec::new();
        let mut collected_playlists = Vec::new();
        for (route, pl) in &app.online_user_playlists {
            if pl.editable {
                created_playlists.push((route, pl));
            } else {
                collected_playlists.push((route, pl));
            }
        }

        let created_section = if created_playlists.is_empty() {
            None
        } else {
            let count = created_playlists.len();
            let collapsed = app.sidebar_created_playlists_collapsed;
            let mut group = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(render_playlist_group_header(
                    crate::i18n::text("ui-created-playlists-082691","创建的歌单"),
                    count,
                    collapsed,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_created_playlists_collapsed =
                            !this.sidebar_created_playlists_collapsed;
                        cx.notify();
                    }),
                ));
            if !collapsed {
                for (route, pl) in created_playlists {
                    let is_active = app.page == AppPage::OnlinePlaylist
                        && app
                            .active_online_playlist
                            .as_ref()
                            .is_some_and(|p| p.title == pl.name);
                    let source = source_label(route);
                    group = group.child(render_playlist_sidebar_item(
                        route.clone(),
                        pl.clone(),
                        is_active,
                        source,
                        cx,
                    ));
                }
            }
            Some(group)
        };

        let collected_section = if collected_playlists.is_empty() {
            None
        } else {
            let count = collected_playlists.len();
            let collapsed = app.sidebar_collected_playlists_collapsed;
            let mut group = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(render_playlist_group_header(
                    crate::i18n::text("ui-saved-playlists-006d22","收藏的歌单"),
                    count,
                    collapsed,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_collected_playlists_collapsed =
                            !this.sidebar_collected_playlists_collapsed;
                        cx.notify();
                    }),
                ));
            if !collapsed {
                for (route, pl) in collected_playlists {
                    let is_active = app.page == AppPage::OnlinePlaylist
                        && app
                            .active_online_playlist
                            .as_ref()
                            .is_some_and(|p| p.title == pl.name);
                    let source = source_label(route);
                    group = group.child(render_playlist_sidebar_item(
                        route.clone(),
                        pl.clone(),
                        is_active,
                        source,
                        cx,
                    ));
                }
            }
            Some(group)
        };

        let (my_pinned, my_collapsed) = sanitized_sidebar_modules(
            &app.config.sidebar_my_pinned,
            &app.config.sidebar_my_collapsed,
            &SIDEBAR_MY_MODULES,
        );
        let mut my_items = div().flex().flex_col().gap_1();
        for module in &my_pinned {
            my_items = my_items.child(sidebar_my_module_item(*module, app, cx));
        }
        if app.sidebar_my_expanded {
            for module in &my_collapsed {
                my_items = my_items.child(sidebar_my_module_item(*module, app, cx));
            }
        }
        if !my_collapsed.is_empty() {
            my_items = my_items.child(sidebar_my_expand_toggle(app.sidebar_my_expanded, cx));
        }
        let my_sec = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(sidebar_my_header(cx))
            .child(my_items);

        let lib_sec = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(sidebar_section_header(crate::i18n::text("ui-library-ab183d","音乐库")))
            .child(sidebar_item(
                crate::i18n::text("ui-album-9e0707","专辑"),
                icon!(disc_3),
                app.page == AppPage::Library && app.library_tab == LibraryTab::Albums,
                cx.listener(|this, _, _, cx| this.show_library_tab(LibraryTab::Albums, cx)),
            ))
            .child(sidebar_item(
                crate::i18n::text("ui-artist-810452","艺术家"),
                icon!(users_round),
                app.page == AppPage::Library && app.library_tab == LibraryTab::Artists,
                cx.listener(|this, _, _, cx| this.show_library_tab(LibraryTab::Artists, cx)),
            ))
            .child(sidebar_item(
                crate::i18n::text("ui-play-queue-f01b68","播放队列"),
                icon!(list_music),
                app.page == AppPage::Library && app.library_tab == LibraryTab::Playlists,
                cx.listener(|this, _, _, cx| {
                    this.show_library_tab(LibraryTab::Playlists, cx);
                }),
            ));

        (
            Some(my_sec),
            created_section,
            collected_section,
            Some(lib_sec),
        )
    } else {
        // Pure local music mode or unauthenticated: clean, focused navigation
        let local_sec = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(sidebar_section_header(crate::i18n::text("ui-library-ab183d","音乐库")))
            .child(sidebar_item(
                crate::i18n::text("ui-local-music-a9531e","本地音乐"),
                icon!(music),
                app.page == AppPage::Library && app.library_tab == LibraryTab::Songs,
                cx.listener(|this, _, _, cx| {
                    this.show_library_tab(LibraryTab::Songs, cx);
                }),
            ))
            .child(sidebar_item(
                crate::i18n::text("ui-player-favorites-c55605","播放器收藏"),
                icon!(heart_handshake),
                app.page == AppPage::Library && app.library_tab == LibraryTab::Favorites,
                cx.listener(|this, _, _, cx| {
                    this.show_library_tab(LibraryTab::Favorites, cx);
                }),
            ))
            .child(sidebar_item(
                crate::i18n::text("ui-recently-played-c35040","最近播放"),
                icon!(history),
                app.page == AppPage::Library && app.library_tab == LibraryTab::Recent,
                cx.listener(|this, _, _, cx| {
                    this.show_library_tab(LibraryTab::Recent, cx);
                }),
            ))
            .child(sidebar_item(
                crate::i18n::text("ui-album-9e0707","专辑"),
                icon!(disc_3),
                app.page == AppPage::Library && app.library_tab == LibraryTab::Albums,
                cx.listener(|this, _, _, cx| this.show_library_tab(LibraryTab::Albums, cx)),
            ))
            .child(sidebar_item(
                crate::i18n::text("ui-artist-810452","艺术家"),
                icon!(users_round),
                app.page == AppPage::Library && app.library_tab == LibraryTab::Artists,
                cx.listener(|this, _, _, cx| this.show_library_tab(LibraryTab::Artists, cx)),
            ))
            .child(sidebar_item(
                crate::i18n::text("ui-play-queue-f01b68","播放队列"),
                icon!(list_music),
                app.page == AppPage::Library && app.library_tab == LibraryTab::Playlists,
                cx.listener(|this, _, _, cx| {
                    this.show_library_tab(LibraryTab::Playlists, cx);
                }),
            ));

        (None, None, None, Some(local_sec))
    };

    div()
        .id("music-app-sidebar")
        .group(SIDEBAR_HOVER_GROUP)
        .w(px(width))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .bg(theme::bg_sidebar())
        .child(
            div()
                .relative()
                .flex_1()
                .min_h(px(0.0))
                .child(
                    div()
                        .id("sidebar-nav-scroll")
                        .size_full()
                        .track_scroll(&app.sidebar_scroll)
                        .overflow_y_scroll()
                        .px_4()
                        .py_2()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(sidebar_section_header(crate::i18n::text("ui-explore-98ceb5","探索")))
                                .child(sidebar_item(
                                    crate::i18n::text("ui-discover-10493d","发现"),
                                    icon!(compass),
                                    app.page == AppPage::Home,
                                    cx.listener(|this, _, _, cx| this.show_page(AppPage::Home, cx)),
                                )),
                        )
                        .children(my_section)
                        .children(created_section)
                        .children(collected_section)
                        .children(music_library_section)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(sidebar_section_header(crate::i18n::text("ui-services-and-system-46b9ed","服务与系统")))
                                .child(sidebar_item(
                                    crate::i18n::text("ui-plugins-b1e126","插件中心"),
                                    icon!(plug),
                                    app.page == AppPage::Settings
                                        && settings_page::workspace()
                                            == settings_page::SettingsWorkspace::Plugins,
                                    cx.listener(|this, _, _, cx| {
                                        this.show_settings_workspace(
                                            settings_page::SettingsWorkspace::Plugins,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(sidebar_item(
                                    crate::i18n::text("service-page-title", "账号管理"),
                                    icon!(cloud),
                                    app.page == AppPage::Settings
                                        && settings_page::workspace() == settings_page::SettingsWorkspace::Services,
                                    cx.listener(|this, _, _, cx| {
                                        this.show_settings_workspace(settings_page::SettingsWorkspace::Services, cx);
                                    }),
                                ))
                                .child(sidebar_item(
                                    crate::i18n::text("ui-preferences-57907a","偏好设置"),
                                    icon!(settings),
                                    app.page == AppPage::Settings
                                        && settings_page::workspace()
                                            == settings_page::SettingsWorkspace::Preferences,
                                    cx.listener(|this, _, _, cx| {
                                        this.show_settings_workspace(
                                            settings_page::SettingsWorkspace::Preferences,
                                            cx,
                                        );
                                    }),
                                )),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .py_2()
                                .rounded_md()
                                .bg(theme::dark::scrim(0.02))
                                .child(div().size(px(7.0)).rounded_full().bg(
                                    if app.scan_in_progress {
                                        theme::WARNING_AMBER
                                    } else {
                                        theme::SUCCESS_GREEN
                                    },
                                ))
                                .child(div().text_xs().text_color(theme::text_tertiary()).child(
                                    if app.scan_in_progress {
                                        crate::i18n::text("ui-scanning-for-changes-cebd0d", "正在扫描同步...").to_string()
                                    } else {
                                        crate::i18n::count("local-track-count", track_count, || format!("已收录 {track_count} 首音乐"))
                                    },
                                )),
                        )
                        .children(
                            app.config
                                .player_chrome
                                .floating_transport
                                .then(super::control_glass::scroll_tail),
                        ),
                )
                .child(sidebar_scrollbar(app, cx)),
        )
}

fn render_playlist_group_header<F>(
    title: &str,
    count: usize,
    collapsed: bool,
    on_toggle: F,
) -> gpui::AnyElement
where
    F: Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
{
    div()
        .flex()
        .items_center()
        .justify_between()
        .px_3()
        .py_1p5()
        .rounded_md()
        .cursor_pointer()
        .hover(|s| s.bg(theme::bg_hover()))
        .transition(theme::hover_transition())
        .on_mouse_down(gpui::MouseButton::Left, on_toggle)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::text_secondary())
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(theme::text_tertiary())
                        .child(format!("{count}")),
                ),
        )
        .child(theme::themed_icon(
            if collapsed {
                icon!(chevron_down)
            } else {
                icon!(chevron_up)
            },
            13.0,
            theme::text_tertiary().into(),
        ))
        .into_any_element()
}

fn render_playlist_sidebar_item(
    route: crate::plugin::abi::PluginRoute,
    pl: crate::plugin::abi::PlaylistDescriptor,
    active: bool,
    source_label: Option<String>,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    let pl_name = pl.name.clone();
    let pl_source_id = pl.source_id.clone();
    let pl_track_count = pl.track_count.unwrap_or(0);
    let pl_cover = pl.cover_url.clone();
    let click_route = route.clone();
    let click_source_id = pl_source_id.clone();
    let click_name = pl_name.clone();
    let click_cover = pl_cover.clone();

    let bg_color = if active {
        theme::accent_red_muted()
    } else {
        theme::transparent()
    };

    div()
        .id(SharedString::from(format!("side-pl-{}", pl_source_id)))
        .flex()
        .items_center()
        .gap_2p5()
        .px_3()
        .py_1p5()
        .rounded_md()
        .cursor_pointer()
        .bg(bg_color)
        .hover(move |s| {
            s.bg(if active {
                theme::accent_red_muted()
            } else {
                theme::bg_hover()
            })
        })
        .transition(theme::hover_transition())
        .active(|s| s.scale(theme::PRESS_SUBTLE))
        .child(
            div()
                .size(px(32.0))
                .flex_none()
                .rounded(px(theme::RADIUS_SM))
                .overflow_hidden()
                .border_1()
                .border_color(theme::border_card())
                .child(crate::ui::image_cache::render_remote_cover(
                    pl_cover.as_deref(),
                    32.0,
                    32.0,
                    4.0,
                    cx,
                )),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_xs()
                        .font_weight(if active {
                            gpui::FontWeight::SEMIBOLD
                        } else {
                            gpui::FontWeight::NORMAL
                        })
                        .text_color(if active {
                            theme::ACCENT_RED
                        } else {
                            theme::text_primary()
                        })
                        .whitespace_normal()
                        .line_clamp(2)
                        .child(pl_name),
                )
                .when_some(source_label, |row, label| {
                    row.child(crate::ui::components::source_chip(&label))
                }),
        )
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.load_and_show_online_playlist(
                    click_route.clone(),
                    crate::plugin::abi::MediaCollectionRef {
                        provider_id: click_route.provider_id.clone(),
                        kind: crate::plugin::abi::MediaCollectionKind::Playlist,
                        source_id: click_source_id.clone(),
                    },
                    click_name.clone(),
                    crate::i18n::count("tracks-count", pl_track_count as usize, || format!("共 {pl_track_count} 首歌曲")),
                    click_cover.clone(),
                    cx,
                );
            }),
        )
        .into_any_element()
}

fn sidebar_sub_item<F>(
    id_str: &str,
    title: &str,
    subtitle: Option<&str>,
    active: bool,
    on_press: F,
) -> gpui::AnyElement
where
    F: Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
{
    let text_color = if active {
        theme::ACCENT_RED
    } else {
        theme::text_secondary()
    };
    let bg_color = if active {
        theme::accent_red_muted()
    } else {
        theme::transparent()
    };

    div()
        .id(SharedString::from(format!("side-sub-{id_str}")))
        .flex()
        .items_center()
        .justify_between()
        .pl_6()
        .pr_2()
        .py_1p5()
        .rounded_md()
        .cursor_pointer()
        .bg(bg_color)
        .hover(move |s| {
            s.bg(if active {
                theme::accent_red_muted()
            } else {
                theme::bg_hover()
            })
        })
        .transition(theme::hover_transition())
        .active(|s| s.scale(theme::PRESS_SUBTLE))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .min_w(px(0.0))
                .flex_1()
                .child(
                    div()
                        .size(px(4.0))
                        .rounded_full()
                        .flex_none()
                        .bg(if active {
                            theme::ACCENT_RED
                        } else {
                            theme::text_tertiary()
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(text_color)
                        .font_weight(if active {
                            gpui::FontWeight::SEMIBOLD
                        } else {
                            gpui::FontWeight::NORMAL
                        })
                        .truncate()
                        .child(title.to_string()),
                ),
        )
        .children(subtitle.map(|sub| {
            div()
                .text_xs()
                .text_color(theme::text_tertiary())
                .flex_none()
                .child(sub.to_string())
        }))
        .on_mouse_down(gpui::MouseButton::Left, on_press)
        .into_any_element()
}

fn sidebar_section_header(title: &str) -> impl IntoElement {
    div()
        .px_2()
        .pt_2()
        .pb_1()
        .text_xs()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(theme::text_tertiary())
        .child(title.to_uppercase())
}

fn sidebar_item<F>(
    label: &'static str,
    icon: &'static str,
    active: bool,
    on_press: F,
) -> impl IntoElement
where
    F: Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
{
    let text_color = if active {
        theme::ACCENT_RED
    } else {
        theme::text_primary()
    };
    let icon_color = if active {
        theme::ACCENT_RED.into()
    } else {
        theme::text_tertiary().into()
    };
    let bg_color = if active {
        theme::accent_red_muted()
    } else {
        theme::transparent()
    };

    div()
        .id(SharedString::from(format!("side-{label}")))
        .flex()
        .items_center()
        .justify_between()
        .px_2()
        .py_1p5()
        .rounded_lg()
        .cursor_pointer()
        .bg(bg_color)
        .hover(move |s| {
            s.bg(if active {
                theme::accent_red_muted()
            } else {
                theme::bg_hover()
            })
        })
        .transition(theme::hover_transition())
        .active(|s| s.scale(theme::PRESS_SUBTLE))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2p5()
                .child(div().w(px(3.0)).h(px(14.0)).rounded_full().bg(if active {
                    theme::ACCENT_RED.into()
                } else {
                    theme::transparent()
                }))
                .child(theme::themed_icon(icon, 16.0, icon_color))
                .child(
                    div()
                        .text_sm()
                        .font_weight(if active {
                            gpui::FontWeight::SEMIBOLD
                        } else {
                            gpui::FontWeight::NORMAL
                        })
                        .text_color(text_color)
                        .child(label),
                ),
        )
        .on_mouse_down(gpui::MouseButton::Left, on_press)
}

fn caption_button(
    id: &'static str,
    icon_path: &'static str,
    label: &'static str,
    close: bool,
    on_press: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    use super::components::tooltip::tooltip;
    div()
        .id(id)
        .size(px(APP_HEADER_CAPTION_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .cursor_pointer()
        .occlude()
        .window_control_area(gpui::WindowControlArea::Client)
        .hover(move |s| s.bg(if close { theme::accent_red_muted() } else { theme::bg_hover() }))
        .transition(theme::press_transition())
        .active(|s| s.scale(theme::PRESS_STANDARD))
        .tooltip(tooltip(label))
        .child(theme::themed_icon(icon_path, 15.0, theme::text_secondary().into()))
        .on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            on_press(event, window, cx);
        })
}

fn library_scan_all(library: &Library, roots: &[PathBuf]) -> Result<Vec<ScanReport>> {
    library.scan_all(roots)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_audio_ack_cannot_overwrite_optimistic_next_track() {
        assert!(stale_track_snapshot(Some(42), Some(41)));
        assert!(stale_track_snapshot(Some(42), None));
        assert!(!stale_track_snapshot(Some(42), Some(42)));
        assert!(!stale_track_snapshot(None, Some(41)));
    }

    #[test]
    fn cached_online_recent_tracks_are_rehydrated_with_fresh_ids() {
        let mut app = MusicApp::new(false);
        let route = crate::plugin::abi::PluginRoute {
            plugin_id: "plugin".into(),
            provider_id: "provider".into(),
            account_id: "account".into(),
            priority: 0,
            is_default: true,
        };
        let remote = crate::plugin::abi::RemoteTrack {
            source: crate::plugin::abi::SourceTrackRef {
                provider_id: "provider".into(),
                source_id: "cached-recent".into(),
            },
            title: "Cached recent".into(),
            playable: true,
            ..Default::default()
        };
        app.hydrate_recent_cache(vec![crate::online_cache::CachedRecentTrack::Online {
            route,
            remote,
        }]);
        assert_eq!(app.recent_plays.len(), 1);
        assert!(app.online_remote_tracks.contains_key(&app.recent_plays[0]));
    }

    #[test]
    fn search_history_deduplicates_and_keeps_newest_first() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let config = std::env::temp_dir().join(format!(
            "yinqidao-search-history-{}-{suffix}.toml",
            std::process::id()
        ));
        let store = ConfigStore::from_path(config.clone());
        let mut app = MusicApp::from_config_store(false, store, config.with_extension("cache"), None);
        app.remember_search("alpha");
        app.remember_search("beta");
        app.remember_search("ALPHA");
        let history = app.config.search_history.clone();
        drop(app);
        let _ = std::fs::remove_file(config);
        assert_eq!(history, vec!["ALPHA", "beta"]);
    }

    #[test]
    fn persisted_online_like_is_visible_before_remote_verification() {
        let mut app = MusicApp::new(false);
        let route = crate::plugin::abi::PluginRoute {
            plugin_id: "plugin".into(),
            provider_id: "provider".into(),
            account_id: "account".into(),
            priority: 0,
            is_default: true,
        };
        let source = crate::plugin::abi::SourceTrackRef {
            provider_id: "provider".into(),
            source_id: "liked-song".into(),
        };
        let track = Track::new(crate::model::TrackData {
            id: -7,
            path: PathBuf::from("remote://provider/liked-song"),
            title: "Liked".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            year: None,
            genre: None,
            duration_ms: 60_000,
            codec: "remote".into(),
            sample_rate: 44_100,
            channels: 2,
            artwork_key: None,
        });
        app.online_playback_meta
            .insert(track.id, (route.clone(), source.clone(), None));
        app.config
            .online_liked_sources
            .insert(crate::settings::SavedLikedSource {
                plugin_id: route.plugin_id.clone(),
                provider_id: route.provider_id.clone(),
                account_id: route.account_id.clone(),
                source_id: source.source_id.clone(),
            });
        assert!(!app.platform_likes_ready(&route));
        assert_eq!(app.track_liked_state(&track), Some(true));
    }

    #[test]
    fn remote_route_identity_includes_plugin_provider_and_account() {
        let route = crate::plugin::abi::PluginRoute {
            plugin_id: "plugin".into(),
            provider_id: "provider".into(),
            account_id: "user-a".into(),
            priority: 0,
            is_default: true,
        };
        let mut other = route.clone();
        assert!(same_online_route(&route, &other));
        other.account_id = "user-b".into();
        assert!(!same_online_route(&route, &other));
        other = route.clone();
        other.plugin_id = "plugin-b".into();
        assert!(!same_online_route(&route, &other));
        other = route.clone();
        other.provider_id = "provider-b".into();
        assert!(!same_online_route(&route, &other));
    }

    #[test]
    fn page_render_keys_ignore_transport_only_updates() {
        let mut app = MusicApp::new(false);
        app.page = AppPage::Home;
        let home_key = home_page_render_key(&app);
        app.snapshot.position_ms = app.snapshot.position_ms.saturating_add(1_000);
        app.config.volume = 0.23;
        app.drag_progress_ratio = Some(0.42);
        app.drag_volume_ratio = Some(0.61);
        assert_eq!(home_key, home_page_render_key(&app));

        app.page = AppPage::Library;
        let library_key = library_page_render_key(&app);
        app.snapshot.position_ms = app.snapshot.position_ms.saturating_add(1_000);
        app.config.volume = 0.77;
        app.drag_progress_ratio = Some(0.11);
        app.drag_volume_ratio = Some(0.88);
        assert_eq!(library_key, library_page_render_key(&app));
    }

    #[test]
    fn page_render_keys_track_visible_content_changes() {
        let mut app = MusicApp::new(false);
        app.page = AppPage::Home;
        let home_key = home_page_render_key(&app);
        app.bump_ui_content_revision();
        assert_ne!(home_key, home_page_render_key(&app));

        app.page = AppPage::Library;
        let library_key = library_page_render_key(&app);
        app.library_tab = LibraryTab::Albums;
        assert_ne!(library_key, library_page_render_key(&app));

        let status_key = library_page_render_key(&app);
        app.status.push_str(" · updated");
        assert_ne!(status_key, library_page_render_key(&app));

        let search_key = library_page_render_key(&app);
        app.search.push_str("ambient");
        assert_ne!(search_key, library_page_render_key(&app));
    }

    #[test]
    fn test_drag_progress_ratio_precedence() {
        let mut app = MusicApp::new(false);
        app.snapshot.duration_ms = 100_000;
        app.snapshot.position_ms = 20_000;

        assert!((app.displayed_progress_ratio() - 0.20).abs() < 0.001);
        assert_eq!(app.displayed_position_ms(), 20_000);

        app.drag_progress_ratio = Some(0.85);
        assert!((app.displayed_progress_ratio() - 0.85).abs() < 0.001);
        assert_eq!(app.displayed_position_ms(), 85_000);

        app.drag_progress_ratio = None;
        assert!((app.displayed_progress_ratio() - 0.20).abs() < 0.001);
    }

    #[test]
    fn test_drag_volume_ratio_precedence() {
        let mut app = MusicApp::new(false);
        app.config.volume = 0.5;

        assert!((app.displayed_volume_ratio() - 0.5).abs() < 0.001);
        app.pending_volume_ratio = Some(0.8);
        assert!((app.displayed_volume_ratio() - 0.8).abs() < 0.001);
        app.drag_volume_ratio = Some(0.3);
        assert!((app.displayed_volume_ratio() - 0.3).abs() < 0.001);
        app.drag_volume_ratio = None;
        assert!((app.displayed_volume_ratio() - 0.8).abs() < 0.001);
        app.pending_volume_ratio = None;
        assert!((app.displayed_volume_ratio() - 0.5).abs() < 0.001);
    }

    #[test]
    fn test_mouse_movement_threshold() {
        let last_pos = gpui::Point::new(gpui::px(100.0), gpui::px(100.0));
        let micro_move = gpui::Point::new(gpui::px(100.5), gpui::px(101.2));
        let dx = f32::from(micro_move.x - last_pos.x).abs();
        let dy = f32::from(micro_move.y - last_pos.y).abs();
        assert!(dx < 2.0 && dy < 2.0, "微小抖动必须被过滤，不得触发唤醒");

        let real_move = gpui::Point::new(gpui::px(103.5), gpui::px(100.0));
        let real_dx = f32::from(real_move.x - last_pos.x).abs();
        assert!(real_dx >= 2.0, "真实鼠标位移必须触发舞台唤醒");
    }

    #[test]
    fn stage_idle_policy_is_twenty_seconds() {
        assert_eq!(stage_chrome::IDLE_TIMEOUT, Duration::from_secs(20));
    }

    #[test]
    fn cold_stage_prewarm_never_mounts_fullscreen_overlay() {
        let mut app = MusicApp::new(false);
        assert!(!app.stage_open);
        assert!(!app.stage_animating);
        assert!(!stage_drawer_needs_surface(
            app.stage_progress,
            app.stage_animating
        ));

        // Completing the background prewarm must not paint a second screen
        // or intercept the first Home-page click.
        app.stage_prepared = true;
        app.stage_prewarm_after = None;
        assert!(!stage_drawer_needs_surface(
            app.stage_progress,
            app.stage_animating
        ));

        assert!(stage_drawer_needs_surface(0.0, true));
        assert!(stage_drawer_needs_surface(0.2, false));
        assert!(stage_drawer_needs_surface(1.0, false));
        assert!(!stage_drawer_needs_surface(0.0, false));
    }

    #[test]
    fn stage_transition_is_short_and_bounded() {
        assert_eq!(STAGE_TRANSITION_DURATION, Duration::from_millis(220));
        for target in [0.0, 1.0] {
            let easing = stage_transition_easing(target);
            assert_eq!(easing.sample(0.0), 0.0);
            assert_eq!(easing.sample(1.0), 1.0);
        }
        assert_eq!(stage_transition_easing(0.0).sample(0.5), 0.5);
        assert_eq!(stage_transition_easing(1.0).sample(0.5), 0.875);
    }

    #[test]
    fn hidden_stage_requires_click_instead_of_pointer_motion() {
        let mut app = MusicApp::new(false);
        app.stage_open = true;
        app.stage_suppress_wake_until = Some(std::time::Instant::now());
        assert!(stage_chrome::needs_wake_surface(&app));
        assert!(!stage_chrome::pointer_motion_may_refresh_activity(&app));

        app.stage_suppress_wake_until = None;
        app.stage_controls_hovered = false;
        app.stage_last_user_activity =
            std::time::Instant::now() - stage_chrome::IDLE_TIMEOUT - Duration::from_secs(1);
        assert!(stage_chrome::needs_wake_surface(&app));
        assert!(!stage_chrome::pointer_motion_may_refresh_activity(&app));

        app.stage_last_user_activity = std::time::Instant::now();
        assert!(!stage_chrome::needs_wake_surface(&app));
        assert!(stage_chrome::pointer_motion_may_refresh_activity(&app));
    }

    #[test]
    fn recent_plays_deduplicates_by_title_and_artist() {
        let mut app = MusicApp::new(false);
        let make_track = |id: TrackId, title: &str, artist: &str, path: &str| {
            Track::new(crate::model::TrackData {
                id,
                path: PathBuf::from(path),
                title: title.into(),
                artist: artist.into(),
                album: "Album".into(),
                year: None,
                genre: None,
                duration_ms: 10_000,
                codec: "flac".into(),
                sample_rate: 48_000,
                channels: 2,
                artwork_key: None,
            })
        };

        let track1 = make_track(-1, "Senbonzakura", "Lindsey Stirling", "stream://1");
        let track2 = make_track(-2, "Celestial", "Ed Sheeran", "stream://2");
        let track1_replayed = make_track(-3, "Senbonzakura", "Lindsey Stirling", "stream://3");

        app.online_track_cache.insert(-1, track1.clone());
        app.online_track_cache.insert(-2, track2.clone());
        app.online_track_cache.insert(-3, track1_replayed.clone());

        app.record_recent_play(&track1);
        assert_eq!(app.recent_plays, vec![-1]);

        app.record_recent_play(&track2);
        assert_eq!(app.recent_plays, vec![-2, -1]);

        // When replaying track 1 with new ID -3, -1 must be removed and -3 moved to head
        app.record_recent_play(&track1_replayed);
        assert_eq!(app.recent_plays, vec![-3, -2]);
        assert_eq!(app.recent_plays.len(), 2);
    }

    #[test]
    fn unavailable_song_restores_previous_audible_playlist() {
        let mut app = MusicApp::new(false);
        let route = crate::plugin::abi::PluginRoute {
            plugin_id: "plugin".into(),
            provider_id: "provider".into(),
            account_id: "account".into(),
            priority: 0,
            is_default: true,
        };
        let song = |source_id: &str| crate::plugin::abi::RemoteTrack {
            source: crate::plugin::abi::SourceTrackRef {
                provider_id: "provider".into(),
                source_id: source_id.into(),
            },
            title: source_id.into(),
            ..Default::default()
        };
        let original = song("audible");
        let unavailable = song("unavailable");
        let playing = Track::new(crate::model::TrackData {
            id: -901,
            path: PathBuf::from("remote://audible"),
            title: "audible".into(),
            artist: "artist".into(),
            album: "album".into(),
            year: None,
            genre: None,
            duration_ms: 120_000,
            codec: "remote".into(),
            sample_rate: 48_000,
            channels: 2,
            artwork_key: None,
        });
        app.snapshot.current_track = Some(playing);
        app.online_playback_meta
            .insert(-901, (route.clone(), original.source.clone(), None));

        let previous = OnlinePlaylistQueue {
            route: route.clone(),
            playlist_title: "Audible list".into(),
            tracks: Arc::from([original]),
            current_index: 0,
        };
        app.online_playlist_rollback = Some(previous);
        app.online_playlist_queue = Some(OnlinePlaylistQueue {
            route: route.clone(),
            playlist_title: "Unavailable list".into(),
            tracks: Arc::from([unavailable.clone()]),
            current_index: 0,
        });
        app.restore_online_playlist_after_failed_play(&route, &unavailable.source);

        assert_eq!(
            app.online_playlist_queue
                .as_ref()
                .map(|q| q.playlist_title.as_str()),
            Some("Audible list")
        );
        assert!(app.online_playlist_rollback.is_none());
        assert_eq!(
            app.config
                .online_playlist_queue
                .as_ref()
                .map(|q| q.current_index),
            Some(0)
        );
    }

    #[test]
    fn failed_selection_reanchors_to_audible_song_in_same_playlist() {
        let mut app = MusicApp::new(false);
        let route = crate::plugin::abi::PluginRoute {
            plugin_id: "plugin".into(),
            provider_id: "provider".into(),
            account_id: "account".into(),
            priority: 0,
            is_default: true,
        };
        let song = |source_id: &str| crate::plugin::abi::RemoteTrack {
            source: crate::plugin::abi::SourceTrackRef {
                provider_id: "provider".into(),
                source_id: source_id.into(),
            },
            title: source_id.into(),
            ..Default::default()
        };
        let audible = song("audible");
        let unavailable = song("unavailable");
        app.snapshot.current_track = Some(Track::new(crate::model::TrackData {
            id: -902,
            path: PathBuf::from("remote://audible"),
            title: "audible".into(),
            artist: String::new(),
            album: String::new(),
            year: None,
            genre: None,
            duration_ms: 30_000,
            codec: "remote".into(),
            sample_rate: 48_000,
            channels: 2,
            artwork_key: None,
        }));
        app.online_playback_meta
            .insert(-902, (route.clone(), audible.source.clone(), None));
        app.online_playlist_queue = Some(OnlinePlaylistQueue {
            route: route.clone(),
            playlist_title: "Current".into(),
            tracks: Arc::from([audible, unavailable.clone()]),
            current_index: 1,
        });
        app.restore_online_playlist_after_failed_play(&route, &unavailable.source);
        assert_eq!(app.online_playlist_queue.as_ref().unwrap().current_index, 0);
        assert_eq!(
            app.config
                .online_playlist_queue
                .as_ref()
                .unwrap()
                .current_index,
            0
        );
    }

    #[test]
    fn sidebar_playlist_collapse_state_defaults_expanded() {
        let mut app = MusicApp::new(false);
        assert!(!app.sidebar_created_playlists_collapsed);
        assert!(!app.sidebar_collected_playlists_collapsed);

        app.sidebar_created_playlists_collapsed = true;
        assert!(app.sidebar_created_playlists_collapsed);
    }

    #[test]
    fn home_render_key_tracks_plugin_and_auth_state() {
        let mut app = MusicApp::new(false);
        app.page = AppPage::Home;
        let key_pure_local = home_page_render_key(&app);
        assert!(!key_pure_local.has_online_plugins);
        assert!(!key_pure_local.online_authenticated);

        app.has_online_plugins = true;
        let key_with_plugin = home_page_render_key(&app);
        assert_ne!(key_pure_local, key_with_plugin);
        assert!(key_with_plugin.has_online_plugins);
        assert!(!key_with_plugin.online_authenticated);

        app.online_authenticated = true;
        let key_authenticated = home_page_render_key(&app);
        assert_ne!(key_with_plugin, key_authenticated);
        assert!(key_authenticated.online_authenticated);
    }
}

#[cfg(test)]
mod artwork_memory_tests {
    use super::*;
    // 注意：`Arc` 一律用全路径 std::sync::Arc，避免任何作用域内名字遮蔽。

    #[test]
    fn artwork_map_eviction_respects_cap_and_protects_current() {
        let mut order = VecDeque::new();
        let mut artworks: HashMap<TrackId, u32> = HashMap::new();
        for id in 0..5 {
            order.push_back(id);
            artworks.insert(id, id as u32);
        }
        evict_artwork_maps(&mut order, &mut artworks, 3, None);
        assert_eq!(order.len(), 3);
        assert!(!artworks.contains_key(&0));
        assert!(!artworks.contains_key(&1));
        assert!(artworks.contains_key(&2));
        assert!(artworks.contains_key(&4));

        // 正在播放的曲目受保护：即使最旧也不被驱逐。
        let mut order: VecDeque<TrackId> = [0, 1, 2].into_iter().collect();
        let mut artworks: HashMap<TrackId, u32> = [(0, 1u32), (1, 1), (2, 1)].into_iter().collect();
        evict_artwork_maps(&mut order, &mut artworks, 1, Some(0));
        assert!(artworks.contains_key(&0), "正在播放的封面不应被驱逐");
        assert_eq!(artworks.len(), 1);
        assert!(order.contains(&0));
    }

    #[test]
    fn remote_history_pruning_releases_old_ids_without_touching_playback() {
        let mut app = MusicApp::new(false);
        let route = crate::plugin::abi::PluginRoute {
            plugin_id: "provider-plugin".into(),
            provider_id: "provider".into(),
            account_id: "account".into(),
            priority: 0,
            is_default: true,
        };

        for sequence in 1..=(MAX_ONLINE_TRACK_METADATA + 30) {
            let track_id = -(sequence as TrackId);
            let source = crate::plugin::abi::SourceTrackRef {
                provider_id: route.provider_id.clone(),
                source_id: sequence.to_string(),
            };
            let remote = crate::plugin::abi::RemoteTrack {
                source: source.clone(),
                title: format!("Track {sequence}"),
                ..Default::default()
            };
            let track = Track::new(crate::model::TrackData {
                id: track_id,
                path: PathBuf::from(format!("remote://{sequence}")),
                title: remote.title.clone(),
                artist: "Artist".into(),
                album: "Album".into(),
                year: None,
                genre: None,
                duration_ms: 60_000,
                codec: "remote".into(),
                sample_rate: 44_100,
                channels: 2,
                artwork_key: None,
            });
            app.online_track_cache.insert(track_id, track);
            app.online_playback_meta
                .insert(track_id, (route.clone(), source, None));
            app.online_remote_tracks
                .insert(track_id, (route.clone(), remote));
            app.lyrics_checked.insert(track_id);
            app.artwork_ready.insert(track_id);
        }

        app.snapshot.current_track = app.online_track_cache.get(&-1).cloned();
        app.config.queue = Arc::new(vec![-2]);
        app.pending_track_ack_id = Some(-3);
        app.recent_plays = vec![-4];
        app.last_polled_track_id = Some(-5);
        app.prune_online_track_metadata();

        for id in [-1, -2, -3, -4, -5] {
            assert!(app.online_track_cache.contains_key(&id));
            assert!(app.online_playback_meta.contains_key(&id));
            assert!(app.online_remote_tracks.contains_key(&id));
        }
        assert!(app.online_track_cache.len() <= ONLINE_TRACK_METADATA_TRIM_TARGET + 5);
        assert!(!app.online_track_cache.contains_key(&-6));
        assert!(!app.lyrics_checked.contains(&-6));
        assert!(!app.artwork_ready.contains(&-6));

        // Further pruning of a bounded working set is a no-op.
        let remaining = app.online_playback_meta.len();
        app.prune_online_track_metadata();
        assert_eq!(app.online_playback_meta.len(), remaining);
    }

    #[test]
    fn fifo_map_eviction_caps_entries() {
        let mut map: HashMap<String, u32> = HashMap::new();
        let mut order = VecDeque::new();
        for i in 0..8 {
            order.push_back(format!("k{i}"));
            map.insert(format!("k{i}"), i);
        }
        evict_fifo_map(&mut map, &mut order, 4);
        assert_eq!(map.len(), 4);
        assert!(!map.contains_key("k0"));
        assert!(map.contains_key("k7"));
        assert_eq!(order.len(), 4);
    }
}
#[cfg(test)]
mod transport_queue_tests {
    use super::*;

    fn test_route(plugin: &str, account: &str) -> crate::plugin::abi::PluginRoute {
        crate::plugin::abi::PluginRoute {
            plugin_id: plugin.into(),
            provider_id: "netease".into(),
            account_id: account.into(),
            priority: 0,
            is_default: true,
        }
    }

    fn test_remote(id: &str) -> crate::plugin::abi::RemoteTrack {
        crate::plugin::abi::RemoteTrack {
            source: crate::plugin::abi::SourceTrackRef {
                provider_id: "netease".into(),
                source_id: id.into(),
            },
            title: format!("track-{id}"),
            artists: vec!["artist".into()],
            album: String::new(),
            duration_ms: Some(180_000),
            isrc: None,
            cover_url: None,
            playable: true,
            explicit: false,
        }
    }

    #[test]
    fn next_queue_index_respects_repeat_and_queue_boundaries() {
        assert_eq!(next_queue_index(Some(0), 1, RepeatMode::Off), None);
        assert_eq!(next_queue_index(Some(0), 1, RepeatMode::All), Some(0));
        assert_eq!(next_queue_index(Some(0), 1, RepeatMode::One), Some(0));
        assert_eq!(next_queue_index(Some(2), 3, RepeatMode::Off), None);
        assert_eq!(next_queue_index(Some(2), 3, RepeatMode::All), Some(0));
        assert_eq!(next_queue_index(Some(1), 3, RepeatMode::Off), Some(2));
        assert_eq!(next_queue_index(None, 3, RepeatMode::Off), Some(0));
        assert_eq!(next_queue_index(None, 0, RepeatMode::All), None);
    }

    #[test]
    fn natural_end_target_ignores_shuffle_and_remote_ids() {
        let queue = [10, 11, 12];
        assert_eq!(
            natural_end_local_target(&queue, Some(10), RepeatMode::Off, false),
            Some(11)
        );
        assert_eq!(
            natural_end_local_target(&queue, Some(12), RepeatMode::All, false),
            Some(10)
        );
        assert_eq!(
            natural_end_local_target(&queue, Some(10), RepeatMode::One, false),
            Some(10)
        );
        assert_eq!(
            natural_end_local_target(&queue, Some(10), RepeatMode::All, true),
            None
        );
        assert_eq!(
            natural_end_local_target(&[-1, -2], Some(-1), RepeatMode::All, false),
            None
        );
    }

    #[test]
    fn crossfaded_online_source_maps_to_its_queue_row() {
        let route = test_route("io.yinqidao.netease", "account-a");
        let queue = OnlinePlaylistQueue {
            route: route.clone(),
            playlist_title: "List".into(),
            tracks: Arc::from([test_remote("1"), test_remote("2")]),
            current_index: 0,
        };

        assert_eq!(
            online_queue_index_for_source(&queue, &route, &queue.tracks[1].source),
            Some(1)
        );
        assert_eq!(
            online_queue_index_for_source(
                &queue,
                &test_route("io.yinqidao.qqmusic", "account-b"),
                &queue.tracks[1].source
            ),
            None
        );
    }

    #[test]
    fn previous_queue_index_switches_track_before_restarting() {
        assert_eq!(previous_queue_index(Some(2), 3, RepeatMode::Off), Some(1));
        assert_eq!(previous_queue_index(Some(0), 3, RepeatMode::Off), None);
        assert_eq!(previous_queue_index(Some(0), 3, RepeatMode::All), Some(2));
        assert_eq!(previous_queue_index(Some(0), 1, RepeatMode::All), Some(0));
        assert_eq!(previous_queue_index(Some(0), 1, RepeatMode::Off), None);
        assert_eq!(previous_queue_index(None, 2, RepeatMode::Off), Some(0));
        assert_eq!(previous_queue_index(None, 0, RepeatMode::Off), None);
    }

    #[test]
    fn warm_search_accepts_a_subset_but_never_a_different_account() {
        let qq = test_route("io.yinqidao.qqmusic", "account-a");
        let netease = test_route("io.yinqidao.netease", "account-b");
        let different = test_route("io.yinqidao.qqmusic", "account-c");
        let entry = WarmSearch {
            query: "兰花草".into(), routes: vec![netease.clone(), qq.clone()],
            tracks: Vec::new(), fetched_at_secs: now_secs(),
        };
        assert!(reusable_search(&entry, "兰花草", &[qq]));
        assert!(!reusable_search(&entry, "兰花草", &[different]));
        assert!(!reusable_search(&entry, "other", &[netease]));
    }

    #[test]
    fn mixed_search_results_queue_only_tracks_for_the_clicked_route() {
        let route = test_route("io.yinqidao.netease", "account-a");
        let multi = vec![
            (route.clone(), test_remote("1")),
            (route.clone(), test_remote("2")),
            (route.clone(), test_remote("3")),
        ];
        let queue = online_search_queue_tracks(&multi, &route).expect("same-route queue");
        assert_eq!(queue.len(), 3);
        assert_eq!(queue[2].title, "track-3");

        assert!(online_search_queue_tracks(&multi[..1], &route).is_none());

        let mut mixed = multi;
        mixed[1].0 = test_route("io.yinqidao.qqmusic", "account-b");
        let queue = online_search_queue_tracks(&mixed, &route).expect("filtered queue");
        assert_eq!(queue.iter().map(|track| track.title.as_str()).collect::<Vec<_>>(), ["track-1", "track-3"]);
        assert!(online_search_queue_tracks(&mixed, &mixed[1].0).is_none());
    }

    #[test]
    fn sidebar_modules_sanitizer_preserves_order_and_dedupes() {
        use SidebarMyModule::*;
        let (pinned, collapsed) = sanitized_sidebar_modules(
            &[Recent, OnlineLiked, Recent],
            &[CloudDrive, Unknown, PlayerFavorites],
            &SIDEBAR_MY_MODULES,
        );

        assert_eq!(pinned, vec![Recent, OnlineLiked]);
        assert_eq!(collapsed, vec![CloudDrive, PlayerFavorites, LocalMusic]);
    }

    #[test]
    fn sidebar_modules_sanitizer_filters_unavailable_modules() {
        use SidebarMyModule::*;
        let available = [PlayerFavorites, Recent, LocalMusic];
        let (pinned, collapsed) = sanitized_sidebar_modules(
            &[OnlineLiked, Recent, Recent],
            &[LocalMusic, CloudDrive, PlayerFavorites],
            &available,
        );

        assert_eq!(pinned, vec![Recent]);
        assert_eq!(collapsed, vec![LocalMusic, PlayerFavorites]);
    }
}
