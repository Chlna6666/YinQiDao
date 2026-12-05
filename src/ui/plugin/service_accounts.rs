use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Result, anyhow};
use gpui::{Context, IntoElement, div, prelude::*, px};
use gpui_tokio::Tokio;

use crate::{
    plugin::{
        abi::{AuthMethod, PluginCapability},
        accounts::{self, PluginAccountSessionStatus, PluginProviderSummary, PluginServiceSummary},
        frontend,
        logout::{PluginAccountLogoutOutcome, PluginLogoutAllResult},
        runtime_ports,
    },
    ui::{MusicApp, theme},
};

#[derive(Clone, Debug, Default)]
struct ServiceAccountsSnapshot {
    loading: bool,
    loaded: bool,
    action_in_flight: bool,
    generation: u64,
    services: Arc<Vec<PluginServiceSummary>>,
    status: String,
    action_status: String,
}

static SERVICE_ACCOUNTS_STATE: OnceLock<Mutex<ServiceAccountsSnapshot>> = OnceLock::new();

fn state() -> &'static Mutex<ServiceAccountsSnapshot> {
    SERVICE_ACCOUNTS_STATE.get_or_init(|| Mutex::new(ServiceAccountsSnapshot::default()))
}

fn snapshot_for_generation(generation: u64) -> (ServiceAccountsSnapshot, bool) {
    let Ok(mut state) = state().lock() else {
        return (ServiceAccountsSnapshot::default(), false);
    };
    if state.loaded && state.generation != generation {
        state.loaded = false;
        state.services = Arc::new(Vec::new());
        state.status = crate::i18n::text("ui-plugin-updated-refreshing-service-accounts-73de5e", "插件已更新，正在刷新音乐服务账号状态…").into();
        state.action_status.clear();
    }
    let should_refresh = !state.loaded && !state.loading;
    (state.clone(), should_refresh)
}

pub(crate) fn invalidate_cache() {
    let Ok(mut state) = state().lock() else {
        return;
    };
    state.loaded = false;
}

fn begin_refresh(generation: u64) -> bool {
    let Ok(mut state) = state().lock() else {
        return false;
    };
    if state.loading || state.action_in_flight {
        return false;
    }
    state.loading = true;
    state.status = crate::i18n::text("ui-loading-services-accounts-and-permissions-65b667", "正在读取音乐服务、账号与权限状态…").into();
    if state.generation != generation {
        state.loaded = false;
        state.services = Arc::new(Vec::new());
    }
    true
}

fn complete_refresh(generation: u64, result: Result<Vec<PluginServiceSummary>>) {
    let current_generation = runtime_ports::package_mutation_generation();
    let Ok(mut state) = state().lock() else {
        return;
    };
    state.loading = false;
    if current_generation != generation {
        state.loaded = false;
        state.generation = current_generation;
        state.services = Arc::new(Vec::new());
        state.status = "插件在读取账号状态期间已更新，旧快照已丢弃".into();
        return;
    }

    state.generation = generation;
    state.loaded = true;
    match result {
        Ok(services) => {
            let provider_count = services
                .iter()
                .map(|service| service.providers.len())
                .sum::<usize>();
            let account_count = services
                .iter()
                .flat_map(|service| service.providers.iter())
                .map(|provider| provider.accounts.len())
                .sum::<usize>();
            state.services = Arc::new(services);
            state.status = format!(
                "已同步 {} 个服务插件 · {provider_count} 个 Provider · {account_count} 个账号",
                state.services.len()
            );
        }
        Err(error) => {
            state.status = format!("读取音乐服务账号状态失败：{error:#}");
        }
    }
}

