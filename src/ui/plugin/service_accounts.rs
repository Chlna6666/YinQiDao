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
    session_generation: u64,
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
    if state.loaded
        && (state.generation != generation
            || state.session_generation != crate::plugin::host::sessions::generation())
    {
        state.loaded = false;
        state.services = Arc::new(Vec::new());
        state.status = crate::i18n::text(
            "ui-plugin-updated-refreshing-service-accounts-73de5e",
            "插件已更新，正在刷新音乐服务账号状态…",
        )
        .into();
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
    state.status = crate::i18n::text(
        "ui-loading-services-accounts-and-permissions-65b667",
        "正在读取音乐服务、账号与权限状态…",
    )
    .into();
    if state.generation != generation {
        state.loaded = false;
        state.services = Arc::new(Vec::new());
    }
    true
}

fn complete_refresh(
    generation: u64,
    session_generation: u64,
    result: Result<Vec<PluginServiceSummary>>,
) {
    let current_generation = runtime_ports::package_mutation_generation();
    let Ok(mut state) = state().lock() else {
        return;
    };
    state.loading = false;
    if current_generation != generation
        || session_generation != crate::plugin::host::sessions::generation()
    {
        state.loaded = false;
        state.generation = current_generation;
        state.services = Arc::new(Vec::new());
        state.status = "插件或会话在读取期间已更新，旧快照已丢弃".into();
        return;
    }

    state.generation = generation;
    state.session_generation = session_generation;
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
    let session_generation = crate::plugin::host::sessions::generation();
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
            complete_refresh(generation, session_generation, result);
            this.sync_online_service_state(cx);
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
        state.action_status = crate::i18n::text(
            "ui-plugin-updated-refresh-account-status-and-tr-f56d07",
            "插件已更新，请刷新账号状态后重试",
        )
        .into();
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
    if !begin_action(
        generation,
        crate::i18n::text(
            "ui-signing-out-and-clearing-local-credentials-688dd0",
            "正在退出账号并撤销 Host 凭据…",
        ),
    ) {
        cx.notify();
        return;
    }
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        let frontend = frontend::global().ok_or_else(|| {
            anyhow!(crate::i18n::text(
                "ui-service-plugin-frontend-is-not-initialized-fcd071",
                "插件服务前端尚未初始化"
            ))
        })?;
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

fn remove_account_action(
    plugin_id: String,
    provider_id: String,
    account_id: String,
    generation: u64,
    cx: &mut Context<MusicApp>,
) {
    if !begin_action(
        generation,
        crate::i18n::text(
            "ui-removing-account-and-clearing-credentials-0aecea",
            "正在移除账号并清理凭据…",
        ),
    ) {
        cx.notify();
        return;
    }
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        tokio::task::spawn_blocking(move || {
            let frontend = frontend::global().ok_or_else(|| {
                anyhow!(crate::i18n::text(
                    "ui-service-plugin-frontend-is-not-initialized-fcd071",
                    "插件服务前端尚未初始化"
                ))
            })?;
            frontend.remove_account_by_id(&plugin_id, &provider_id, &account_id)?;
            Ok::<_, anyhow::Error>(
                crate::i18n::text(
                    "ui-account-removed-and-credentials-cleared-d88d44",
                    "账号已彻底移除并清理凭据",
                )
                .to_string(),
            )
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
    if !begin_action(
        generation,
        crate::i18n::text(
            "ui-signing-out-of-all-accounts-for-this-provide-a207d8",
            "正在退出该 Provider 的全部账号并撤销凭据…",
        ),
    ) {
        cx.notify();
        return;
    }
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        let frontend = frontend::global().ok_or_else(|| {
            anyhow!(crate::i18n::text(
                "ui-service-plugin-frontend-is-not-initialized-fcd071",
                "插件服务前端尚未初始化"
            ))
        })?;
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
    if !begin_action(
        generation,
        crate::i18n::text(
            "ui-signing-out-of-all-accounts-for-this-plugin-04bf5f",
            "正在退出该插件的全部账号并撤销凭据…",
        ),
    ) {
        cx.notify();
        return;
    }
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        let frontend = frontend::global().ok_or_else(|| {
            anyhow!(crate::i18n::text(
                "ui-service-plugin-frontend-is-not-initialized-fcd071",
                "插件服务前端尚未初始化"
            ))
        })?;
        let result = frontend.logout_plugin_all(&plugin_id).await?;
        Ok::<_, anyhow::Error>(summarize_bulk_logout(
            crate::i18n::text("ui-plugin-e806fb", "插件"),
            &result,
        ))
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

pub(super) fn render(app: &MusicApp, cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    use crate::i18n::text;
    let generation = runtime_ports::package_mutation_generation();
    let (initial, should_refresh) = snapshot_for_generation(generation);
    if should_refresh {
        refresh_services(cx);
    }
    let current = state().lock().map(|state| state.clone()).unwrap_or(initial);
    let busy = current.loading || current.action_in_flight || app.service_account_switch.is_busy();
    let selected = app
        .online_route
        .as_ref()
        .filter(|_| app.online_authenticated);
    let has_services = current
        .services
        .iter()
        .any(|service| service.enabled && !service.providers.is_empty());
    let mut providers = div()
        .flex()
        .flex_col()
        .rounded_xl()
        .border_1()
        .border_color(theme::border_hairline())
        .bg(theme::bg_card());
    let mut details = None;
    let open = app.service_account_details.open_route();
    let mut first = true;
    for service in current.services.iter() {
        for provider in &service.providers {
            if let Some(route) = open.filter(|r| {
                service.enabled
                    && r.plugin_id == service.plugin_id
                    && r.provider_id == provider.provider_id
            }) && let Some(account) = provider.accounts.iter().find(|a| {
                a.account_id == route.account_id
                    && a.state == PluginAccountSessionStatus::Authenticated
            }) {
                details = app
                    .service_account_details
                    .panel(&account.display_name, &provider.display_name);
            }
            if !first {
                providers = providers.child(div().mx_4().h(px(1.0)).bg(theme::border_hairline()));
            }
            first = false;
            providers = providers.child(provider_group(
                service,
                provider,
                selected,
                busy,
                generation,
                &app.service_account_details,
                cx,
            ));
        }
    }
    if !current
        .services
        .iter()
        .any(|service| !service.providers.is_empty())
    {
        providers = providers.child(
            div()
                .p_5()
                .rounded_xl()
                .border_1()
                .border_color(theme::border_card())
                .bg(theme::bg_card())
                .flex()
                .flex_col()
                .items_start()
                .gap_3()
                .child(div().text_sm().text_color(theme::text_secondary()).child(
                    if current.loading {
                        text("ui-loading-music-services-53c907", "正在读取音乐服务…")
                    } else {
                        text("service-page-empty", "还没有音乐平台，可到插件中心添加。")
                    },
                ))
                .when(!current.loading, |container| {
                    container.child(refresh_button(
                        false,
                        text("ui-plugins-b1e126", "插件中心"),
                        cx.listener(|app, _, _, cx| {
                            app.show_settings_workspace(super::SettingsWorkspace::Plugins, cx)
                        }),
                    ))
                }),
        );
    }

    let notice = if app.service_account_switch.is_busy() {
        Some((
            text("sidebar-service-switching", "正在切换账号…").to_owned(),
            false,
        ))
    } else if app.service_account_switch.failed() {
        Some((
            text("sidebar-service-switch-error", "未能切换，当前账号未更改").to_owned(),
            true,
        ))
    } else if !current.action_status.is_empty() {
        Some((
            current.action_status.clone(),
            status_is_error(&current.action_status),
        ))
    } else if status_is_error(&current.status) {
        Some((current.status.clone(), true))
    } else {
        None
    };

    div()
        .id("service-accounts-scroll")
        .size_full()
        .overflow_y_scroll()
        .bg(theme::bg_canvas())
        .px_7()
        .pt_6()
        .pb(px(110.0))
        .child(
            div()
                .max_w(px(900.0))
                .mx_auto()
                .flex()
                .flex_col()
                .gap_5()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_2xl()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(theme::text_primary())
                                        .child(text("service-page-title", "账号管理")),
                                )
                                .child(div().text_sm().text_color(theme::text_secondary()).child(
                                    text(
                                        "service-page-description",
                                        "在这里切换和管理音乐账号。切换不会打断正在播放的歌曲。",
                                    ),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .children(has_services.then(|| {
                                    refresh_button(
                                        busy,
                                        text("ui-add-account-91af6e", "添加账号"),
                                        cx.listener(|app, _, _, cx| {
                                            app.open_modal(
                                                crate::ui::components::GlobalModal::ServiceAuth,
                                                cx,
                                            )
                                        }),
                                    )
                                }))
                                .child(refresh_button(
                                    busy,
                                    text("ui-refresh-status-802a40", "刷新状态"),
                                    cx.listener(|_, _, _, cx| refresh_services(cx)),
                                )),
                        ),
                )
                .children(notice.map(|(message, failed)| {
                    div()
                        .rounded_md()
                        .bg(theme::bg_hover())
                        .px_3()
                        .py_2()
                        .text_xs()
                        .text_color(if failed {
                            theme::ACCENT_RED.into()
                        } else {
                            theme::text_secondary()
                        })
                        .child(message)
                }))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .gap_4()
                        .child(providers.flex_basis(px(410.0)).flex_grow().min_w(px(0.0)))
                        .children(has_services.then(|| {
                            details.unwrap_or_else(crate::ui::service_account_details::empty_panel)
                        })),
                ),
        )
        .into_any_element()
}

fn provider_group(
    service: &PluginServiceSummary,
    provider: &PluginProviderSummary,
    selected: Option<&crate::plugin::abi::PluginRoute>,
    busy: bool,
    generation: u64,
    details: &crate::ui::service_account_details::AccountDetails,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    use crate::i18n::text;
    use crate::ui::service_account_switch::same_account;

    let mut group = div()
        .id(gpui::SharedString::from(format!(
            "service-group:{}:{}",
            service.plugin_id, provider.provider_id
        )))
        .px_4()
        .py_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .truncate()
                                .text_base()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme::text_primary())
                                .child(provider.display_name.clone()),
                        )
                        .children((!service.enabled).then(|| enabled_badge(false))),
                )
                .children(
                    (service.enabled
                        && provider.accounts.is_empty()
                        && !provider.auth_methods.is_empty())
                    .then(|| {
                        action_button(
                            text("ui-add-account-91af6e", "添加账号"),
                            busy,
                            cx.listener(|app, _, _, cx| {
                                app.open_modal(crate::ui::components::GlobalModal::ServiceAuth, cx);
                            }),
                        )
                    }),
                ),
        );
    if provider.accounts.is_empty() {
        return group
            .child(
                div()
                    .py_1()
                    .text_sm()
                    .text_color(theme::text_tertiary())
                    .child(text("service-page-no-accounts", "未添加账号")),
            )
            .into_any_element();
    }

    for account in &provider.accounts {
        let route = crate::plugin::abi::PluginRoute {
            plugin_id: service.plugin_id.clone(),
            provider_id: provider.provider_id.clone(),
            account_id: account.account_id.clone(),
            priority: account.priority,
            is_default: account.is_default,
        };
        let current = service.enabled
            && account.state == PluginAccountSessionStatus::Authenticated
            && selected.is_some_and(|active| same_account(&route, active));
        let can_switch = service.enabled
            && !current
            && account.state == PluginAccountSessionStatus::Authenticated;
        let signed_out = account.state == PluginAccountSessionStatus::LoggedOut;
        let removal = route.clone();
        let action = action_button(
            if signed_out {
                text("ui-remove-account-f83faa", "移除账号")
            } else {
                text("ui-sign-out-498e1d", "退出")
            },
            busy,
            cx.listener(move |_, _, _, cx| {
                if signed_out {
                    remove_account_action(
                        removal.plugin_id.clone(),
                        removal.provider_id.clone(),
                        removal.account_id.clone(),
                        generation,
                        cx,
                    );
                } else {
                    logout_account_action(
                        removal.plugin_id.clone(),
                        removal.provider_id.clone(),
                        removal.account_id.clone(),
                        generation,
                        cx,
                    );
                }
            }),
        );
        let avatar = crate::ui::image_cache::render_remote_avatar(
            account
                .avatar_url
                .as_deref()
                .filter(|_| service.enabled && !signed_out),
            32.0,
            false,
            cx,
        );
        let details_route = route.clone();
        let details_open = details.is_open(&route);
        let can_view = service.enabled
            && account.state == PluginAccountSessionStatus::Authenticated
            && account
                .capabilities
                .contains(&PluginCapability::UserProfile);
        group = group.child(
            div()
                .id(gpui::SharedString::from(format!(
                    "service-account:{}:{}:{}",
                    route.plugin_id, route.provider_id, route.account_id
                )))
                .min_w(px(0.0))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .flex_wrap()
                .px_3()
                .py_2()
                .rounded_lg()
                .when(details_open, |row| row.bg(theme::bg_hover()))
                .when(can_view && !busy, |row| {
                    row.cursor_pointer()
                        .hover(|style| style.bg(theme::bg_hover()))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            crate::ui::service_account_details::select(
                                app,
                                details_route.clone(),
                                cx,
                            );
                        }))
                })
                .child(
                    div()
                        .min_w(px(0.0))
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(avatar)
                        .child(
                            div()
                                .min_w(px(0.0))
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(theme::text_primary())
                                        .child(account.display_name.clone()),
                                )
                                .child(div().flex().items_center().gap_1().child(if current {
                                    small_badge(text("service-page-active", "当前使用"))
                                } else {
                                    session_badge(account.state)
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .children(can_switch.then(|| {
                            action_button(
                                text("sidebar-service-use-account", "使用此账号"),
                                busy,
                                cx.listener(move |app, _, _, cx| {
                                    crate::ui::service_account_switch::select_account(
                                        app,
                                        route.clone(),
                                        cx,
                                    )
                                }),
                            )
                        }))
                        .child(action),
                ),
        );
    }
    group.into_any_element()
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
        .child(if enabled {
            crate::i18n::text("ui-enabled-dfb802", "已启用")
        } else {
            crate::i18n::text("ui-disabled-bc5a87", "已禁用")
        })
        .into_any_element()
}

