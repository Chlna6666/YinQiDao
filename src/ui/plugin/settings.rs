use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Result, anyhow};
use gpui::{Context, IntoElement, SharedString, div, prelude::*, px};
use gpui_tokio::Tokio;

use crate::plugin::management::{self, PluginSummary};

use super::{shell::MusicApp, theme};

#[derive(Clone, Debug, Default)]
struct PluginSettingsSnapshot {
    loading: bool,
    operation_in_flight: bool,
    loaded: bool,
    plugins: Arc<Vec<PluginSummary>>,
    status: String,
    pending_uninstall: Option<String>,
}

static PLUGIN_SETTINGS_STATE: OnceLock<Mutex<PluginSettingsSnapshot>> = OnceLock::new();

fn state() -> &'static Mutex<PluginSettingsSnapshot> {
    PLUGIN_SETTINGS_STATE.get_or_init(|| Mutex::new(PluginSettingsSnapshot::default()))
}

fn snapshot() -> PluginSettingsSnapshot {
    state()
        .lock()
        .map(|state| state.clone())
        .unwrap_or_default()
}

fn begin_refresh() -> bool {
    let Ok(mut state) = state().lock() else {
        return false;
    };
    if state.loading || state.operation_in_flight {
        return false;
    }
    state.loading = true;
    true
}

fn complete_refresh(result: Result<Vec<PluginSummary>>) {
    let Ok(mut state) = state().lock() else {
        return;
    };
    state.loading = false;
    state.loaded = true;
    match result {
        Ok(plugins) => {
            state.plugins = Arc::new(plugins);
            if state.status.is_empty() {
                state.status = crate::i18n::text("ui-plugin-list-is-up-to-date-60e381", "插件列表已同步").into();
            }
        }
        Err(error) => state.status = format!("读取插件列表失败：{error:#}"),
    }
}

fn refresh_plugins(cx: &mut Context<MusicApp>) {
    if !begin_refresh() {
        return;
    }
    let task = Tokio::spawn_result(cx, async move {
        tokio::task::spawn_blocking(management::list_installed)
            .await
            .map_err(|_| anyhow!("插件列表任务异常退出"))?
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        this.update(cx, |_this, cx| {
            complete_refresh(result);
            cx.notify();
        })?;
        Ok(())
    })
    .detach();
}

fn begin_operation(status: impl Into<String>) -> bool {
    let Ok(mut state) = state().lock() else {
        return false;
    };
    if state.operation_in_flight {
        return false;
    }
    state.operation_in_flight = true;
    state.loading = false;
    state.status = status.into();
    true
}

fn complete_operation(result: Result<(String, Vec<PluginSummary>)>) {
    let Ok(mut state) = state().lock() else {
        return;
    };
    state.operation_in_flight = false;
    state.loaded = true;
    state.pending_uninstall = None;
    match result {
        Ok((status, plugins)) => {
            state.status = status;
            state.plugins = Arc::new(plugins);
        }
        Err(error) => state.status = format!("插件操作失败：{error:#}"),
    }
}

fn import_plugin(cx: &mut Context<MusicApp>) {
    if !begin_operation("等待选择插件文件…") {
        return;
    }
    let selection = crate::ui::local_import::select_files(
        cx,
        crate::i18n::text("ui-choose-a-plugin-package-cf61fe", "选择插件文件"),
        "插件文件 (*.zip, *.wasm, *.toml)",
        &["zip", "wasm", "toml"],
        false,
    );
    let task = Tokio::spawn_result(cx, async move {
        let picked = selection.await?.and_then(|files| files.into_iter().next());
        let Some(path) = picked else {
            return Ok::<_, anyhow::Error>(None);
        };
        let candidate = tokio::task::spawn_blocking(move || management::inspect_plugin_file(&path))
            .await
            .map_err(|_| anyhow!("插件预检任务异常退出"))??;
        Ok(Some(candidate))
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        this.update(cx, |this_app, cx| {
            let Ok(mut state) = state().lock() else {
                return;
            };
            state.operation_in_flight = false;
            match result {
                Ok(Some(candidate)) => {
                    state.status = format!("请确认是否导入插件 {}", candidate.name);
                    this_app.open_modal(
                        super::components::modal::GlobalModal::PluginImport(Box::new(candidate)),
                        cx,
                    );
                }
                Ok(None) => {
                    state.status = "已取消选择插件文件".into();
                }
                Err(err) => {
                    state.status = format!("插件预检失败：{err:#}");
                }
            }
            cx.notify();
        })?;
        Ok(())
    })
    .detach();
}

