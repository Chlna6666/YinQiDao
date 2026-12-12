//! First-run setup; no scan, network grant, or sign-in before the corresponding action.
use gpui::{
    AnyElement, App, Context, FocusHandle, FontWeight, IntoElement, Window, div, prelude::*, px,
};
use gpui_tokio::Tokio;
use lucide_gpui::icon;

use super::{MusicApp, theme};
use crate::{
    i18n::{Language, text as tr},
    model::AppPage,
    plugin::management::{self, BuiltinPlugin, BuiltinPluginStatus},
    settings::AppearancePreference,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Step {
    #[default]
    Welcome,
    Local,
    Online,
    Appearance,
    Ready,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Intent {
    #[default]
    Explore,
    Local,
    Online,
}

#[derive(Default)]
pub(super) struct Session {
    step: Step,
    intent: Intent,
    focus: Option<FocusHandle>,
    busy: bool,
    fetched: bool,
    services: Vec<Service>,
    error: bool,
    report_import_result: bool,
}

struct Service {
    plugin: BuiltinPlugin,
    status: anyhow::Result<BuiltinPluginStatus>,
    domains: Vec<String>,
    allowed: bool,
}

impl Session {
    fn previous(&mut self) {
        self.step = match self.step {
            Step::Welcome | Step::Local | Step::Online => Step::Welcome,
            Step::Appearance => match self.intent {
                Intent::Explore => Step::Welcome,
                Intent::Local => Step::Local,
                Intent::Online => Step::Online,
            },
            Step::Ready => Step::Appearance,
        };
    }

    fn start(&mut self, intent: Intent) {
        self.intent = intent;
        self.step = match intent {
            Intent::Explore => Step::Appearance,
            Intent::Local => Step::Local,
            Intent::Online => Step::Online,
        };
    }

    fn waiting(&self, scanning: bool) -> bool {
        self.busy || scanning
    }
}

#[derive(Clone, Copy)]
enum ServiceAction {
    Load,
    Install(BuiltinPlugin),
    Allow(BuiltinPlugin),
}

fn services(app: &mut MusicApp, action: ServiceAction, cx: &mut Context<MusicApp>) {
    let Some(session) = app.onboarding.as_mut() else {
        return;
    };
    if session.busy {
        return;
    }
    let selected_domains = match action {
        ServiceAction::Allow(plugin) => session
            .services
            .iter()
            .find(|s| s.plugin == plugin)
            .map(|s| s.domains.clone())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if matches!(action, ServiceAction::Allow(_)) && selected_domains.is_empty() {
        return;
    }
    session.busy = true;
    session.error = false;
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        tokio::task::spawn_blocking(move || {
            let outcome = match action {
                ServiceAction::Load => Ok(()),
                ServiceAction::Install(plugin) => {
                    management::install_builtin_plugin(plugin).map(|_| ())
                }
                ServiceAction::Allow(plugin) => {
                    management::authorize_builtin_plugin_network(plugin, &selected_domains)
                }
            };
            if let Err(error) = &outcome {
                tracing::warn!(%error, "onboarding plugin action did not finish");
            }
            let rows = [BuiltinPlugin::Netease, BuiltinPlugin::QqMusic]
                .into_iter()
                .map(|plugin| {
                    let status = management::builtin_plugin_status(plugin);
                    if let Err(error) = &status {
                        tracing::warn!(%error, "could not inspect onboarding plugin");
                    }
                    let domains =
                        management::builtin_plugin_network_domains(plugin).unwrap_or_default();
                    let allowed = !domains.is_empty()
                        && crate::plugin::host::permissions::global().is_some_and(|store| {
                            store.read().is_ok_and(|state| {
                                state.grant_for(plugin.plugin_id()).is_some_and(|grant| {
                                    domains
                                        .iter()
                                        .all(|domain| grant.network_domains.contains(domain))
                                })
                            })
                        });
                    Service {
                        plugin,
                        status,
                        domains,
                        allowed,
                    }
                })
                .collect::<Vec<_>>();
            Ok((rows, outcome.is_err()))
        })
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?
    });
    cx.spawn(async move |this, cx| {
        let result = task.await;
        let _ = this.update(cx, |app, cx| {
            if let Some(session) = app.onboarding.as_mut() {
                session.busy = false;
                session.fetched = true;
                match result {
                    Ok((rows, failed)) => {
                        session.services = rows;
                        session.error = failed;
                    }
                    Err(_) => {
                        session.error = true;
                    }
                }
                cx.notify();
            }
        });
    })
    .detach();
}

fn change_language(
    app: &mut MusicApp,
    language: Language,
    window: &mut Window,
    cx: &mut Context<MusicApp>,
) {
    if app.config.interface_language == language {
        return;
    }
    if let Err(error) = crate::i18n::apply(language) {
        tracing::warn!(%error, "onboarding language unchanged");
        return;
    }
    app.config.interface_language = language;
    app.save_config();
    window.set_title(tr("app-name", "音栖岛"));
    crate::desktop::refresh_language(cx);
    crate::desktop::refresh_taskbar(app, cx);
    cx.notify();
}

pub(super) fn render(
    app: &mut MusicApp,
    window: &mut Window,
    cx: &mut Context<MusicApp>,
) -> AnyElement {
    let session = app
        .onboarding
        .as_mut()
        .expect("render only with active onboarding");
    if session.focus.is_none() {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        session.focus = Some(focus);
    }
    let focus = session.focus.as_ref().expect("assigned").clone();
    let step = session.step;
    let intent = session.intent;
    let waiting = session.waiting(app.scan_in_progress);
    let step_count = if intent == Intent::Explore { 3 } else { 4 };
    let index = match step {
        Step::Welcome => 1,
        Step::Local | Step::Online => 2,
        Step::Appearance => step_count - 1,
        Step::Ready => step_count,
    };
    let (title, description) = match step {
        Step::Welcome => (
            tr("on-welcome", "欢迎来到音栖岛"),
            tr(
                "on-welcome-body",
                "从你想听的音乐开始。所有选择都能在设置里改。",
            ),
        ),
        Step::Local => (
            tr("on-local", "导入本地音乐"),
            if cfg!(target_os = "android") {
                if crate::i18n::locale_tag() == "en" {
                    "Choose audio files. Copies are stored on this device; the originals are unchanged."
                } else {
                    "请选择要收录的音频文件。副本保存在设备上，不会移动或上传原文件。"
                }
            } else {
                tr("on-local-body", "选择几首音频，或导入整个音乐文件夹。不会移动或上传原文件。")
            },
        ),
        Step::Online => (
            tr("on-online", "连接在线音乐"),
            tr(
                "on-online-body",
                "按需安装随应用提供的服务插件。不自动联网、不自动登录。",
            ),
        ),
        Step::Appearance => (
            tr("on-look", "调整外观和语言"),
            tr("on-look-body", "这里会即时预览。也可以保持跟随系统。"),
        ),
        Step::Ready => (
            tr("on-ready", "准备好听音乐了"),
            tr("on-ready-body", "以后可在偏好设置里重新打开引导。"),
        ),
    };
    let body = match step {
        Step::Welcome => div()
            .flex()
            .flex_col()
            .gap_3()
            .children(
                [
                    (
                        "on-local-start",
                        icon!(folder),
                        tr("on-local-start", "听本地音乐"),
                        Intent::Local,
                    ),
                    (
                        "on-online-start",
                        icon!(headphones),
                        tr("on-online-start", "听在线音乐"),
                        Intent::Online,
                    ),
                    (
                        "on-explore-start",
                        icon!(sparkles),
                        tr("on-explore-start", "先看看"),
                        Intent::Explore,
                    ),
                ]
                .into_iter()
                .map(|(id, glyph, label, intent)| {
                    button(
                        id,
                        Some(glyph),
                        label,
                        false,
                        true,
                        cx.listener(move |app, _, _, cx| {
                            if let Some(session) = app.onboarding.as_mut() {
                                session.start(intent);
                            }
                            if intent == Intent::Online
                                && app.onboarding.as_ref().is_some_and(|s| !s.fetched)
                            {
                                services(app, ServiceAction::Load, cx);
                            }
                            cx.notify();
                        }),
                    )
                }),
            )
            .into_any_element(),
        Step::Local => div()
            .flex()
            .flex_col()
            .gap_3()
            .child(button(
                "on-pick-files",
                Some(icon!(file_music)),
                tr("on-pick-files", "选择音频文件"),
                true,
                !waiting,
                cx.listener(|app, _, _, cx| {
                    if let Some(session) = app.onboarding.as_mut() {
                        session.report_import_result = true;
                    }
                    app.choose_audio_files(cx);
                    cx.notify();
                }),
            ))
            .children((!cfg!(target_os = "android")).then(|| button(
                "on-pick-folder",
                Some(icon!(folder)),
                tr("on-pick-folder", "选择音乐文件夹"),
                false,
                !waiting,
                cx.listener(|app, _, _, cx| {
                    if let Some(session) = app.onboarding.as_mut() {
                        session.report_import_result = true;
                    }
                    app.choose_folder(cx);
                    cx.notify();
                }),
            )))
            .children(session.report_import_result.then(|| {
                div()
                    .text_sm()
                    .text_color(theme::text_secondary())
                    .child(app.status.clone())
            }))
            .into_any_element(),
        Step::Online => {
            let busy = session.busy;
            let error = session.error;
            let mut cards = div().flex().flex_col().gap_2();
            for row in &session.services {
                let plugin = row.plugin;
                let name = plugin.name();
                let (id, allow_id) = match plugin {
                    BuiltinPlugin::Netease => ("on-install-ncm", "on-allow-ncm"),
                    BuiltinPlugin::QqMusic => ("on-install-qq", "on-allow-qq"),
                };
                let details = match &row.status {
                    Ok(BuiltinPluginStatus::Available) => button(
                        id,
                        None,
                        tr("on-plugin-install", "安装插件"),
                        true,
                        !busy,
                        cx.listener(move |app, _, _, cx| {
                            services(app, ServiceAction::Install(plugin), cx)
                        }),
                    ),
                    Ok(BuiltinPluginStatus::Installed { enabled: true, .. }) if row.allowed => {
                        div()
                            .text_sm()
                            .text_color(theme::success_fg())
                            .child(tr("on-plugin-connected", "已安装，已允许联网"))
                            .into_any_element()
                    }
                    Ok(BuiltinPluginStatus::Installed { enabled: true, .. })
                        if !row.domains.is_empty() =>
                    {
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::text_secondary())
                                    .child(row.domains.join(" · ")),
                            )
                            .child(button(
                                allow_id,
                                None,
                                tr("on-plugin-allow", "允许访问以上域名"),
                                false,
                                !busy,
                                cx.listener(move |app, _, _, cx| {
                                    services(app, ServiceAction::Allow(plugin), cx)
                                }),
                            ))
                            .into_any_element()
                    }
                    Ok(BuiltinPluginStatus::Installed { enabled: false, .. }) => div()
                        .text_sm()
                        .text_color(theme::text_secondary())
                        .child(tr("on-plugin-disabled", "已安装但已停用。原设置未更改。"))
                        .into_any_element(),
                    Ok(BuiltinPluginStatus::Installed { .. }) => div()
                        .text_sm()
                        .text_color(theme::text_secondary())
                        .child(tr(
                            "on-plugin-existing",
                            "保留已安装版本。可在插件管理中核对权限。",
                        ))
                        .into_any_element(),
                    Err(_) => div()
                        .text_sm()
                        .text_color(theme::warning_fg())
                        .child(tr(
                            "on-plugin-inspection-failed",
                            "无法读取插件状态。请重试。",
                        ))
                        .into_any_element(),
                    Ok(BuiltinPluginStatus::Unavailable) => div()
                        .text_sm()
                        .text_color(theme::text_secondary())
                        .child(tr(
                            "on-plugin-unavailable",
                            "此构建未包含安装包。可稍后手动导入。",
                        ))
                        .into_any_element(),
                };
                cards = cards.child(
                    div()
                        .p_3()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme::border_card())
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                        .child(details),
                );
            }
            if error || session.services.iter().any(|row| row.status.is_err()) {
                cards = cards.child(button(
                    "on-plugin-retry",
                    None,
                    tr("on-plugin-retry", "重新检查插件"),
                    false,
                    !busy,
                    cx.listener(|app, _, _, cx| services(app, ServiceAction::Load, cx)),
                ));
            }
            cards = cards.child(button(
                "on-plugin-manage",
                None,
                tr("on-plugin-manage", "去插件管理手动导入"),
                false,
                !busy,
                cx.listener(|app, _, _, cx| {
                    app.finish_onboarding(cx);
                    app.show_settings_workspace(super::settings::SettingsWorkspace::Plugins, cx);
                }),
            ));
            cards
                .children(busy.then(|| {
                    div()
                        .text_sm()
                        .text_color(theme::text_secondary())
                        .child(tr("on-working", "正在处理…"))
                }))
                .children(error.then(|| {
                    div().text_sm().text_color(theme::warning_fg()).child(tr(
                        "on-plugin-error",
                        "操作未完成。可重试或跳过，在偏好设置管理插件。",
                    ))
                }))
                .into_any_element()
        }
        Step::Appearance => {
            let appearance = app.config.appearance;
            let language = app.config.interface_language;
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("on-look-label", "主题")),
                )
                .child(appearance_buttons(appearance, cx))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("language-title", "应用语言")),
                )
                .child(
                    div().flex().flex_wrap().gap_2().children(
                        [
                            (
                                "on-lang-system",
                                Language::System,
                                tr("language-system", "跟随系统"),
                            ),
                            ("on-lang-zh", Language::Chinese, "简体中文"),
                            ("on-lang-en", Language::English, "English"),
                        ]
                        .into_iter()
                        .map(|(id, value, label)| {
                            button(
                                id,
                                None,
                                label,
                                value == language,
                                true,
                                cx.listener(move |app, _, window, cx| {
                                    change_language(app, value, window, cx)
                                }),
                            )
                        }),
                    ),
                )
                .into_any_element()
        }
        Step::Ready => div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(theme::text_secondary())
                    .child(match intent {
                        Intent::Explore => tr("on-ready-home", "进入发现页，之后随时添加音乐。"),
                        Intent::Local if app.tracks.is_empty() => tr(
                            "on-ready-empty",
                            "还没有导入曲目。你可以稍后从本地音乐页添加。",
                        ),
                        Intent::Local => tr("on-ready-local", "进入本地音乐，挑一首开始播放。"),
                        Intent::Online => tr("on-ready-online", "进入音乐服务页，需要时再登录。"),
                    }),
            )
            .into_any_element(),
    };

    let header = div()
        .h(px(48.))
        .flex_none()
        .flex()
        .items_center()
        .px_4()
        .justify_between()
        .window_control_area(gpui::WindowControlArea::Drag)
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(tr("app-name", "音栖岛")),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .window_control_area(gpui::WindowControlArea::Client)
                .when(cfg!(windows), |row| {
                    row.child(button(
                        "on-minimize",
                        Some(icon!(minus)),
                        tr("ui-minimize-22ce00", "最小化"),
                        false,
                        true,
                        |_, window, _| window.minimize_window(),
                    ))
                    .child(button(
                        "on-close",
                        Some(icon!(x)),
                        tr("ui-close-b3c8e6", "关闭"),
                        false,
                        !waiting,
                        |_, window, cx| crate::desktop::close(window, cx),
                    ))
                }),
        );

    div()
        .id("onboarding")
        .track_focus(&focus)
        .size_full()
        .flex()
        .flex_col()
        .bg(theme::bg_canvas())
        .text_color(theme::text_primary())
        .on_key_down(cx.listener(move |app, event: &gpui::KeyDownEvent, _, cx| {
            if event.keystroke.key == "escape" && !waiting {
                cx.stop_propagation();
                if step == Step::Welcome {
                    app.finish_onboarding(cx);
                } else if let Some(session) = app.onboarding.as_mut() {
                    session.previous();
                    cx.notify();
                }
            }
        }))
        .child(header)
        .child(
            div()
                .id("onboarding-scroll")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .px_6()
                .pb_5()
                .child(
                    div()
                        .w_full()
                        .max_w(px(560.))
                        .mx_auto()
                        .px_5()
                        .py_5()
                        .rounded_xl()
                        .border_1()
                        .border_color(theme::border_card())
                        .bg(theme::bg_card())
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(div().text_sm().text_color(theme::text_secondary()).child(
                            if step == Step::Welcome {
                                tr("on-first-run", "首次使用").to_owned()
                            } else {
                                format!("{index} / {step_count}")
                            },
                        ))
                        .child(div().text_2xl().font_weight(FontWeight::BOLD).child(title))
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme::text_secondary())
                                .child(description),
                        )
                        .child(body),
                ),
        )
        .child(
            div()
                .h(px(58.))
                .px_5()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .border_t_1()
                .border_color(theme::border_hairline())
                .bg(theme::bg_card())
                .child(button(
                    "on-skip",
                    None,
                    tr("on-skip", "跳过引导"),
                    false,
                    !waiting,
                    cx.listener(|app, _, _, cx| app.finish_onboarding(cx)),
                ))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .children((step != Step::Welcome).then(|| {
                            button(
                                "on-back",
                                None,
                                tr("on-back", "上一步"),
                                false,
                                !waiting,
                                cx.listener(|app, _, _, cx| {
                                    if let Some(s) = app.onboarding.as_mut() {
                                        s.previous();
                                        cx.notify();
                                    }
                                }),
                            )
                        }))
                        .children((step != Step::Welcome).then(|| {
                            button(
                                "on-next",
                                None,
                                if step == Step::Ready {
                                    tr("on-finish", "开始使用")
                                } else {
                                    tr("on-next", "继续")
                                },
                                true,
                                !waiting,
                                cx.listener(move |app, _, _, cx| {
                                    if step == Step::Ready {
                                        app.finish_onboarding(cx);
                                        match intent {
                                            Intent::Local => app.show_page(AppPage::Library, cx),
                                            Intent::Online => app.show_settings_workspace(
                                                super::settings::SettingsWorkspace::Services,
                                                cx,
                                            ),
                                            Intent::Explore => app.show_page(AppPage::Home, cx),
                                        }
                                    } else if let Some(session) = app.onboarding.as_mut() {
                                        session.step = if step == Step::Appearance {
                                            Step::Ready
                                        } else {
                                            Step::Appearance
                                        };
                                        cx.notify();
                                    }
                                }),
                            )
                        })),
                ),
        )
        .into_any_element()
}

