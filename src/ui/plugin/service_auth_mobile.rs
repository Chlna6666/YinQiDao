use super::*;

pub(crate) fn mobile_auth_has_step() -> bool {
    state().lock().is_ok_and(|state| {
        state.flow_busy || state.active_flow.is_some() || state.authenticated_account.is_some()
    })
}

pub(crate) fn render_mobile_auth(
    password_mode: bool,
    platform: Option<&(String, String)>,
    platform_menu: bool,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    let (snapshot, should_refresh) = render_snapshot(runtime_ports::package_mutation_generation());
    if should_refresh {
        refresh_options(cx);
    }
    let t = crate::i18n::text;
    let body = if let Some(account) = &snapshot.authenticated_account {
        authenticated_user_card(account, cx)
    } else if let Some(flow) = snapshot.active_flow.clone() {
        if flow.challenge.kind == AuthChallengeKind::Form && !snapshot.form_submitted {
            render_form(&flow, &snapshot, password_mode, cx)
        } else {
            challenge_card(
                flow,
                snapshot.flow_busy,
                snapshot.qr_png_bytes.clone(),
                snapshot.form_submitted,
                &snapshot.committed_fields,
                &cx.entity().downgrade(),
                cx,
            )
        }
    } else if snapshot.flow_busy || snapshot.options_loading {
        div()
            .py_4()
            .text_sm()
            .text_color(theme::text_secondary())
            .child(t("mobile-auth-loading", "正在准备登录…"))
            .into_any_element()
    } else {
        render_methods(&snapshot.options, platform, platform_menu, cx)
    };
    let inline_sms = !password_mode
        && !snapshot.form_submitted
        && snapshot
            .active_flow
            .as_ref()
            .is_some_and(has_netease_sms_action);
    let show_message = !inline_sms
        && (snapshot.status == auth_dns_hint()
            || snapshot.status.contains("失败")
            || snapshot.status.contains("过期")
            || snapshot.status.contains("拒绝")
            || (snapshot.active_flow.is_some() && !snapshot.status.is_empty()));
    div()
        .w_full()
        .max_w(px(560.0))
        .mx_auto()
        .py_3()
        .flex()
        .flex_col()
        .gap_4()
        .child_if(show_message, || {
            div()
                .text_sm()
                .text_color(theme::text_secondary())
                .child(snapshot.status)
        })
        .child(body)
        .into_any_element()
}

fn has_netease_sms_action(flow: &PluginAuthFlowSnapshot) -> bool {
    is_netease_phone_form(flow)
        && flow
            .challenge
            .fields
            .iter()
            .any(|field| field.key == NETEASE_SMS_FIELD)
}

fn platform_label(option: &AuthProviderOption, all: &[AuthProviderOption]) -> String {
    let service =
        crate::plugin::management::localized_plugin_name(&option.plugin_id, &option.service_name);
    if all
        .iter()
        .filter(|other| other.plugin_id == option.plugin_id)
        .count()
        > 1
        && option.provider_name != service
    {
        format!("{service} · {}", option.provider_name)
    } else {
        service
    }
}

