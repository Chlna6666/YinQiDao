use std::{
    fmt::Write as _,
    sync::{Arc, OnceLock, RwLock},
    time::Duration,
};

use anyhow::{Result, anyhow, bail};

use crate::lyrics::LyricsDocument;

use super::{
    abi::{
        AccountState, ArtworkDescriptor, AuthChallenge, AuthMethod, AuthPollResult, KeyValue,
        LyricLine as PluginLyricLine, PluginAccount, PluginAccountPreference, PluginCapability,
        PluginLyricDocument, PluginRoute, ProviderAccount, RemoteTrack, RoutingPolicy, ServiceKind,
        SourceTrackRef, StreamDescriptor, StreamRequest, TrackEngagement, TrackQuery,
    },
    client::{PluginClientRegistry, PluginProviderClient},
    host::{
        catalog::PluginHostState,
        http::PluginHttpRequest,
        runtime::{PluginCallKey, PluginHostServices},
        secrets,
        sessions::{PluginAccountKey, PluginSessionCoordinator, bump_session_generation},
    },
    routing::gate::{GatedRoutePlan, plan_routes},
};

const STREAM_ROUTE_HEDGE_DELAY: Duration = Duration::from_millis(120);
const MAX_STREAM_ROUTE_RACES: usize = 3;
const STARTUP_RESTORE_CONCURRENCY: usize = 2;
const STARTUP_RESTORE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct StartupAccountRestore {
    pub preferred: bool,
    pub validated: bool,
}
const MAX_PLUGIN_LYRIC_LINES: usize = 10_000;
const MAX_PLUGIN_LYRIC_WORDS_PER_LINE: usize = 4_096;
const MAX_PLUGIN_LYRIC_INPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_PLUGIN_LYRIC_TTML_BYTES: usize = 8 * 1024 * 1024;
const MAX_PLUGIN_LYRIC_SOURCE_BYTES: usize = 1_024;
const MAX_PLUGIN_ACCOUNTS_PER_PROVIDER: usize = 64;
const MAX_PLUGIN_ACCOUNT_TEXT_BYTES: usize = 8 * 1024;
const MAX_AUTH_CHALLENGE_ID_BYTES: usize = 1_024;
const MAX_AUTH_CHALLENGE_PAYLOAD_BYTES: usize = 128 * 1024;
const MAX_AUTH_CHALLENGE_FIELDS: usize = 64;
const MAX_AUTH_DENIED_REASON_BYTES: usize = 8 * 1024;
const MAX_PLUGIN_TRACK_ARTISTS: usize = 128;
const MAX_PLUGIN_TRACK_TEXT_BYTES: usize = 32 * 1024;
const MAX_PLUGIN_SOURCE_PROVIDER_BYTES: usize = 128;
const MAX_PLUGIN_SOURCE_ID_BYTES: usize = 4 * 1024;
const MAX_PLUGIN_COVER_URL_BYTES: usize = 16 * 1024;
const MAX_PLUGIN_DESCRIPTOR_HEADER_COUNT: usize = 96;
const MAX_PLUGIN_DESCRIPTOR_HEADER_BYTES: usize = 64 * 1024;
const MAX_PLUGIN_STREAM_QUALITY_BYTES: usize = 256;
const MAX_PLUGIN_STREAM_CODEC_BYTES: usize = 128;
const MAX_PLUGIN_STREAM_BITRATE: u32 = 512_000_000;
const MAX_PLUGIN_STREAM_SAMPLE_RATE: u32 = 50_000_000;
const MAX_PLUGIN_STREAM_CHANNELS: u16 = 64;
const MAX_PLUGIN_TRACK_DURATION_MS: u64 = 24 * 60 * 60 * 1_000;

static PLUGIN_FRONTEND: OnceLock<Arc<PluginServiceFrontend>> = OnceLock::new();

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginCallFailure {
    pub route: PluginRoute,
    pub error: String,
}

#[derive(Clone, Debug)]
pub struct PluginSingleResult<T> {
    pub value: Option<T>,
    pub route: Option<PluginRoute>,
    pub plan: GatedRoutePlan,
    pub failures: Vec<PluginCallFailure>,
    /// False means no Wasmtime/provider adapter is installed yet. Callers should use normal
    /// built-in/local fallback rather than treating that as a provider failure.
    pub client_ready: bool,
}

impl<T> PluginSingleResult<T> {
    fn unavailable(plan: GatedRoutePlan) -> Self {
        Self {
            value: None,
            route: None,
            plan,
            failures: Vec::new(),
            client_ready: false,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginLogoutResult {
    pub local_state_changed: bool,
    pub remote_acknowledged: bool,
    pub remote_error: Option<String>,
}

/// Unified authenticated-plugin execution frontend.
///
/// This is the only layer ordinary online features should call. It freezes the security/routing
/// order as: current-process session gate -> runtime health gate -> provider client snapshot ->
/// Host call permit/deadline -> operation. Wasmtime adapters therefore cannot become the authority
/// for account eligibility, concurrency, timeout, rate-limit or circuit policy.
pub struct PluginServiceFrontend {
    host: Arc<RwLock<PluginHostState>>,
    sessions: Arc<RwLock<PluginSessionCoordinator>>,
    runtime: Arc<PluginHostServices>,
    clients: Arc<PluginClientRegistry>,
}

impl std::fmt::Debug for PluginServiceFrontend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PluginServiceFrontend")
            .field("client_ready", &self.clients.is_ready().unwrap_or(false))
            .finish_non_exhaustive()
    }
}

impl PluginServiceFrontend {
    pub fn new(
        host: Arc<RwLock<PluginHostState>>,
        sessions: Arc<RwLock<PluginSessionCoordinator>>,
        runtime: Arc<PluginHostServices>,
        clients: Arc<PluginClientRegistry>,
    ) -> Self {
        Self {
            host,
            sessions,
            runtime,
            clients,
        }
    }

    /// Build a route plan while respecting the global lock order: sessions -> host.
    ///
    /// Session mutation paths hold the session write lock before touching Host account state, so
    /// taking these read locks in the opposite order would create an ABBA deadlock opportunity.
    pub fn plan(&self, service: ServiceKind, policy: &RoutingPolicy) -> Result<GatedRoutePlan> {
        let sessions = self
            .sessions
            .read()
            .map_err(|error| anyhow!("插件会话状态锁已损坏: {error}"))?;
        let host = self
            .host
            .read()
            .map_err(|error| anyhow!("插件宿主状态锁已损坏: {error}"))?;
        Ok(plan_routes(
            host.router(),
            &sessions,
            self.runtime.as_ref(),
            service,
            policy,
        ))
    }

    /// Begin one Host-approved authentication flow. The requested auth method must be declared by
    /// the installed provider manifest; a guest cannot silently expose a new login surface.
    pub async fn auth_begin(
        &self,
        plugin_id: &str,
        provider_id: &str,
        method: AuthMethod,
    ) -> Result<AuthChallenge> {
        self.validate_auth_method(plugin_id, provider_id, method)?;
        let client = self.require_client()?;
        let key = PluginCallKey::provider(plugin_id, provider_id);
        let challenge = self
            .runtime
            .execute_guest_call(key, client.auth_begin(plugin_id, provider_id, method))
            .await?;
        validate_auth_challenge(&challenge)?;
        Ok(challenge)
    }

    /// Poll one authentication challenge and register a successful account through Host state.
    pub async fn auth_poll(
        &self,
        plugin_id: &str,
        provider_id: &str,
        challenge_id: &str,
    ) -> Result<AuthPollResult> {
        self.validate_auth_provider(plugin_id, provider_id)?;
        validate_challenge_id(challenge_id)?;
        let client = self.require_client()?;
        let key = PluginCallKey::provider(plugin_id, provider_id);
        let result = self
            .runtime
            .execute_guest_call(key, client.auth_poll(plugin_id, provider_id, challenge_id))
            .await?;
        validate_auth_poll_result(&result, provider_id)?;
        if let AuthPollResult::Authenticated(account) = &result {
            self.accept_authenticated_account(plugin_id, provider_id, account.clone())?;
        }
        Ok(result)
    }

