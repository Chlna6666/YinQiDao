use std::sync::{Arc, RwLock};

use anyhow::{Result, anyhow};
use wasmtime::Store;

use super::{
    gc,
    lifecycle::LazyCompiledComponentCache,
    registry::PluginComponentRegistry,
    wasmtime::{
        PluginStoreData, PluginWasmtimeRuntime,
        bindings::{self, yinqidao::music_plugin::types as wit_types},
    },
};
use crate::plugin::{
    abi::{
        AccountMembership, ArtworkDescriptor, AuthChallenge, AuthChallengeKind, AuthMethod,
        AuthPollResult, CollectionRecommendationItem, CollectionRecommendationRequest,
        CollectionRecommendationSurface, KeyValue, MediaCollection, MediaCollectionKind,
        MediaCollectionRef, PlaybackSignal, PlaybackSignalKind, PlaylistDescriptor,
        PluginCapability, PluginLyricDocument, PluginManifest, ProviderAccount, ProviderDescriptor,
        RecognitionRequest, RecognitionResult, RecommendationItem, RecommendationRequest,
        RecommendationSurface, RemoteTrack, SourceTrackRef, StreamDescriptor, StreamRequest,
        TrackEngagement, TrackQuery, UserProfile,
    },
    client::{PluginClientFuture, PluginProviderClient},
    host::catalog::PluginHostState,
    runtime_ports::PluginRuntimeHotSwap,
};

pub(crate) struct WasmtimeComponentAdapter {
    runtime: Arc<PluginWasmtimeRuntime>,
    components: Arc<PluginComponentRegistry>,
    host: Arc<RwLock<PluginHostState>>,
    compiled_cache: Arc<LazyCompiledComponentCache<bindings::MusicPluginPre<PluginStoreData>>>,
}

impl WasmtimeComponentAdapter {
    pub(crate) fn new(
        runtime: Arc<PluginWasmtimeRuntime>,
        components: Arc<PluginComponentRegistry>,
        host: Arc<RwLock<PluginHostState>>,
        max_compiled_components: usize,
    ) -> Self {
        let compiled_cache = gc::global()
            .and_then(
                |controller| match controller.new_compiled_cache(max_compiled_components) {
                    Ok(cache) => Some(cache),
                    Err(error) => {
                        tracing::warn!(%error, "Host GC 注册 compiled Component 缓存失败");
                        None
                    }
                },
            )
            .unwrap_or_else(|| Arc::new(LazyCompiledComponentCache::new(max_compiled_components)));
        Self {
            runtime,
            components,
            host,
            compiled_cache,
        }
    }

    async fn instantiate(
        &self,
        plugin_id: &str,
    ) -> Result<(Store<PluginStoreData>, bindings::MusicPlugin)> {
        let (mut store, prepared, started) = self.prepare_instance(plugin_id).await?;
        let prep_us = started.elapsed().as_micros() as u64;
        let instance = prepared
            .instantiate_async(&mut store)
            .await
            .map_err(|error| anyhow!("实例化插件 Component 失败: {error}"))?;
        tracing::debug!(
            target: "yinqidao_plugin_perf",
            plugin_id,
            prep_us,
            elapsed_us = started.elapsed().as_micros() as u64,
            "plugin instance ready"
        );
        Ok((store, instance))
    }

    async fn prepare_instance(
        &self,
        plugin_id: &str,
    ) -> Result<(
        Store<PluginStoreData>,
        Arc<bindings::MusicPluginPre<PluginStoreData>>,
        std::time::Instant,
    )> {
        let plugin = {
            let host = self
                .host
                .read()
                .map_err(|e| anyhow!("插件 Host 状态锁已损坏: {e}"))?;
            host.catalog()
                .plugin(plugin_id)
                .cloned()
                .ok_or_else(|| anyhow!("未在 catalog 中发现插件: {plugin_id}"))?
        };

        // Component snapshot validation performs filesystem metadata/read work, while
        // Component::from_binary may spend significant CPU compiling a cold guest.
        let components = self.components.clone();
        let compiled_cache = self.compiled_cache.clone();
        let engine = self.runtime.engine().clone();
        let linker = self.runtime.linker()?;
        let started = std::time::Instant::now();
        let prepared = tokio::task::spawn_blocking(move || -> Result<_> {
            let snapshot = components.snapshot(&plugin)?;
            compiled_cache.get_or_try_compile(&snapshot, |snapshot| {
                let component =
                    wasmtime::component::Component::from_binary(&engine, &snapshot.bytes)
                        .map_err(|error| anyhow!("编译插件 Component 失败: {error}"))?;
                let imports = linker
                    .instantiate_pre(&component)
                    .map_err(|error| anyhow!("链接插件 Component imports 失败: {error}"))?;
                bindings::MusicPluginPre::new(imports)
                    .map_err(|error| anyhow!("解析插件 Component exports 失败: {error}"))
            })
        })
        .await
        .map_err(|error| anyhow!("插件 Component 编译任务异常退出: {error}"))??;
        Ok((self.runtime.store(plugin_id)?, prepared, started))
    }
}

impl PluginRuntimeHotSwap for WasmtimeComponentAdapter {
    fn refresh_plugin(&self, plugin_id: &str) -> Result<()> {
        let _ = self.compiled_cache.invalidate_plugin(plugin_id)?;
        let _ = self.components.invalidate(plugin_id)?;
        Ok(())
    }
}