fn refresh_services(cx: &mut Context<MusicApp>) {
    let generation = runtime_ports::package_mutation_generation();
    if !begin_refresh(generation) {
        return;
    }
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        tokio::task::spawn_blocking(accounts::service_summaries)
            .await
            .map_err(|_| anyhow!("音乐服务账号快照任务异常退出"))?
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        this.update(cx, |this, cx| {
            complete_refresh(generation, result);
            let is_auth = this.check_online_authenticated();
            this.online_authenticated = is_auth;
            if !is_auth {
                this.online_daily_tracks = Vec::new().into();
                this.online_playlists.clear();
                this.online_new_tracks.clear();
                this.online_route = None;
            }
            this.bump_ui_content_revision();
            cx.notify();
        })?;
        Ok(())
    })
    .detach();
}

fn begin_action(generation: u64, message: &str) -> bool {
    let current_generation = runtime_ports::package_mutation_generation();
    let Ok(mut state) = state().lock() else {
        return false;
    };
    if current_generation != generation {
        state.loaded = false;
        state.generation = current_generation;
        state.services = Arc::new(Vec::new());
        state.action_status = crate::i18n::text("ui-plugin-updated-refresh-account-status-and-tr-f56d07", "插件已更新，请刷新账号状态后重试").into();
        return false;
    }
    if state.loading || state.action_in_flight {
        return false;
    }
    state.action_in_flight = true;
    state.action_status = message.into();
    true
}

fn complete_action(generation: u64, result: Result<String>) -> bool {
    let current_generation = runtime_ports::package_mutation_generation();
    let Ok(mut state) = state().lock() else {
        return false;
    };
    state.action_in_flight = false;
    state.loaded = false;
    state.services = Arc::new(Vec::new());
    if current_generation != generation {
        state.generation = current_generation;
        state.action_status = "插件在账号操作期间已更新，旧操作结果未复用".into();
        return true;
    }
    state.generation = generation;
    state.action_status = match result {
        Ok(status) => status,
        Err(error) => format!("账号操作失败：{error:#}"),
    };
    true
}

fn logout_account_action(
    plugin_id: String,
    provider_id: String,
    account_id: String,
    generation: u64,
    cx: &mut Context<MusicApp>,
) {
    if !begin_action(generation, crate::i18n::text("ui-signing-out-and-clearing-local-credentials-688dd0", "正在退出账号并撤销 Host 凭据…")) {
        cx.notify();
        return;
    }
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        let frontend = frontend::global().ok_or_else(|| anyhow!(crate::i18n::text("ui-service-plugin-frontend-is-not-initialized-fcd071", "插件服务前端尚未初始化")))?;
        let outcome = frontend
            .logout_account_by_id(&plugin_id, &provider_id, &account_id)
            .await?;
        Ok::<_, anyhow::Error>(summarize_account_logout(&outcome))
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        this.update(cx, |_this, cx| {
            if complete_action(generation, result) {
                refresh_services(cx);
            } else {
                cx.notify();
            }
        })?;
        Ok(())
    })
    .detach();
}

fn switch_default_account_action(
    plugin_id: String,
    provider_id: String,
    account_id: String,
    generation: u64,
    cx: &mut Context<MusicApp>,
) {
    if !begin_action(generation, crate::i18n::text("ui-switching-active-account-86189f", "正在切换当前生效账号…")) {
        cx.notify();
        return;
    }
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        tokio::task::spawn_blocking(move || {
            let frontend = frontend::global().ok_or_else(|| anyhow!(crate::i18n::text("ui-service-plugin-frontend-is-not-initialized-fcd071", "插件服务前端尚未初始化")))?;
            frontend.set_default_account(&plugin_id, &provider_id, &account_id)?;
            Ok::<_, anyhow::Error>(crate::i18n::text("ui-this-account-is-now-active-a18bd0","已成功将该账号切换为当前生效账号").to_string())
        })
        .await
        .map_err(|_| anyhow!("切换账号任务异常退出"))?
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        this.update(cx, |_this, cx| {
            if complete_action(generation, result) {
                refresh_services(cx);
            } else {
                cx.notify();
            }
        })?;
        Ok(())
    })
    .detach();
}