    pub async fn auth_cancel(
        &self,
        plugin_id: &str,
        provider_id: &str,
        challenge_id: &str,
    ) -> Result<bool> {
        self.validate_auth_provider(plugin_id, provider_id)?;
        validate_challenge_id(challenge_id)?;
        let client = self.require_client()?;
        self.runtime
            .execute_guest_call(
                PluginCallKey::provider(plugin_id, provider_id),
                client.auth_cancel(plugin_id, provider_id, challenge_id),
            )
            .await
    }

    /// Query provider-owned sessions and validate a previously quarantined account.
    pub async fn restore_pending_account(&self, key: &PluginAccountKey) -> Result<bool> {
        if super::host::package_manager::global().is_some_and(|m| !m.is_enabled(&key.plugin_id)) {
            return Ok(false);
        }
        self.validate_auth_provider(&key.plugin_id, &key.provider_id)?;
        let client = self.require_client()?;
        // The persisted account index only proves that metadata exists. Ask the
        // provider to validate the actual cookie/session before re-enabling
        // routing; otherwise a stale NetEase cookie is restored as
        // Authenticated and later surfaces as a copyright/VIP failure.
        let valid = client
            .validate_account(&key.plugin_id, &key.provider_id, &key.account_id)
            .await?;
        if super::host::package_manager::global().is_some_and(|m| !m.is_enabled(&key.plugin_id)) {
            return Ok(false);
        }

        if valid {
            let missing_recommendations = key.plugin_id == "io.yinqidao.netease"
                && self.host.read().ok().is_some_and(|host| {
                    host.router().accounts().iter().any(|account| {
                        PluginAccountKey::from(account) == *key
                            && !account.capabilities.contains(&PluginCapability::Recommendations)
                    })
                });
            let capabilities = if missing_recommendations {
                self.reported_netease_capabilities(key).await
            } else {
                None
            };
            if super::host::package_manager::global().is_some_and(|m| !m.is_enabled(&key.plugin_id)) {
                return Ok(false);
            }
            let mut sessions = self.sessions.write()
                .map_err(|_| anyhow!("插件会话状态锁已损坏"))?;
            if let Some(capabilities) = capabilities {
                return sessions.restore_with_reported_capabilities(&self.host, key, capabilities);
            }
            sessions.mark_validated(&self.host, key)?;
            return Ok(true);
        }

        self.sessions
            .write()
            .map_err(|error| anyhow!("插件会话状态锁已损坏: {error}"))?
            .mark_validation_failed(&self.host, key)?;
        Ok(false)
    }

    /// Older NetEase login results omitted extended capabilities even though the
    /// same guest reports them from its local account list. Reconcile only that
    /// exact account; the host still validates metadata against its manifest.
    pub(crate) async fn reported_netease_capabilities(
        &self,
        key: &PluginAccountKey,
    ) -> Option<Vec<PluginCapability>> {
        if key.plugin_id != "io.yinqidao.netease" || key.provider_id != "netease" {
            return None;
        }
        let client = self.require_client().ok()?;
        let accounts = tokio::time::timeout(Duration::from_millis(700), self.runtime.execute_guest_call(
            PluginCallKey::provider(&key.plugin_id, &key.provider_id),
            client.accounts(&key.plugin_id, &key.provider_id),
        )).await.ok()?.ok()?;
        validate_provider_accounts(&accounts, &key.provider_id).ok()?;
        let mut matches = accounts.into_iter().filter(|account| account.account_id == key.account_id);
        let account = matches.next()?;
        if matches.next().is_some() || !account.capabilities.contains(&PluginCapability::Recommendations) {
            return None;
        }
        Some(account.capabilities)
    }

    /// Run distinct plugins independently but keep each plugin's account restores
    /// ordered. Publish outcomes before joining the slower providers.
    pub(crate) async fn restore_startup_accounts(
        self: &Arc<Self>,
        preferred: Option<PluginAccountKey>,
        outcomes: tokio::sync::mpsc::Sender<StartupAccountRestore>,
    ) {
        let pending = {
            let Ok(sessions) = self.sessions.read() else { return };
            sessions.pending_accounts().cloned().collect::<Vec<_>>()
        };
        let mut groups = std::collections::BTreeMap::<_, Vec<_>>::new();
        for key in pending {
            groups.entry(key.plugin_id.clone()).or_default().push(key);
        }
        let mut groups = groups.into_values().collect::<Vec<_>>();
        let has_preference = preferred.is_some();
        let preferred = preferred.filter(|key| groups.iter().any(|group| group.contains(key)));
        if has_preference && preferred.is_none() {
            // A route can already be authenticated (or removed) before the
            // startup task snapshots pending accounts. Do not wait for it.
            if outcomes.send(StartupAccountRestore { preferred: true, validated: false })
                .await.is_err()
            {
                return;
            }
        }
        if let Some(key) = &preferred
            && let Some(index) = groups.iter().position(|group| group.contains(key))
        {
            groups.swap(0, index);
        }
        for group in &mut groups {
            group.sort_by(|left, right| {
                (Some(right) == preferred.as_ref())
                    .cmp(&(Some(left) == preferred.as_ref()))
                    .then_with(|| left.provider_id.cmp(&right.provider_id))
                    .then_with(|| left.account_id.cmp(&right.account_id))
            });
        }

        let mut groups = groups.into_iter();
        let mut running = tokio::task::JoinSet::new();
        loop {
            while running.len() < STARTUP_RESTORE_CONCURRENCY {
                let Some(group) = groups.next() else { break };
                let frontend = self.clone();
                let preferred = preferred.clone();
                let outcomes = outcomes.clone();
                running.spawn(async move {
                    for key in group {
                        if outcomes.is_closed() {
                            break;
                        }
                        let started = std::time::Instant::now();
                        let result = tokio::time::timeout(
                            STARTUP_RESTORE_TIMEOUT,
                            frontend.restore_pending_account(&key),
                        )
                        .await;
                        let validated = matches!(&result, Ok(Ok(true)));
                        tracing::debug!(
                            target: "yinqidao_plugin_perf",
                            plugin_id = %key.plugin_id,
                            preferred = Some(&key) == preferred.as_ref(),
                            validated,
                            transport_error = matches!(&result, Err(_) | Ok(Err(_))),
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            "startup account validation finished"
                        );
                        if outcomes.send(StartupAccountRestore {
                            preferred: Some(&key) == preferred.as_ref(),
                            validated,
                        }).await.is_err() {
                            break;
                        }
                    }
                });
            }
            match running.join_next().await {
                Some(Err(_)) => tracing::warn!("插件启动会话恢复任务异常结束"),
                Some(Ok(())) => {}
                None => break,
            }
        }
    }