fn render_methods(
    options: &[AuthProviderOption],
    selected: Option<&(String, String)>,
    menu_open: bool,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    let t = crate::i18n::text;
    if options.is_empty() {
        return div()
            .py_4()
            .text_sm()
            .text_color(theme::text_secondary())
            .child(t(
                "mobile-auth-no-service",
                "没有可登录的音乐服务。请先在插件中心启用插件。",
            ))
            .into_any_element();
    }
    let selected = selected.and_then(|(plugin, provider)| {
        options
            .iter()
            .find(|option| &option.plugin_id == plugin && &option.provider_id == provider)
    });
    let label = selected
        .map(|option| platform_label(option, options))
        .unwrap_or_else(|| t("mobile-auth-choose-platform", "选择登录平台").to_owned());
    let dropdown = div()
        .id("auth-platform-dropdown")
        .min_h(px(48.0))
        .px_4()
        .rounded_lg()
        .border_1()
        .border_color(theme::border_hairline())
        .bg(theme::bg_card())
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .text_color(theme::text_primary())
        .child(div().min_w(px(0.0)).flex_1().truncate().child(label))
        .child(theme::themed_icon(
            if menu_open {
                icon!(chevron_up)
            } else {
                icon!(chevron_down)
            },
            18.0,
            theme::text_secondary().into(),
        ))
        .on_click(cx.listener(|app, _, _, cx| {
            app.mobile_auth_platform_menu = !app.mobile_auth_platform_menu;
            cx.notify();
        }));
    let mut body = div().flex().flex_col().gap_3().child(dropdown);
    if menu_open {
        let mut items = div()
            .rounded_lg()
            .overflow_hidden()
            .bg(theme::bg_card())
            .border_1()
            .border_color(theme::border_hairline())
            .flex()
            .flex_col();
        for (index, option) in options.iter().enumerate() {
            let plugin = option.plugin_id.clone();
            let provider = option.provider_id.clone();
            let active = selected
                .is_some_and(|entry| entry.plugin_id == plugin && entry.provider_id == provider);
            items =
                items.child(
                    div()
                        .id(SharedString::from(format!(
                            "auth-platform-{plugin}-{provider}"
                        )))
                        .min_h(px(44.0))
                        .px_4()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .when(index != 0, |row| {
                            row.border_t_1().border_color(theme::border_hairline())
                        })
                        .when(active, |row| row.bg(theme::accent_red_muted()))
                        .text_color(theme::text_primary())
                        .child(
                            div()
                                .min_w(px(0.0))
                                .flex_1()
                                .truncate()
                                .child(platform_label(option, options)),
                        )
                        .children(active.then(|| {
                            theme::themed_icon(icon!(check), 16.0, theme::ACCENT_RED.into())
                        }))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.mobile_auth_platform = Some((plugin.clone(), provider.clone()));
                            app.mobile_auth_platform_menu = false;
                            cx.notify();
                        })),
                );
        }
        body = body.child(items);
    } else if let Some(option) = selected {
        body = body.child(
            div()
                .pt_2()
                .text_sm()
                .text_color(theme::text_secondary())
                .child(t("mobile-auth-select", "选择登录方式")),
        );
        let mut methods = div()
            .rounded_xl()
            .overflow_hidden()
            .bg(theme::bg_card())
            .flex()
            .flex_col();
        for (index, &method) in option.methods.iter().enumerate() {
            let label = match method {
                AuthMethod::CookieImport => t("mobile-auth-cookie-title", "导入 Cookie"),
                AuthMethod::QrCode => t("mobile-auth-qr", "扫码登录"),
                AuthMethod::CustomForm if option.plugin_id == "io.yinqidao.netease" => {
                    t("ui-auth-netease-phone", "手机号登录")
                }
                _ => auth_method_label(method),
            };
            let id = SharedString::from(format!(
                "mobile-auth-{}-{}-{method:?}",
                option.plugin_id, option.provider_id
            ));
            let plugin = option.plugin_id.clone();
            let provider = option.provider_id.clone();
            methods = methods.child(button(
                id,
                label,
                AuthControl::Method {
                    separator: index != 0,
                },
                false,
                cx.listener(move |app, _, _, cx| {
                    begin_auth(app, plugin.clone(), provider.clone(), method, cx);
                }),
            ));
        }
        body = body.child(methods);
    }
    body.into_any_element()
}