fn remove_account_action(
    plugin_id: String,
    provider_id: String,
    account_id: String,
    generation: u64,
    cx: &mut Context<MusicApp>,
) {
    if !begin_action(generation, crate::i18n::text("ui-removing-account-and-clearing-credentials-0aecea", "正在移除账号并清理凭据…")) {
        cx.notify();
        return;
    }
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        tokio::task::spawn_blocking(move || {
            let frontend = frontend::global().ok_or_else(|| anyhow!(crate::i18n::text("ui-service-plugin-frontend-is-not-initialized-fcd071", "插件服务前端尚未初始化")))?;
            frontend.remove_account_by_id(&plugin_id, &provider_id, &account_id)?;
            Ok::<_, anyhow::Error>(crate::i18n::text("ui-account-removed-and-credentials-cleared-d88d44", "账号已彻底移除并清理凭据").to_string())
        })
        .await
        .map_err(|_| anyhow!("移除账号任务异常退出"))?
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        this.update(cx, |_this, cx| {
            if complete_action(generation, result) {
                refresh_services(cx);
            } else {
                cx.notify();
            }
        })?;
        Ok(())
    })
    .detach();
}

fn logout_provider_action(
    plugin_id: String,
    provider_id: String,
    generation: u64,
    cx: &mut Context<MusicApp>,
) {
    if !begin_action(generation, crate::i18n::text("ui-signing-out-of-all-accounts-for-this-provide-a207d8", "正在退出该 Provider 的全部账号并撤销凭据…")) {
        cx.notify();
        return;
    }
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        let frontend = frontend::global().ok_or_else(|| anyhow!(crate::i18n::text("ui-service-plugin-frontend-is-not-initialized-fcd071", "插件服务前端尚未初始化")))?;
        let result = frontend
            .logout_provider_all(&plugin_id, &provider_id)
            .await?;
        Ok::<_, anyhow::Error>(summarize_bulk_logout("Provider", &result))
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        this.update(cx, |_this, cx| {
            if complete_action(generation, result) {
                refresh_services(cx);
            } else {
                cx.notify();
            }
        })?;
        Ok(())
    })
    .detach();
}

fn logout_plugin_action(plugin_id: String, generation: u64, cx: &mut Context<MusicApp>) {
    if !begin_action(generation, crate::i18n::text("ui-signing-out-of-all-accounts-for-this-plugin-04bf5f", "正在退出该插件的全部账号并撤销凭据…")) {
        cx.notify();
        return;
    }
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        let frontend = frontend::global().ok_or_else(|| anyhow!(crate::i18n::text("ui-service-plugin-frontend-is-not-initialized-fcd071", "插件服务前端尚未初始化")))?;
        let result = frontend.logout_plugin_all(&plugin_id).await?;
        Ok::<_, anyhow::Error>(summarize_bulk_logout(crate::i18n::text("ui-plugin-e806fb","插件"), &result))
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        this.update(cx, |_this, cx| {
            if complete_action(generation, result) {
                refresh_services(cx);
            } else {
                cx.notify();
            }
        })?;
        Ok(())
    })
    .detach();
}

fn summarize_account_logout(outcome: &PluginAccountLogoutOutcome) -> String {
    if outcome.operation_error.is_some() {
        return format!(
            "账号退出未完整完成：本地会话操作失败；Host 已撤销 {} 项账号凭据",
            outcome.secrets_revoked
        );
    }
    if outcome.secret_cleanup_error.is_some() {
        return "账号已退出，但 Host Secret 清理失败；请重试清理凭据".into();
    }
    if !outcome.remote_acknowledged || outcome.remote_error.is_some() {
        return format!(
            "账号已从本地路由退出并撤销 {} 项 Host 凭据；远端注销未确认",
            outcome.secrets_revoked
        );
    }
    format!(
        "账号已退出，远端已确认，并撤销 {} 项 Host 凭据",
        outcome.secrets_revoked
    )
}