    /// Attempt to restore sessions for a specific plugin after it is enabled.
    /// This queries the plugin's persisted credentials and revives any matching accounts to Authenticated.
    pub async fn restore_plugin_accounts(&self, plugin_id: &str) -> Result<usize> {
        if super::host::package_manager::global().is_some_and(|m| !m.is_enabled(plugin_id)) {
            return Ok(0);
        }

        let providers: Vec<String> = {
            let catalog_view = self.runtime.catalog();
            let plugin = catalog_view
                .plugins()
                .iter()
                .find(|p| p.manifest.id == plugin_id);
            let Some(plugin) = plugin else {
                return Ok(0);
            };
            plugin
                .manifest
                .providers
                .iter()
                .filter(|p| p.capabilities.contains(&PluginCapability::Authentication))
                .map(|p| p.id.clone())
                .collect()
        };

        if providers.is_empty() {
            return Ok(0);
        }

        let client = self.require_client()?;
        let mut restored_count = 0;

        for provider_id in providers {
            let call_key = PluginCallKey::provider(plugin_id, &provider_id);
            let accounts_result = self
                .runtime
                .execute_guest_call(call_key, client.accounts(plugin_id, &provider_id))
                .await;

            let accounts = match accounts_result {
                Ok(accounts) => accounts,
                Err(error) => {
                    tracing::warn!(%error, plugin_id, provider_id = %provider_id, "查询插件已存账号以自愈恢复会话失败");
                    continue;
                }
            };

            if let Err(error) = validate_provider_accounts(&accounts, &provider_id) {
                tracing::warn!(%error, plugin_id, provider_id = %provider_id, "插件返回的已存账号校验失败");
                continue;
            }

            for account in accounts {
                // Never revive a persisted account on metadata alone. A stale
                // provider cookie must stay Expired so service routing does not
                // send playback through an unauthenticated session.
                match client
                    .validate_account(plugin_id, &provider_id, &account.account_id)
                    .await
                {
                    Ok(true) => {
                        if let Err(error) =
                            self.accept_authenticated_account(plugin_id, &provider_id, account)
                        {
                            tracing::warn!(%error, plugin_id, provider_id = %provider_id, "自愈恢复插件账号失败");
                        } else {
                            restored_count += 1;
                        }
                    }
                    Ok(false) => {
                        let key = PluginAccountKey::new(
                            plugin_id,
                            provider_id.clone(),
                            account.account_id.clone(),
                        );
                        if let Ok(mut sessions) = self.sessions.write() {
                            let _ = sessions.mark_validation_failed(&self.host, &key);
                        }
                        tracing::warn!(
                            plugin_id,
                            provider_id = %provider_id,
                            account_id = %account.account_id,
                            "插件已存账号会话校验失败，保持 Expired"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            plugin_id,
                            provider_id = %provider_id,
                            account_id = %account.account_id,
                            "插件已存账号会话校验请求失败，账号保持待验证"
                        );
                    }
                }
            }
        }

        Ok(restored_count)
    }

    /// Local logout is authoritative and happens before best-effort remote cleanup.
    pub async fn logout(&self, key: &PluginAccountKey) -> Result<PluginLogoutResult> {
        let local_state_changed = self
            .sessions
            .write()
            .map_err(|error| anyhow!("插件会话状态锁已损坏: {error}"))?
            .logout(&self.host, key)?;

        let Some(client) = self.clients.client()? else {
            return Ok(PluginLogoutResult {
                local_state_changed,
                remote_acknowledged: false,
                remote_error: Some("插件 Provider client 尚未就绪".into()),
            });
        };

        match self
            .runtime
            .execute_guest_call(
                PluginCallKey::provider(&key.plugin_id, &key.provider_id),
                client.logout(&key.plugin_id, &key.provider_id, &key.account_id),
            )
            .await
        {
            Ok(remote_acknowledged) => Ok(PluginLogoutResult {
                local_state_changed,
                remote_acknowledged,
                remote_error: None,
            }),
            Err(error) => Ok(PluginLogoutResult {
                local_state_changed,
                remote_acknowledged: false,
                remote_error: Some(format!("{error:#}")),
            }),
        }
    }

    /// Switch the active/default account for a provider.
    pub fn set_default_account(
        &self,
        plugin_id: &str,
        provider_id: &str,
        account_id: &str,
    ) -> Result<bool> {
        let changed = self
            .host
            .write()
            .map_err(|error| anyhow!("插件宿主状态锁已损坏: {error}"))?
            .set_default_account(plugin_id, provider_id, account_id)?;
        if changed {
            bump_session_generation();
        }
        Ok(changed)
    }

    /// Completely remove an account from Host state and clean its secrets.
    pub fn remove_account_by_id(
        &self,
        plugin_id: &str,
        provider_id: &str,
        account_id: &str,
    ) -> Result<bool> {
        if let Some(store) = secrets::global() {
            let _ = store.delete_account(plugin_id, provider_id, account_id);
        }
        let changed = self
            .host
            .write()
            .map_err(|error| anyhow!("插件宿主状态锁已损坏: {error}"))?
            .remove_account(plugin_id, provider_id, account_id)?;
        if changed {
            bump_session_generation();
        }
        Ok(changed)
    }

    pub async fn resolve_track(
        &self,
        query: &TrackQuery,
        policy: &RoutingPolicy,
    ) -> Result<PluginSingleResult<RemoteTrack>> {
        validate_track_query(query)?;
        let plan = self.plan(ServiceKind::Metadata, policy)?;
        let Some(client) = self.clients.client()? else {
            return Ok(PluginSingleResult::unavailable(plan));
        };

        let mut failures = Vec::new();
        for route in &plan.eligible_routes {
            let key = PluginCallKey::provider(&route.plugin_id, &route.provider_id);
            let call = client.resolve_track(
                &route.plugin_id,
                &route.provider_id,
                Some(&route.account_id),
                query,
            );
            match self.runtime.execute_guest_call(key, call).await {
                Ok(Some(track)) => match validate_remote_track(route, &track) {
                    Ok(()) => {
                        return Ok(PluginSingleResult {
                            value: Some(track),
                            route: Some(route.clone()),
                            plan,
                            failures,
                            client_ready: true,
                        });
                    }
                    Err(error) => failures.push(PluginCallFailure {
                        route: route.clone(),
                        error: format!("Metadata 返回值非法: {error:#}"),
                    }),
                },
                Ok(None) => {}
                Err(error) => failures.push(PluginCallFailure {
                    route: route.clone(),
                    error: format!("{error:#}"),
                }),
            }
        }

        Ok(PluginSingleResult {
            value: None,
            route: None,
            plan,
            failures,
            client_ready: true,
        })
    }

    pub async fn lyrics_for_route(
        &self,
        metadata_route: &PluginRoute,
        track: &SourceTrackRef,
    ) -> Result<PluginSingleResult<PluginLyricDocument>> {
        self.validate_source_route(metadata_route, track, "歌词")?;
        let plan = self.same_provider_plan(ServiceKind::Lyrics, metadata_route)?;
        let Some(client) = self.clients.client()? else {
            return Ok(PluginSingleResult::unavailable(plan));
        };

        let mut failures = Vec::new();
        for route in &plan.eligible_routes {
            let key = PluginCallKey::provider(&route.plugin_id, &route.provider_id);
            let call = client.lyrics(
                &route.plugin_id,
                &route.provider_id,
                Some(&route.account_id),
                track,
            );
            match self.runtime.execute_guest_call(key, call).await {
                Ok(Some(lyrics)) => match validate_plugin_lyrics_document(&lyrics) {
                    Ok(()) => {
                        return Ok(PluginSingleResult {
                            value: Some(lyrics),
                            route: Some(route.clone()),
                            plan,
                            failures,
                            client_ready: true,
                        });
                    }
                    Err(error) => failures.push(PluginCallFailure {
                        route: route.clone(),
                        error: format!("Lyrics 返回值非法: {error:#}"),
                    }),
                },
                Ok(None) => {}
                Err(error) => failures.push(PluginCallFailure {
                    route: route.clone(),
                    error: format!("{error:#}"),
                }),
            }
        }

        Ok(PluginSingleResult {
            value: None,
            route: None,
            plan,
            failures,
            client_ready: true,
        })
    }