pub(crate) fn confirm_import(
    candidate: management::PluginImportCandidate,
    cx: &mut Context<MusicApp>,
) {
    let plugin_id = candidate.plugin_id.clone();
    let action_verb = match &candidate.install_status {
        management::PluginInstallStatus::NewInstall => crate::i18n::text("ui-import-576d81", "导入"),
        management::PluginInstallStatus::Upgrade { .. } => "升级",
        management::PluginInstallStatus::SameVersion { .. } => "覆盖",
        management::PluginInstallStatus::Downgrade { .. } => "降级导入",
    };
    if !begin_operation(format!("正在{action_verb}插件 {plugin_id}…")) {
        return;
    }
    let task = Tokio::spawn_result(cx, async move {
        let imported =
            tokio::task::spawn_blocking(move || management::import_candidate(&candidate))
                .await
                .map_err(|_| anyhow!("插件导入任务异常退出"))??;
        let plugins = tokio::task::spawn_blocking(management::list_installed)
            .await
            .map_err(|_| anyhow!(crate::i18n::text("ui-the-plugin-refresh-task-failed-277dd3", "插件列表刷新任务异常退出")))??;
        let action = if imported.updated_existing {
            crate::i18n::text("ui-update-3055a0", "更新")
        } else {
            crate::i18n::text("ui-import-576d81", "导入")
        };
        let runtime_note = if imported.provider_runtime_refresh_pending {
            "；Provider/UI runtime 热替换未完成，旧运行时已安全停用，请重启应用恢复"
        } else {
            ""
        };
        Ok::<_, anyhow::Error>((
            format!(
                "插件 {} {}完成，版本 {}{}",
                imported.plugin_id, action, imported.version, runtime_note
            ),
            plugins,
        ))
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        this.update(cx, |_this, cx| {
            complete_operation(result);
            cx.notify();
        })?;
        Ok(())
    })
    .detach();
}

fn set_plugin_enabled(plugin_id: String, enabled: bool, cx: &mut Context<MusicApp>) {
    if !begin_operation(if enabled {
        crate::i18n::text("ui-enabling-plugin-fffae8", "正在启用插件…")
    } else {
        crate::i18n::text("ui-disabling-plugin-c21d64", "正在禁用插件…")
    }) {
        return;
    }
    let task = Tokio::spawn_result(cx, async move {
        let id_for_task = plugin_id.clone();
        let id_to_set = id_for_task.clone();
        let changed =
            tokio::task::spawn_blocking(move || management::set_enabled(&id_to_set, enabled))
                .await
                .map_err(|_| anyhow!("插件启停任务异常退出"))??;

        if enabled && changed {
            if let Some(frontend) = crate::plugin::frontend::global() {
                let _ = frontend.restore_plugin_accounts(&id_for_task).await;
            }
        }

        let plugins = tokio::task::spawn_blocking(management::list_installed)
            .await
            .map_err(|_| anyhow!(crate::i18n::text("ui-the-plugin-refresh-task-failed-277dd3", "插件列表刷新任务异常退出")))??;
        let action = if enabled { crate::i18n::text("ui-enable-f4f0ea", "启用") } else { crate::i18n::text("ui-disable-7df5c4", "禁用") };
        let status = if changed {
            format!("插件 {plugin_id} 已{action}")
        } else {
            format!("插件 {plugin_id} 已处于目标状态")
        };
        Ok::<_, anyhow::Error>((status, plugins, enabled, changed))
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        let (complete_arg, enabled_val, changed_val) = match result {
            Ok((status, plugins, enabled, changed)) => (Ok((status, plugins)), enabled, changed),
            Err(e) => (Err(e), false, false),
        };
        this.update(cx, |this, cx| {
            complete_operation(complete_arg);
            if changed_val {
                this.sync_online_service_state(cx);
                if enabled_val && this.online_authenticated {
                    this.refresh_online_recommendations(cx);
                }
            }
            cx.notify();
        })?;
        Ok(())
    })
    .detach();
}

fn request_uninstall(plugin_id: String, cx: &mut Context<MusicApp>) {
    let armed = {
        let Ok(mut state) = state().lock() else {
            return;
        };
        if state.operation_in_flight {
            return;
        }
        if state.pending_uninstall.as_deref() != Some(plugin_id.as_str()) {
            state.pending_uninstall = Some(plugin_id.clone());
            state.status = format!("再次点击“确认卸载”将删除插件 {plugin_id} 及其账号 Secret/权限");
            false
        } else {
            state.pending_uninstall = None;
            true
        }
    };
    if !armed {
        cx.notify();
        return;
    }
    if !begin_operation("正在卸载插件并回收资源…") {
        return;
    }
    let task = Tokio::spawn_result(cx, async move {
        let id_for_task = plugin_id.clone();
        let removed = tokio::task::spawn_blocking(move || management::uninstall(&id_for_task))
            .await
            .map_err(|_| anyhow!("插件卸载任务异常退出"))??;
        let plugins = tokio::task::spawn_blocking(management::list_installed)
            .await
            .map_err(|_| anyhow!(crate::i18n::text("ui-the-plugin-refresh-task-failed-277dd3", "插件列表刷新任务异常退出")))??;
        Ok::<_, anyhow::Error>((
            if removed {
                format!("插件 {plugin_id} 已卸载，Host 资源已进入自动回收链")
            } else {
                format!("插件 {plugin_id} 已不存在")
            },
            plugins,
        ))
    });
    cx.spawn(async move |this, cx| -> Result<()> {
        let result = task.await;
        this.update(cx, |_this, cx| {
            complete_operation(result);
            cx.notify();
        })?;
        Ok(())
    })
    .detach();
}

