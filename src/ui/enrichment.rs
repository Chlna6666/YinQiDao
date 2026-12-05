use std::sync::Arc;

use anyhow::{Result, anyhow};
use gpui::Context;
use gpui_tokio::Tokio;

use crate::{
    lyrics::LyricsDocument,
    model::AppPage,
    online::{EnrichmentResult, OnlineServices},
};

use super::shell::MusicApp;

struct EnrichmentOutcome {
    result: EnrichmentResult,
    artwork_key: Option<String>,
    artwork: Option<PreparedArtwork>,
    cached_lyrics: Option<LyricsDocument>,
}

struct PreparedArtwork {
    png: Vec<u8>,
    palette: Option<crate::artwork::ArtworkPalette>,
}

impl MusicApp {
    pub(crate) fn request_current_enrichment(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.snapshot.current_track.clone() else {
            return;
        };
        // 在线流媒体曲目（ID <= 0）由插件直接提供元数据与歌词，不参与本地 SQLite 持久化识别
        if track.id <= 0 {
            return;
        }
        let pending_artwork_fallback = self.artwork_online_fallback_requested.contains(&track.id);
        if (self.enrichment_done.contains(&track.id) && !pending_artwork_fallback)
            || !self.enrichment_loading.insert(track.id)
        {
            return;
        }
        let needs_artwork_fallback = self.artwork_online_fallback_requested.remove(&track.id);
        let Some(library) = self.library.clone() else {
            self.enrichment_loading.remove(&track.id);
            return;
        };
        let cache = self.artwork_cache.clone();
        let metadata_enabled = self.config.online_metadata;
        let lyrics_enabled = self.config.online_lyrics;
        let api_key = self
            .config
            .acoustid_api_key
            .clone()
            .or_else(|| std::env::var("YINQIDAO_ACOUSTID_API_KEY").ok());
        let track_id = track.id;
        let task = Tokio::spawn_result(cx, async move {
            let lookup_library = library.clone();
            let lookup_track = track.clone();
            let stored =
                tokio::task::spawn_blocking(move || lookup_library.enrichment(&lookup_track))
                    .await
                    .map_err(|_| anyhow!("读取歌词缓存任务异常退出"))??;

            if !metadata_enabled && !lyrics_enabled {
                return Ok(EnrichmentOutcome {
                    result: EnrichmentResult::default(),
                    artwork_key: None,
                    artwork: None,
                    cached_lyrics: stored.lyrics,
                });
            }

            // Older caches considered a successful online lookup final even when the selected
            // provider only supplied monolingual lyrics. Upgrade those entries once through the
            // translation-only provider path instead of refetching metadata and cover artwork.
            // Plugin-authored lyrics stay on the plugin that owns the track. Mixing in a
            // different platform's translation or word timing makes line boundaries and
            // onsets drift even when both documents nominally describe the same song.
            let plugin_lyrics = stored
                .lyrics
                .as_ref()
                .is_some_and(LyricsDocument::is_plugin_sourced);
            let needs_translation_upgrade = stored.checked_online
                && lyrics_enabled
                && !plugin_lyrics
                && stored
                    .lyrics
                    .as_ref()
                    .is_some_and(|lyrics| !lyrics.has_translation());
            // Older online caches from any provider can contain only line-level LRC. Lyrics quality
            // is now independent from the metadata winner, so detect the semantic capability instead
            // of hard-coding a provider name. `enrichment_done` keeps the upgrade to one attempt per
            // track/session when no authored word-timed source exists.
            let needs_word_timing_upgrade = stored.checked_online
                && lyrics_enabled
                && !plugin_lyrics
                && stored.lyrics.as_ref().is_some_and(|lyrics| {
                    !lyrics.timed_lines().is_empty()
                        && !lyrics
                            .timed_lines()
                            .iter()
                            .any(|line| !line.words.is_empty())
                });
            let needs_lyrics_upgrade = needs_translation_upgrade || needs_word_timing_upgrade;

            if stored.checked_online && !needs_lyrics_upgrade && !needs_artwork_fallback {
                return Ok(EnrichmentOutcome {
                    result: EnrichmentResult::default(),
                    artwork_key: None,
                    artwork: None,
                    cached_lyrics: stored.lyrics,
                });
            }

            let services = OnlineServices::new(api_key)?;
            let mut result = if needs_word_timing_upgrade && !needs_artwork_fallback {
                // Upgrade line-only caches through the dedicated word-timing path first. This avoids
                // refetching unrelated metadata/artwork for QQ/legacy cache rows. If a bilingual
                // cache would lose its translation, fall back to the full lyrics-only provider chain,
                // which can merge authored timing with a translated provider result.
                if let Some(lyrics) = services.fetch_word_timed_lyrics_for_track(&track).await {
                    let cached_has_translation = stored
                        .lyrics
                        .as_ref()
                        .is_some_and(LyricsDocument::has_translation);
                    if cached_has_translation && !lyrics.has_translation() {
                        services.enrich(&track, true, false).await?
                    } else {
                        EnrichmentResult {
                            lyrics: Some(lyrics),
                            ..EnrichmentResult::default()
                        }
                    }
                } else if needs_translation_upgrade {
                    let Some(lyrics) = services.fetch_translated_lyrics_for_track(&track).await
                    else {
                        return Ok(EnrichmentOutcome {
                            result: EnrichmentResult::default(),
                            artwork_key: None,
                            artwork: None,
                            cached_lyrics: stored.lyrics,
                        });
                    };
                    EnrichmentResult {
                        lyrics: Some(lyrics),
                        ..EnrichmentResult::default()
                    }
                } else {
                    return Ok(EnrichmentOutcome {
                        result: EnrichmentResult::default(),
                        artwork_key: None,
                        artwork: None,
                        cached_lyrics: stored.lyrics,
                    });
                }
            } else if needs_translation_upgrade && !needs_artwork_fallback {
                let Some(lyrics) = services.fetch_translated_lyrics_for_track(&track).await else {
                    return Ok(EnrichmentOutcome {
                        result: EnrichmentResult::default(),
                        artwork_key: None,
                        artwork: None,
                        cached_lyrics: stored.lyrics,
                    });
                };
                EnrichmentResult {
                    lyrics: Some(lyrics),
                    ..EnrichmentResult::default()
                }
            } else {
                services
                    .enrich(&track, lyrics_enabled, needs_artwork_fallback)
                    .await?
            };

            if !metadata_enabled {
                result.metadata = None;
            }
            let artwork_key = result.artwork_key.take().or_else(|| {
                result
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.release_mbid.as_ref())
                    .zip(result.artwork.as_ref())
                    .map(|(release, _)| format!("musicbrainz:{release}"))
            });
            let raw_artwork = result.artwork.take();
            let artwork = match (cache, artwork_key.clone(), raw_artwork) {
                (Some(cache), Some(key), Some(bytes)) => {
                    let artwork = tokio::task::spawn_blocking(move || cache.store(&key, &bytes))
                        .await
                        .map_err(|_| anyhow!("在线封面缓存任务异常退出"))??;
                    Some(PreparedArtwork {
                        png: artwork.png,
                        palette: Some(artwork.palette),
                    })
                }
                (_, _, Some(bytes)) => {
                    let artwork = tokio::task::spawn_blocking(move || {
                        let Ok(image) = image::load_from_memory(&bytes) else {
                            return PreparedArtwork {
                                png: bytes,
                                palette: None,
                            };
                        };
                        let palette = Some(crate::artwork::extract_palette(&image));
                        PreparedArtwork {
                            png: bytes,
                            palette,
                        }
                    })
                    .await
                    .map_err(|_| anyhow!("在线封面处理任务异常退出"))?;
                    Some(artwork)
                }
                _ => None,
            };
            let persist_library = library.clone();
            // 持久化只借用共享结果。LyricsDocument 内含原始歌词 String，过去这里为了跨
            // spawn_blocking 深 clone 整个 EnrichmentResult，会复制大段逐字歌词文本。
            // Arc 仅跨越这一个 blocking 任务；任务完成后立即恢复唯一所有权。
            let result = Arc::new(result);
            let persist_result = result.clone();
            let persist_key = artwork_key.clone();
            tokio::task::spawn_blocking(move || {
                persist_library.apply_enrichment(
                    track_id,
                    persist_result.as_ref(),
                    persist_key.as_deref(),
                )
            })
            .await
            .map_err(|_| anyhow!("保存联网识别结果任务异常退出"))??;
            let result = Arc::try_unwrap(result)
                .map_err(|_| anyhow!("联网识别结果持久化后仍存在额外引用"))?;
            Ok(EnrichmentOutcome {
                result,
                artwork_key,
                artwork,
                cached_lyrics: stored.lyrics,
            })
        });