impl PluginProviderClient for WasmtimeComponentAdapter {
    fn manifest<'a>(&'a self, plugin_id: &'a str) -> PluginClientFuture<'a, PluginManifest> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let manifest = instance
                .yinqidao_music_plugin_provider()
                .call_manifest(&mut store)
                .await
                .map_err(|e| anyhow!("调用插件 manifest 失败: {e}"))?;
            Ok(manifest.into())
        })
    }

    fn accounts<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
    ) -> PluginClientFuture<'a, Vec<ProviderAccount>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let accounts = instance
                .yinqidao_music_plugin_provider()
                .call_accounts(&mut store, provider_id)
                .await
                .map_err(|e| anyhow!("调用插件 accounts 失败: {e}"))?
                .map_err(|e| anyhow!("插件 accounts 错误: {e}"))?;
            Ok(accounts.into_iter().map(Into::into).collect())
        })
    }

    fn validate_account<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
    ) -> PluginClientFuture<'a, bool> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let valid = instance
                .yinqidao_music_plugin_provider()
                .call_validate_account(&mut store, provider_id, account_id)
                .await
                .map_err(|e| anyhow!("调用插件 validate_account 失败: {e}"))?
                .map_err(|e| anyhow!("插件 validate_account 错误: {e}"))?;
            Ok(valid)
        })
    }

    fn auth_begin<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        method: AuthMethod,
    ) -> PluginClientFuture<'a, AuthChallenge> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let challenge = instance
                .yinqidao_music_plugin_provider()
                .call_auth_begin(&mut store, provider_id, method.into())
                .await
                .map_err(|e| anyhow!("调用插件 auth_begin 失败: {e}"))?
                .map_err(|e| anyhow!("插件 auth_begin 业务错误: {e}"))?;
            Ok(challenge.into())
        })
    }

    fn auth_poll<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        challenge_id: &'a str,
    ) -> PluginClientFuture<'a, AuthPollResult> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let poll_result = instance
                .yinqidao_music_plugin_provider()
                .call_poll_auth(&mut store, provider_id, challenge_id)
                .await
                .map_err(|e| anyhow!("调用插件 poll_auth 失败: {e}"))?
                .map_err(|e| anyhow!("插件 poll_auth 业务错误: {e}"))?;
            Ok(poll_result.into())
        })
    }

    fn auth_submit<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        challenge_id: &'a str,
        values: &'a [KeyValue],
    ) -> PluginClientFuture<'a, AuthPollResult> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_values: Vec<wit_types::KeyValue> =
                values.iter().cloned().map(Into::into).collect();
            let poll_result = instance
                .yinqidao_music_plugin_provider()
                .call_auth_submit(&mut store, provider_id, challenge_id, &wit_values)
                .await
                .map_err(|e| anyhow!("调用插件 auth_submit 失败: {e}"))?
                .map_err(|e| anyhow!("插件 auth_submit 业务错误: {e}"))?;
            Ok(poll_result.into())
        })
    }

    fn auth_cancel<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        challenge_id: &'a str,
    ) -> PluginClientFuture<'a, bool> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let result = instance
                .yinqidao_music_plugin_provider()
                .call_auth_cancel(&mut store, provider_id, challenge_id)
                .await
                .map_err(|e| anyhow!("调用插件 auth_cancel 失败: {e}"))?
                .map_err(|e| anyhow!("插件 auth_cancel 业务错误: {e}"))?;
            Ok(result)
        })
    }

    fn logout<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
    ) -> PluginClientFuture<'a, bool> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let result = instance
                .yinqidao_music_plugin_provider()
                .call_logout(&mut store, provider_id, account_id)
                .await
                .map_err(|e| anyhow!("调用插件 logout 失败: {e}"))?
                .map_err(|e| anyhow!("插件 logout 业务错误: {e}"))?;
            Ok(result)
        })
    }

    fn search<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: Option<&'a str>,
        query: &'a str,
        limit: u16,
    ) -> PluginClientFuture<'a, Vec<RemoteTrack>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let tracks = instance
                .yinqidao_music_plugin_provider()
                .call_search(&mut store, provider_id, account_id, query, limit)
                .await
                .map_err(|e| anyhow!("调用插件 search 失败: {e}"))?
                .map_err(|e| anyhow!("插件 search 业务错误: {e}"))?;
            Ok(tracks.into_iter().map(Into::into).collect())
        })
    }

    fn resolve_track<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: Option<&'a str>,
        query: &'a TrackQuery,
    ) -> PluginClientFuture<'a, Option<RemoteTrack>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_query: wit_types::TrackQuery = query.clone().into();
            let track = instance
                .yinqidao_music_plugin_provider()
                .call_resolve_track(&mut store, provider_id, account_id, &wit_query)
                .await
                .map_err(|e| anyhow!("调用插件 resolve_track 失败: {e}"))?
                .map_err(|e| anyhow!("插件 resolve_track 业务错误: {e}"))?;
            Ok(track.map(Into::into))
        })
    }

    fn lyrics<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: Option<&'a str>,
        track: &'a SourceTrackRef,
    ) -> PluginClientFuture<'a, Option<PluginLyricDocument>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_track: wit_types::SourceTrackRef = track.clone().into();
            let doc = instance
                .yinqidao_music_plugin_provider()
                .call_lyrics(&mut store, provider_id, account_id, &wit_track)
                .await
                .map_err(|e| anyhow!("调用插件 lyrics 失败: {e}"))?
                .map_err(|e| anyhow!("插件 lyrics 业务错误: {e}"))?;
            Ok(doc.map(Into::into))
        })
    }

    fn artwork<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: Option<&'a str>,
        track: &'a SourceTrackRef,
    ) -> PluginClientFuture<'a, Option<ArtworkDescriptor>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_track: wit_types::SourceTrackRef = track.clone().into();
            let art = instance
                .yinqidao_music_plugin_provider()
                .call_artwork(&mut store, provider_id, account_id, &wit_track)
                .await
                .map_err(|e| anyhow!("调用插件 artwork 失败: {e}"))?
                .map_err(|e| anyhow!("插件 artwork 业务错误: {e}"))?;
            Ok(art.map(Into::into))
        })
    }

    fn stream<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        request: &'a StreamRequest,
    ) -> PluginClientFuture<'a, StreamDescriptor> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_req: wit_types::StreamRequest = request.clone().into();
            let desc = instance
                .yinqidao_music_plugin_provider()
                .call_stream(&mut store, provider_id, account_id, &wit_req)
                .await
                .map_err(|e| anyhow!("调用插件 stream 失败: {e}"))?
                .map_err(|e| anyhow!("插件 stream 业务错误: {e}"))?;
            Ok(desc.into())
        })
    }

    fn playlists<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
    ) -> PluginClientFuture<'a, Vec<PlaylistDescriptor>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let playlists = instance
                .yinqidao_music_plugin_provider()
                .call_playlists(&mut store, provider_id, account_id)
                .await
                .map_err(|e| anyhow!("调用插件 playlists 失败: {e}"))?
                .map_err(|e| anyhow!("插件 playlists 业务错误: {e}"))?;
            Ok(playlists.into_iter().map(Into::into).collect())
        })
    }

    fn playlist_tracks<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        playlist_id: &'a str,
        offset: u32,
        limit: u16,
    ) -> PluginClientFuture<'a, Vec<RemoteTrack>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let tracks = instance
                .yinqidao_music_plugin_provider()
                .call_playlist_tracks(
                    &mut store,
                    provider_id,
                    account_id,
                    playlist_id,
                    offset,
                    limit,
                )
                .await
                .map_err(|e| anyhow!("调用插件 playlist_tracks 失败: {e}"))?
                .map_err(|e| anyhow!("插件 playlist_tracks 业务错误: {e}"))?;
            Ok(tracks.into_iter().map(Into::into).collect())
        })
    }

    fn playlist_create<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        name: &'a str,
    ) -> PluginClientFuture<'a, PlaylistDescriptor> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let playlist = instance
                .yinqidao_music_plugin_provider()
                .call_playlist_create(&mut store, provider_id, account_id, name)
                .await
                .map_err(|e| anyhow!("调用插件 playlist_create 失败: {e}"))?
                .map_err(|e| anyhow!("插件 playlist_create 业务错误: {e}"))?;
            Ok(playlist.into())
        })
    }

    fn playlist_add<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        playlist_id: &'a str,
        tracks: &'a [SourceTrackRef],
    ) -> PluginClientFuture<'a, bool> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_tracks: Vec<wit_types::SourceTrackRef> =
                tracks.iter().cloned().map(Into::into).collect();
            let result = instance
                .yinqidao_music_plugin_provider()
                .call_playlist_add(
                    &mut store,
                    provider_id,
                    account_id,
                    playlist_id,
                    &wit_tracks,
                )
                .await
                .map_err(|e| anyhow!("调用插件 playlist_add 失败: {e}"))?
                .map_err(|e| anyhow!("插件 playlist_add 业务错误: {e}"))?;
            Ok(result)
        })
    }

    fn playlist_remove<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        playlist_id: &'a str,
        tracks: &'a [SourceTrackRef],
    ) -> PluginClientFuture<'a, bool> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_tracks: Vec<wit_types::SourceTrackRef> =
                tracks.iter().cloned().map(Into::into).collect();
            let result = instance
                .yinqidao_music_plugin_provider()
                .call_playlist_remove(
                    &mut store,
                    provider_id,
                    account_id,
                    playlist_id,
                    &wit_tracks,
                )
                .await
                .map_err(|e| anyhow!("调用插件 playlist_remove 失败: {e}"))?
                .map_err(|e| anyhow!("插件 playlist_remove 业务错误: {e}"))?;
            Ok(result)
        })
    }

    fn playlist_rename<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        playlist_id: &'a str,
        name: &'a str,
    ) -> PluginClientFuture<'a, bool> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let result = instance
                .yinqidao_music_plugin_provider()
                .call_playlist_rename(&mut store, provider_id, account_id, playlist_id, name)
                .await
                .map_err(|e| anyhow!("调用插件 playlist_rename 失败: {e}"))?
                .map_err(|e| anyhow!("插件 playlist_rename 业务错误: {e}"))?;
            Ok(result)
        })
    }

    fn playlist_delete<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        playlist_id: &'a str,
    ) -> PluginClientFuture<'a, bool> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let result = instance
                .yinqidao_music_plugin_provider()
                .call_playlist_delete(&mut store, provider_id, account_id, playlist_id)
                .await
                .map_err(|e| anyhow!("调用插件 playlist_delete 失败: {e}"))?
                .map_err(|e| anyhow!("插件 playlist_delete 业务错误: {e}"))?;
            Ok(result)
        })
    }

    fn media_collections<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        kind: MediaCollectionKind,
        offset: u32,
        limit: u16,
    ) -> PluginClientFuture<'a, Vec<MediaCollection>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let collections = instance
                .yinqidao_music_plugin_provider()
                .call_media_collections(
                    &mut store,
                    provider_id,
                    account_id,
                    kind.into(),
                    offset,
                    limit,
                )
                .await
                .map_err(|e| anyhow!("调用插件 media_collections 失败: {e}"))?
                .map_err(|e| anyhow!("插件 media_collections 业务错误: {e}"))?;
            Ok(collections.into_iter().map(Into::into).collect())
        })
    }

    fn media_collection_detail<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: Option<&'a str>,
        collection: &'a MediaCollectionRef,
    ) -> PluginClientFuture<'a, MediaCollection> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_collection: wit_types::MediaCollectionRef = collection.clone().into();
            let detail = instance
                .yinqidao_music_plugin_provider()
                .call_media_collection_detail(&mut store, provider_id, account_id, &wit_collection)
                .await
                .map_err(|e| anyhow!("调用插件 media_collection_detail 失败: {e}"))?
                .map_err(|e| anyhow!("插件 media_collection_detail 业务错误: {e}"))?;
            Ok(detail.into())
        })
    }

    fn collection_tracks<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: Option<&'a str>,
        collection: &'a MediaCollectionRef,
        offset: u32,
        limit: u16,
    ) -> PluginClientFuture<'a, Vec<RemoteTrack>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_collection: wit_types::MediaCollectionRef = collection.clone().into();
            let tracks = instance
                .yinqidao_music_plugin_provider()
                .call_collection_tracks(
                    &mut store,
                    provider_id,
                    account_id,
                    &wit_collection,
                    offset,
                    limit,
                )
                .await
                .map_err(|e| anyhow!("调用插件 collection_tracks 失败: {e}"))?
                .map_err(|e| anyhow!("插件 collection_tracks 业务错误: {e}"))?;
            Ok(tracks.into_iter().map(Into::into).collect())
        })
    }

    fn collection_items<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: Option<&'a str>,
        collection: &'a MediaCollectionRef,
        offset: u32,
        limit: u16,
    ) -> PluginClientFuture<'a, Vec<MediaCollection>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_collection: wit_types::MediaCollectionRef = collection.clone().into();
            let items = instance
                .yinqidao_music_plugin_provider()
                .call_collection_items(
                    &mut store,
                    provider_id,
                    account_id,
                    &wit_collection,
                    offset,
                    limit,
                )
                .await
                .map_err(|e| anyhow!("调用插件 collection_items 失败: {e}"))?
                .map_err(|e| anyhow!("插件 collection_items 业务错误: {e}"))?;
            Ok(items.into_iter().map(Into::into).collect())
        })
    }

    fn set_media_saved<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        collection: &'a MediaCollectionRef,
        saved: bool,
    ) -> PluginClientFuture<'a, bool> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_collection: wit_types::MediaCollectionRef = collection.clone().into();
            let result = instance
                .yinqidao_music_plugin_provider()
                .call_set_media_saved(&mut store, provider_id, account_id, &wit_collection, saved)
                .await
                .map_err(|e| anyhow!("调用插件 set_media_saved 失败: {e}"))?
                .map_err(|e| anyhow!("插件 set_media_saved 业务错误: {e}"))?;
            Ok(result)
        })
    }

    fn collection_recommendations<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        request: &'a CollectionRecommendationRequest,
    ) -> PluginClientFuture<'a, Vec<CollectionRecommendationItem>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_req: wit_types::CollectionRecommendationRequest = request.clone().into();
            let items = instance
                .yinqidao_music_plugin_provider()
                .call_collection_recommendations(&mut store, provider_id, account_id, &wit_req)
                .await
                .map_err(|e| anyhow!("调用插件 collection_recommendations 失败: {e}"))?
                .map_err(|e| anyhow!("插件 collection_recommendations 业务错误: {e}"))?;
            Ok(items.into_iter().map(Into::into).collect())
        })
    }

    fn user_profile<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
    ) -> PluginClientFuture<'a, UserProfile> {
        Box::pin(async move {
            let (mut store, prepared, _) = self.prepare_instance(plugin_id).await?;
            let raw = prepared
                .instance_pre()
                .instantiate_async(&mut store)
                .await
                .map_err(|error| anyhow!("实例化插件 Component 失败: {error}"))?;
            if let Some(export) = raw.get_export_index(&mut store, None, "get-account-details") {
                type Membership = (bool, Option<String>, Option<u32>, Option<String>);
                type Details =
                    std::result::Result<(wit_types::UserProfile, Option<Membership>), String>;
                let func = raw
                    .get_typed_func::<(&str, &str), (Details,)>(&mut store, &export)
                    .map_err(|error| anyhow!("插件账号资料接口类型错误: {error}"))?;
                let (result,) = func
                    .call_async(&mut store, (provider_id, account_id))
                    .await
                    .map_err(|error| anyhow!("读取插件账号资料失败: {error}"))?;
                let (profile, membership) =
                    result.map_err(|error| anyhow!("读取插件账号资料失败: {error}"))?;
                let mut profile: UserProfile = profile.into();
                profile.membership =
                    membership.map(|(active, tier, level, expires_on)| AccountMembership {
                        active,
                        tier,
                        level,
                        expires_on,
                    });
                return Ok(profile);
            }
            let instance = bindings::MusicPlugin::new(&mut store, &raw)
                .map_err(|error| anyhow!("解析插件 Component exports 失败: {error}"))?;
            let profile = instance
                .yinqidao_music_plugin_provider()
                .call_get_user_profile(&mut store, provider_id, account_id)
                .await
                .map_err(|e| anyhow!("调用插件 get_user_profile 失败: {e}"))?
                .map_err(|e| anyhow!("插件 get_user_profile 业务错误: {e}"))?;
            Ok(profile.into())
        })
    }

    fn track_engagement<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: Option<&'a str>,
        track: &'a SourceTrackRef,
    ) -> PluginClientFuture<'a, TrackEngagement> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_track: wit_types::SourceTrackRef = track.clone().into();
            let stats = instance
                .yinqidao_music_plugin_provider()
                .call_get_track_engagement(&mut store, provider_id, account_id, &wit_track)
                .await
                .map_err(|e| anyhow!("调用插件 get_track_engagement 失败: {e}"))?
                .map_err(|e| anyhow!("插件 get_track_engagement 业务错误: {e}"))?;
            Ok(stats.into())
        })
    }

    fn cloud_library<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        offset: u32,
        limit: u16,
    ) -> PluginClientFuture<'a, Vec<RemoteTrack>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let tracks = instance
                .yinqidao_music_plugin_provider()
                .call_cloud_library(&mut store, provider_id, account_id, offset, limit)
                .await
                .map_err(|e| anyhow!("调用插件 cloud_library 失败: {e}"))?
                .map_err(|e| anyhow!("插件 cloud_library 业务错误: {e}"))?;
            Ok(tracks.into_iter().map(Into::into).collect())
        })
    }

    fn liked_tracks<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        offset: u32,
        limit: u16,
    ) -> PluginClientFuture<'a, Vec<RemoteTrack>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let tracks = instance
                .yinqidao_music_plugin_provider()
                .call_liked_tracks(&mut store, provider_id, account_id, offset, limit)
                .await
                .map_err(|e| anyhow!("调用插件 liked_tracks 失败: {e}"))?
                .map_err(|e| anyhow!("插件 liked_tracks 业务错误: {e}"))?;
            Ok(tracks.into_iter().map(Into::into).collect())
        })
    }

    fn set_liked<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        track: &'a SourceTrackRef,
        liked: bool,
    ) -> PluginClientFuture<'a, bool> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_track: wit_types::SourceTrackRef = track.clone().into();
            let result = instance
                .yinqidao_music_plugin_provider()
                .call_set_liked(&mut store, provider_id, account_id, &wit_track, liked)
                .await
                .map_err(|e| anyhow!("调用插件 set_liked 失败: {e}"))?
                .map_err(|e| anyhow!("插件 set_liked 业务错误: {e}"))?;
            Ok(result)
        })
    }

    fn recommendations<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        request: &'a RecommendationRequest,
    ) -> PluginClientFuture<'a, Vec<RecommendationItem>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_req: wit_types::RecommendationRequest = request.clone().into();
            let items = instance
                .yinqidao_music_plugin_provider()
                .call_recommendations(&mut store, provider_id, account_id, &wit_req)
                .await
                .map_err(|e| anyhow!("调用插件 recommendations 失败: {e:#}"))?
                .map_err(|e| anyhow!("插件 recommendations 业务错误: {e}"))?;
            Ok(items.into_iter().map(Into::into).collect())
        })
    }

    fn recognize<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: Option<&'a str>,
        request: &'a RecognitionRequest,
    ) -> PluginClientFuture<'a, Option<RecognitionResult>> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_req: wit_types::RecognitionRequest = request.clone().into();
            let result = instance
                .yinqidao_music_plugin_provider()
                .call_recognize(&mut store, provider_id, account_id, &wit_req)
                .await
                .map_err(|e| anyhow!("调用插件 recognize 失败: {e}"))?
                .map_err(|e| anyhow!("插件 recognize 业务错误: {e}"))?;
            Ok(result.map(Into::into))
        })
    }

    fn report_playback<'a>(
        &'a self,
        plugin_id: &'a str,
        provider_id: &'a str,
        account_id: &'a str,
        signal: &'a PlaybackSignal,
    ) -> PluginClientFuture<'a, bool> {
        Box::pin(async move {
            let (mut store, instance) = self.instantiate(plugin_id).await?;
            let wit_signal: wit_types::PlaybackSignal = signal.clone().into();
            let result = instance
                .yinqidao_music_plugin_provider()
                .call_report_playback(&mut store, provider_id, account_id, &wit_signal)
                .await
                .map_err(|e| anyhow!("调用插件 report_playback 失败: {e}"))?
                .map_err(|e| anyhow!("插件 report_playback 业务错误: {e}"))?;
            Ok(result)
        })
    }
}

