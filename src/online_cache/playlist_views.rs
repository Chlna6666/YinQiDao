//! Indexed, bounded host-owned playlist details. The UI reads one key at a time.
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, types::ValueRef};

use super::{
    CachedPlaylistView, MAX_PLAYLIST_TRACKS, MAX_PLAYLIST_VIEWS, now_secs, same_catalog_route,
    saved_age,
};
use crate::plugin::abi::{PluginRoute, RemoteTrack};

const VIEW_FRESHNESS: Duration = Duration::from_secs(120);
const MAX_ROW_BYTES: usize = 256 * 1024;
const CONTENT_BUDGET: i64 = 16 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct PlaylistViews(PathBuf);

impl PlaylistViews {
    pub(super) fn beside_snapshot(path: &Path) -> Self {
        Self(path.with_extension("playlists.sqlite3"))
    }

    fn connect(&self, write: bool) -> Result<Connection> {
        let parent = self
            .0
            .parent()
            .ok_or_else(|| anyhow::anyhow!("playlist cache has no parent"))?;
        for path in [parent, self.0.as_path()] {
            ensure!(
                !fs::symlink_metadata(path).is_ok_and(|stat| stat.file_type().is_symlink()),
                "playlist cache cannot be a symlink"
            );
        }
        if write {
            fs::create_dir_all(parent)?;
        }
        let flags = if write {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let conn = Connection::open_with_flags(&self.0, flags)?;
        conn.busy_timeout(Duration::from_millis(250))?;
        conn.execute_batch("PRAGMA cache_size = -1024; PRAGMA foreign_keys = ON;")?;
        if write {
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA journal_size_limit = 1048576;
                 CREATE TABLE IF NOT EXISTS playlist_meta (key TEXT PRIMARY KEY NOT NULL);
                 CREATE TABLE IF NOT EXISTS playlist_view (
                    key TEXT PRIMARY KEY NOT NULL,
                    route BLOB NOT NULL, title TEXT NOT NULL, subtitle TEXT NOT NULL,
                    cover_url TEXT, checked INTEGER NOT NULL,
                    content_bytes INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE INDEX IF NOT EXISTS playlist_view_checked ON playlist_view(checked DESC);
                 CREATE TABLE IF NOT EXISTS playlist_track (
                    view_key TEXT NOT NULL REFERENCES playlist_view(key) ON DELETE CASCADE,
                    record_key TEXT NOT NULL, payload BLOB NOT NULL,
                    PRIMARY KEY(view_key, record_key)
                 ) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS playlist_order (
                    view_key TEXT NOT NULL REFERENCES playlist_view(key) ON DELETE CASCADE,
                    position INTEGER NOT NULL, record_key TEXT NOT NULL,
                    PRIMARY KEY (view_key, position),
                    FOREIGN KEY (view_key, record_key) REFERENCES playlist_track(view_key, record_key)
                 ) WITHOUT ROWID;
                 CREATE INDEX IF NOT EXISTS playlist_order_record ON playlist_order(view_key, record_key);",
            )?;
        }
        Ok(conn)
    }

    pub(crate) fn read(
        &self,
        key: &str,
        route: &PluginRoute,
    ) -> Result<Option<(CachedPlaylistView, bool)>> {
        if !self.0.is_file() {
            return Ok(None);
        }
        let mut conn = self.connect(false)?;
        // A consistent snapshot across the view header and its rows during a concurrent write.
        let tx = conn.transaction()?;
        let Some((stored_route, title, subtitle, cover_url, checked)) = tx
            .query_row(
                "SELECT route,title,subtitle,cover_url,checked FROM playlist_view WHERE key = ?1",
                [key],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get::<_, u64>(4)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        let stored_route: PluginRoute = serde_json::from_slice(&stored_route)?;
        if !same_catalog_route(&stored_route, route) {
            return Ok(None);
        }
        let mut tracks = Vec::new();
        let mut query = tx.prepare_cached(
            "SELECT t.payload FROM playlist_order o
             JOIN playlist_track t USING (view_key, record_key)
             WHERE o.view_key = ?1 ORDER BY o.position LIMIT ?2",
        )?;
        let mut rows = query.query(params![key, MAX_PLAYLIST_TRACKS])?;
        while let Some(row) = rows.next()? {
            let ValueRef::Blob(payload) = row.get_ref(0)? else {
                anyhow::bail!("invalid playlist payload type");
            };
            ensure!(
                payload.len() <= MAX_ROW_BYTES,
                "playlist track exceeds cache limit"
            );
            tracks.push(serde_json::from_slice::<RemoteTrack>(payload)?);
        }
        let fresh = saved_age(checked).is_some_and(|age| age < VIEW_FRESHNESS);
        Ok(Some((
            CachedPlaylistView {
                title,
                subtitle,
                cover_url,
                tracks,
                route: route.clone(),
            },
            fresh,
        )))
    }

    pub(super) fn write(
        &self,
        views: impl IntoIterator<Item = (String, CachedPlaylistView, u64)>,
        clear: bool,
        legacy: bool,
        allowed: Option<&[PluginRoute]>,
    ) -> Result<usize> {
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        if legacy
            && tx
                .query_row(
                    "SELECT 1 FROM playlist_meta WHERE key = 'legacy-v3'",
                    [],
                    |_| Ok(()),
                )
                .optional()?
                .is_some()
        {
            return Ok(0);
        }
        if clear {
            tx.execute("DELETE FROM playlist_view", [])?;
        } else if let Some(allowed) = allowed {
            let mut obsolete = Vec::new();
            {
                let mut find = tx.prepare_cached("SELECT key, route FROM playlist_view")?;
                let mut rows = find.query([])?;
                while let Some(row) = rows.next()? {
                    let route: Vec<u8> = row.get(1)?;
                    if !serde_json::from_slice::<PluginRoute>(&route)
                        .ok()
                        .is_some_and(|route| {
                            allowed.iter().any(|item| same_catalog_route(item, &route))
                        })
                    {
                        obsolete.push(row.get::<_, String>(0)?);
                    }
                }
            }
            for key in obsolete {
                tx.execute("DELETE FROM playlist_view WHERE key = ?1", [key])?;
            }
        }
        let mut modified_tracks = 0;
        for (key, view, checked) in views {
            if allowed.is_some_and(|allowed| {
                !allowed
                    .iter()
                    .any(|route| same_catalog_route(route, &view.route))
            }) {
                continue;
            }
            let route = serde_json::to_vec(&view.route)?;
            let header_size = route.len()
                + view.title.len()
                + view.subtitle.len()
                + view.cover_url.as_ref().map_or(0, |cover| cover.len())
                + key.len();
            if header_size > MAX_ROW_BYTES {
                continue;
            }
            if legacy
                && tx
                    .query_row("SELECT 1 FROM playlist_view WHERE key = ?1", [&key], |_| {
                        Ok(())
                    })
                    .optional()?
                    .is_some()
            {
                // A prior interrupted migration may already have newer values.
                continue;
            }
            let mut serialized_bytes = header_size as i64;
            let mut encoded = Vec::with_capacity(view.tracks.len().min(MAX_PLAYLIST_TRACKS));
            let mut valid = true;
            let mut occurrences = HashMap::new();
            for track in view.tracks.iter().take(MAX_PLAYLIST_TRACKS) {
                let row = serde_json::to_vec(track)?;
                let source = (&track.source.provider_id, &track.source.source_id);
                let occurrence = occurrences.entry(source).or_insert(0u32);
                let record = serde_json::to_string(&(source, *occurrence))?;
                *occurrence += 1;
                serialized_bytes += (row.len() + record.len() * 2) as i64;
                if row.len() > MAX_ROW_BYTES || serialized_bytes > CONTENT_BUDGET {
                    valid = false;
                    break;
                }
                encoded.push((record, row));
            }
            if !valid {
                continue;
            }
            tx.execute(
                "INSERT INTO playlist_view(key,route,title,subtitle,cover_url,checked,content_bytes)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(key) DO UPDATE SET route=excluded.route, title=excluded.title,
                   subtitle=excluded.subtitle, cover_url=excluded.cover_url,
                   checked=excluded.checked, content_bytes=excluded.content_bytes
                 WHERE route IS NOT excluded.route OR title IS NOT excluded.title OR
                   subtitle IS NOT excluded.subtitle OR cover_url IS NOT excluded.cover_url OR
                   checked IS NOT excluded.checked OR content_bytes IS NOT excluded.content_bytes",
                params![key, route, view.title, view.subtitle, view.cover_url, checked, serialized_bytes],
            )?;
            let mut update = tx.prepare_cached(
                "INSERT INTO playlist_track(view_key,record_key,payload) VALUES (?1,?2,?3)
                 ON CONFLICT(view_key,record_key) DO UPDATE SET payload=excluded.payload
                 WHERE payload IS NOT excluded.payload",
            )?;
            let mut order = tx.prepare_cached(
                "INSERT INTO playlist_order(view_key,position,record_key) VALUES (?1,?2,?3)
                 ON CONFLICT(view_key,position) DO UPDATE SET record_key=excluded.record_key
                 WHERE record_key IS NOT excluded.record_key",
            )?;
            for (position, (record, row)) in encoded.iter().enumerate() {
                modified_tracks += update.execute(params![key, record, row])?;
                order.execute(params![key, position, record])?;
            }
            tx.execute(
                "DELETE FROM playlist_order WHERE view_key = ?1 AND position >= ?2",
                params![key, encoded.len()],
            )?;
            modified_tracks += tx.execute(
                "DELETE FROM playlist_track AS t WHERE t.view_key = ?1 AND NOT EXISTS (
                    SELECT 1 FROM playlist_order o WHERE o.view_key = t.view_key AND o.record_key = t.record_key
                 )",
                [&key],
            )?;
        }
        let mut bytes = 0i64;
        let mut evicted = Vec::new();
        {
            let mut query = tx.prepare_cached(
                "SELECT key, content_bytes FROM playlist_view ORDER BY checked DESC, key ASC",
            )?;
            let mut rows = query.query([])?;
            let mut kept = 0;
            while let Some(row) = rows.next()? {
                let len: i64 = row.get(1)?;
                if kept < MAX_PLAYLIST_VIEWS && bytes.saturating_add(len) <= CONTENT_BUDGET {
                    kept += 1;
                    bytes += len;
                } else {
                    evicted.push(row.get::<_, String>(0)?);
                }
            }
        }
        for key in evicted {
            tx.execute("DELETE FROM playlist_view WHERE key = ?1", [key])?;
        }
        if legacy {
            tx.execute(
                "INSERT OR IGNORE INTO playlist_meta(key) VALUES ('legacy-v3')",
                [],
            )?;
        }
        tx.commit()?;
        Ok(modified_tracks)
    }

    pub(super) fn write_now(
        &self,
        views: impl IntoIterator<Item = (String, CachedPlaylistView)>,
        clear: bool,
        allowed: Option<&[PluginRoute]>,
    ) -> Result<usize> {
        self.write(
            views.into_iter().map(|(key, view)| (key, view, now_secs())),
            clear,
            false,
            allowed,
        )
    }
}