fn summarize_bulk_logout(scope: &str, result: &PluginLogoutAllResult) -> String {
    let local_failures = result.local_failures();
    let remote_failures = result.remote_failures();
    let secret_failures = result.secret_cleanup_failures();
    let account_count = result.accounts.len();
    if local_failures != 0 || secret_failures != 0 {
        return format!(
            "{scope} 批量退出完成但存在异常：{account_count} 个账号 · 本地失败 {local_failures} · 凭据清理失败 {secret_failures}"
        );
    }
    if remote_failures != 0 {
        return format!(
            "{scope} 的 {account_count} 个账号已完成本地退出与凭据清理；{remote_failures} 个远端注销未确认"
        );
    }
    format!(
        "{scope} 的 {account_count} 个账号已安全退出；额外撤销 {} 项残余 Host 凭据",
        result.secrets_revoked
    )
}

pub(super) fn render(cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    let generation = runtime_ports::package_mutation_generation();
    let (initial, should_refresh) = snapshot_for_generation(generation);
    if should_refresh {
        refresh_services(cx);
    }
    let current = state().lock().map(|state| state.clone()).unwrap_or(initial);
    let interaction_busy = current.loading || current.action_in_flight;

    let mut services = div().flex().flex_col().gap_4();
    if current.services.is_empty() {
        services = services.child(
            div()
                .p_5()
                .rounded_xl()
                .bg(theme::bg_card())
                .border_1()
                .border_color(theme::border_card())
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::text_primary())
                        .child(if current.loading {
                            crate::i18n::text("ui-loading-music-services-53c907","正在读取音乐服务…")
                        } else if current.action_in_flight {
                            crate::i18n::text("ui-updating-account-ce37fc","正在处理账号操作…")
                        } else {
                            crate::i18n::text("ui-no-music-service-plugins-to-show-78244b","当前没有可显示的音乐服务插件")
                        }),
                )
                .child(div().text_xs().text_color(theme::text_tertiary()).child(
                    if interaction_busy {
                        "Host 正在后台执行账号/凭据操作，不会在 render 路径执行插件代码。"
                    } else {
                        crate::i18n::text("ui-install-a-provider-plugin-to-view-accounts-c-30dbd1", "安装带 Provider 的插件后，可在此查看账号会话、能力和 Host 权限授权状态。")
                    },
                )),
        );
    } else {
        for service in current.services.iter().cloned() {
            services = services.child(service_card(service, interaction_busy, generation, cx));
        }
    }

    let refresh_label = if current.action_in_flight {
        crate::i18n::text("ui-working-b78011","操作中…")
    } else if current.loading {
        crate::i18n::text("ui-refreshing-7f3c83","刷新中…")
    } else {
        crate::i18n::text("ui-refresh-status-802a40","刷新状态")
    };

    div()
        .id("service-accounts-scroll")
        .size_full()
        .overflow_y_scroll()
        .bg(theme::bg_canvas())
        .px_8()
        .py_6()
        .child(
            div()
                .max_w(px(980.0))
                .mx_auto()
                .flex()
                .flex_col()
                .gap_5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_2xl()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(theme::text_primary())
                                        .child(crate::i18n::text("ui-music-services-and-accounts-036933", "音乐服务与账号")),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(theme::text_secondary())
                                        .child(crate::i18n::text("ui-view-providers-accounts-sign-in-methods-capa-dee8a8", "统一查看插件 Provider、账号会话、认证方式、能力与 Host 权限；Secret 不进入此页面。")),
                                ),
                        )
                        .child(refresh_button(
                            interaction_busy,
                            refresh_label,
                            cx.listener(|_, _, _, cx| refresh_services(cx)),
                        )),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if status_is_error(&current.status) {
                            theme::ACCENT_RED
                        } else {
                            theme::text_tertiary()
                        })
                        .child(if current.status.is_empty() {
                            "账号状态来自 Host SessionCoordinator；PendingValidation 不会参与在线路由。".to_string()
                        } else {
                            current.status
                        }),
                )
                .child_if(!current.action_status.is_empty(), || {
                    div()
                        .p_3()
                        .rounded_lg()
                        .bg(theme::bg_card())
                        .border_1()
                        .border_color(theme::border_hairline())
                        .text_xs()
                        .text_color(if status_is_error(&current.action_status) {
                            theme::ACCENT_RED
                        } else {
                            theme::text_secondary()
                        })
                        .child(current.action_status.clone())
                })
                .child(services)
                .child(
                    div()
                        .p_4()
                        .rounded_xl()
                        .bg(theme::bg_card())
                        .border_1()
                        .border_color(theme::border_card())
                        .text_xs()
                        .text_color(theme::text_tertiary())
                        .child("本页只展示 Host 已验证的非 Secret 元数据。退出操作先使本地 Session 失效，再 best-effort 注销远端，最后由 Host 精确撤销账号、Provider 或插件 Secret namespace。"),
                ),
        )
        .into_any_element()
}