pub(super) fn appearance_buttons(
    preference: AppearancePreference,
    cx: &Context<MusicApp>,
) -> impl IntoElement {
    div().flex().flex_wrap().gap_2().children(
        [
            (
                "appearance-system",
                AppearancePreference::System,
                tr("language-system", "跟随系统"),
            ),
            (
                "appearance-light",
                AppearancePreference::Light,
                tr("appearance-light", "浅色"),
            ),
            (
                "appearance-dark",
                AppearancePreference::Dark,
                tr("appearance-dark", "深色"),
            ),
        ]
        .into_iter()
        .map(|(id, value, label)| {
            button(
                id,
                None,
                label,
                value == preference,
                true,
                cx.listener(move |app, _, window, cx| app.set_appearance(value, window, cx)),
            )
        }),
    )
}

fn button(
    id: &'static str,
    glyph: Option<&'static str>,
    label: impl Into<gpui::SharedString>,
    primary: bool,
    enabled: bool,
    action: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let foreground = if primary {
        theme::TEXT_WHITE
    } else {
        theme::text_primary()
    };
    div()
        .id(id)
        .min_h(px(34.))
        .px_3()
        .rounded_md()
        .flex()
        .items_center()
        .gap_2()
        .font_weight(FontWeight::MEDIUM)
        .text_sm()
        .text_color(foreground)
        .bg(if primary {
            theme::ACCENT_RED.into()
        } else {
            theme::bg_hover()
        })
        .when(enabled, |b| {
            b.focusable()
                .tab_stop(true)
                .cursor_pointer()
                .focus(|b| b.border_1().border_color(theme::ACCENT_RED))
                .hover(|b| b.opacity(0.82))
                .on_click(action)
        })
        .when(!enabled, |b| b.opacity(0.45))
        .children(glyph.map(|source| theme::themed_icon(source, 16., foreground.into())))
        .child(label.into())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_and_online_setup_can_return_without_losing_the_choice() {
        for (intent, source) in [(Intent::Local, Step::Local), (Intent::Online, Step::Online)] {
            let mut session = Session::default();
            session.start(intent);
            assert_eq!(session.step, source);
            session.step = Step::Appearance;
            session.previous();
            assert_eq!(session.step, source);
            session.previous();
            assert_eq!(session.step, Step::Welcome);
        }
    }

    #[test]
    fn exploring_needs_no_import_or_plugin_operation() {
        let mut session = Session::default();
        session.start(Intent::Explore);
        assert_eq!(session.step, Step::Appearance);
        assert!(!session.waiting(false));
        assert!(session.services.is_empty());
        assert!(!session.fetched);
        session.previous();
        assert_eq!(session.step, Step::Welcome);
    }
}