    /// Fetch authenticated artwork through the Host HTTP boundary. The guest returns only a
    /// descriptor; it never owns the socket or response body.
    pub async fn artwork_for_route(
        &self,
        metadata_route: &PluginRoute,
        track: &SourceTrackRef,
    ) -> Result<PluginSingleResult<Vec<u8>>> {
        self.validate_source_route(metadata_route, track, "封面")?;
        let plan = self.same_provider_plan(ServiceKind::Artwork, metadata_route)?;
        let Some(client) = self.clients.client()? else {
            return Ok(PluginSingleResult::unavailable(plan));
        };

        let mut failures = Vec::new();
        for route in &plan.eligible_routes {
            let key = PluginCallKey::provider(&route.plugin_id, &route.provider_id);
            let descriptor = match self
                .runtime
                .execute_guest_call(
                    key,
                    client.artwork(
                        &route.plugin_id,
                        &route.provider_id,
                        Some(&route.account_id),
                        track,
                    ),
                )
                .await
            {
                Ok(Some(descriptor)) => descriptor,
                Ok(None) => continue,
                Err(error) => {
                    failures.push(PluginCallFailure {
                        route: route.clone(),
                        error: format!("{error:#}"),
                    });
                    continue;
                }
            };

            if let Err(error) = validate_artwork_descriptor(&descriptor) {
                failures.push(PluginCallFailure {
                    route: route.clone(),
                    error: format!("Artwork descriptor 非法: {error:#}"),
                });
                continue;
            }
            if descriptor
                .expires_at_ms
                .is_some_and(|expires_at_ms| expires_at_ms <= self.runtime.now_ms())
            {
                failures.push(PluginCallFailure {
                    route: route.clone(),
                    error: "插件 artwork descriptor 已过期".into(),
                });
                continue;
            }

            let response = match self
                .runtime
                .http_request(
                    &route.plugin_id,
                    &route.provider_id,
                    Some(&route.account_id),
                    PluginHttpRequest {
                        method: "GET".into(),
                        url: descriptor.url,
                        headers: descriptor.headers,
                        body: Vec::new(),
                    },
                )
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    failures.push(PluginCallFailure {
                        route: route.clone(),
                        error: format!("artwork Host HTTP 失败: {error:#}"),
                    });
                    continue;
                }
            };
            if !(200..300).contains(&response.status) {
                failures.push(PluginCallFailure {
                    route: route.clone(),
                    error: format!("artwork HTTP 状态码 {}", response.status),
                });
                continue;
            }
            if response.body.is_empty() {
                failures.push(PluginCallFailure {
                    route: route.clone(),
                    error: "artwork HTTP body 为空".into(),
                });
                continue;
            }
            return Ok(PluginSingleResult {
                value: Some(response.body),
                route: Some(route.clone()),
                plan,
                failures,
                client_ready: true,
            });
        }

        Ok(PluginSingleResult {
            value: None,
            route: None,
            plan,
            failures,
            client_ready: true,
        })
    }

    fn accept_stream_descriptor(
        &self,
        route: &PluginRoute,
        result: Result<StreamDescriptor>,
        failures: &mut Vec<PluginCallFailure>,
    ) -> Option<StreamDescriptor> {
        match result {
            Ok(descriptor) => {
                if let Err(error) = validate_stream_descriptor(&descriptor) {
                    failures.push(PluginCallFailure {
                        route: route.clone(),
                        error: format!("Stream descriptor 非法: {error:#}"),
                    });
                    return None;
                }
                if descriptor
                    .expires_at_ms
                    .is_some_and(|expires_at_ms| expires_at_ms <= self.runtime.now_ms())
                {
                    failures.push(PluginCallFailure {
                        route: route.clone(),
                        error: "插件 stream descriptor 已过期".into(),
                    });
                    return None;
                }
                Some(descriptor)
            }
            Err(error) => {
                failures.push(PluginCallFailure {
                    route: route.clone(),
                    error: format!("{error:#}"),
                });
                None
            }
        }
    }

    fn accepted_stream_race_joined(
        &self,
        joined: Option<
            std::result::Result<(PluginRoute, Result<StreamDescriptor>), tokio::task::JoinError>,
        >,
        failures: &mut Vec<PluginCallFailure>,
    ) -> Option<(PluginRoute, StreamDescriptor)> {
        match joined {
            Some(Ok((route, result))) => self
                .accept_stream_descriptor(&route, result, failures)
                .map(|descriptor| (route, descriptor)),
            Some(Err(error)) => {
                tracing::warn!(%error, "插件音频路由竞速任务异常退出");
                None
            }
            None => None,
        }
    }

    pub async fn track_engagement_for_route(
        &self,
        route: &PluginRoute,
        source: &SourceTrackRef,
    ) -> Result<TrackEngagement> {
        self.validate_source_route(route, source, "读取互动数据")?;
        let client = self.require_client()?;
        self.runtime
            .execute_guest_call(
                PluginCallKey::provider(&route.plugin_id, &route.provider_id),
                client.track_engagement(
                    &route.plugin_id,
                    &route.provider_id,
                    Some(route.account_id.as_str()),
                    source,
                ),
            )
            .await
    }

    /// Resolve a remote playback descriptor on the ordinary async control path. The descriptor is
    /// only metadata; Host playback/download code remains responsible for network I/O, buffering,
    /// decoding, seeking and realtime delivery, so the audio callback never invokes plugin code.
    pub async fn stream_for_route(
        &self,
        metadata_route: &PluginRoute,
        request: &StreamRequest,
    ) -> Result<PluginSingleResult<StreamDescriptor>> {
        self.validate_source_route(metadata_route, &request.track, "播放")?;
        validate_stream_request(request)?;
        let plan = self.same_provider_plan(ServiceKind::Streaming, metadata_route)?;
        let Some(client) = self.clients.client()? else {
            return Ok(PluginSingleResult::unavailable(plan));
        };

        let mut failures = Vec::new();
        let race_limit = stream_route_race_limit(
            plan.eligible_routes.len(),
            self.runtime.max_concurrent_calls_per_route(),
        );
        if race_limit <= 1 {
            for route in &plan.eligible_routes {
                let key = PluginCallKey::provider(&route.plugin_id, &route.provider_id);
                let call = client.stream(
                    &route.plugin_id,
                    &route.provider_id,
                    &route.account_id,
                    request,
                );
                let result = self.runtime.execute_guest_call(key, call).await;
                if let Some(descriptor) =
                    self.accept_stream_descriptor(route, result, &mut failures)
                {
                    return Ok(PluginSingleResult {
                        value: Some(descriptor),
                        route: Some(route.clone()),
                        plan,
                        failures,
                        client_ready: true,
                    });
                }
            }
            return Ok(PluginSingleResult {
                value: None,
                route: None,
                plan,
                failures,
                client_ready: true,
            });
        }

        // Hedged route race. Start the preferred route immediately, then launch
        // the next eligible route when the current wave has not produced a
        // descriptor after a short delay. The first valid descriptor wins and
        // dropping the JoinSet aborts every loser. When the runtime serializes
        // route calls, the sequential branch above remains the entire policy.
        let routes = plan.eligible_routes.clone();
        let runtime = Arc::clone(&self.runtime);
        let mut set: tokio::task::JoinSet<(PluginRoute, Result<StreamDescriptor>)> =
            tokio::task::JoinSet::new();
        let mut next_route = 0;
        while !set.is_empty() || next_route < routes.len() {
            if set.is_empty() {
                if next_route >= routes.len() {
                    break;
                }
                let route = routes[next_route].clone();
                next_route += 1;
                spawn_stream_route(
                    &mut set,
                    Arc::clone(&runtime),
                    Arc::clone(&client),
                    request.clone(),
                    route,
                );
                continue;
            }

            let can_hedge = next_route < routes.len() && set.len() < race_limit;
            let joined = if can_hedge {
                match tokio::time::timeout(STREAM_ROUTE_HEDGE_DELAY, set.join_next()).await {
                    Ok(joined) => joined,
                    Err(_) => {
                        let route = routes[next_route].clone();
                        next_route += 1;
                        spawn_stream_route(
                            &mut set,
                            Arc::clone(&runtime),
                            Arc::clone(&client),
                            request.clone(),
                            route,
                        );
                        continue;
                    }
                }
            } else {
                set.join_next().await
            };

            if let Some((route, descriptor)) =
                self.accepted_stream_race_joined(joined, &mut failures)
            {
                return Ok(PluginSingleResult {
                    value: Some(descriptor),
                    route: Some(route),
                    plan: plan.clone(),
                    failures,
                    client_ready: true,
                });
            }
        }

        Ok(PluginSingleResult {
            value: None,
            route: None,
            plan,
            failures,
            client_ready: true,
        })
    }

    fn same_provider_plan(
        &self,
        service: ServiceKind,
        metadata_route: &PluginRoute,
    ) -> Result<GatedRoutePlan> {
        let policy = RoutingPolicy {
            preferred_account: Some(PluginAccountPreference {
                plugin_id: metadata_route.plugin_id.clone(),
                provider_id: metadata_route.provider_id.clone(),
                account_id: metadata_route.account_id.clone(),
            }),
            ..RoutingPolicy::default()
        };
        let mut plan = self.plan(service, &policy)?;
        plan.eligible_routes.retain(|route| {
            route.plugin_id == metadata_route.plugin_id
                && route.provider_id == metadata_route.provider_id
        });
        plan.plan.plugin_routes = plan.eligible_routes.first().cloned().into_iter().collect();
        Ok(plan)
    }

    fn validate_source_route(
        &self,
        metadata_route: &PluginRoute,
        track: &SourceTrackRef,
        operation: &str,
    ) -> Result<()> {
        validate_source_track_ref(track)?;
        if track.provider_id != metadata_route.provider_id {
            bail!(
                "{operation} source provider 与 metadata route 不一致: source={}, route={}",
                track.provider_id,
                metadata_route.provider_id
            );
        }
        Ok(())
    }

    fn require_client(&self) -> Result<Arc<dyn PluginProviderClient>> {
        self.clients
            .client()?
            .ok_or_else(|| anyhow!("插件 Provider client 尚未就绪"))
    }

    fn validate_auth_provider(&self, plugin_id: &str, provider_id: &str) -> Result<()> {
        let provider = self
            .runtime
            .catalog()
            .provider(plugin_id, provider_id)
            .ok_or_else(|| anyhow!("未安装插件 Provider: {plugin_id}/{provider_id}"))?;
        if !provider
            .capabilities
            .contains(&PluginCapability::Authentication)
        {
            bail!("插件 Provider 未声明 authentication capability");
        }
        Ok(())
    }

    fn validate_auth_method(
        &self,
        plugin_id: &str,
        provider_id: &str,
        method: AuthMethod,
    ) -> Result<()> {
        self.validate_auth_provider(plugin_id, provider_id)?;
        let provider = self
            .runtime
            .catalog()
            .provider(plugin_id, provider_id)
            .ok_or_else(|| anyhow!("未安装插件 Provider: {plugin_id}/{provider_id}"))?;
        if !provider.auth_methods.contains(&method) {
            bail!("插件 Provider 未声明登录方式 {method:?}");
        }
        Ok(())
    }

    fn accept_authenticated_account(
        &self,
        plugin_id: &str,
        provider_id: &str,
        account: ProviderAccount,
    ) -> Result<()> {
        validate_provider_account(&account, provider_id)?;
        let mut sessions = self
            .sessions
            .write()
            .map_err(|error| anyhow!("插件会话状态锁已损坏: {error}"))?;

        let (priority, is_default) = {
            let host = self
                .host
                .read()
                .map_err(|error| anyhow!("插件宿主状态锁已损坏: {error}"))?;
            let provider_accounts = host.router().accounts().iter().filter(|existing| {
                existing.plugin_id == plugin_id && existing.provider_id == provider_id
            });
            let mut existing_priority = None;
            let mut existing_default = false;
            let mut provider_has_default = false;
            for existing in provider_accounts {
                provider_has_default |= existing.is_default;
                if existing.account_id == account.account_id {
                    existing_priority = Some(existing.priority);
                    existing_default = existing.is_default;
                }
            }
            (
                existing_priority.unwrap_or(0),
                if existing_priority.is_some() {
                    existing_default
                } else {
                    !provider_has_default
                },
            )
        };

        sessions.register_authenticated_account(
            &self.host,
            PluginAccount {
                plugin_id: plugin_id.to_owned(),
                provider_id: provider_id.to_owned(),
                account_id: account.account_id,
                display_name: account.display_name,
                avatar_url: account.avatar_url,
                state: AccountState::Authenticated,
                capabilities: account.capabilities,
                priority,
                is_default,
            },
        )
    }
}

