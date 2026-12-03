//! Host-owned persistent cache for remote discovery and recent-play state.
//!
//! Plugin packages may keep their own opaque cache under `cache/plugins/<id>`;
//! this file only stores Host-normalized data under `cache/app`. No guest can
//! read or write this namespace.

use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        mpsc::{self, Sender},
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    plugin::abi::{CollectionRecommendationItem, PlaylistDescriptor, PluginRoute, RemoteTrack},
    settings::SavedTrackInfo,
};

const CACHE_SCHEMA_VERSION: u32 = 1;
const MAX_CACHE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_RECENT: usize = 100;
const MAX_PLAYLIST_VIEWS: usize = 16;
const MAX_USER_PLAYLISTS: usize = 256;
const MAX_RECOMMENDATIONS: usize = 100;
const MAX_PLAYLIST_TRACKS: usize = 5_000;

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

enum CacheCommand {
    Write(Box<OnlineCacheState>),
    Delete,
}

/// App-owned cache. Mutations are cheap; serialization and disk I/O run on a
/// dedicated writer thread so transport/UI frames never wait for the cache.
pub(crate) struct OnlineCache {
    state: Mutex<OnlineCacheState>,
    writer: Option<Sender<CacheCommand>>,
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
        state.schema_version = CACHE_SCHEMA_VERSION;
        trim_state(&mut state);
        let (writer, receiver) = mpsc::channel();
        let thread_path = path.clone();
        let _ = thread::Builder::new()
            .name("yinqidao-online-cache".into())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    match command {
                        CacheCommand::Write(state) => {
                            if let Err(error) = write_state(&thread_path, &state) {
                                tracing::warn!(%error, "写入在线缓存失败");
                            }
                        }
                        CacheCommand::Delete => {
                            if let Err(error) = fs::remove_file(&thread_path)
                                && error.kind() != std::io::ErrorKind::NotFound
                            {
                                tracing::warn!(%error, "删除在线缓存失败");
                            }
                        }
                    }
                }
            });
        Self {
            state: Mutex::new(state),
            writer: Some(writer),
        }
    }

    pub(crate) fn state(&self) -> OnlineCacheState {
        self.state
            .lock()
            .map(|state| state.clone())
            .unwrap_or_default()
    }

    pub(crate) fn select_route(&self, route: PluginRoute) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.route = Some(route);
        self.persist(&state);
    }

    pub(crate) fn set_catalog(
        &self,
        route: PluginRoute,
        daily_tracks: Vec<RemoteTrack>,
        recommended_playlists: Vec<CollectionRecommendationItem>,
        new_tracks: Vec<RemoteTrack>,
        user_playlists: Vec<(PluginRoute, PlaylistDescriptor)>,
    ) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.route = Some(route);
        state.daily_tracks = daily_tracks;
        state.recommended_playlists = recommended_playlists;
        state.new_tracks = new_tracks;
        state.user_playlists = user_playlists
            .into_iter()
            .map(|(route, playlist)| CachedUserPlaylist { route, playlist })
            .collect();
        trim_state(&mut state);
        self.persist(&state);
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

    pub(crate) fn cache_playlist_view(&self, key: String, mut view: CachedPlaylistView) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        view.tracks.truncate(MAX_PLAYLIST_TRACKS);
        state.playlist_views.retain(|entry| entry.key != key);
        state
            .playlist_views
            .insert(0, CachedPlaylistViewEntry { key, view });
        state.playlist_views.truncate(MAX_PLAYLIST_VIEWS);
        self.persist(&state);
    }

    pub(crate) fn clear(&self) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        *state = OnlineCacheState {
            schema_version: CACHE_SCHEMA_VERSION,
            ..Default::default()
        };
        if let Some(writer) = &self.writer {
            let _ = writer.send(CacheCommand::Delete);
        }
    }

    fn persist(&self, state: &OnlineCacheState) {
        if let Some(writer) = &self.writer {
            let _ = writer.send(CacheCommand::Write(Box::new(state.clone())));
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

fn trim_state(state: &mut OnlineCacheState) {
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
    (state.schema_version == 0 || state.schema_version == CACHE_SCHEMA_VERSION).then_some(state)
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
    let bytes = serde_json::to_vec_pretty(state)?;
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
}