// Type conversions: ABI <-> WIT
// ---------------------------------------------------------------------------

impl From<PluginCapability> for wit_types::Capability {
    fn from(c: PluginCapability) -> Self {
        match c {
            PluginCapability::Authentication => wit_types::Capability::Authentication,
            PluginCapability::Search => wit_types::Capability::Search,
            PluginCapability::Metadata => wit_types::Capability::Metadata,
            PluginCapability::Lyrics => wit_types::Capability::Lyrics,
            PluginCapability::Artwork => wit_types::Capability::Artwork,
            PluginCapability::Streaming => wit_types::Capability::Streaming,
            PluginCapability::Playlists => wit_types::Capability::Playlists,
            PluginCapability::MediaCollections => wit_types::Capability::MediaCollections,
            PluginCapability::CloudLibrary => wit_types::Capability::CloudLibrary,
            PluginCapability::Recommendations => wit_types::Capability::Recommendations,
            PluginCapability::Recognition => wit_types::Capability::Recognition,
            PluginCapability::UserProfile => wit_types::Capability::UserProfile,
            PluginCapability::LikeSync => wit_types::Capability::LikeSync,
            PluginCapability::PlaybackEvents => wit_types::Capability::PlaybackEvents,
        }
    }
}

impl From<wit_types::Capability> for PluginCapability {
    fn from(c: wit_types::Capability) -> Self {
        match c {
            wit_types::Capability::Authentication => PluginCapability::Authentication,
            wit_types::Capability::Search => PluginCapability::Search,
            wit_types::Capability::Metadata => PluginCapability::Metadata,
            wit_types::Capability::Lyrics => PluginCapability::Lyrics,
            wit_types::Capability::Artwork => PluginCapability::Artwork,
            wit_types::Capability::Streaming => PluginCapability::Streaming,
            wit_types::Capability::Playlists => PluginCapability::Playlists,
            wit_types::Capability::MediaCollections => PluginCapability::MediaCollections,
            wit_types::Capability::CloudLibrary => PluginCapability::CloudLibrary,
            wit_types::Capability::Recommendations => PluginCapability::Recommendations,
            wit_types::Capability::Recognition => PluginCapability::Recognition,
            wit_types::Capability::UserProfile => PluginCapability::UserProfile,
            wit_types::Capability::LikeSync => PluginCapability::LikeSync,
            wit_types::Capability::PlaybackEvents => PluginCapability::PlaybackEvents,
        }
    }
}