fn validate_challenge_id(challenge_id: &str) -> Result<()> {
    if challenge_id.trim().is_empty()
        || challenge_id.len() > MAX_AUTH_CHALLENGE_ID_BYTES
        || challenge_id.contains('\0')
    {
        bail!("插件 auth challenge id 非法");
    }
    Ok(())
}

fn validate_auth_poll_result(result: &AuthPollResult, provider_id: &str) -> Result<()> {
    match result {
        AuthPollResult::Authenticated(account) => validate_provider_account(account, provider_id),
        AuthPollResult::Denied(reason) => {
            if reason.len() > MAX_AUTH_DENIED_REASON_BYTES || reason.contains('\0') {
                bail!("插件认证拒绝原因超过 Host 文本限制或包含 NUL");
            }
            Ok(())
        }
        AuthPollResult::Pending | AuthPollResult::Expired => Ok(()),
    }
}

fn validate_auth_challenge(challenge: &AuthChallenge) -> Result<()> {
    validate_challenge_id(&challenge.challenge_id)?;
    if challenge.fields.len() > MAX_AUTH_CHALLENGE_FIELDS {
        bail!("插件 auth challenge fields 数量超过限制");
    }
    for value in [
        challenge.verification_uri.as_deref(),
        challenge.user_code.as_deref(),
        challenge.qr_payload.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if value.contains('\0') {
            bail!("插件 auth challenge 文本包含 NUL");
        }
    }
    let mut payload_bytes = challenge
        .verification_uri
        .as_ref()
        .map_or(0usize, String::len)
        .saturating_add(challenge.user_code.as_ref().map_or(0, String::len))
        .saturating_add(challenge.qr_payload.as_ref().map_or(0, String::len));
    for field in &challenge.fields {
        if field.key.contains('\0') || field.value.contains('\0') {
            bail!("插件 auth challenge field 包含 NUL");
        }
        payload_bytes = payload_bytes
            .saturating_add(field.key.len())
            .saturating_add(field.value.len());
    }
    if payload_bytes > MAX_AUTH_CHALLENGE_PAYLOAD_BYTES {
        bail!("插件 auth challenge payload 超过大小限制");
    }
    Ok(())
}

fn validate_provider_accounts(accounts: &[ProviderAccount], provider_id: &str) -> Result<()> {
    if accounts.len() > MAX_PLUGIN_ACCOUNTS_PER_PROVIDER {
        bail!(
            "插件 Provider 返回账号数超过 {} 限制",
            MAX_PLUGIN_ACCOUNTS_PER_PROVIDER
        );
    }
    for account in accounts {
        validate_provider_account(account, provider_id)?;
    }
    Ok(())
}