        cx.spawn(async move |this, cx| -> Result<()> {
            let outcome = task.await;
            this.update(cx, |this, cx| {
                this.enrichment_loading.remove(&track_id);
                this.enrichment_done.insert(track_id);
                let mut artwork_changed = false;
                let mut metadata_changed = false;
                let mut catalog_metadata_changed = false;
                match outcome {
                    Ok(outcome) => {
                        artwork_changed = outcome.artwork.is_some();
                        metadata_changed = outcome.result.metadata.is_some();

                        if let Some(lyrics) = outcome.result.lyrics.or(outcome.cached_lyrics) {
                            this.cache_lyrics(track_id, lyrics);
                            this.sync_lyrics_surfaces(track_id, cx);
                        }
                        if let Some(artwork) = outcome.artwork {
                            // Local embedded/sidecar artwork is absolute priority. Even if a stale
                            // `artwork_missing` marker exists, an already installed local image must
                            // never be replaced by an online fallback.
                            if !this.artworks.contains_key(&track_id) {
                                this.set_artwork_parts(track_id, artwork.png, artwork.palette);
                                this.artwork_missing.remove(&track_id);
                                this.artwork_online_fallback_requested.remove(&track_id);
                            }
                        }

                        // Enrichment only changes one logical track. Re-querying the entire library
                        // here used to make the GPUI callback clone every Track again before
                        // register_tracks, producing a visible hitch on large libraries while a song
                        // was already playing. Patch the one in-memory Track and refresh exactly one
                        // engine registry entry instead.
                        let mut updated_track = None;
                        if let Some(track) =
                            this.tracks.iter_mut().find(|track| track.id == track_id)
                        {
                            if let Some(metadata) = outcome.result.metadata.as_ref() {
                                track.title.clone_from(&metadata.title);
                                track.artist.clone_from(&metadata.artist);
                                track.album.clone_from(&metadata.album);
                            }
                            if let Some(artwork_key) = outcome.artwork_key.as_ref() {
                                track.artwork_key = Some(artwork_key.clone());
                            }
                            updated_track = Some(track.clone());
                        }

                        if metadata_changed && updated_track.is_some() {
                            // HomePage caches album/artist aggregates by this revision.
                            // Updating one track's metadata invalidates that cache once,
                            // instead of rescanning the catalog on every GPUI frame.
                            this.bump_ui_content_revision();
                            catalog_metadata_changed = true;
                        }

                        if let Some(track) = updated_track {
                            if let Some(current) = this
                                .snapshot
                                .current_track
                                .as_mut()
                                .filter(|current| current.id == track_id)
                            {
                                current.clone_from(&track);
                            }
                            if let Some(engine) = &this.engine {
                                engine.register_tracks(std::iter::once(track));
                            }
                        }

                        if let Some(metadata) = outcome.result.metadata.as_ref() {
                            let source = metadata.source.as_deref().unwrap_or(crate::i18n::text("ui-online-services-1760b9", "在线服务"));
                            this.status = format!("已从{source}更新歌曲信息");
                        } else if outcome.artwork_key.is_some() {
                            this.status = crate::i18n::text("ui-online-artwork-updated-df5578", "在线封面已更新").into();
                        } else if this.lyrics.contains_key(&track_id) {
                            this.status = crate::i18n::text("ui-lyrics-ready-3070ff","歌词已就绪").into();
                        } else {
                            this.status = crate::i18n::text("ui-no-reliable-online-match-or-lyrics-found-d0cd02", "未找到可靠的联网匹配或歌词").into();
                        }
                    }
                    Err(error) => this.status = format!("联网识别失败：{error:#}"),
                }
                if this.artwork_online_fallback_requested.contains(&track_id)
                    && !this.artworks.contains_key(&track_id)
                    && !this.enrichment_loading.contains(&track_id)
                {
                    this.enrichment_done.remove(&track_id);
                    this.request_current_enrichment(cx);
                }

                let current_track = this
                    .snapshot
                    .current_track
                    .as_ref()
                    .is_some_and(|track| track.id == track_id);
                let root_visible_change = this.page == AppPage::Library
                    || (current_track && (artwork_changed || metadata_changed))
                    || (this.page == AppPage::Home && catalog_metadata_changed);
                if root_visible_change {
                    cx.notify();
                }
            })?;
            Ok(())
        })
        .detach();
    }

    pub(crate) fn retry_current_enrichment(&mut self, cx: &mut Context<Self>) {
        if let Some(track) = &self.snapshot.current_track {
            self.enrichment_done.remove(&track.id);
        }
        self.status = crate::i18n::text("ui-identifying-current-track-a66fa4","正在重新识别当前歌曲…").into();
        self.request_current_enrichment(cx);
        cx.notify();
    }

    pub(crate) fn toggle_online_metadata(&mut self, cx: &mut Context<Self>) {
        self.config.online_metadata = !self.config.online_metadata;
        self.save_config();
        cx.notify();
    }

    pub(crate) fn toggle_online_lyrics(&mut self, cx: &mut Context<Self>) {
        self.config.online_lyrics = !self.config.online_lyrics;
        self.save_config();
        cx.notify();
    }

    pub(crate) fn edit_acoustid_key(&mut self, cx: &mut Context<Self>) {
        self.acoustid_key_active = true;
        self.config.acoustid_api_key.get_or_insert_default();
        self.status = crate::i18n::text("ui-enter-the-acoustid-api-key-press-enter-to-sa-977ab5", "请输入 AcoustID 应用 API key，按 Enter 保存，Esc 取消编辑").into();
        cx.notify();
    }

    pub(crate) fn update_acoustid_key(&mut self, key: &str, cx: &mut Context<Self>) {
        match key {
            "enter" => {
                self.acoustid_key_active = false;
                if self
                    .config
                    .acoustid_api_key
                    .as_ref()
                    .is_some_and(|key| key.trim().is_empty())
                {
                    self.config.acoustid_api_key = None;
                }
                self.save_config();
                self.status = crate::i18n::text("ui-acoustid-settings-saved-d43bff", "AcoustID 配置已保存").into();
            }
            "escape" => {
                self.acoustid_key_active = false;
                self.status = crate::i18n::text("ui-finished-editing-the-acoustid-key-25a4a6", "已结束 AcoustID 密钥编辑").into();
            }
            "backspace" => {
                if let Some(value) = &mut self.config.acoustid_api_key {
                    value.pop();
                }
            }
            value if value.len() == 1 && !value.chars().next().is_some_and(char::is_control) => {
                self.config
                    .acoustid_api_key
                    .get_or_insert_default()
                    .push_str(value);
            }
            _ => {}
        }
        cx.notify();
    }
}