impl From<AuthMethod> for wit_types::AuthMethod {
    fn from(m: AuthMethod) -> Self {
        match m {
            AuthMethod::QrCode => wit_types::AuthMethod::QrCode,
            AuthMethod::BrowserOAuth => wit_types::AuthMethod::BrowserOauth,
            AuthMethod::DeviceCode => wit_types::AuthMethod::DeviceCode,
            AuthMethod::CookieImport => wit_types::AuthMethod::CookieImport,
            AuthMethod::CustomForm => wit_types::AuthMethod::CustomForm,
        }
    }
}

impl From<wit_types::AuthMethod> for AuthMethod {
    fn from(m: wit_types::AuthMethod) -> Self {
        match m {
            wit_types::AuthMethod::QrCode => AuthMethod::QrCode,
            wit_types::AuthMethod::BrowserOauth => AuthMethod::BrowserOAuth,
            wit_types::AuthMethod::DeviceCode => AuthMethod::DeviceCode,
            wit_types::AuthMethod::CookieImport => AuthMethod::CookieImport,
            wit_types::AuthMethod::CustomForm => AuthMethod::CustomForm,
        }
    }
}

impl From<KeyValue> for wit_types::KeyValue {
    fn from(kv: KeyValue) -> Self {
        wit_types::KeyValue {
            key: kv.key,
            value: kv.value,
        }
    }
}