fn validate_provider_account(account: &ProviderAccount, provider_id: &str) -> Result<()> {
    if account.provider_id != provider_id {
        bail!(
            "插件账号 provider 不匹配: expected={provider_id}, actual={}",
            account.provider_id
        );
    }
    if account.account_id.trim().is_empty()
        || account.account_id.len() > 512
        || account.account_id.contains('\0')
    {
        bail!("插件 account id 非法");
    }
    let text_bytes = account
        .display_name
        .len()
        .saturating_add(account.avatar_url.as_ref().map_or(0, String::len));
    if text_bytes > MAX_PLUGIN_ACCOUNT_TEXT_BYTES
        || account.display_name.contains('\0')
        || account
            .avatar_url
            .as_ref()
            .is_some_and(|value| value.contains('\0'))
    {
        bail!("插件账号展示信息超过大小限制或包含 NUL");
    }
    Ok(())
}

fn validate_track_query(query: &TrackQuery) -> Result<()> {
    if query.artists.len() > MAX_PLUGIN_TRACK_ARTISTS {
        bail!("Metadata track query artists 数量超过限制");
    }
    if query
        .duration_ms
        .is_some_and(|duration_ms| duration_ms == 0 || duration_ms > MAX_PLUGIN_TRACK_DURATION_MS)
    {
        bail!("Metadata track query duration_ms 超出允许范围");
    }
    let mut bytes = query
        .title
        .len()
        .saturating_add(query.album.len())
        .saturating_add(query.isrc.as_ref().map_or(0, String::len))
        .saturating_add(
            query
                .musicbrainz_recording_id
                .as_ref()
                .map_or(0, String::len),
        )
        .saturating_add(query.fingerprint_id.as_ref().map_or(0, String::len));
    for artist in &query.artists {
        if artist.contains('\0') {
            bail!("Metadata track query artist 包含 NUL");
        }
        bytes = bytes.saturating_add(artist.len());
    }
    if query.title.contains('\0')
        || query.album.contains('\0')
        || query
            .isrc
            .as_ref()
            .is_some_and(|value| value.contains('\0'))
        || query
            .musicbrainz_recording_id
            .as_ref()
            .is_some_and(|value| value.contains('\0'))
        || query
            .fingerprint_id
            .as_ref()
            .is_some_and(|value| value.contains('\0'))
    {
        bail!("Metadata track query 文本包含 NUL");
    }
    if bytes > MAX_PLUGIN_TRACK_TEXT_BYTES {
        bail!(
            "Metadata track query 文本超过 {} bytes",
            MAX_PLUGIN_TRACK_TEXT_BYTES
        );
    }
    Ok(())
}

fn validate_source_track_ref(track: &SourceTrackRef) -> Result<()> {
    if track.provider_id.trim().is_empty()
        || track.provider_id.len() > MAX_PLUGIN_SOURCE_PROVIDER_BYTES
        || track.provider_id.contains('\0')
    {
        bail!("source track provider id 非法");
    }
    if track.source_id.trim().is_empty()
        || track.source_id.len() > MAX_PLUGIN_SOURCE_ID_BYTES
        || track.source_id.contains('\0')
    {
        bail!("source track source id 非法");
    }
    Ok(())
}

fn validate_remote_track(route: &PluginRoute, track: &RemoteTrack) -> Result<()> {
    validate_source_track_ref(&track.source)?;
    if track.source.provider_id != route.provider_id {
        bail!(
            "Metadata track provider 不匹配: expected={}, actual={}",
            route.provider_id,
            track.source.provider_id
        );
    }
    if track.title.trim().is_empty() || track.title.contains('\0') {
        bail!("Metadata track title 非法");
    }
    if track.artists.len() > MAX_PLUGIN_TRACK_ARTISTS {
        bail!("Metadata track artists 数量超过限制");
    }
    if track
        .duration_ms
        .is_some_and(|duration_ms| duration_ms == 0 || duration_ms > MAX_PLUGIN_TRACK_DURATION_MS)
    {
        bail!("Metadata track duration_ms 超出允许范围");
    }
    if track
        .cover_url
        .as_ref()
        .is_some_and(|value| value.len() > MAX_PLUGIN_COVER_URL_BYTES || value.contains('\0'))
    {
        bail!("Metadata track cover URL 非法或超过大小限制");
    }

    let mut bytes = track
        .source
        .provider_id
        .len()
        .saturating_add(track.source.source_id.len())
        .saturating_add(track.title.len())
        .saturating_add(track.album.len())
        .saturating_add(track.isrc.as_ref().map_or(0, String::len))
        .saturating_add(track.cover_url.as_ref().map_or(0, String::len));
    for artist in &track.artists {
        if artist.contains('\0') {
            bail!("Metadata track artist 包含 NUL");
        }
        bytes = bytes.saturating_add(artist.len());
    }
    if track.album.contains('\0')
        || track
            .isrc
            .as_ref()
            .is_some_and(|value| value.contains('\0'))
    {
        bail!("Metadata track 文本包含 NUL");
    }
    if bytes > MAX_PLUGIN_TRACK_TEXT_BYTES {
        bail!(
            "Metadata track 文本超过 {} bytes Host 上限",
            MAX_PLUGIN_TRACK_TEXT_BYTES
        );
    }
    Ok(())
}

fn validate_descriptor_request(url: &str, headers: &[KeyValue], context: &str) -> Result<()> {
    if url.trim().is_empty()
        || url.len() > MAX_PLUGIN_COVER_URL_BYTES
        || url.contains('\0')
        || url.contains('\r')
        || url.contains('\n')
    {
        bail!("{context} URL 为空、超过大小限制或包含控制字符");
    }
    if headers.len() > MAX_PLUGIN_DESCRIPTOR_HEADER_COUNT {
        bail!("{context} header 数量超过限制");
    }

    let mut header_bytes = 0usize;
    for header in headers {
        if header.key.trim().is_empty()
            || header.key.contains('\0')
            || header.key.contains('\r')
            || header.key.contains('\n')
            || header.value.contains('\0')
            || header.value.contains('\r')
            || header.value.contains('\n')
        {
            bail!("{context} header 非法或包含控制字符");
        }
        header_bytes = header_bytes
            .saturating_add(header.key.len())
            .saturating_add(header.value.len());
        if header_bytes > MAX_PLUGIN_DESCRIPTOR_HEADER_BYTES {
            bail!("{context} header 总大小超过限制");
        }
    }
    Ok(())
}

fn validate_artwork_descriptor(descriptor: &ArtworkDescriptor) -> Result<()> {
    validate_descriptor_request(&descriptor.url, &descriptor.headers, "Artwork descriptor")
}

fn validate_stream_request(request: &StreamRequest) -> Result<()> {
    if let Some(quality) = request.quality.as_deref()
        && (quality.trim().is_empty()
            || quality.len() > MAX_PLUGIN_STREAM_QUALITY_BYTES
            || quality.contains('\0')
            || quality.contains('\r')
            || quality.contains('\n'))
    {
        bail!("Stream quality 为空、超过大小限制或包含控制字符");
    }
    Ok(())
}

/// Number of provider routes worth racing for one stream resolution. A route
/// whose runtime concurrency limit is one must stay strictly sequential.
fn stream_route_race_limit(route_count: usize, per_route_limit: usize) -> usize {
    route_count
        .min(per_route_limit.max(1))
        .min(MAX_STREAM_ROUTE_RACES)
}

fn spawn_stream_route(
    set: &mut tokio::task::JoinSet<(PluginRoute, Result<StreamDescriptor>)>,
    runtime: Arc<PluginHostServices>,
    client: Arc<dyn PluginProviderClient>,
    request: StreamRequest,
    route: PluginRoute,
) {
    set.spawn(async move {
        let key = PluginCallKey::provider(&route.plugin_id, &route.provider_id);
        let call = client.stream(
            &route.plugin_id,
            &route.provider_id,
            &route.account_id,
            &request,
        );
        let result = runtime.execute_guest_call(key, call).await;
        (route, result)
    });
}