fn render_form(
    flow: &PluginAuthFlowSnapshot,
    snapshot: &AuthRenderSnapshot,
    password_mode: bool,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    let t = crate::i18n::text;
    let flow_id = flow.flow_id;
    let phone_form = is_netease_phone_form(flow);
    let cookie_form = flow.method == AuthMethod::CookieImport;
    let brand = snapshot
        .options
        .iter()
        .find(|option| option.plugin_id == flow.plugin_id && option.provider_id == flow.provider_id)
        .map(|option| {
            crate::plugin::management::localized_plugin_name(
                &option.plugin_id,
                &option.service_name,
            )
        })
        .unwrap_or_else(|| t("mobile-auth-title", "账号登录").to_owned());
    let mut section = div().flex().flex_col().gap_3().child(
        div()
            .text_xl()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(theme::text_primary())
            .child(brand),
    );
    if phone_form {
        let modes = [
            (false, t("mobile-auth-sms", "短信验证码")),
            (true, t("mobile-auth-password", "密码")),
        ];
        section = section.child(
            div()
                .flex()
                .gap_1()
                .p_1()
                .rounded_full()
                .bg(theme::bg_hover())
                .children(modes.into_iter().map(|(password, label)| {
                    button(
                        SharedString::from(if password {
                            "mobile-auth-password-mode"
                        } else {
                            "mobile-auth-sms-mode"
                        }),
                        label,
                        AuthControl::Segment {
                            selected: password == password_mode,
                        },
                        snapshot.flow_busy,
                        cx.listener(move |app, _, _, cx| {
                            if app.mobile_auth_password != password {
                                app.mobile_auth_password = password;
                                cx.notify();
                            }
                        }),
                    )
                    .flex_1()
                })),
        );
        section = section.child(editor_row(
            flow_id,
            "phone",
            t("mobile-auth-phone", "手机号"),
            false,
            false,
            cx,
        ));
        let credential = if password_mode { "password" } else { "captcha" };
        let label = if password_mode {
            t("mobile-auth-password", "密码")
        } else {
            t("mobile-auth-code", "验证码")
        };
        let credential_editor = editor_row(flow_id, credential, label, password_mode, false, cx);
        if !password_mode && has_netease_sms_action(flow) {
            let (label, cooldown) = sms_button_state();
            let send_code = button(
                "mobile-auth-send-code".into(),
                label,
                AuthControl::Text { accent: true },
                snapshot.flow_busy || cooldown,
                cx.listener(move |_, _, _, cx| {
                    if draft(flow_id, "phone", cx).is_none() {
                        if let Ok(mut state) = state().lock() {
                            state.status = crate::i18n::text(
                                "mobile-auth-sms-phone-required",
                                "请先填写 11 位手机号，再获取验证码。",
                            )
                            .into();
                        }
                        cx.notify();
                    } else if stage_values(flow_id, &["phone"], false, cx) {
                        request_netease_sms(flow_id, cx);
                    }
                }),
            )
            .flex_none()
            .w(px(116.0))
            .text_xs();
            section = section.child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(div().min_w(px(0.0)).flex_1().child(credential_editor))
                    .child(send_code),
            );
            if !snapshot.status.is_empty()
                && snapshot.status != t("ui-auth-sending-sms", "正在请求验证码…")
            {
                section = section.child(
                    div()
                        .text_sm()
                        .text_color(theme::text_secondary())
                        .child(snapshot.status.clone()),
                );
            }
        } else {
            section = section.child(credential_editor);
        }
        section = section.child(button(
            "mobile-auth-submit-phone".into(),
            t("mobile-auth-login", "登录"),
            AuthControl::Primary,
            snapshot.flow_busy,
            cx.listener(move |_, _, _, cx| {
                if stage_values(flow_id, &["phone", credential], true, cx) {
                    submit_netease_phone_form(flow_id, cx);
                }
            }),
        ));
        if snapshot.status == netease_risk_message()
            && snapshot.options.iter().any(|option| {
                option.plugin_id == flow.plugin_id
                    && option.provider_id == flow.provider_id
                    && option.methods.contains(&AuthMethod::QrCode)
            })
        {
            let plugin = flow.plugin_id.clone();
            let provider = flow.provider_id.clone();
            section = section.child(button(
                "mobile-auth-use-qr-after-decline".into(),
                t("mobile-auth-qr", "扫码登录"),
                AuthControl::Text { accent: true },
                snapshot.flow_busy,
                cx.listener(move |app, _, _, cx| {
                    cancel_active_if_any(cx);
                    begin_auth(
                        app,
                        plugin.clone(),
                        provider.clone(),
                        AuthMethod::QrCode,
                        cx,
                    );
                }),
            ));
        } else if flow
            .challenge
            .fields
            .iter()
            .any(|field| field.key == "anonymous")
        {
            section = section.child(button(
                "mobile-auth-guest".into(),
                t("mobile-auth-guest", "游客登录"),
                AuthControl::Text { accent: false },
                snapshot.flow_busy,
                cx.listener(move |_, _, _, cx| {
                    if let Ok(mut state) = state().lock() {
                        state.form_values.clear();
                        state
                            .form_values
                            .insert("anonymous".into(), SensitiveValue::new("true".into()));
                    }
                    submit_netease_phone_form(flow_id, cx);
                }),
            ));
        }
    } else {
        if cookie_form {
            section = section.child(div().text_sm().text_color(theme::text_secondary()).child(t(
                "mobile-auth-cookie-help",
                "粘贴此平台的 Cookie，再点击导入。",
            )));
        }
        let keys = flow
            .challenge
            .fields
            .iter()
            .map(|field| field.key.clone())
            .collect::<Vec<_>>();
        for field in &flow.challenge.fields {
            let label = if cookie_form { "Cookie" } else { &field.value };
            section = section.child(editor_row(
                flow_id,
                &field.key,
                label,
                true,
                !cookie_form,
                cx,
            ));
        }
        section = section.child(button(
            "mobile-auth-submit-form".into(),
            if cookie_form {
                t("mobile-auth-cookie-title", "导入 Cookie")
            } else {
                t("mobile-auth-login", "登录")
            },
            AuthControl::Primary,
            snapshot.flow_busy,
            cx.listener(move |_, _, _, cx| {
                if keys.is_empty() {
                    return;
                }
                let mut values = Vec::with_capacity(keys.len());
                for key in &keys {
                    let Some(value) = draft(flow_id, key, cx) else {
                        prompt_for_fields(cx);
                        return;
                    };
                    values.push((key.clone(), value));
                }
                for (key, value) in values {
                    commit_form_value(flow_id, key, value, cx);
                }
            }),
        ));
    }
    section.into_any_element()
}