impl From<wit_types::KeyValue> for KeyValue {
    fn from(kv: wit_types::KeyValue) -> Self {
        KeyValue {
            key: kv.key,
            value: kv.value,
        }
    }
}

impl From<wit_types::AuthChallengeKind> for AuthChallengeKind {
    fn from(k: wit_types::AuthChallengeKind) -> Self {
        match k {
            wit_types::AuthChallengeKind::QrCode => AuthChallengeKind::QrCode,
            wit_types::AuthChallengeKind::Browser => AuthChallengeKind::Browser,
            wit_types::AuthChallengeKind::DeviceCode => AuthChallengeKind::DeviceCode,
            wit_types::AuthChallengeKind::Form => AuthChallengeKind::Form,
        }
    }
}

impl From<wit_types::AuthChallenge> for AuthChallenge {
    fn from(c: wit_types::AuthChallenge) -> Self {
        AuthChallenge {
            challenge_id: c.challenge_id,
            kind: c.kind.into(),
            verification_uri: c.verification_uri,
            user_code: c.user_code,
            qr_payload: c.qr_payload,
            fields: c.fields.into_iter().map(Into::into).collect(),
            expires_at_ms: c.expires_at_ms,
        }
    }
}

impl From<wit_types::Account> for ProviderAccount {
    fn from(a: wit_types::Account) -> Self {
        ProviderAccount {
            account_id: a.account_id,
            provider_id: a.provider_id,
            display_name: a.display_name,
            avatar_url: a.avatar_url,
            capabilities: a.capabilities.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<wit_types::AuthPoll> for AuthPollResult {
    fn from(p: wit_types::AuthPoll) -> Self {
        match p {
            wit_types::AuthPoll::Pending => AuthPollResult::Pending,
            wit_types::AuthPoll::Authenticated(account) => {
                AuthPollResult::Authenticated(account.into())
            }
            wit_types::AuthPoll::Expired => AuthPollResult::Expired,
            wit_types::AuthPoll::Denied(reason) => AuthPollResult::Denied(reason),
        }
    }
}

impl From<SourceTrackRef> for wit_types::SourceTrackRef {
    fn from(r: SourceTrackRef) -> Self {
        wit_types::SourceTrackRef {
            provider_id: r.provider_id,
            source_id: r.source_id,
        }
    }
}

impl From<wit_types::SourceTrackRef> for SourceTrackRef {
    fn from(r: wit_types::SourceTrackRef) -> Self {
        SourceTrackRef {
            provider_id: r.provider_id,
            source_id: r.source_id,
        }
    }
}

impl From<TrackQuery> for wit_types::TrackQuery {
    fn from(q: TrackQuery) -> Self {
        wit_types::TrackQuery {
            title: q.title,
            artists: q.artists,
            album: q.album,
            duration_ms: q.duration_ms,
            isrc: q.isrc,
            musicbrainz_recording_id: q.musicbrainz_recording_id,
            fingerprint_id: q.fingerprint_id,
        }
    }
}

impl From<wit_types::TrackQuery> for TrackQuery {
    fn from(q: wit_types::TrackQuery) -> Self {
        TrackQuery {
            title: q.title,
            artists: q.artists,
            album: q.album,
            duration_ms: q.duration_ms,
            isrc: q.isrc,
            musicbrainz_recording_id: q.musicbrainz_recording_id,
            fingerprint_id: q.fingerprint_id,
        }
    }
}

impl From<wit_types::RemoteTrack> for RemoteTrack {
    fn from(t: wit_types::RemoteTrack) -> Self {
        RemoteTrack {
            source: t.source.into(),
            title: t.title,
            artists: t.artists,
            album: t.album,
            duration_ms: t.duration_ms,
            isrc: t.isrc,
            cover_url: t.cover_url,
            playable: t.playable,
            explicit: t.explicit,
        }
    }
}

impl From<wit_types::LyricWord> for crate::plugin::abi::LyricWord {
    fn from(w: wit_types::LyricWord) -> Self {
        Self {
            timestamp_ms: w.timestamp_ms,
            duration_ms: w.duration_ms,
            text: w.text,
        }
    }
}

impl From<wit_types::LyricLine> for crate::plugin::abi::LyricLine {
    fn from(l: wit_types::LyricLine) -> Self {
        Self {
            timestamp_ms: l.timestamp_ms,
            text: l.text,
            translation: l.translation,
            words: l.words.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<wit_types::LyricDocument> for PluginLyricDocument {
    fn from(d: wit_types::LyricDocument) -> Self {
        Self {
            source: d.source,
            plain: d.plain,
            lines: d.lines.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<wit_types::ArtworkDescriptor> for ArtworkDescriptor {
    fn from(a: wit_types::ArtworkDescriptor) -> Self {
        ArtworkDescriptor {
            url: a.url,
            headers: a.headers.into_iter().map(Into::into).collect(),
            expires_at_ms: a.expires_at_ms,
        }
    }
}

impl From<StreamRequest> for wit_types::StreamRequest {
    fn from(r: StreamRequest) -> Self {
        wit_types::StreamRequest {
            track: r.track.into(),
            quality: r.quality,
        }
    }
}

impl From<wit_types::StreamDescriptor> for StreamDescriptor {
    fn from(d: wit_types::StreamDescriptor) -> Self {
        StreamDescriptor {
            url: d.url,
            headers: d.headers.into_iter().map(Into::into).collect(),
            codec: d.codec,
            bitrate: d.bitrate,
            sample_rate: d.sample_rate,
            channels: d.channels,
            expires_at_ms: d.expires_at_ms,
        }
    }
}

impl From<wit_types::Playlist> for PlaylistDescriptor {
    fn from(p: wit_types::Playlist) -> Self {
        PlaylistDescriptor {
            provider_id: p.provider_id,
            source_id: p.source_id,
            name: p.name,
            cover_url: p.cover_url,
            track_count: p.track_count,
            editable: p.editable,
        }
    }
}

impl From<MediaCollectionKind> for wit_types::MediaCollectionKind {
    fn from(k: MediaCollectionKind) -> Self {
        match k {
            MediaCollectionKind::Playlist => wit_types::MediaCollectionKind::Playlist,
            MediaCollectionKind::Album => wit_types::MediaCollectionKind::Album,
            MediaCollectionKind::Artist => wit_types::MediaCollectionKind::Artist,
            MediaCollectionKind::Video => wit_types::MediaCollectionKind::Video,
        }
    }
}

impl From<wit_types::MediaCollectionKind> for MediaCollectionKind {
    fn from(k: wit_types::MediaCollectionKind) -> Self {
        match k {
            wit_types::MediaCollectionKind::Playlist => MediaCollectionKind::Playlist,
            wit_types::MediaCollectionKind::Album => MediaCollectionKind::Album,
            wit_types::MediaCollectionKind::Artist => MediaCollectionKind::Artist,
            wit_types::MediaCollectionKind::Video => MediaCollectionKind::Video,
        }
    }
}

impl From<MediaCollectionRef> for wit_types::MediaCollectionRef {
    fn from(r: MediaCollectionRef) -> Self {
        wit_types::MediaCollectionRef {
            provider_id: r.provider_id,
            kind: r.kind.into(),
            source_id: r.source_id,
        }
    }
}

impl From<wit_types::MediaCollectionRef> for MediaCollectionRef {
    fn from(r: wit_types::MediaCollectionRef) -> Self {
        MediaCollectionRef {
            provider_id: r.provider_id,
            kind: r.kind.into(),
            source_id: r.source_id,
        }
    }
}

impl From<wit_types::MediaCollection> for MediaCollection {
    fn from(c: wit_types::MediaCollection) -> Self {
        MediaCollection {
            source: c.source.into(),
            title: c.title,
            subtitle: c.subtitle,
            artwork_url: c.artwork_url,
            item_count: c.item_count,
            editable: c.editable,
            saved: c.saved,
        }
    }
}

impl From<CollectionRecommendationSurface> for wit_types::CollectionRecommendationSurface {
    fn from(s: CollectionRecommendationSurface) -> Self {
        match s {
            CollectionRecommendationSurface::Home => {
                wit_types::CollectionRecommendationSurface::Home
            }
            CollectionRecommendationSurface::Daily => {
                wit_types::CollectionRecommendationSurface::Daily
            }
            CollectionRecommendationSurface::Discovery => {
                wit_types::CollectionRecommendationSurface::Discovery
            }
            CollectionRecommendationSurface::Similar => {
                wit_types::CollectionRecommendationSurface::Similar
            }
        }
    }
}

impl From<CollectionRecommendationRequest> for wit_types::CollectionRecommendationRequest {
    fn from(r: CollectionRecommendationRequest) -> Self {
        wit_types::CollectionRecommendationRequest {
            surface: r.surface.into(),
            kind: r.kind.into(),
            seed: r.seed.map(Into::into),
            limit: r.limit,
            exclude: r.exclude.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<wit_types::CollectionRecommendationItem> for CollectionRecommendationItem {
    fn from(item: wit_types::CollectionRecommendationItem) -> Self {
        CollectionRecommendationItem {
            collection: item.collection.into(),
            score: item.score,
            reason: item.reason,
        }
    }
}

impl From<wit_types::UserProfile> for UserProfile {
    fn from(p: wit_types::UserProfile) -> Self {
        UserProfile {
            membership: None,
            provider_id: p.provider_id,
            account_id: p.account_id,
            display_name: p.display_name,
            avatar_url: p.avatar_url,
            bio: p.bio,
            level: p.level,
            follower_count: p.follower_count,
            following_count: p.following_count,
            playlist_count: p.playlist_count,
            listen_count: p.listen_count,
        }
    }
}

impl From<wit_types::TrackEngagement> for TrackEngagement {
    fn from(stats: wit_types::TrackEngagement) -> Self {
        TrackEngagement {
            like_count: stats.like_count,
            comment_count: stats.comment_count,
        }
    }
}

impl From<PlaybackSignalKind> for wit_types::PlaybackSignalKind {
    fn from(k: PlaybackSignalKind) -> Self {
        match k {
            PlaybackSignalKind::Started => wit_types::PlaybackSignalKind::Started,
            PlaybackSignalKind::Completed => wit_types::PlaybackSignalKind::Completed,
            PlaybackSignalKind::Skipped => wit_types::PlaybackSignalKind::Skipped,
            PlaybackSignalKind::Liked => wit_types::PlaybackSignalKind::Liked,
            PlaybackSignalKind::Unliked => wit_types::PlaybackSignalKind::Unliked,
            PlaybackSignalKind::Disliked => wit_types::PlaybackSignalKind::Disliked,
        }
    }
}

impl From<PlaybackSignal> for wit_types::PlaybackSignal {
    fn from(s: PlaybackSignal) -> Self {
        wit_types::PlaybackSignal {
            kind: s.kind.into(),
            track: s.track.into(),
            source: s.source.map(Into::into),
            position_ms: s.position_ms,
            duration_ms: s.duration_ms,
            occurred_at_ms: s.occurred_at_ms,
        }
    }
}

impl From<RecommendationSurface> for wit_types::RecommendationSurface {
    fn from(s: RecommendationSurface) -> Self {
        match s {
            RecommendationSurface::Home => wit_types::RecommendationSurface::Home,
            RecommendationSurface::DailyMix => wit_types::RecommendationSurface::DailyMix,
            RecommendationSurface::Discovery => wit_types::RecommendationSurface::Discovery,
            RecommendationSurface::SimilarTrack => wit_types::RecommendationSurface::SimilarTrack,
            RecommendationSurface::ArtistRadio => wit_types::RecommendationSurface::ArtistRadio,
            RecommendationSurface::ContinueListening => {
                wit_types::RecommendationSurface::ContinueListening
            }
        }
    }
}

impl From<RecommendationRequest> for wit_types::RecommendationRequest {
    fn from(r: RecommendationRequest) -> Self {
        wit_types::RecommendationRequest {
            surface: r.surface.into(),
            seed: r.seed.map(Into::into),
            limit: r.limit,
            exclude: r.exclude.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<wit_types::RecommendationItem> for RecommendationItem {
    fn from(i: wit_types::RecommendationItem) -> Self {
        RecommendationItem {
            track: i.track.into(),
            score: i.score,
            reason: i.reason,
        }
    }
}

impl From<RecognitionRequest> for wit_types::RecognitionRequest {
    fn from(r: RecognitionRequest) -> Self {
        wit_types::RecognitionRequest {
            algorithm: r.algorithm,
            fingerprint: r.fingerprint,
            duration_ms: r.duration_ms,
        }
    }
}

impl From<wit_types::RecognitionResult> for RecognitionResult {
    fn from(r: wit_types::RecognitionResult) -> Self {
        RecognitionResult {
            track: r.track.into(),
            confidence: r.confidence,
        }
    }
}

impl From<wit_types::ProviderDescriptor> for ProviderDescriptor {
    fn from(d: wit_types::ProviderDescriptor) -> Self {
        ProviderDescriptor {
            id: d.id,
            display_name: d.display_name,
            capabilities: d.capabilities.into_iter().map(Into::into).collect(),
            auth_methods: d.auth_methods.into_iter().map(Into::into).collect(),
            quality_profiles: Vec::new(),
            liked_tracks_readable: false,
        }
    }
}

impl From<wit_types::PluginManifest> for PluginManifest {
    fn from(m: wit_types::PluginManifest) -> Self {
        PluginManifest {
            id: m.id,
            name: m.name,
            version: m.version,
            abi_version: m.abi_version,
            description: m.description,
            homepage: m.homepage,
            providers: m.providers.into_iter().map(Into::into).collect(),
            network_domains: m.network_domains,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::{Arc, RwLock},
    };

    use super::*;
    use crate::plugin::{
        component::{policy::PluginEnginePolicy, registry::PluginComponentRegistry},
        host::{
            catalog::PluginHostState,
            http::PluginHttpExecutor,
            permissions::PluginPermissionState,
            runtime::{PluginHostServices, PluginRuntimeLimits},
            secrets::MemorySecretStore,
        },
    };

    /// Uses real guest binaries but no network, user credentials, or app state.
    #[test]
    #[ignore = "local performance test; needs built NetEase and QQ Music WASM fixtures"]
    fn benchmark_plugin_instantiation() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            struct TempRoot(PathBuf);
            impl Drop for TempRoot {
                fn drop(&mut self) {
                    let _ = fs::remove_dir_all(&self.0);
                }
            }
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let temp = TempRoot(std::env::temp_dir().join(format!(
                "yinqidao-plugin-perf-{}-{nonce}",
                std::process::id(),
            )));
            let root = temp.0.as_path();
            for name in ["netease", "qqmusic"] {
                let dir = root.join("plugins").join(format!("io.yinqidao.{name}"));
                fs::create_dir_all(&dir).unwrap();
                for file in ["plugin.toml", "provider.wasm"] {
                    fs::copy(
                        PathBuf::from("plugins").join(name).join(file),
                        dir.join(file),
                    )
                    .unwrap();
                }
            }
            let host = Arc::new(RwLock::new(PluginHostState::load(root)));
            let catalog = host.read().unwrap().catalog().clone();
            let permissions = Arc::new(RwLock::new(PluginPermissionState::load(root, &catalog)));
            let services = Arc::new(PluginHostServices::new(
                catalog,
                permissions,
                PluginHttpExecutor::default(),
                Arc::new(MemorySecretStore::default()),
                Arc::new(crate::plugin::host::cache::PluginDataCache::new(
                    root.join("cache"),
                )),
                PluginRuntimeLimits::default(),
            ));
            let runtime = Arc::new(
                PluginWasmtimeRuntime::new(services, PluginEnginePolicy::default()).unwrap(),
            );
            let registry = Arc::new(PluginComponentRegistry::new(root, Default::default()));
            let adapter =
                WasmtimeComponentAdapter::new(runtime.clone(), registry.clone(), host.clone(), 4);
            let linker = runtime.linker().unwrap();
            for name in ["netease", "qqmusic"] {
                let id = format!("io.yinqidao.{name}");
                let plugin = host.read().unwrap().catalog().plugin(&id).unwrap().clone();
                let cold = std::time::Instant::now();
                assert_eq!(adapter.manifest(&id).await.unwrap().id, id);
                let cold_ms = cold.elapsed().as_secs_f64() * 1000.0;
                let snapshot = registry.snapshot(&plugin).unwrap();
                let component =
                    wasmtime::component::Component::from_binary(runtime.engine(), &snapshot.bytes)
                        .unwrap();
                let prepared =
                    bindings::MusicPluginPre::new(linker.instantiate_pre(&component).unwrap())
                        .unwrap();
                let mut samples = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
                for i in 0..64 {
                    // Rotate order so warmup, scheduling, and temporal effects do not favour one path.
                    for mode in [i % 4, (i + 1) % 4, (i + 2) % 4, (i + 3) % 4] {
                        let started = std::time::Instant::now();
                        match mode {
                            0 | 1 => {
                                let mut store = runtime.store(&id).unwrap();
                                let instance = if mode == 0 {
                                    bindings::MusicPlugin::instantiate_async(
                                        &mut store, &component, &linker,
                                    )
                                    .await
                                    .unwrap()
                                } else {
                                    prepared.instantiate_async(&mut store).await.unwrap()
                                };
                                assert_eq!(
                                    instance
                                        .yinqidao_music_plugin_provider()
                                        .call_manifest(&mut store)
                                        .await
                                        .unwrap()
                                        .id,
                                    id
                                );
                            }
                            2 => assert_eq!(adapter.manifest(&id).await.unwrap().id, id),
                            3 => {
                                // Former adapter: same source revalidation and blocking dispatch,
                                // but imports/exports are linked on every call.
                                let plugin = plugin.clone();
                                let registry = registry.clone();
                                let component = component.clone();
                                let component = tokio::task::spawn_blocking(move || {
                                    registry.snapshot(&plugin).unwrap();
                                    component
                                })
                                .await
                                .unwrap();
                                let mut store = runtime.store(&id).unwrap();
                                let instance = bindings::MusicPlugin::instantiate_async(
                                    &mut store, &component, &linker,
                                )
                                .await
                                .unwrap();
                                assert_eq!(
                                    instance
                                        .yinqidao_music_plugin_provider()
                                        .call_manifest(&mut store)
                                        .await
                                        .unwrap()
                                        .id,
                                    id
                                );
                            }
                            _ => unreachable!(),
                        }
                        if i >= 4 {
                            samples[mode].push(started.elapsed().as_secs_f64() * 1_000_000.0);
                        }
                    }
                }
                println!("{name}: cold_ms={cold_ms:.2}");
                for (label, times) in ["unprepared", "prepared", "adapter", "former_adapter_model"]
                    .into_iter()
                    .zip(&mut samples)
                {
                    times.sort_by(f64::total_cmp);
                    println!(
                        "  {label} n={} p50_us={:.1} p95_us={:.1}",
                        times.len(),
                        times[(times.len() - 1) / 2],
                        times[(times.len() * 95).div_ceil(100) - 1]
                    );
                }
                adapter.refresh_plugin(&id).unwrap();
                assert_eq!(adapter.manifest(&id).await.unwrap().id, id);
            }
        });
    }

    #[test]
    fn wasmtime_adapter_instantiates_netease_fixture() {
        let rebuilt = std::env::var_os("YINQIDAO_TEST_I18N_GUEST");
        let rebuilt_fixture = rebuilt.is_some();
        let wasm_file = rebuilt.map_or_else(
            || PathBuf::from("plugins/netease/provider.wasm"),
            PathBuf::from,
        );
        if !wasm_file.is_file() {
            assert!(
                !rebuilt_fixture,
                "explicit fixture does not exist: {wasm_file:?}"
            );
            return;
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!("yinqidao-adapter-test-{nonce}"));
            let plugin_dir = root.join("plugins").join("io.yinqidao.netease");
            fs::create_dir_all(&plugin_dir).expect("create test plugin dir");

            let toml_file = PathBuf::from("plugins/netease/plugin.toml");
            fs::copy(&toml_file, plugin_dir.join("plugin.toml")).expect("copy toml");
            fs::copy(&wasm_file, plugin_dir.join("provider.wasm")).expect("copy wasm");

            let host_state = Arc::new(RwLock::new(PluginHostState::load(&root)));
            let catalog = host_state.read().unwrap().catalog().clone();
            let permissions = Arc::new(RwLock::new(PluginPermissionState::load(&root, &catalog)));
            let services = Arc::new(PluginHostServices::new(
                catalog,
                permissions,
                PluginHttpExecutor::default(),
                Arc::new(MemorySecretStore::default()),
                Arc::new(crate::plugin::host::cache::PluginDataCache::new(
                    root.join("cache").join("plugins"),
                )),
                PluginRuntimeLimits::default(),
            ));
            let policy = PluginEnginePolicy::default();
            let wasmtime_runtime =
                super::super::wasmtime::PluginWasmtimeRuntime::new(services, policy).unwrap();
            let wasmtime_runtime = Arc::new(wasmtime_runtime);

            let components = Arc::new(PluginComponentRegistry::new(
                &root.join("cache"),
                Default::default(),
            ));
            let adapter =
                WasmtimeComponentAdapter::new(wasmtime_runtime, components, host_state, 4);

            // 1. Test manifest call
            let manifest = adapter
                .manifest("io.yinqidao.netease")
                .await
                .expect("manifest call");
            assert_eq!(manifest.id, "io.yinqidao.netease");
            assert_eq!(manifest.name, "网易云音乐");

            // 2. Test auth_begin call
            let challenge = adapter
                .auth_begin("io.yinqidao.netease", "netease", AuthMethod::CookieImport)
                .await
                .expect("auth_begin call");
            assert_eq!(challenge.challenge_id, "cookie-import-v1");
            assert_eq!(challenge.kind, AuthChallengeKind::Form);

            if rebuilt_fixture {
                // Keep a single Store and instance alive across both selections.
                let (mut store, instance) =
                    adapter.instantiate("io.yinqidao.netease").await.unwrap();
                let provider = instance.yinqidao_music_plugin_provider();
                for (language, label) in [
                    (crate::i18n::Language::English, "NetEase Music web cookie"),
                    (crate::i18n::Language::Chinese, "网易云音乐 Web Cookie"),
                ] {
                    crate::i18n::apply(language).unwrap();
                    let challenge = provider
                        .call_auth_begin(&mut store, "netease", wit_types::AuthMethod::CookieImport)
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(challenge.fields[0].key, "cookie");
                    assert_eq!(challenge.fields[0].value, label);
                }
            }

            let _ = fs::remove_dir_all(root);
        });
    }
}