fn session_badge(status: PluginAccountSessionStatus) -> gpui::AnyElement {
    let (label, background, text) = match status {
        PluginAccountSessionStatus::Authenticated => (
            crate::i18n::text("ui-authenticated-9a6463", "已认证"),
            theme::success_tint(0.12),
            theme::success_fg(),
        ),
        PluginAccountSessionStatus::PendingValidation => (
            crate::i18n::text("ui-pending-validation-76a2e8", "待验证"),
            theme::warning_tint(0.14),
            theme::warning_fg(),
        ),
        PluginAccountSessionStatus::Expired => (
            crate::i18n::text("ui-expired-2fe0e3", "已过期"),
            theme::error_tint(0.12),
            theme::ACCENT_RED.into(),
        ),
        PluginAccountSessionStatus::LoggedOut => (
            crate::i18n::text("ui-signed-out-899df7", "已退出"),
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
    F: Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let button = div()
        .id(label)
        .flex_none()
        .px_2()
        .py(px(6.0))
        .rounded_md()
        .text_xs()
        .text_color(theme::text_secondary())
        .child(label);
    if disabled {
        button
            .opacity(0.40)
            .on_click(|_, _, cx| cx.stop_propagation())
            .into_any_element()
    } else {
        button
            .cursor_pointer()
            .hover(|style| style.bg(theme::bg_hover()))
            .active(|style| style.scale(0.98))
            .on_click(move |event, window, cx| {
                // Account actions are not profile selections.
                cx.stop_propagation();
                on_press(event, window, cx);
            })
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
    status.contains(crate::i18n::text("ui-failed-28384d", "失败"))
        || status.contains(crate::i18n::text("ui-error-428fb8", "异常"))
        || status.contains(crate::i18n::text("ui-unconfirmed-c098e8", "未确认"))
        || status.contains(crate::i18n::text("ui-discarded-ba23ce", "已丢弃"))
}

fn capability_list(capabilities: &[PluginCapability]) -> String {
    if capabilities.is_empty() {
        return "无".into();
    }
    capabilities
        .iter()
        .map(|capability| match capability {
            PluginCapability::Authentication => {
                crate::i18n::text("ui-authentication-d2d648", "认证")
            }
            PluginCapability::Search => crate::i18n::text("ui-search-44ce7a", "搜索"),
            PluginCapability::Metadata => crate::i18n::text("ui-metadata-aeae1c", "元数据"),
            PluginCapability::Lyrics => crate::i18n::text("ui-lyrics-9dbfa9", "歌词"),
            PluginCapability::Artwork => crate::i18n::text("ui-artwork-ccbb5e", "封面"),
            PluginCapability::Streaming => crate::i18n::text("ui-streaming-4300c9", "串流"),
            PluginCapability::Playlists => crate::i18n::text("ui-playlist-473e57", "歌单"),
            PluginCapability::MediaCollections => {
                crate::i18n::text("ui-media-collections-71bb64", "媒体收藏")
            }
            PluginCapability::CloudLibrary => {
                crate::i18n::text("ui-cloud-library-c1b200", "云曲库")
            }
            PluginCapability::Recommendations => {
                crate::i18n::text("ui-recommendations-1452de", "推荐")
            }
            PluginCapability::Recognition => crate::i18n::text("ui-recognition-d11889", "识别"),
            PluginCapability::UserProfile => {
                crate::i18n::text("ui-user-profile-d2ff54", "用户资料")
            }
            PluginCapability::LikeSync => crate::i18n::text("ui-sync-favorites-ec5267", "喜欢同步"),
            PluginCapability::PlaybackEvents => {
                crate::i18n::text("ui-playback-events-9e00c0", "播放事件")
            }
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
            AuthMethod::QrCode => crate::i18n::text("ui-qr-code-9b1cd3", "二维码"),
            AuthMethod::BrowserOAuth => {
                crate::i18n::text("ui-browser-oauth-bd4d4e", "浏览器 OAuth")
            }
            AuthMethod::DeviceCode => crate::i18n::text("ui-device-code-78ebef", "设备码"),
            AuthMethod::CookieImport => {
                crate::i18n::text("ui-import-cookies-4e16b1", "Cookie 导入")
            }
            AuthMethod::CustomForm => crate::i18n::text("ui-host-form-5705f6", "Host 表单"),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}
