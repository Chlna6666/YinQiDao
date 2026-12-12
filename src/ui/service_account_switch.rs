//! Verified account selection shared by the music-services workspace.
use anyhow::{Result, anyhow};
use gpui::Context;
use gpui_tokio::Tokio;

use crate::plugin::{
    abi::PluginRoute,
    accounts::{
        self, PluginAccountSessionStatus as Status, PluginAccountSummary, PluginProviderSummary,
        PluginServiceSummary,
    },
    frontend,
    host::sessions,
    runtime_ports,
};

use super::MusicApp;

#[derive(Clone, Copy, Eq, PartialEq)]
struct SnapshotKey(u64, u64, &'static str);

fn snapshot_key() -> SnapshotKey {
    SnapshotKey(
        runtime_ports::package_mutation_generation(),
        sessions::generation(),
        crate::i18n::locale_tag(),
    )
}

#[derive(Default)]
pub(super) struct AccountSwitch {
    switching: Option<PluginRoute>,
    switch_failed: bool,
}

impl AccountSwitch {
    pub(super) fn is_busy(&self) -> bool {
        self.switching.is_some()
    }
    pub(super) fn failed(&self) -> bool {
        self.switch_failed
    }
}

fn route_for(
    service: &PluginServiceSummary,
    provider: &PluginProviderSummary,
    account: &PluginAccountSummary,
) -> PluginRoute {
    PluginRoute {
        plugin_id: service.plugin_id.clone(),
        provider_id: provider.provider_id.clone(),
        account_id: account.account_id.clone(),
        priority: account.priority,
        is_default: account.is_default,
    }
}

pub(super) fn same_account(left: &PluginRoute, right: &PluginRoute) -> bool {
    left.plugin_id == right.plugin_id
        && left.provider_id == right.provider_id
        && left.account_id == right.account_id
}

/// Resolve identity and live eligibility without ever accepting a display name or a stale UI row.
fn authenticated_route(
    services: &[PluginServiceSummary],
    route: &PluginRoute,
) -> Option<PluginRoute> {
    let service = services
        .iter()
        .find(|s| s.enabled && s.plugin_id == route.plugin_id)?;
    let provider = service
        .providers
        .iter()
        .find(|p| p.provider_id == route.provider_id)?;
    let account = provider
        .accounts
        .iter()
        .find(|a| a.account_id == route.account_id && a.state == Status::Authenticated)?;
    Some(route_for(service, provider, account))
}

pub(super) fn select_account(app: &mut MusicApp, target: PluginRoute, cx: &mut Context<MusicApp>) {
    if app.service_account_switch.switching.is_some()
        || app
            .online_route
            .as_ref()
            .is_some_and(|route| same_account(route, &target))
    {
        return;
    }
    app.service_account_switch.switch_failed = false;
    app.service_account_switch.switching = Some(target.clone());
    cx.notify();
    let job = Tokio::spawn_result(cx, async move {
        tokio::task::spawn_blocking(move || -> Result<(PluginRoute, SnapshotKey)> {
            if authenticated_route(&accounts::service_summaries()?, &target).is_none() {
                return Err(anyhow!("Selected music account is not authenticated"));
            }
            let service =
                frontend::global().ok_or_else(|| anyhow!("Music service is not initialized"))?;
            service.set_default_account(
                &target.plugin_id,
                &target.provider_id,
                &target.account_id,
            )?;
            let key = snapshot_key();
            let route = authenticated_route(&accounts::service_summaries()?, &target)
                .ok_or_else(|| anyhow!("Selected music account changed"))?;
            Ok((route, key))
        })
        .await?
    });
    cx.spawn(async move |view, cx| {
        let result = job.await;
        let _ = view.update(cx, |app, cx| {
            app.service_account_switch.switching = None;
            match result {
                Ok((route, key)) if key == snapshot_key() => {
                    app.sync_online_service_state(cx);
                    app.switch_online_route(route, cx);
                }
                _ => app.service_account_switch.switch_failed = true,
            }
            cx.notify();
        });
    })
    .detach();
}