fn service_card(
    service: PluginServiceSummary,
    interaction_busy: bool,
    generation: u64,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    let enabled = service.enabled;
    let provider_count = service.providers.len();
    let requested_domains = service.permissions.requested_network_domains.len();
    let granted_domains = service.permissions.granted_network_domains.len();
    let network_summary = if requested_domains == 0 {
        crate::i18n::text("ui-network-domains-not-requested-51b7bb","网络域：未请求").to_string()
    } else {
        format!("网络域授权：{granted_domains}/{requested_domains}")
    };
    let playback_summary = if !service.permissions.playback_events_requested {
        crate::i18n::text("ui-playback-events-not-requested-8017b6","播放事件：未请求")
    } else if service.permissions.playback_events_granted {
        crate::i18n::text("ui-playback-events-granted-3bfd26","播放事件：已授权")
    } else {
        crate::i18n::text("ui-playback-events-not-granted-6124e3","播放事件：未授权")
    };
    let plugin_id = service.plugin_id.clone();

    let mut providers = div().flex().flex_col().gap_3();
    if service.providers.is_empty() {
        providers = providers.child(
            div()
                .p_3()
                .rounded_lg()
                .bg(theme::bg_canvas())
                .text_xs()
                .text_color(theme::text_tertiary())
                .child(crate::i18n::text("ui-this-plugin-declares-no-music-provider-c69e26", "此插件没有声明音乐 Provider。")),
        );
    } else {
        for provider in service.providers {
            providers = providers.child(provider_card(
                &plugin_id,
                provider,
                interaction_busy,
                generation,
                cx,
            ));
        }
    }

    let plugin_id_for_logout = plugin_id.clone();
    div()
        .p_4()
        .rounded_xl()
        .bg(theme::bg_card())
        .border_1()
        .border_color(theme::border_card())
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme::text_primary())
                                        .child(crate::plugin::management::localized_plugin_name(&service.plugin_id, &service.name)),
                                )
                                .child(enabled_badge(enabled)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::text_secondary())
                                .child(format!("{} · v{}", plugin_id, service.version)),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::text_tertiary())
                                .child(format!("{provider_count} 个 Provider")),
                        )
                        .child(action_button(
                            crate::i18n::text("ui-sign-out-all-1accd1","退出全部"),
                            interaction_busy,
                            cx.listener(move |_, _, _, cx| {
                                logout_plugin_action(plugin_id_for_logout.clone(), generation, cx)
                            }),
                        )),
                ),
        )
        .child(
            div()
                .p_3()
                .rounded_lg()
                .bg(theme::bg_canvas())
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::text_secondary())
                        .child(crate::i18n::text("ui-host-permissions-722f51", "Host 权限")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_tertiary())
                        .child(format!("{network_summary} · {playback_summary}")),
                )
                .child_if(
                    !service.permissions.requested_network_domains.is_empty(),
                    || {
                        div()
                            .text_xs()
                            .text_color(theme::text_tertiary())
                            .truncate()
                            .child(format!(
                                "声明域名：{}",
                                service.permissions.requested_network_domains.join(", ")
                            ))
                    },
                )
                .child_if(
                    !service.permissions.granted_network_domains.is_empty(),
                    || {
                        div()
                            .text_xs()
                            .text_color(theme::text_tertiary())
                            .truncate()
                            .child(format!(
                                "已授权：{}",
                                service.permissions.granted_network_domains.join(", ")
                            ))
                    },
                ),
        )
        .child(providers)
        .into_any_element()
}