fn draft(flow_id: u64, field: &str, cx: &App) -> Option<SensitiveValue> {
    let input = active_input(&AuthInputKey {
        flow_id,
        field_id: field.to_owned(),
    })?;
    let value = input.read(cx).value();
    if value.trim().is_empty() {
        None
    } else {
        Some(SensitiveValue::new(value.to_owned()))
    }
}

fn stage_values(flow_id: u64, fields: &[&str], required: bool, cx: &mut Context<MusicApp>) -> bool {
    let mut values = HashMap::new();
    for &key in fields {
        if let Some(value) = draft(flow_id, key, cx) {
            values.insert(key.to_owned(), value);
        } else {
            prompt_for_fields(cx);
            return false;
        }
    }
    let Ok(mut state) = state().lock() else {
        return false;
    };
    if state.flow_busy
        || state
            .active_flow
            .as_ref()
            .is_none_or(|flow| flow.flow_id != flow_id)
    {
        return false;
    }
    if required {
        // Submit only the selected mode, never a credential from the other mode.
        state.form_values = values;
    } else {
        // The SMS action may read the phone number, not the password or the code.
        state.form_values.remove("anonymous");
        state.form_values.extend(values);
    }
    true
}

fn prompt_for_fields(cx: &mut Context<MusicApp>) {
    if let Ok(mut state) = state().lock() {
        state.status =
            crate::i18n::text("mobile-auth-required-fields", "请先填写上面的必填项。").into();
    }
    cx.notify();
}