fn validate_stream_descriptor(descriptor: &StreamDescriptor) -> Result<()> {
    validate_descriptor_request(&descriptor.url, &descriptor.headers, "Stream descriptor")?;
    if let Some(codec) = descriptor.codec.as_deref()
        && (codec.trim().is_empty()
            || codec.len() > MAX_PLUGIN_STREAM_CODEC_BYTES
            || codec.contains('\0')
            || codec.contains('\r')
            || codec.contains('\n'))
    {
        bail!("Stream codec 为空、超过大小限制或包含控制字符");
    }
    if descriptor
        .bitrate
        .is_some_and(|value| value == 0 || value > MAX_PLUGIN_STREAM_BITRATE)
    {
        bail!("Stream bitrate hint 超出允许范围");
    }
    if descriptor
        .sample_rate
        .is_some_and(|value| value == 0 || value > MAX_PLUGIN_STREAM_SAMPLE_RATE)
    {
        bail!("Stream sample_rate hint 超出允许范围");
    }
    if descriptor
        .channels
        .is_some_and(|value| value == 0 || value > MAX_PLUGIN_STREAM_CHANNELS)
    {
        bail!("Stream channels hint 超出允许范围");
    }
    Ok(())
}

fn validate_plugin_lyrics_document(document: &PluginLyricDocument) -> Result<()> {
    if document.source.len() > MAX_PLUGIN_LYRIC_SOURCE_BYTES || document.source.contains('\0') {
        bail!("插件歌词 source 超过大小限制或包含 NUL");
    }
    if document.lines.len() > MAX_PLUGIN_LYRIC_LINES {
        bail!("插件歌词行数超过 {} 限制", MAX_PLUGIN_LYRIC_LINES);
    }

    let mut input_bytes = 0usize;
    if let Some(plain) = document.plain.as_deref() {
        if plain.contains('\0') {
            bail!("插件歌词 plain 文本包含 NUL");
        }
        input_bytes = checked_lyric_bytes(input_bytes, plain.len())?;
    }
    for line in &document.lines {
        if line.words.len() > MAX_PLUGIN_LYRIC_WORDS_PER_LINE {
            bail!(
                "插件歌词单行 word 数超过 {} 限制",
                MAX_PLUGIN_LYRIC_WORDS_PER_LINE
            );
        }
        if line.text.contains('\0') {
            bail!("插件歌词行文本包含 NUL");
        }
        input_bytes = checked_lyric_bytes(input_bytes, line.text.len())?;
        if let Some(translation) = line.translation.as_deref() {
            if translation.contains('\0') {
                bail!("插件歌词翻译文本包含 NUL");
            }
            input_bytes = checked_lyric_bytes(input_bytes, translation.len())?;
        }
        for word in &line.words {
            if word.text.contains('\0') {
                bail!("插件歌词 word 文本包含 NUL");
            }
            input_bytes = checked_lyric_bytes(input_bytes, word.text.len())?;
        }
    }
    Ok(())
}

pub fn plugin_lyrics_to_player(
    document: PluginLyricDocument,
    source_prefix: &str,
) -> Result<Option<LyricsDocument>> {
    validate_plugin_lyrics_document(&document)?;
    let plain = document.plain.filter(|value| !value.trim().is_empty());
    let synced = serialize_plugin_ttml(&document.lines)?;
    if plain.is_none() && synced.is_none() {
        return Ok(None);
    }

    let guest_source = document.source.trim();
    let source = if guest_source.is_empty() {
        source_prefix.to_owned()
    } else if source_prefix.trim().is_empty() {
        guest_source.to_owned()
    } else {
        format!("{} · {}", source_prefix.trim(), guest_source)
    };
    Ok(Some(LyricsDocument::from_sources(
        plain, synced, None, source,
    )))
}

fn checked_lyric_bytes(current: usize, additional: usize) -> Result<usize> {
    let total = current
        .checked_add(additional)
        .ok_or_else(|| anyhow!("插件歌词文本大小溢出"))?;
    if total > MAX_PLUGIN_LYRIC_INPUT_BYTES {
        bail!(
            "插件歌词文本超过 {} bytes 限制",
            MAX_PLUGIN_LYRIC_INPUT_BYTES
        );
    }
    Ok(total)
}

fn serialize_plugin_ttml(lines: &[PluginLyricLine]) -> Result<Option<String>> {
    let meaningful = lines
        .iter()
        .filter(|line| !line.text.trim().is_empty())
        .collect::<Vec<_>>();
    if meaningful.is_empty() {
        return Ok(None);
    }

    let mut output = String::with_capacity((meaningful.len() * 128).min(64 * 1024));
    output.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?><tt><body><div>");
    for line in meaningful {
        write!(&mut output, "<p begin=\"{}ms\">", line.timestamp_ms)
            .map_err(|_| anyhow!("构建插件 TTML 失败"))?;

        if authored_words_are_consistent(line) {
            for word in &line.words {
                write!(&mut output, "<span begin=\"{}ms\"", word.timestamp_ms)
                    .map_err(|_| anyhow!("构建插件 TTML 失败"))?;
                if let Some(duration_ms) = word.duration_ms.filter(|duration| *duration > 0) {
                    write!(&mut output, " dur=\"{duration_ms}ms\"")
                        .map_err(|_| anyhow!("构建插件 TTML 失败"))?;
                }
                output.push('>');
                push_xml_text(&mut output, &word.text)?;
                output.push_str("</span>");
                ensure_ttml_limit(&output)?;
            }
        } else {
            push_xml_text(&mut output, &line.text)?;
        }

        if let Some(translation) = line
            .translation
            .as_deref()
            .filter(|translation| !translation.trim().is_empty())
        {
            output.push_str("<span role=\"x-translation\">");
            push_xml_text(&mut output, translation)?;
            output.push_str("</span>");
        }
        output.push_str("</p>");
        ensure_ttml_limit(&output)?;
    }
    output.push_str("</div></body></tt>");
    ensure_ttml_limit(&output)?;
    Ok(Some(output))
}

fn authored_words_are_consistent(line: &PluginLyricLine) -> bool {
    if line.words.is_empty() {
        return false;
    }
    let mut previous_timestamp = line.timestamp_ms;
    let mut rebuilt_len = 0usize;
    for word in &line.words {
        if word.timestamp_ms < line.timestamp_ms || word.timestamp_ms < previous_timestamp {
            return false;
        }
        previous_timestamp = word.timestamp_ms;
        rebuilt_len = rebuilt_len.saturating_add(word.text.len());
    }
    if rebuilt_len != line.text.len() {
        return false;
    }

    let mut rebuilt = String::with_capacity(rebuilt_len);
    for word in &line.words {
        rebuilt.push_str(&word.text);
    }
    rebuilt == line.text
}

fn push_xml_text(output: &mut String, value: &str) -> Result<()> {
    for character in value.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&apos;"),
            character => output.push(character),
        }
        if output.len() > MAX_PLUGIN_LYRIC_TTML_BYTES {
            bail!(
                "插件 canonical TTML 超过 {} bytes 限制",
                MAX_PLUGIN_LYRIC_TTML_BYTES
            );
        }
    }
    Ok(())
}

fn ensure_ttml_limit(output: &str) -> Result<()> {
    if output.len() > MAX_PLUGIN_LYRIC_TTML_BYTES {
        bail!(
            "插件 canonical TTML 超过 {} bytes 限制",
            MAX_PLUGIN_LYRIC_TTML_BYTES
        );
    }
    Ok(())
}