pub(super) fn render(_app: &MusicApp, cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    let current = snapshot();
    if !current.loaded && !current.loading && !current.operation_in_flight {
        refresh_plugins(cx);
    }
    let current = snapshot();

    let mobile = cfg!(target_os = "android");
    let mut list = div().flex().flex_col().when(!mobile, |list| list.gap_3())
        .when(mobile && !current.plugins.is_empty(), |list| {
            list.rounded_xl().overflow_hidden().bg(theme::bg_card())
        });
    if current.plugins.is_empty() {
        list = list.child(
            div()
                .p_5()
                .rounded_xl()
                .bg(theme::bg_card())
                .border_1()
                .border_color(theme::border_card())
                .text_sm()
                .text_color(theme::text_secondary())
                .child(if current.loading {
                    crate::i18n::text("ui-loading-plugins-9e23e4", "正在读取插件…")
                } else {
                    crate::i18n::text("ui-no-plugins-installed-select-import-plugin-an-acead9", "尚未安装插件。点击右上角“导入插件”选择 .wasm 插件或 plugin.toml 清单包进行导入。")
                }),
        );
    } else {
        for (index, plugin) in current.plugins.iter().cloned().enumerate() {
            list = list.child(plugin_card(plugin, &current, index > 0, cx));
        }
    }

    let scroll_content = div()
        .id("plugin-settings-scroll")
        .size_full()
        .overflow_y_scroll()
        .bg(theme::bg_canvas())
        .when(cfg!(target_os = "android"), |el| el.px_4())
        .when(!cfg!(target_os = "android"), |el| el.px_8())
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
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .when(mobile, |title| title.text_xl())
                                        .when(!mobile, |title| title.text_2xl())
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(theme::text_primary())
                                        .child(crate::i18n::text("ui-plugin-management-35fcbd", "插件管理")),
                                )
                                .children((!mobile).then(|| {
                                    div()
                                        .text_sm()
                                        .text_color(theme::text_secondary())
                                        .child(crate::i18n::text("ui-import-enable-disable-or-remove-music-servic-57120b", "管理已安装的音乐服务插件，支持导入、启用、禁用、卸载与账号认证。"))
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(action_button(
                                    "plugin-import",
                                    crate::i18n::text("ui-import-plugin-7a1b0c", "导入插件"),
                                    false,
                                    current.operation_in_flight,
                                    cx.listener(|_, _, _, cx| import_plugin(cx)),
                                ))
                                .child(action_button(
                                    "plugin-refresh-list",
                                    crate::i18n::text("ui-refresh-aee887", "刷新"),
                                    false,
                                    current.operation_in_flight || current.loading,
                                    cx.listener(|_, _, _, cx| refresh_plugins(cx)),
                                )),
                        ),
                )
                .child(list)
                .child(
                    div()
                        .text_xs()
                        .text_color(if current.status.starts_with("插件操作失败")
                            || current.status.starts_with("插件预检失败")
                            || current.status.starts_with("读取插件列表失败")
                        {
                            theme::ACCENT_RED
                        } else {
                            theme::text_tertiary()
                        })
                        .child(if current.status.is_empty() {
                            crate::i18n::text("ui-import-a-wasm-file-or-plugin-toml-package-pl-5c19e6", "支持导入 .wasm 插件文件或 plugin.toml 清单包；插件在沙盒环境中安全隔离运行。").to_string()
                        } else {
                            current.status.clone()
                        }),
                ),
        );

    scroll_content.into_any_element()
}

