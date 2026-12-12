//! Host-owned persistent cache for remote discovery and recent-play state.
//!
//! Plugin packages may keep their own opaque cache under `cache/plugins/<id>`;
//! this file only stores Host-normalized data under `cache/app`. No guest can
//! read or write this namespace.

mod playlist_views;
pub(crate) use playlist_views::PlaylistViews;

use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    plugin::abi::{CollectionRecommendationItem, PlaylistDescriptor, PluginRoute, RemoteTrack},
    settings::SavedTrackInfo,
};

const CACHE_SCHEMA_VERSION: u32 = 3;
const MAX_SAVED_PLAYLIST_ACCOUNTS: usize = 16;
const SAVED_PLAYLIST_FRESHNESS: Duration = Duration::from_secs(120);
const CACHE_CHECKPOINT_INTERVAL: Duration = Duration::from_secs(600);
const MAX_CACHE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_RECENT: usize = 100;
const MAX_WARM_CATALOGS: usize = 4;
const WARM_CATALOG_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_WARM_SEARCHES: usize = 8;
pub(crate) const SEARCH_FRESHNESS: Duration = Duration::from_secs(120);
pub(crate) const SEARCH_MAX_AGE: Duration = Duration::from_secs(30 * 60);
pub(crate) const WARM_CATALOG_FRESHNESS: Duration = Duration::from_secs(120);
const MAX_PLAYLIST_VIEWS: usize = 16;
const MAX_USER_PLAYLISTS: usize = 256;
const MAX_RECOMMENDATIONS: usize = 100;
const MAX_PLAYLIST_TRACKS: usize = 100; // Current collection and cloud-library page size.

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct OnlineCacheState {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    pub route: Option<PluginRoute>,
    #[serde(default)]
    pub daily_tracks: Vec<RemoteTrack>,
    #[serde(default)]
    pub recommended_playlists: Vec<CollectionRecommendationItem>,
    #[serde(default)]
    pub new_tracks: Vec<RemoteTrack>,
    #[serde(default)]
    pub user_playlists: Vec<CachedUserPlaylist>,
    #[serde(default)]
    pub recent: Vec<CachedRecentTrack>,
    #[serde(default)]
    pub playlist_views: Vec<CachedPlaylistViewEntry>,
    #[serde(default)]
    catalogs: Vec<WarmCatalog>,
    #[serde(default)]
    pub searches: Vec<WarmSearch>,
    #[serde(default)]
    saved_playlist_indexes: Vec<SavedPlaylistIndex>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SavedPlaylistIndex {
    route: PluginRoute,
    playlists: Vec<PlaylistDescriptor>,
    #[serde(default)]
    checked_at_secs: u64,
    #[serde(default)]
    checkpoint_at_secs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CachedUserPlaylist {
    pub route: PluginRoute,
    pub playlist: PlaylistDescriptor,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CachedPlaylistViewEntry {
    pub key: String,
    pub view: CachedPlaylistView,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CachedPlaylistView {
    pub title: String,
    pub subtitle: String,
    pub cover_url: Option<String>,
    pub tracks: Vec<RemoteTrack>,
    pub route: PluginRoute,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum CachedRecentTrack {
    Local(SavedTrackInfo),
    Online {
        route: PluginRoute,
        remote: RemoteTrack,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WarmCatalog {
    pub route: PluginRoute,
    pub daily_tracks: Vec<RemoteTrack>,
    pub recommended_playlists: Vec<CollectionRecommendationItem>,
    pub new_tracks: Vec<RemoteTrack>,
    pub user_playlists: Vec<CachedUserPlaylist>,
    pub fetched_at_secs: u64,
    #[serde(default)]
    section_times: Option<[u64; 3]>,
}

#[derive(Default)]
pub(crate) struct CatalogPatch {
    pub daily: Option<Vec<RemoteTrack>>,
    pub featured: Option<Vec<CollectionRecommendationItem>>,
    pub new: Option<Vec<RemoteTrack>>,
}

pub(crate) struct DiscoveryRefresh {
    pub daily: bool,
    pub featured: bool,
    pub new: bool,
}

impl DiscoveryRefresh {
    pub(crate) fn for_catalog(catalog: Option<&WarmCatalog>, force: bool) -> Self {
        let times = catalog.map_or([0; 3], WarmCatalog::times);
        let stale = |index: usize| {
            force || !saved_age(times[index]).is_some_and(|age| age < WARM_CATALOG_FRESHNESS)
        };
        Self {
            daily: stale(0),
            featured: stale(1),
            new: stale(2),
        }
    }

    pub(crate) fn any(&self) -> bool {
        self.daily || self.featured || self.new
    }
}

pub(crate) fn scoped_playlist_key(kind: &str, route: &PluginRoute, identity: &str) -> String {
    format!(
        "{kind}:{}",
        serde_json::json!([
            route.plugin_id,
            route.provider_id,
            route.account_id,
            identity
        ])
    )
}

fn migrated_view_key(entry: &CachedPlaylistViewEntry) -> Option<String> {
    // The old cloud view could contain multiple accounts; there is no per-track owner to recover.
    let route = &entry.view.route;
    let prefix = format!(
        "collection:{}:{}:{}:",
        route.plugin_id, route.provider_id, route.account_id
    );
    let identity = entry.key.strip_prefix(&prefix)?;
    Some(scoped_playlist_key("collection", route, identity))
}

pub(crate) fn same_catalog_route(left: &PluginRoute, right: &PluginRoute) -> bool {
    left.plugin_id == right.plugin_id
        && left.provider_id == right.provider_id
        && left.account_id == right.account_id
}

impl WarmCatalog {
    fn times(&self) -> [u64; 3] {
        self.section_times.unwrap_or([self.fetched_at_secs; 3])
    }

    fn retain_displayable(&mut self) -> bool {
        let mut times = self.times();
        let live = times.map(|at| saved_age(at).is_some_and(|age| age < WARM_CATALOG_MAX_AGE));
        if !live[0] {
            self.daily_tracks.clear();
            times[0] = 0;
        }
        if !live[1] {
            self.recommended_playlists.clear();
            times[1] = 0;
        }
        if !live[2] {
            self.new_tracks.clear();
            times[2] = 0;
        }
        self.section_times = Some(times);
        live.into_iter().any(|value| value)
    }

    pub(crate) fn is_fresh(&self) -> bool {
        !DiscoveryRefresh::for_catalog(Some(self), false).any()
    }
}

pub(crate) type SearchTracks = Vec<(PluginRoute, RemoteTrack)>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WarmSearch {
    pub query: String,
    pub routes: Vec<PluginRoute>,
    pub tracks: SearchTracks,
    pub fetched_at_secs: u64,
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn saved_age(seconds: u64) -> Option<Duration> {
    now_secs()
        .checked_sub(seconds)
        .filter(|_| seconds > 0)
        .map(Duration::from_secs)
}

#[derive(Default)]
struct PendingWrites {
    state: Option<OnlineCacheState>,
    views: Vec<(String, CachedPlaylistView)>,
    clear_views: bool,
    retain_views: Option<Vec<PluginRoute>>,
}

struct CacheWriter {
    pending: Arc<Mutex<PendingWrites>>,
    playlist_scopes: Mutex<Option<Vec<PluginRoute>>>,
    playlists: PlaylistViews,
    wake: SyncSender<()>,
    worker: thread::JoinHandle<()>,
}

/// App-owned cache. Mutations are cheap; serialization and disk I/O run on a
/// dedicated writer thread so transport/UI frames never wait for the cache.
pub(crate) struct OnlineCache {
    state: Mutex<OnlineCacheState>,
    writer: Option<CacheWriter>,
}

impl Drop for OnlineCache {
    fn drop(&mut self) {
        if let Some(CacheWriter { wake, worker, .. }) = self.writer.take() {
            drop(wake);
            let _ = worker.join();
        }
    }
}

impl OnlineCache {
    pub(crate) fn load(base_dir: &Path) -> Self {
        Self::from_path(base_dir.join("cache").join("app").join("online.json"))
    }

    pub(crate) fn disabled() -> Self {
        Self {
            state: Mutex::new(OnlineCacheState::default()),
            writer: None,
        }
    }

    fn from_path(path: PathBuf) -> Self {
        let mut state = read_state(&path).unwrap_or_default();
        migrate_saved_playlist_indexes(&mut state);
        state.schema_version = CACHE_SCHEMA_VERSION;
        trim_state(&mut state);
        let playlists = PlaylistViews::beside_snapshot(&path);
        let mut initial_writes = PendingWrites::default();
        if !state.playlist_views.is_empty() {
            let legacy_views = state
                .playlist_views
                .iter()
                .filter_map(|entry| Some((migrated_view_key(entry)?, entry.view.clone(), 0)));
            match playlists.write(legacy_views, false, true, None) {
                Ok(_) => {
                    state.playlist_views.clear();
                    initial_writes.state = Some(state.clone());
                }
                Err(error) => tracing::warn!(%error, "迁移在线歌单缓存失败，保留旧快照"),
            }
        }
        let (wake, receiver) = mpsc::sync_channel(1);
        let pending = Arc::new(Mutex::new(initial_writes));
        let thread_pending = pending.clone();
        let thread_playlists = playlists.clone();
        let writer = thread::Builder::new()
            .name("yinqidao-online-cache".into())
            .spawn(move || {
                while receiver.recv().is_ok() {
                    let Some(batch) = thread_pending
                        .lock()
                        .ok()
                        .map(|mut slot| std::mem::take(&mut *slot))
                    else {
                        continue;
                    };
                    if (batch.clear_views
                        || !batch.views.is_empty()
                        || batch.retain_views.is_some())
                        && let Err(error) = thread_playlists.write_now(
                            batch.views,
                            batch.clear_views,
                            batch.retain_views.as_deref(),
                        )
                    {
                        tracing::warn!(%error, "写入在线歌单缓存失败");
                    }
                    if let Some(state) = batch.state
                        && let Err(error) = write_state(&path, &state)
                    {
                        tracing::warn!(%error, "写入在线缓存失败");
                    }
                }
            })
            .ok()
            .map(|worker| {
                // Drain a pending legacy migration even without later playback changes.
                let _ = wake.try_send(());
                CacheWriter {
                    pending,
                    playlists,
                    playlist_scopes: Mutex::new(None),
                    wake,
                    worker,
                }
            });
        Self {
            state: Mutex::new(state),
            writer,
        }
    }

    pub(crate) fn state(&self) -> OnlineCacheState {
        self.state
            .lock()
            .map(|state| state.clone())
            .unwrap_or_default()
    }

    pub(crate) fn catalog_for(&self, route: &PluginRoute) -> Option<WarmCatalog> {
        let mut catalog = self
            .state
            .lock()
            .ok()?
            .catalogs
            .iter()
            .find(|item| same_catalog_route(&item.route, route))?
            .clone();
        catalog.retain_displayable().then_some(catalog)
    }

    /// Choose an exact platform account and never persist it beside another account's list.
    pub(crate) fn select_route(&self, route: PluginRoute) -> Option<WarmCatalog> {
        let mut state = self.state.lock().ok()?;
        trim_state(&mut state);
        let catalog = state
            .catalogs
            .iter()
            .position(|item| same_catalog_route(&item.route, &route))
            .map(|index| state.catalogs.remove(index));
        if let Some(item) = &catalog {
            state.catalogs.insert(0, item.clone());
        }
        let route_changed = state.route.as_ref() != Some(&route);
        state.route = Some(route);
        // v1 flat lists did not carry an independent account/age marker. Keep
        // reading their history and playlist views, but bind discovery to v2 snapshots.
        state.daily_tracks.clear();
        state.recommended_playlists.clear();
        state.new_tracks.clear();
        state.user_playlists.clear();
        if route_changed {
            self.persist(&state);
        }
        catalog
    }

    /// None means skipped or failed; Some(empty) is an authoritative empty section.
    pub(crate) fn update_catalog(
        &self,
        route: &PluginRoute,
        patch: CatalogPatch,
    ) -> Option<(WarmCatalog, bool)> {
        let mut state = self.state.lock().ok()?;
        trim_state(&mut state);
        let old = state
            .catalogs
            .iter()
            .position(|item| same_catalog_route(&item.route, route));
        if patch.daily.is_none() && patch.featured.is_none() && patch.new.is_none() {
            return old.map(|index| (state.catalogs[index].clone(), false));
        }
        let mut changed = old.is_none();
        let mut catalog = old
            .map(|index| state.catalogs.remove(index))
            .unwrap_or_else(|| WarmCatalog {
                route: route.clone(),
                daily_tracks: Vec::new(),
                recommended_playlists: Vec::new(),
                new_tracks: Vec::new(),
                user_playlists: Vec::new(),
                fetched_at_secs: 0,
                section_times: Some([0; 3]),
            });
        let now = now_secs();
        let mut times = catalog.times();
        changed |= merge_section(&mut catalog.daily_tracks, patch.daily, &mut times[0], now);
        changed |= merge_section(
            &mut catalog.recommended_playlists,
            patch.featured,
            &mut times[1],
            now,
        );
        changed |= merge_section(&mut catalog.new_tracks, patch.new, &mut times[2], now);
        catalog.section_times = Some(times);
        let checkpoint = changed
            || !saved_age(catalog.fetched_at_secs)
                .is_some_and(|age| age < CACHE_CHECKPOINT_INTERVAL);
        if checkpoint {
            catalog.fetched_at_secs = now;
        }
        state.catalogs.insert(0, catalog.clone());
        state.catalogs.truncate(MAX_WARM_CATALOGS);
        if checkpoint {
            self.persist(&state);
        }
        Some((catalog, changed))
    }

    #[cfg(test)]
    fn set_catalog(
        &self,
        route: PluginRoute,
        daily: Vec<RemoteTrack>,
        featured: Vec<CollectionRecommendationItem>,
        new: Vec<RemoteTrack>,
        _legacy_saved: Vec<(PluginRoute, PlaylistDescriptor)>,
    ) {
        self.update_catalog(
            &route,
            CatalogPatch {
                daily: Some(daily),
                featured: Some(featured),
                new: Some(new),
            },
        );
    }

    pub(crate) fn stale_playlist_accounts(&self, verified: &[PluginRoute]) -> Vec<PluginRoute> {
        let Ok(state) = self.state.lock() else {
            return Vec::new();
        };
        verified
            .iter()
            .filter(|route| {
                !state.saved_playlist_indexes.iter().any(|entry| {
                    same_catalog_route(&entry.route, route)
                        && saved_age(entry.checked_at_secs)
                            .is_some_and(|age| age < SAVED_PLAYLIST_FRESHNESS)
                })
            })
            .cloned()
            .collect()
    }

    pub(crate) fn saved_playlists(
        &self,
        verified: &[PluginRoute],
    ) -> Vec<(PluginRoute, PlaylistDescriptor)> {
        let Ok(state) = self.state.lock() else {
            return Vec::new();
        };
        verified
            .iter()
            .flat_map(|route| {
                state
                    .saved_playlist_indexes
                    .iter()
                    .find(|index| same_catalog_route(&index.route, route))
                    .into_iter()
                    .flat_map(move |index| {
                        index
                            .playlists
                            .iter()
                            .cloned()
                            .map(move |item| (route.clone(), item))
                    })
            })
            .collect()
    }

    /// Only successful, validated plugin responses may replace a saved playlist index.
    pub(crate) fn replace_saved_playlists(
        &self,
        snapshots: Vec<(PluginRoute, Vec<PlaylistDescriptor>)>,
    ) -> bool {
        let mut changed = false;
        let mut checkpoint = false;
        if let Ok(mut state) = self.state.lock() {
            let now = now_secs();
            for (route, mut playlists) in snapshots {
                playlists.retain(|item| item.provider_id == route.provider_id);
                playlists.truncate(MAX_USER_PLAYLISTS);
                let position = state
                    .saved_playlist_indexes
                    .iter()
                    .position(|entry| same_catalog_route(&entry.route, &route));
                if let Some(position) = position {
                    let entry = &mut state.saved_playlist_indexes[position];
                    entry.checked_at_secs = now;
                    if entry.playlists == playlists {
                        if !saved_age(entry.checkpoint_at_secs)
                            .is_some_and(|age| age < CACHE_CHECKPOINT_INTERVAL)
                        {
                            entry.checkpoint_at_secs = now;
                            checkpoint = true;
                        }
                        continue;
                    }
                    state.saved_playlist_indexes.remove(position);
                }
                changed = true;
                state.saved_playlist_indexes.insert(
                    0,
                    SavedPlaylistIndex {
                        route,
                        playlists,
                        checked_at_secs: now,
                        checkpoint_at_secs: now,
                    },
                );
            }
            if changed || checkpoint {
                trim_state(&mut state);
                self.persist(&state);
            }
        }
        changed
    }

    pub(crate) fn retain_saved_playlist_accounts(&self, known: &[PluginRoute]) {
        if let Ok(mut state) = self.state.lock() {
            let old = state.saved_playlist_indexes.len();
            state.saved_playlist_indexes.retain(|entry| {
                known
                    .iter()
                    .any(|route| same_catalog_route(&entry.route, route))
            });
            if old != state.saved_playlist_indexes.len() {
                self.persist(&state);
            }
        }
    }

    pub(crate) fn remember_search(&self, entry: WarmSearch) {
        if entry.query.is_empty() || entry.query.len() > 256 || entry.routes.is_empty() {
            return;
        }
        if let Ok(mut state) = self.state.lock() {
            state
                .searches
                .retain(|item| item.query != entry.query || item.routes != entry.routes);
            state.searches.insert(0, entry);
            trim_state(&mut state);
            self.persist(&state);
        }
    }

    pub(crate) fn clear_searches(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.searches.clear();
            self.persist(&state);
        }
    }

    pub(crate) fn retain_accounts(&self, allowed: &[PluginRoute]) {
        if let Some(writer) = &self.writer
            && let Ok(mut previous) = writer.playlist_scopes.lock()
            && previous.as_deref() != Some(allowed)
            && let Ok(mut pending) = writer.pending.lock()
        {
            *previous = Some(allowed.to_vec());
            pending.retain_views = Some(allowed.to_vec());
            let _ = writer.wake.try_send(());
        }
        if let Ok(mut state) = self.state.lock() {
            let old = (
                state.catalogs.len(),
                state.searches.len(),
                state.route.is_some(),
            );
            let permitted =
                |route: &PluginRoute| allowed.iter().any(|item| same_catalog_route(item, route));
            state.catalogs.retain(|entry| permitted(&entry.route));
            state
                .searches
                .retain(|entry| entry.routes.iter().all(permitted));
            if state.route.as_ref().is_some_and(|route| !permitted(route)) {
                state.route = None;
                state.daily_tracks.clear();
                state.recommended_playlists.clear();
                state.new_tracks.clear();
                state.user_playlists.clear();
            }
            trim_state(&mut state);
            if old
                != (
                    state.catalogs.len(),
                    state.searches.len(),
                    state.route.is_some(),
                )
            {
                self.persist(&state);
            }
        }
    }

    pub(crate) fn record_local(&self, track: &crate::model::Track) {
        if track.id < 0 || track.path.to_string_lossy().starts_with("remote://") {
            return;
        }
        self.record_recent(CachedRecentTrack::Local(SavedTrackInfo::from(track)));
    }

    pub(crate) fn record_online(&self, route: PluginRoute, remote: RemoteTrack) {
        self.record_recent(CachedRecentTrack::Online { route, remote });
    }

    pub(crate) fn merge_recent_during_startup(&self, mut newer: Vec<CachedRecentTrack>) {
        if newer.is_empty() {
            return;
        }
        let Ok(mut state) = self.state.lock() else { return };
        newer.append(&mut state.recent);
        let mut seen = std::collections::HashSet::new();
        newer.retain(|entry| seen.insert(recent_key(entry)));
        newer.truncate(MAX_RECENT);
        state.recent = newer;
        self.persist(&state);
    }

    fn record_recent(&self, entry: CachedRecentTrack) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let key = recent_key(&entry);
        state.recent.retain(|existing| recent_key(existing) != key);
        state.recent.insert(0, entry);
        state.recent.truncate(MAX_RECENT);
        self.persist(&state);
    }

    pub(crate) fn playlist_views(&self) -> Option<PlaylistViews> {
        self.writer.as_ref().map(|writer| writer.playlists.clone())
    }

    pub(crate) fn cache_playlist_view(&self, key: String, mut view: CachedPlaylistView) {
        view.tracks.truncate(MAX_PLAYLIST_TRACKS);
        if let Some(writer) = &self.writer {
            if let Ok(scopes) = writer.playlist_scopes.lock()
                && !scopes.as_ref().is_some_and(|routes| {
                    !routes
                        .iter()
                        .any(|route| same_catalog_route(route, &view.route))
                })
                && let Ok(mut pending) = writer.pending.lock()
            {
                pending.views.retain(|(existing, _)| existing != &key);
                pending.views.insert(0, (key, view));
                pending.views.truncate(MAX_PLAYLIST_VIEWS);
                let _ = writer.wake.try_send(());
            }
            return;
        }
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.playlist_views.retain(|entry| entry.key != key);
        state
            .playlist_views
            .insert(0, CachedPlaylistViewEntry { key, view });
        state.playlist_views.truncate(MAX_PLAYLIST_VIEWS);
        self.persist(&state);
    }

    /// Clear only disposable online snapshots, not the user's playback history.
    pub(crate) fn clear(&self) {
        if let Some(writer) = &self.writer
            && let Ok(mut pending) = writer.pending.lock()
        {
            pending.views.clear();
            pending.clear_views = true;
            let _ = writer.wake.try_send(());
        }
        if let Ok(mut state) = self.state.lock() {
            let recent = std::mem::take(&mut state.recent);
            let saved_playlist_indexes = std::mem::take(&mut state.saved_playlist_indexes);
            *state = OnlineCacheState {
                schema_version: CACHE_SCHEMA_VERSION,
                recent,
                saved_playlist_indexes,
                ..Default::default()
            };
            self.persist(&state);
        }
    }

    fn persist(&self, state: &OnlineCacheState) {
        if let Some(writer) = &self.writer
            && let Ok(mut pending) = writer.pending.lock()
        {
            pending.state = Some(state.clone());
            let _ = writer.wake.try_send(());
        }
    }
}

fn recent_key(entry: &CachedRecentTrack) -> String {
    match entry {
        CachedRecentTrack::Local(track) => format!("local:{}", track.path.to_lowercase()),
        CachedRecentTrack::Online { route, remote } => format!(
            "online:{}:{}:{}:{}",
            route.plugin_id, route.provider_id, route.account_id, remote.source.source_id
        ),
    }
}

fn migrate_saved_playlist_indexes(state: &mut OnlineCacheState) {
    if state.schema_version >= 3 {
        return;
    }
    for (route, entries) in state
        .catalogs
        .iter()
        .map(|it| (&it.route, &it.user_playlists))
        .chain(
            state
                .route
                .iter()
                .map(|route| (route, &state.user_playlists)),
        )
    {
        if state
            .saved_playlist_indexes
            .iter()
            .any(|item| same_catalog_route(&item.route, route))
        {
            continue;
        }
        let playlists: Vec<_> = entries
            .iter()
            .filter(|item| {
                same_catalog_route(&item.route, route)
                    && item.playlist.provider_id == route.provider_id
            })
            .map(|item| item.playlist.clone())
            .take(MAX_USER_PLAYLISTS)
            .collect();
        if !playlists.is_empty() {
            state.saved_playlist_indexes.push(SavedPlaylistIndex {
                route: route.clone(),
                playlists,
                checked_at_secs: 0,
                checkpoint_at_secs: 0,
            });
        }
    }
}

fn merge_section<T: PartialEq>(
    current: &mut Vec<T>,
    incoming: Option<Vec<T>>,
    checked_at: &mut u64,
    now: u64,
) -> bool {
    let Some(mut incoming) = incoming else {
        return false;
    };
    incoming.truncate(MAX_RECOMMENDATIONS);
    *checked_at = now;
    if *current == incoming {
        return false;
    }
    *current = incoming;
    true
}

fn trim_state(state: &mut OnlineCacheState) {
    state
        .saved_playlist_indexes
        .truncate(MAX_SAVED_PLAYLIST_ACCOUNTS);
    state.catalogs.retain_mut(WarmCatalog::retain_displayable);
    state.catalogs.truncate(MAX_WARM_CATALOGS);
    for catalog in &mut state.catalogs {
        catalog.daily_tracks.truncate(MAX_RECOMMENDATIONS);
        catalog.recommended_playlists.truncate(MAX_RECOMMENDATIONS);
        catalog.new_tracks.truncate(MAX_RECOMMENDATIONS);
        catalog.user_playlists.truncate(MAX_USER_PLAYLISTS);
    }
    state.searches.retain(|item| {
        !item.query.is_empty()
            && item.query.len() <= 256
            && !item.routes.is_empty()
            && item.routes.len() <= 16
            && saved_age(item.fetched_at_secs).is_some_and(|age| age < SEARCH_MAX_AGE)
    });
    state.searches.truncate(MAX_WARM_SEARCHES);
    for search in &mut state.searches {
        search.tracks.truncate(480);
    }
    state.daily_tracks.truncate(MAX_RECOMMENDATIONS);
    state.new_tracks.truncate(MAX_RECOMMENDATIONS);
    state.recommended_playlists.truncate(MAX_RECOMMENDATIONS);
    state.user_playlists.truncate(MAX_USER_PLAYLISTS);
    state.recent.truncate(MAX_RECENT);
    state.playlist_views.truncate(MAX_PLAYLIST_VIEWS);
    for view in &mut state.playlist_views {
        view.view.tracks.truncate(MAX_PLAYLIST_TRACKS);
    }
}

fn read_state(path: &Path) -> Option<OnlineCacheState> {
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return None;
    }
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_CACHE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_CACHE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_CACHE_BYTES {
        return None;
    }
    let state: OnlineCacheState = serde_json::from_slice(&bytes).ok()?;
    (state.schema_version <= CACHE_SCHEMA_VERSION).then_some(state)
}

fn write_state(path: &Path, state: &OnlineCacheState) -> anyhow::Result<()> {
    let Some(parent) = path.parent() else {
        anyhow::bail!("在线缓存缺少父目录");
    };
    if let Ok(metadata) = fs::symlink_metadata(parent)
        && metadata.file_type().is_symlink()
    {
        anyhow::bail!("在线缓存目录不能是符号链接");
    }
    fs::create_dir_all(parent)?;
    let mut bytes = serde_json::to_vec(state)?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        let mut reduced = state.clone();
        // The budget protects playback history even when a provider returns large metadata.
        while reduced.playlist_views.pop().is_some()
            || reduced.searches.pop().is_some()
            || reduced.catalogs.pop().is_some()
            || reduced.saved_playlist_indexes.pop().is_some()
        {
            bytes = serde_json::to_vec(&reduced)?;
            if bytes.len() as u64 <= MAX_CACHE_BYTES {
                break;
            }
        }
        anyhow::ensure!(
            bytes.len() as u64 <= MAX_CACHE_BYTES,
            "在线缓存超过最大容量"
        );
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp = parent.join(format!(".online-{}-{nonce}.tmp", std::process::id()));
    let mut file = File::create(&temp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::abi::SourceTrackRef;

    fn route() -> PluginRoute {
        PluginRoute {
            plugin_id: "plugin".into(),
            provider_id: "provider".into(),
            account_id: "account".into(),
            priority: 0,
            is_default: true,
        }
    }

    fn remote(id: &str) -> RemoteTrack {
        RemoteTrack {
            source: SourceTrackRef {
                provider_id: "provider".into(),
                source_id: id.into(),
            },
            title: id.into(),
            ..Default::default()
        }
    }

    fn playlist(id: &str, route: &PluginRoute) -> PlaylistDescriptor {
        PlaylistDescriptor {
            provider_id: route.provider_id.clone(),
            source_id: id.into(),
            name: id.into(),
            cover_url: None,
            track_count: None,
            editable: true,
        }
    }

    #[test]
    fn saved_playlists_survive_shutdown_and_are_scoped_to_verified_accounts() {
        let path = std::env::temp_dir().join(format!(
            "yinqidao-saved-playlists-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let first = route();
        let mut second = route();
        second.account_id = "other".into();
        {
            let cache = OnlineCache::from_path(path.clone());
            cache.replace_saved_playlists(vec![
                (first.clone(), vec![playlist("first", &first)]),
                (second.clone(), vec![playlist("second", &second)]),
            ]);
            cache.select_route(first.clone());
            cache.clear(); // Refresh/cache maintenance cannot erase the playlist directory.
        }
        let cache = OnlineCache::from_path(path.clone());
        assert!(cache.saved_playlists(&[]).is_empty());
        let current = cache.saved_playlists(std::slice::from_ref(&second));
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].1.source_id, "second");
        cache.replace_saved_playlists(vec![(second.clone(), vec![])]);
        assert_eq!(
            cache.saved_playlists(&[first, second])[0].1.source_id,
            "first"
        );
        drop(cache);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn migrates_legacy_playlist_directory_even_if_discovery_is_expired() {
        let first = route();
        let mut other = route();
        other.account_id = "other".into();
        let mut state = OnlineCacheState {
            schema_version: 2,
            route: Some(first.clone()),
            user_playlists: vec![
                CachedUserPlaylist {
                    route: first.clone(),
                    playlist: playlist("legacy", &first),
                },
                CachedUserPlaylist {
                    route: other.clone(),
                    playlist: playlist("wrong", &other),
                },
            ],
            ..Default::default()
        };
        migrate_saved_playlist_indexes(&mut state);
        trim_state(&mut state);
        let cache = OnlineCache {
            state: Mutex::new(state),
            writer: None,
        };
        assert_eq!(
            cache.saved_playlists(&[first, other])[0].1.source_id,
            "legacy"
        );
        assert_eq!(cache.state().saved_playlist_indexes[0].playlists.len(), 1);
    }

    #[test]
    fn refreshes_only_the_missing_section_and_does_not_change_identical_rows() {
        let cache = OnlineCache::disabled();
        let route = route();
        let incoming = || CatalogPatch {
            daily: Some(vec![remote("daily")]),
            new: Some(vec![remote("new")]),
            ..CatalogPatch::default()
        };
        let (catalog, changed) = cache.update_catalog(&route, incoming()).unwrap();
        assert!(changed);
        let refresh = DiscoveryRefresh::for_catalog(Some(&catalog), false);
        assert!(!refresh.daily && refresh.featured && !refresh.new);
        let (_, changed) = cache.update_catalog(&route, incoming()).unwrap();
        assert!(!changed);
        let (catalog, _) = cache
            .update_catalog(
                &route,
                CatalogPatch {
                    featured: Some(vec![]), // A successful empty result is cached, not retried.
                    ..CatalogPatch::default()
                },
            )
            .unwrap();
        assert!(catalog.is_fresh());
        assert_eq!(catalog.daily_tracks[0].title, "daily");
        assert_eq!(catalog.new_tracks[0].title, "new");
        let (catalog, _) = cache
            .update_catalog(&route, CatalogPatch::default())
            .unwrap();
        assert_eq!(catalog.daily_tracks.len(), 1);
    }

    #[test]
    fn unchanged_playlist_index_does_not_trigger_a_change_and_other_account_stays_stale() {
        let cache = OnlineCache::disabled();
        let first = route();
        let mut second = route();
        second.account_id = "second".into();
        let rows = || vec![(first.clone(), vec![playlist("saved", &first)])];
        assert!(cache.replace_saved_playlists(rows()));
        assert!(!cache.replace_saved_playlists(rows()));
        assert_eq!(
            cache.stale_playlist_accounts(&[first.clone(), second.clone()]),
            vec![second]
        );
        assert_eq!(cache.saved_playlists(&[first]).len(), 1);
    }

    #[test]
    fn recent_online_entries_deduplicate_by_route_and_source() {
        let cache = OnlineCache::disabled();
        cache.record_online(route(), remote("a"));
        cache.record_online(route(), remote("b"));
        cache.record_online(route(), remote("a"));
        let recent = cache.state().recent;
        assert_eq!(recent.len(), 2);
        assert!(matches!(
            &recent[0],
            CachedRecentTrack::Online { remote, .. } if remote.source.source_id == "a"
        ));
    }

    #[test]
    fn route_switch_uses_only_the_exact_accounts_cached_catalog() {
        let cache = OnlineCache::disabled();
        let a = route();
        let mut b = a.clone();
        b.account_id = "other-account".into();
        cache.set_catalog(a.clone(), vec![remote("a")], vec![], vec![], vec![]);
        assert!(cache.select_route(b.clone()).is_none());
        assert!(cache.state().daily_tracks.is_empty());
        cache.set_catalog(b.clone(), vec![remote("b")], vec![], vec![], vec![]);
        assert_eq!(cache.select_route(a).unwrap().daily_tracks[0].title, "a");
        assert_eq!(
            cache.select_route(b.clone()).unwrap().daily_tracks[0].title,
            "b"
        );
        cache.retain_accounts(&[route()]);
        assert!(cache.select_route(b).is_none());
    }

    #[test]
    fn two_catalogs_and_committed_search_survive_snapshot_reload() {
        let cache = OnlineCache::disabled();
        let a = route();
        let mut b = a.clone();
        b.provider_id = "other-provider".into();
        cache.set_catalog(a.clone(), vec![remote("a")], vec![], vec![], vec![]);
        cache.select_route(b.clone());
        cache.set_catalog(b.clone(), vec![remote("b")], vec![], vec![], vec![]);
        cache.remember_search(WarmSearch {
            query: "query".into(),
            routes: vec![a.clone()],
            tracks: vec![(a.clone(), remote("hit"))],
            fetched_at_secs: now_secs(),
        });
        let dir = std::env::temp_dir().join(format!(
            "yqd-cache-restart-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("online.json");
        write_state(&path, &cache.state()).unwrap();
        // Windows must also be able to atomically replace a previous snapshot.
        cache.select_route(a.clone());
        write_state(&path, &cache.state()).unwrap();
        let restored = read_state(&path).unwrap();
        assert_eq!(restored.route, Some(a));
        assert_eq!(restored.catalogs.len(), 2);
        assert_eq!(restored.searches[0].tracks[0].1.title, "hit");
        let _ = fs::remove_file(path);
        let _ = fs::remove_dir(dir);
    }

    #[test]
    fn expiry_prunes_search_cache_without_clearing_recent_history() {
        let cache = OnlineCache::disabled();
        let a = route();
        cache.record_online(a.clone(), remote("played"));
        cache.remember_search(WarmSearch {
            query: "old".into(),
            routes: vec![a],
            tracks: vec![],
            fetched_at_secs: now_secs() - SEARCH_MAX_AGE.as_secs() - 1,
        });
        assert!(cache.state().searches.is_empty());
        cache.clear();
        assert_eq!(cache.state().recent.len(), 1);
    }

    #[test]
    fn state_round_trips_through_disk() {
        let dir = std::env::temp_dir().join(format!(
            "yinqidao-online-cache-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let path = dir.join("online.json");
        let cache = OnlineCache::disabled();
        cache.record_online(route(), remote("disk"));
        let state = cache.state();
        write_state(&path, &state).expect("write");
        let restored = read_state(&path).expect("read");
        assert_eq!(restored.recent.len(), 1);
        assert!(matches!(
            &restored.recent[0],
            CachedRecentTrack::Online { remote, .. } if remote.source.source_id == "disk"
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn playlist_views_are_bounded_and_move_to_front() {
        let cache = OnlineCache::disabled();
        for index in 0..(MAX_PLAYLIST_VIEWS + 4) {
            cache.cache_playlist_view(
                format!("key-{index}"),
                CachedPlaylistView {
                    title: index.to_string(),
                    subtitle: String::new(),
                    cover_url: None,
                    tracks: Vec::new(),
                    route: route(),
                },
            );
        }
        let views = cache.state().playlist_views;
        assert_eq!(views.len(), MAX_PLAYLIST_VIEWS);
        assert_eq!(views[0].key, format!("key-{}", MAX_PLAYLIST_VIEWS + 3));
    }

    fn playlist_cache_test_path() -> PathBuf {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!(
                "yinqidao-indexed-cache-{}-{suffix}",
                std::process::id()
            ))
            .join("online.json")
    }

    fn test_view(route: &PluginRoute, ids: &[&str]) -> CachedPlaylistView {
        CachedPlaylistView {
            title: "Warm".into(),
            subtitle: String::new(),
            cover_url: None,
            tracks: ids.iter().map(|id| remote(id)).collect(),
            route: route.clone(),
        }
    }

    #[test]
    fn indexed_playlist_writes_only_changed_payload_and_keeps_duplicate_order() {
        let path = playlist_cache_test_path();
        let route = route();
        let key = scoped_playlist_key("collection", &route, "album:sample");
        let store = PlaylistViews::beside_snapshot(&path);
        let mut view = test_view(&route, &["a", "b", "a"]);
        view.tracks[2].title = "alternate a".into();
        let write = |view: &CachedPlaylistView| {
            store
                .write_now([(key.clone(), view.clone())], false, None)
                .unwrap()
        };
        assert_eq!(write(&view), 3);
        assert_eq!(write(&view), 0);
        view.tracks.swap(0, 1);
        assert_eq!(
            write(&view),
            0,
            "reordering must not rewrite track payloads"
        );
        view.tracks[1].title = "changed a".into();
        assert_eq!(write(&view), 1);
        let (restored, fresh) = store.read(&key, &route).unwrap().unwrap();
        assert!(fresh);
        assert_eq!(restored.tracks, view.tracks);
        view.tracks.remove(0);
        assert_eq!(
            write(&view),
            1,
            "remove exactly one unreferenced track payload"
        );
        assert_eq!(
            store.read(&key, &route).unwrap().unwrap().0.tracks,
            view.tracks
        );
        let mut other = route.clone();
        other.account_id = "wrong account".into();
        assert!(store.read(&key, &other).unwrap().is_none());
    }

    #[test]
    fn indexed_playlist_persists_after_shutdown_and_removes_revoked_account() {
        let path = playlist_cache_test_path();
        let route = route();
        let key = scoped_playlist_key("collection", &route, "playlist:owned");
        {
            let cache = OnlineCache::from_path(path.clone());
            cache.cache_playlist_view(key.clone(), test_view(&route, &["cached"]));
            cache.record_online(route.clone(), remote("played"));
            assert!(
                cache.state().playlist_views.is_empty(),
                "views must not be copied into resident state"
            );
        }
        {
            let cache = OnlineCache::from_path(path.clone());
            assert!(cache.state().playlist_views.is_empty());
            assert_eq!(cache.state().recent.len(), 1);
            let (view, _) = cache
                .playlist_views()
                .unwrap()
                .read(&key, &route)
                .unwrap()
                .unwrap();
            assert_eq!(view.tracks[0].title, "cached");
            cache.retain_accounts(&[]);
            cache.cache_playlist_view(key.clone(), test_view(&route, &["straggler"]));
        }
        let cache = OnlineCache::from_path(path);
        assert!(
            cache
                .playlist_views()
                .unwrap()
                .read(&key, &route)
                .unwrap()
                .is_none()
        );
        assert_eq!(cache.state().recent.len(), 1);
    }

    #[test]
    fn migrates_legacy_playlist_without_marking_it_fresh_or_importing_cloud_fanout() {
        let path = playlist_cache_test_path();
        let route = route();
        let id = "Playlist:123";
        let legacy = format!(
            "collection:{}:{}:{}:{id}",
            route.plugin_id, route.provider_id, route.account_id
        );
        let view = test_view(&route, &["migrated"]);
        let state = OnlineCacheState {
            schema_version: CACHE_SCHEMA_VERSION,
            recent: vec![CachedRecentTrack::Online {
                route: route.clone(),
                remote: remote("history"),
            }],
            playlist_views: vec![
                CachedPlaylistViewEntry {
                    key: legacy,
                    view: view.clone(),
                },
                CachedPlaylistViewEntry {
                    key: "netease_cloud_library".into(),
                    view,
                },
            ],
            ..Default::default()
        };
        write_state(&path, &state).unwrap();
        let key = scoped_playlist_key("collection", &route, id);
        {
            let cache = OnlineCache::from_path(path.clone());
            assert!(cache.state().playlist_views.is_empty());
            let store = cache.playlist_views().unwrap();
            let (view, fresh) = store.read(&key, &route).unwrap().unwrap();
            assert!(!fresh);
            assert_eq!(view.tracks[0].source.source_id, "migrated");
            assert!(
                store
                    .read("netease_cloud_library", &route)
                    .unwrap()
                    .is_none()
            );
        }
        let persisted = read_state(&path).unwrap();
        assert!(persisted.playlist_views.is_empty());
        assert_eq!(persisted.recent.len(), 1);
        {
            let cache = OnlineCache::from_path(path.clone());
            cache.clear();
        }
        // Simulate replaying a v3 snapshot after the first SQL commit and later clear.
        write_state(&path, &state).unwrap();
        let cache = OnlineCache::from_path(path);
        assert!(
            cache
                .playlist_views()
                .unwrap()
                .read(&key, &route)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn playlist_lookup_skips_corrupt_other_keys_and_caps_the_selected_page() {
        let path = playlist_cache_test_path();
        let route = route();
        let a = scoped_playlist_key("collection", &route, "a");
        let b = scoped_playlist_key("collection", &route, "b");
        let store = PlaylistViews::beside_snapshot(&path);
        let long = vec!["a"; MAX_PLAYLIST_TRACKS + 7];
        store
            .write_now(
                [
                    (a.clone(), test_view(&route, &long)),
                    (b.clone(), test_view(&route, &["b"])),
                ],
                false,
                None,
            )
            .unwrap();
        let conn = rusqlite::Connection::open(path.with_extension("playlists.sqlite3")).unwrap();
        conn.execute(
            "UPDATE playlist_track SET payload = X'FF' WHERE view_key = ?1",
            [&b],
        )
        .unwrap();
        assert_eq!(
            store.read(&a, &route).unwrap().unwrap().0.tracks.len(),
            MAX_PLAYLIST_TRACKS
        );
        assert!(store.read(&b, &route).is_err());
    }
}