fn editor_row(
    flow_id: u64,
    field: &str,
    label: &str,
    secret: bool,
    show_caption: bool,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    let key = AuthInputKey {
        flow_id,
        field_id: field.to_owned(),
    };
    let editor = active_input(&key).unwrap_or_else(|| {
        crate::ui::components::input::ensure_initialized(cx);
        let label = SharedString::from(label.to_owned());
        let editor = cx.new(|cx| HostTextInput::new(cx, "", label, secret, Rc::new(|_, _, _| {})));
        AUTH_INPUTS.with(|inputs| inputs.borrow_mut().insert(key, editor.clone()));
        editor
    });
    let focus_editor = editor.clone();
    let notify = cx.entity().downgrade();
    div()
        .relative()
        .flex()
        .flex_col()
        .gap_1()
        .children(show_caption.then(|| {
            div()
                .text_sm()
                .text_color(theme::text_secondary())
                .child(label.to_owned())
        }))
        .child(editor)
        .child(
            gpui::canvas(
                move |bounds, window, cx| {
                    if !cx
                        .global::<crate::android::ContentInsets>()
                        .keyboard_bottom
                        .is_sign_positive()
                        || cx.global::<crate::android::ContentInsets>().keyboard_bottom == 0.0
                        || !focus_editor.read(cx).focus_handle(cx).is_focused(window)
                    {
                        return;
                    }
                    if let Some((scroll, offset)) = cx
                        .global::<crate::android::AuthImeScroll>()
                        .reveal(focus_editor.entity_id(), bounds)
                    {
                        cx.defer(move |cx| {
                            scroll.set_offset(offset);
                            let _ = notify.update(cx, |_, cx| cx.notify());
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .into_any_element()
}

#[derive(Clone, Copy)]
enum AuthControl {
    Primary,
    Segment { selected: bool },
    Text { accent: bool },
    Method { separator: bool },
}

fn button(
    id: SharedString,
    label: impl Into<SharedString>,
    appearance: AuthControl,
    busy: bool,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let button = div().id(id).min_h(px(44.0)).flex().items_center();
    let button = match appearance {
        AuthControl::Primary => button
            .min_h(px(48.0))
            .rounded_full()
            .px_4()
            .justify_center()
            .bg(theme::ACCENT_RED)
            .text_color(gpui::rgb(0xff_ff_ff))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(label),
        AuthControl::Segment { selected } => button
            .min_w(px(0.0))
            .rounded_full()
            .px_2()
            .justify_center()
            .text_sm()
            .when(selected, |segment| segment.bg(theme::bg_card()))
            .text_color(if selected {
                theme::text_primary()
            } else {
                theme::text_secondary()
            })
            .font_weight(gpui::FontWeight::MEDIUM)
            .child(label),
        AuthControl::Text { accent } => button
            .justify_center()
            .text_sm()
            .text_color(if accent {
                theme::ACCENT_RED
            } else {
                theme::text_secondary()
            })
            .child(div().text_center().child(label)),
        AuthControl::Method { separator } => button
            .min_h(px(52.0))
            .px_4()
            .gap_2()
            .justify_between()
            .when(separator, |row| {
                row.border_t_1().border_color(theme::border_hairline())
            })
            .text_color(theme::text_primary())
            .child(div().min_w(px(0.0)).flex_1().child(label))
            .child(theme::themed_icon(
                icon!(chevron_right),
                16.0,
                theme::text_tertiary().into(),
            )),
    };
    button
        .when(busy, |button| button.opacity(0.55))
        .when(!busy, |button| button.active(|style| style.opacity(0.76)))
        .on_click(move |event, window, cx| {
            if !busy {
                click(event, window, cx);
            }
        })
}