fn plugin_card(
    plugin: PluginSummary,
    state: &PluginSettingsSnapshot,
    separator: bool,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    let mobile = cfg!(target_os = "android");
    let plugin_id_for_toggle = plugin.plugin_id.clone();
    let target_enabled = !plugin.enabled;
    let plugin_id_for_remove = plugin.plugin_id.clone();
    let uninstall_armed = state.pending_uninstall.as_deref() == Some(plugin.plugin_id.as_str());

    div()
        .p_4()
        .when(!mobile, |card| card.rounded_xl().bg(theme::bg_card()).border_1().border_color(theme::border_card()))
        .when(mobile && separator, |row| row.border_t_1().border_color(theme::border_hairline()))
        .flex()
        .items_center()
        .justify_between()
        .when(mobile, |row| row.flex_col().items_start().gap_1())
        .when(!mobile, |row| row.gap_4())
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
                                .child(management::localized_plugin_name(&plugin.plugin_id, &plugin.name)),
                        )
                        .child(
                            div()
                                .px_2()
                                .py(px(2.0))
                                .rounded_full()
                                .bg(if plugin.enabled {
                                    theme::success_tint(0.12)
                                } else {
                                    theme::dark::scrim(0.05)
                                })
                                .text_xs()
                                .text_color(if plugin.enabled {
                                    theme::success_fg()
                                } else {
                                    theme::text_tertiary().into()
                                })
                                .child(if plugin.enabled {
                                    crate::i18n::text("ui-enabled-dfb802","已启用")
                                } else {
                                    crate::i18n::text("ui-disabled-bc5a87","已禁用")
                                }),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_secondary())
                        .child(if mobile {
                            format!("v{}", plugin.version)
                        } else {
                            format!("{} · v{}", plugin.plugin_id, plugin.version)
                        }),
                )
                .children((!mobile).then(|| {
                    div()
                        .text_xs()
                        .text_color(theme::text_tertiary())
                        .child(format!(
                            "Provider {} · 网络域 {}",
                            plugin.provider_count, plugin.network_domain_count
                        ))
                })),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .when(cfg!(target_os = "android"), |el| el.w_full().flex_wrap())
                .gap_2()
                .children((plugin.enabled && plugin.provider_count > 0).then(|| {
                    action_button(
                        SharedString::from(format!("plugin-auth-{}", plugin.plugin_id)),
                        crate::i18n::text("ui-account-sign-in-edd855","账号认证"),
                        false,
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.show_settings_workspace(
                                super::settings::SettingsWorkspace::Authentication,
                                cx,
                            );
                        }),
                    )
                }))
                .child(action_button(
                    SharedString::from(format!("plugin-toggle-{}", plugin.plugin_id)),
                    if plugin.enabled { crate::i18n::text("ui-disable-7df5c4", "禁用") } else { crate::i18n::text("ui-enable-f4f0ea", "启用") },
                    false,
                    state.operation_in_flight,
                    cx.listener(move |_, _, _, cx| {
                        set_plugin_enabled(plugin_id_for_toggle.clone(), target_enabled, cx)
                    }),
                ))
                .child(action_button(
                    SharedString::from(format!("plugin-uninstall-{}", plugin.plugin_id)),
                    if uninstall_armed {
                        crate::i18n::text("ui-confirm-uninstall-4fec20", "确认卸载")
                    } else {
                        crate::i18n::text("ui-uninstall-06bc14", "卸载")
                    },
                    true,
                    state.operation_in_flight,
                    cx.listener(move |_, _, _, cx| {
                        request_uninstall(plugin_id_for_remove.clone(), cx)
                    }),
                )),
        )
        .into_any_element()
}

fn action_button<I, F>(
    id: I,
    label: &'static str,
    danger: bool,
    disabled: bool,
    on_press: F,
) -> gpui::AnyElement
where
    I: Into<gpui::ElementId>,
    F: Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let id = id.into();
    let mobile = cfg!(target_os = "android");
    let primary = mobile && id == gpui::ElementId::from("plugin-import");
    let text = if primary {
        gpui::rgb(0xff_ff_ff)
    } else if danger {
        theme::ACCENT_RED
    } else {
        theme::text_primary()
    };
    let button = div()
        .id(id)
        .px_3()
        .text_sm()
        .text_color(text)
        .when(mobile, |button| {
            button.min_h(px(44.0)).flex().items_center().justify_center().rounded_full()
        })
        .when(primary, |button| button.bg(theme::ACCENT_RED))
        .when(!mobile, |button| {
            button.py_2().rounded_lg().border_1().border_color(theme::border_card())
                .bg(if danger { theme::accent_red_muted() } else { theme::bg_canvas().into() })
        })
        .child(label);
    if disabled {
        button.opacity(0.45).into_any_element()
    } else {
        button
            .cursor_pointer()
            .when(!mobile, |button| button.hover(|style| style.bg(theme::bg_hover())).active(|style| style.scale(0.98)))
            .when(mobile, |button| button.active(|style| style.opacity(0.78)))
            .on_mouse_down(gpui::MouseButton::Left, on_press)
            .into_any_element()
    }
}