fn provider_card(
    plugin_id: &str,
    provider: PluginProviderSummary,
    interaction_busy: bool,
    generation: u64,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    let capability_text = capability_list(&provider.capabilities);
    let auth_text = auth_method_list(&provider.auth_methods);
    let account_count = provider.accounts.len();
    let provider_id = provider.provider_id.clone();
    let mut accounts = div().flex().flex_col().gap_2();
    if provider.accounts.is_empty() {
        accounts = accounts.child(
            div()
                .p_3()
                .rounded_lg()
                .bg(theme::bg_card())
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_tertiary())
                        .child(crate::i18n::text("ui-no-accounts-added-add-an-account-or-clear-cr-760c71", "尚无已登记账号；可点击右侧添加账号或使用 Provider 级清理。")),
                )
                .child(action_button(
                    crate::i18n::text("ui-add-account-91af6e","添加账号"),
                    interaction_busy,
                    cx.listener(move |app, _, _, cx| {
                        app.open_modal(crate::ui::components::GlobalModal::ServiceAuth, cx);
                    }),
                )),
        );
    } else {
        for account in provider.accounts {
            let account_capabilities = capability_list(&account.capabilities);
            let account_id = account.account_id.clone();
            let plugin_id_for_account = plugin_id.to_owned();
            let provider_id_for_account = provider_id.clone();
            let plugin_id_for_switch = plugin_id.to_owned();
            let provider_id_for_switch = provider_id.clone();
            let account_id_for_switch = account_id.clone();
            let plugin_id_for_remove = plugin_id.to_owned();
            let provider_id_for_remove = provider_id.clone();
            let account_id_for_remove = account_id.clone();
            let is_logged_out = account.state == PluginAccountSessionStatus::LoggedOut;
            let action_label = if is_logged_out {
                crate::i18n::text("ui-remove-account-f83faa","移除账号")
            } else {
                crate::i18n::text("ui-sign-out-498e1d","退出")
            };
            let avatar_element = crate::ui::image_cache::render_remote_avatar(
                account.avatar_url.as_deref(),
                34.0,
                account.is_default,
                cx,
            );

            accounts = accounts.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(theme::bg_card())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(avatar_element)
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .truncate()
                                                    .child(account.display_name),
                                            )
                                            .child_if(account.is_default, || {
                                                active_badge(crate::i18n::text("ui-active-59def2", "✓ 当前生效"))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme::text_tertiary())
                                            .truncate()
                                            .child(format!(
                                                "UID: {} · 优先级 {} · 能力：{}",
                                                account.account_id,
                                                account.priority,
                                                account_capabilities
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(session_badge(account.state))
                            .child_if(!account.is_default && !is_logged_out, || {
                                action_button(
                                    crate::i18n::text("ui-make-active-21c867","设为当前"),
                                    interaction_busy,
                                    cx.listener(move |_, _, _, cx| {
                                        switch_default_account_action(
                                            plugin_id_for_switch.clone(),
                                            provider_id_for_switch.clone(),
                                            account_id_for_switch.clone(),
                                            generation,
                                            cx,
                                        )
                                    }),
                                )
                            })
                            .child(action_button(
                                action_label,
                                interaction_busy,
                                cx.listener(move |_, _, _, cx| {
                                    if is_logged_out {
                                        remove_account_action(
                                            plugin_id_for_remove.clone(),
                                            provider_id_for_remove.clone(),
                                            account_id_for_remove.clone(),
                                            generation,
                                            cx,
                                        )
                                    } else {
                                        logout_account_action(
                                            plugin_id_for_account.clone(),
                                            provider_id_for_account.clone(),
                                            account_id.clone(),
                                            generation,
                                            cx,
                                        )
                                    }
                                }),
                            )),
                    ),
            );
        }
    }

    let plugin_id_for_provider = plugin_id.to_owned();
    let provider_id_for_logout = provider_id.clone();
    div()
        .p_3()
        .rounded_lg()
        .bg(theme::bg_canvas())
        .border_1()
        .border_color(theme::border_hairline())
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme::text_primary())
                                .child(crate::plugin::management::localized_provider_name(plugin_id, &provider_id, &provider.display_name)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::text_secondary())
                                .child(provider_id),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::text_tertiary())
                                .child(format!("{account_count} 个账号")),
                        )
                        .child(action_button(
                            crate::i18n::text("ui-add-account-91af6e","添加账号"),
                            interaction_busy,
                            cx.listener(move |app, _, _, cx| {
                                app.open_modal(crate::ui::components::GlobalModal::ServiceAuth, cx);
                            }),
                        ))
                        .child(action_button(
                            crate::i18n::text("ui-sign-out-all-1accd1","退出全部"),
                            interaction_busy,
                            cx.listener(move |_, _, _, cx| {
                                logout_provider_action(
                                    plugin_id_for_provider.clone(),
                                    provider_id_for_logout.clone(),
                                    generation,
                                    cx,
                                )
                            }),
                        )),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme::text_tertiary())
                .child(format!("能力：{capability_text}")),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme::text_tertiary())
                .child(format!("认证方式：{auth_text}")),
        )
        .child(accounts)
        .into_any_element()
}