pub fn initialize(
    host: Arc<RwLock<PluginHostState>>,
    sessions: Arc<RwLock<PluginSessionCoordinator>>,
    runtime: Arc<PluginHostServices>,
    clients: Arc<PluginClientRegistry>,
) -> Arc<PluginServiceFrontend> {
    PLUGIN_FRONTEND
        .get_or_init(|| Arc::new(PluginServiceFrontend::new(host, sessions, runtime, clients)))
        .clone()
}

pub fn global() -> Option<Arc<PluginServiceFrontend>> {
    PLUGIN_FRONTEND.get().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::abi::{LyricWord as PluginLyricWord, PluginLyricDocument};

    fn route(account_id: &str, priority: i32, is_default: bool) -> PluginRoute {
        PluginRoute {
            plugin_id: "plugin.test".into(),
            provider_id: "test".into(),
            account_id: account_id.into(),
            priority,
            is_default,
        }
    }

    fn remote_track(provider_id: &str, source_id: &str) -> RemoteTrack {
        RemoteTrack {
            source: SourceTrackRef {
                provider_id: provider_id.into(),
                source_id: source_id.into(),
            },
            title: "Song".into(),
            artists: vec!["Artist".into()],
            ..RemoteTrack::default()
        }
    }

    #[test]
    fn generic_auth_challenge_rejects_nul_payload() {
        let challenge = AuthChallenge {
            challenge_id: "challenge".into(),
            qr_payload: Some("bad\0payload".into()),
            ..AuthChallenge::default()
        };
        assert!(validate_auth_challenge(&challenge).is_err());
    }

    #[test]
    fn low_level_auth_poll_rejects_unbounded_denied_reason() {
        assert!(
            validate_auth_poll_result(
                &AuthPollResult::Denied("x".repeat(MAX_AUTH_DENIED_REASON_BYTES + 1)),
                "test"
            )
            .is_err()
        );
    }

    #[test]
    fn metadata_query_and_result_are_bounded() {
        let query = TrackQuery {
            title: "Song".into(),
            artists: vec!["Artist".into()],
            ..TrackQuery::default()
        };
        assert!(validate_track_query(&query).is_ok());
        let route = route("account", 0, true);
        assert!(validate_remote_track(&route, &remote_track("test", "song")).is_ok());
        assert!(validate_remote_track(&route, &remote_track("other", "song")).is_err());
    }

    #[test]
    fn metadata_query_rejects_oversized_text() {
        let query = TrackQuery {
            title: "x".repeat(MAX_PLUGIN_TRACK_TEXT_BYTES + 1),
            ..TrackQuery::default()
        };
        assert!(validate_track_query(&query).is_err());
    }

    #[test]
    fn source_track_ref_and_artwork_descriptor_are_bounded() {
        let source = SourceTrackRef {
            provider_id: "test".into(),
            source_id: "song".into(),
        };
        assert!(validate_source_track_ref(&source).is_ok());

        let oversized_source = SourceTrackRef {
            provider_id: "test".into(),
            source_id: "x".repeat(MAX_PLUGIN_SOURCE_ID_BYTES + 1),
        };
        assert!(validate_source_track_ref(&oversized_source).is_err());

        let descriptor = ArtworkDescriptor {
            url: "https://cdn.example.com/cover.jpg".into(),
            headers: vec![KeyValue {
                key: "authorization".into(),
                value: "Bearer token".into(),
            }],
            expires_at_ms: None,
        };
        assert!(validate_artwork_descriptor(&descriptor).is_ok());

        let mut invalid = descriptor;
        invalid.headers[0].value = "bad\r\nheader".into();
        assert!(validate_artwork_descriptor(&invalid).is_err());
    }

    #[test]
    fn stream_request_and_descriptor_are_bounded() {
        let request = StreamRequest {
            track: SourceTrackRef {
                provider_id: "test".into(),
                source_id: "song".into(),
            },
            quality: Some("lossless".into()),
        };
        assert!(validate_stream_request(&request).is_ok());

        let descriptor = StreamDescriptor {
            url: "https://cdn.example.com/audio.flac".into(),
            headers: Vec::new(),
            codec: Some("flac".into()),
            bitrate: Some(4_608_000),
            sample_rate: Some(192_000),
            channels: Some(2),
            expires_at_ms: None,
        };
        assert!(validate_stream_descriptor(&descriptor).is_ok());

        let mut invalid = descriptor;
        invalid.channels = Some(MAX_PLUGIN_STREAM_CHANNELS + 1);
        assert!(validate_stream_descriptor(&invalid).is_err());
    }

    #[test]
    fn plugin_lyrics_document_rejects_nul_and_oversized_text() {
        let nul = PluginLyricDocument {
            source: "test".into(),
            plain: Some("bad\0lyrics".into()),
            lines: Vec::new(),
        };
        assert!(validate_plugin_lyrics_document(&nul).is_err());

        let oversized = PluginLyricDocument {
            source: "test".into(),
            plain: Some("x".repeat(MAX_PLUGIN_LYRIC_INPUT_BYTES + 1)),
            lines: Vec::new(),
        };
        assert!(validate_plugin_lyrics_document(&oversized).is_err());
    }

    #[test]
    fn plugin_lyrics_round_trip_word_timing_translation_and_xml_text() {
        let document = PluginLyricDocument {
            source: "provider-authored".into(),
            plain: Some("你&好".into()),
            lines: vec![PluginLyricLine {
                timestamp_ms: 1_000,
                text: "你&好".into(),
                translation: Some("<hello & hi>".into()),
                words: vec![
                    PluginLyricWord {
                        timestamp_ms: 1_000,
                        duration_ms: Some(300),
                        text: "你&".into(),
                    },
                    PluginLyricWord {
                        timestamp_ms: 1_300,
                        duration_ms: Some(400),
                        text: "好".into(),
                    },
                ],
            }],
        };

        let player = plugin_lyrics_to_player(document, "插件 QQ")
            .expect("convert")
            .expect("lyrics");
        assert_eq!(player.source, "插件 QQ · provider-authored");
        assert!(
            player
                .synced
                .as_deref()
                .is_some_and(|value| value.contains("&amp;"))
        );
        let line = &player.timed_lines()[0];
        assert_eq!(line.text, "你&好");
        assert_eq!(line.translation.as_deref(), Some("<hello & hi>"));
        assert_eq!(line.words.len(), 2);
        assert_eq!(line.words[0].duration_ms, Some(300));
        assert_eq!(line.words[0].text, "你&");
    }

    #[test]
    fn inconsistent_word_payload_falls_back_to_exact_line_text() {
        let document = PluginLyricDocument {
            source: "test".into(),
            plain: None,
            lines: vec![PluginLyricLine {
                timestamp_ms: 500,
                text: "authoritative line".into(),
                translation: None,
                words: vec![PluginLyricWord {
                    timestamp_ms: 500,
                    duration_ms: Some(100),
                    text: "wrong".into(),
                }],
            }],
        };
        let player = plugin_lyrics_to_player(document, "插件")
            .expect("convert")
            .expect("lyrics");
        assert_eq!(player.timed_lines()[0].text, "authoritative line");
        assert!(player.timed_lines()[0].words.is_empty());
    }

    #[test]
    fn empty_plugin_lyrics_is_none() {
        assert!(
            plugin_lyrics_to_player(PluginLyricDocument::default(), "插件")
                .expect("convert")
                .is_none()
        );
    }
    #[test]
    fn stream_route_race_respects_runtime_concurrency_and_route_count() {
        assert_eq!(stream_route_race_limit(0, 4), 0);
        assert_eq!(stream_route_race_limit(1, 4), 1);
        assert_eq!(stream_route_race_limit(5, 1), 1);
        assert_eq!(stream_route_race_limit(2, 2), 2);
        assert_eq!(stream_route_race_limit(8, 4), MAX_STREAM_ROUTE_RACES);
    }
}