fn enabled_badge(enabled: bool) -> gpui::AnyElement {
    div()
        .px_2()
        .py(px(2.0))
        .rounded_full()
        .bg(if enabled {
            theme::success_tint(0.12)
        } else {
            theme::dark::scrim(0.05)
        })
        .text_xs()
        .text_color(if enabled {
            theme::success_fg()
        } else {
            theme::text_tertiary().into()
        })
        .child(if enabled { crate::i18n::text("ui-enabled-dfb802", "已启用") } else { crate::i18n::text("ui-disabled-bc5a87", "已禁用") })
        .into_any_element()
}

fn session_badge(status: PluginAccountSessionStatus) -> gpui::AnyElement {
    let (label, background, text) = match status {
        PluginAccountSessionStatus::Authenticated => {
            (crate::i18n::text("ui-authenticated-9a6463","已认证"), theme::success_tint(0.12), theme::success_fg())
        }
        PluginAccountSessionStatus::PendingValidation => {
            (crate::i18n::text("ui-pending-validation-76a2e8","待验证"), theme::warning_tint(0.14), theme::warning_fg())
        }
        PluginAccountSessionStatus::Expired => {
            (crate::i18n::text("ui-expired-2fe0e3","已过期"), theme::error_tint(0.12), theme::ACCENT_RED.into())
        }
        PluginAccountSessionStatus::LoggedOut => (
            crate::i18n::text("ui-signed-out-899df7","已退出"),
            theme::dark::scrim(0.05),
            theme::text_tertiary().into(),
        ),
    };
    div()
        .flex_none()
        .px_2()
        .py(px(2.0))
        .rounded_full()
        .bg(background)
        .text_xs()
        .text_color(text)
        .child(label)
        .into_any_element()
}

fn small_badge(label: &'static str) -> gpui::AnyElement {
    div()
        .px_2()
        .py(px(1.0))
        .rounded_full()
        .bg(theme::accent_red_muted())
        .text_xs()
        .text_color(theme::ACCENT_RED)
        .child(label)
        .into_any_element()
}

fn active_badge(label: &'static str) -> gpui::AnyElement {
    div()
        .px_2()
        .py(px(1.0))
        .rounded_full()
        .bg(theme::success_tint(0.14))
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme::success_fg())
        .child(label)
        .into_any_element()
}

fn action_button<F>(label: &'static str, disabled: bool, on_press: F) -> gpui::AnyElement
where
    F: Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let button = div()
        .id(label)
        .flex_none()
        .px_2()
        .py(px(4.0))
        .rounded_lg()
        .border_1()
        .border_color(theme::border_hairline())
        .bg(theme::accent_red_muted())
        .text_xs()
        .text_color(theme::ACCENT_RED)
        .child(label);
    if disabled {
        button.opacity(0.40).into_any_element()
    } else {
        button
            .cursor_pointer()
            .hover(|style| style.bg(theme::bg_hover()))
            .active(|style| style.scale(0.98))
            .on_mouse_down(gpui::MouseButton::Left, on_press)
            .into_any_element()
    }
}

fn refresh_button<F>(disabled: bool, label: &'static str, on_press: F) -> gpui::AnyElement
where
    F: Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let button = div()
        .id(label)
        .px_3()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(theme::border_card())
        .bg(theme::bg_card())
        .text_sm()
        .text_color(theme::text_primary())
        .child(label);
    if disabled {
        button.opacity(0.45).into_any_element()
    } else {
        button
            .cursor_pointer()
            .hover(|style| style.bg(theme::bg_hover()))
            .active(|style| style.scale(0.98))
            .on_mouse_down(gpui::MouseButton::Left, on_press)
            .into_any_element()
    }
}

fn status_is_error(status: &str) -> bool {
    status.contains(crate::i18n::text("ui-failed-28384d","失败"))
        || status.contains(crate::i18n::text("ui-error-428fb8","异常"))
        || status.contains(crate::i18n::text("ui-unconfirmed-c098e8","未确认"))
        || status.contains(crate::i18n::text("ui-discarded-ba23ce","已丢弃"))
}

fn capability_list(capabilities: &[PluginCapability]) -> String {
    if capabilities.is_empty() {
        return "无".into();
    }
    capabilities
        .iter()
        .map(|capability| match capability {
            PluginCapability::Authentication => crate::i18n::text("ui-authentication-d2d648","认证"),
            PluginCapability::Search => crate::i18n::text("ui-search-44ce7a","搜索"),
            PluginCapability::Metadata => crate::i18n::text("ui-metadata-aeae1c","元数据"),
            PluginCapability::Lyrics => crate::i18n::text("ui-lyrics-9dbfa9","歌词"),
            PluginCapability::Artwork => crate::i18n::text("ui-artwork-ccbb5e","封面"),
            PluginCapability::Streaming => crate::i18n::text("ui-streaming-4300c9","串流"),
            PluginCapability::Playlists => crate::i18n::text("ui-playlist-473e57","歌单"),
            PluginCapability::MediaCollections => crate::i18n::text("ui-media-collections-71bb64","媒体收藏"),
            PluginCapability::CloudLibrary => crate::i18n::text("ui-cloud-library-c1b200","云曲库"),
            PluginCapability::Recommendations => crate::i18n::text("ui-recommendations-1452de","推荐"),
            PluginCapability::Recognition => crate::i18n::text("ui-recognition-d11889","识别"),
            PluginCapability::UserProfile => crate::i18n::text("ui-user-profile-d2ff54","用户资料"),
            PluginCapability::LikeSync => crate::i18n::text("ui-sync-favorites-ec5267","喜欢同步"),
            PluginCapability::PlaybackEvents => crate::i18n::text("ui-playback-events-9e00c0","播放事件"),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn auth_method_list(methods: &[AuthMethod]) -> String {
    if methods.is_empty() {
        return crate::i18n::text("ui-not-declared-524a0b", "未声明").into();
    }
    methods
        .iter()
        .map(|method| match method {
            AuthMethod::QrCode => crate::i18n::text("ui-qr-code-9b1cd3","二维码"),
            AuthMethod::BrowserOAuth => crate::i18n::text("ui-browser-oauth-bd4d4e","浏览器 OAuth"),
            AuthMethod::DeviceCode => crate::i18n::text("ui-device-code-78ebef","设备码"),
            AuthMethod::CookieImport => crate::i18n::text("ui-import-cookies-4e16b1","Cookie 导入"),
            AuthMethod::CustomForm => crate::i18n::text("ui-host-form-5705f6","Host 表单"),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}
