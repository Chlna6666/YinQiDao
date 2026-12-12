use gpui::{Context, IntoElement, SharedString, div, prelude::*, px, rgb};
use lucide_gpui::icon;

use crate::{
    audio::{EqPreset, SpatialPreset, classify_smart_audio},
    desktop_lyrics::LyricsColorTarget,
    model::{SourceLayoutOverride, SpatialMotionMode, TransitionMode, VirtualBedMode},
    preferences::SpatialControl,
    settings::{
        DesktopLyricsAlignment, SpectrumAlignment, SpectrumStyle, StageLyricAlignment,
        StageEffect, StageLyricEffect, StageLyricMotion,
    },
};

use super::{
    components::{SliderStyle, interactive_slider, interactive_vertical_slider},
    shell::MusicApp,
    theme::{
        self, ACCENT_RED, border_card, border_hairline, text_primary, text_secondary,
        text_tertiary, TEXT_WHITE, press_transition,
    },
};

#[derive(Default)]
struct SettingsNavigationState {
    scroll: gpui::ScrollHandle,
}

impl gpui::Global for SettingsNavigationState {}

fn settings_scroll_handle(cx: &mut Context<MusicApp>) -> gpui::ScrollHandle {
    if !cx.has_global::<SettingsNavigationState>() {
        cx.set_global(SettingsNavigationState::default());
    }
    cx.try_global::<SettingsNavigationState>()
        .map(|state| state.scroll.clone())
        .unwrap_or_default()
}

pub(super) fn render(app: &MusicApp, cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    let scroll = settings_scroll_handle(cx);

    div()
        .id("settings-page")
        .size_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .child(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .px_8()
                .py_2()
                .gap_1()
                .bg(theme::bg_card())
                .border_b_1()
                .border_color(border_hairline())
                .children((!cfg!(target_os = "android")).then(header))
                .child(settings_tabs(&scroll, cx)),
        )
        .child(
            div()
                .id("settings-scroll")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                // Keep the ordinary page scrollbar on the right. It is both a position indicator
                // and a direct drag target; the tab strip therefore does not need a second progress
                // rail competing for vertical space.
                .when(!cfg!(target_os = "android"), |scroll| scroll.scrollbar_width(px(9.0)))
                .track_scroll(&scroll)
                .flex()
                .flex_col()
                .px_8()
                .pt_5()
                .pb_8()
                .when(app.config.player_chrome.floating_transport, |view| view.pb(px(crate::ui::control_glass::FLOAT_RESERVE + 32.0)))
                .gap_8()
                // Let GPUI's ScrollHandle own continuous wheel motion. Forcing
                // a full MusicApp render at section boundaries reinitializes the
                // scroll subtree during active inertial scrolling and causes
                // stutter / clipped cards / scroll-position jumping.
                .child(audio_device_group(app, cx))
                .child(smart_audio_group(app, cx))
                .child(eq_group(app, cx))
                .child(spatial_group(app, cx))
                .child(audio_laboratory_group(app, cx))
                .child(track_transition_group(app, cx))
                .child(stage_settings_group(app, cx))
                .child(desktop_lyrics_group(app, cx))
                .child(global_shortcuts_group(app, cx))
                .child(directories_group(app, cx))
                .child(online_group(app, cx))
                .child(appearance_group(app, cx))
                .child(log_group(app, cx)),
        )
        .into_any_element()
}

fn settings_active_tab(scroll: &gpui::ScrollHandle) -> usize {
    match scroll.top_item() {
        0 | 1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 | 6 => 4,
        7 => 5,
        8..=10 => 6,
        _ => 7,
    }
}

fn settings_tabs(scroll: &gpui::ScrollHandle, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let active = settings_active_tab(scroll);
    let tabs = [
        (crate::i18n::text("ui-audio-296c63","音频"), 0usize),
        (crate::i18n::text("ui-eq-18558c","EQ"), 2),
        (crate::i18n::text("ui-spatial-3347e0","空间"), 3),
        (crate::i18n::text("ui-laboratory-ba8681","实验室"), 4),
        (crate::i18n::text("ui-play-c33961","播放"), 5),
        (crate::i18n::text("ui-lyrics-9dbfa9","歌词"), 7),
        (crate::i18n::text("ui-system-5b50d7","系统"), 8),
        (crate::i18n::text("ui-appearance-diagnostics-c01f6b","外观 / 诊断"), 11),
    ];

    let mut row = div().w_full().flex().flex_wrap().items_center().gap_1();
    for (index, (label, target)) in tabs.into_iter().enumerate() {
        let selected = index == active;
        let handle = scroll.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("settings-tab-{index}")))
                .flex_none()
                .h(px(30.0))
                .px_2p5()
                .flex()
                .items_center()
                .rounded_md()
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .when(selected, |tab| tab.bg(theme::accent_red_muted()))
                .text_sm()
                .font_weight(if selected {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::MEDIUM
                })
                .text_color(if selected { ACCENT_RED } else { text_primary() })
                .hover(move |style| {
                    style.bg(if selected {
                        theme::accent_red_muted()
                    } else {
                        theme::bg_hover()
                    })
                })
                .transition(press_transition())
                .active(|style| style.scale(0.96))
                .child(label)
                .on_click(cx.listener(move |_this, _, _, cx| {
                    handle.scroll_to_top_of_item(target);
                    cx.notify();
                })),
        );
    }
    row
}

fn interface_preferences(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .pb_4()
        .border_b_1()
        .border_color(border_hairline())
        .child(language_selector(app, cx))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .text_color(text_secondary())
                        .child(crate::i18n::text("on-look-label", "主题")),
                )
                .child(crate::ui::onboarding::appearance_buttons(app.config.appearance, cx)),
        )
        .child(
            div().flex().child(
                div()
                    .id("onboarding-reopen")
                    .px_3()
                    .py_1p5()
                    .rounded_md()
                    .bg(theme::bg_hover())
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .text_xs()
                    .child(crate::i18n::text("on-reopen", "重新打开使用引导"))
                    .on_click(cx.listener(|app, _, _, cx| app.show_onboarding(cx))),
            ),
        )
}

fn language_selector(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    use crate::i18n::{Language, text};
    let selected = app.config.interface_language;
    div().flex().items_center().flex_wrap().gap_2()
        .child(div().mr_1().text_sm().text_color(text_secondary())
            .child(text("language-title", "应用语言")))
        .children([
            ("language-system", Language::System, text("language-system", "跟随系统")),
            ("language-zh", Language::Chinese, "简体中文"),
            ("language-en", Language::English, "English"),
        ].into_iter().map(|(id, language, label)| {
            div().id(id).px_3().py_1p5().rounded_full().text_xs().cursor_pointer()
                .bg(if selected == language { ACCENT_RED.into() } else { theme::bg_hover() })
                .text_color(if selected == language { TEXT_WHITE } else { text_primary() })
                .child(label)
                .on_click(cx.listener(move |app, _, window, cx| {
                    if app.config.interface_language == language { return; }
                    if let Err(error) = crate::i18n::apply(language) {
                        tracing::warn!(%error, "could not set interface language");
                        return;
                    }
                    app.config.interface_language = language;
                    app.save_config();
                    window.set_title(text("app-name", crate::i18n::text("ui-yinqidao-16a72c","音栖岛")));
                    crate::desktop::refresh_language(cx);
                    crate::desktop::refresh_taskbar(app,cx);
                    cx.notify();
                }))
        }))
}

fn header() -> impl IntoElement {
    div()
        .text_lg()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(text_primary())
        .child(crate::i18n::text("ui-preferences-57907a", "偏好设置"))
}

fn output_format_label(rate: i64, channels: i64, format: &str, max_rate: i64, max_channels: i64) -> String {
    crate::i18n::format_dynamic(
        "settings-output-format",
        &egpui::MessageArguments::new()
            .with("rate", rate).with("channels", channels).with("format", format)
            .with("max-rate", max_rate).with("max-channels", max_channels),
        || format!("{rate} Hz · {channels} 声道 · {format} · 最高 {max_rate} Hz / {max_channels} 声道"),
    )
}

fn audio_device_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let mut devices = div().flex().flex_col().gap_2();
    let output_devices = app.output_devices.as_deref().unwrap_or_default();
    if app.output_devices.is_none() {
        devices = devices.child(
            div()
                .text_xs()
                .text_color(text_tertiary())
                .child(crate::i18n::text("settings-audio-device-loading", "正在读取音频输出设备…")),
        );
    } else if output_devices.is_empty() {
        devices = devices.child(
            div()
                .text_xs()
                .text_color(text_tertiary())
                .child(crate::i18n::text("ui-no-audio-output-devices-found-617e96", "未检测到可用音频输出设备")),
        );
    } else {
        for device in output_devices {
            let id = device.id.clone();
            let active = app.config.output_device.as_deref() == Some(device.id.as_str());
            devices = devices.child(
                div()
                    .id(SharedString::from(format!("settings-output-{}", device.id)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .when(cfg!(target_os = "android"), |row| row.w_full().min_w(px(0.0)).gap_3())
                    .px_4()
                    .py_2p5()
                    .rounded_xl()
                    .cursor_pointer()
                    .bg(if active {
                        theme::accent_red_muted()
                    } else {
                        theme::bg_hover()
                    })
                    .hover(|style| style.opacity(0.86))
                    .transition(press_transition())
                    .active(|style| style.scale(0.99))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .when(cfg!(target_os = "android"), |label| label.flex_1().min_w(px(0.0)))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(text_primary())
                                    .when(cfg!(target_os = "android"), |name| name.truncate())
                                    .child(device.name.clone()),
                            )
                            .child(div().text_xs().text_color(text_tertiary()).child(output_format_label(device.sample_rate.into(), device.channels.into(),
                                if device.float_output { "F32" } else { device.sample_format.as_str() },
                                device.max_sample_rate.into(), device.max_channels.into()))),
                    )
                    .child(div().flex_none().child(value_badge(if active {
                        crate::i18n::text("ui-in-use-fa48e8", "使用中")
                    } else {
                        crate::i18n::text("ui-switch-eff514", "切换")
                    })))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.set_output_device(id.clone(), cx)),
                    ),
            );
        }
    }

    card(
        crate::i18n::text("ui-audio-hardware-and-output-e57ce8","音频硬件与输出"),
        crate::i18n::text("ui-rebuild-the-audio-engine-when-switching-devi-f2a64f", "输出设备切换后重新建立音频引擎，并恢复当前持久化 DSP 策略"),
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(step_row(
                crate::i18n::text("ui-master-volume-0782c3","主输出音量"),
                crate::i18n::text("ui-final-output-gain-c61a8f", "播放器最终输出增益"),
                format!("{}%", (app.config.volume * 100.0).round() as u32),
                "settings-volume-dec",
                "settings-volume-inc",
                cx.listener(|this, _, _, cx| this.adjust_volume(-0.05, cx)),
                cx.listener(|this, _, _, cx| this.adjust_volume(0.05, cx)),
            ))
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(devices),
    )
}

fn smart_audio_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let current_profile = app
        .snapshot
        .current_track
        .as_ref()
        .map(|track| {
            let (profile, confidence) = classify_smart_audio(track);
            format!("{} · 置信度 {:.0}%", profile.label(), confidence * 100.0)
        })
        .unwrap_or_else(|| crate::i18n::text("ui-play-a-track-to-see-the-current-detected-pro-d9bacb", "播放歌曲后显示当前自动识别结果").to_string());

    let weak = cx.weak_entity();
    let intensity_slider = interactive_slider(
        "smart-audio-intensity",
        app.config.smart_audio.intensity,
        SliderStyle::settings_control(),
        {
            let weak = weak.clone();
            move |ratio, cx| {
                let _ = weak.update(cx, |app, app_cx| {
                    app.adjust_smart_audio_intensity(
                        ratio - app.config.smart_audio.intensity,
                        app_cx,
                    );
                });
            }
        },
        |_ratio, _cx| {},
        move |ratio, cx| {
            let _ = weak.update(cx, |app, app_cx| {
                app.adjust_smart_audio_intensity(ratio - app.config.smart_audio.intensity, app_cx);
            });
        },
    )
    .when(cfg!(target_os = "android"), |slider| slider.flex_1().min_w(px(0.0)))
    .when(!cfg!(target_os = "android"), |slider| slider.w(px(280.0)));

    card(
        crate::i18n::text("ui-smart-audio-automatic-genre-matching-437444", "智能音效 · 自动曲风匹配"),
        crate::i18n::text("ui-use-genre-title-album-and-source-tags-to-cho-5c3361", "根据 Genre、标题、专辑和音源标签选择 EQ 与静态空间参数；已标记 8D / 360° / Binaural / Atmos 的音源避免重复空间化"),
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(
                        crate::i18n::text("ui-automatic-tuning-1d7282","自动调音"),
                        crate::i18n::text("ui-the-audio-worker-reevaluates-each-track-even-5337bd", "每次切歌由音频工作线程重新判断，不依赖设置页存活"),
                    ))
                    .child(toggle_switch(
                        "smart-audio-enabled",
                        app.config.smart_audio.enabled,
                        cx.listener(|this, _, _, cx| this.toggle_smart_audio(cx)),
                    )),
            )
            .child(
                div()
                    .p_4()
                    .rounded_xl()
                    .bg(theme::accent_red_muted())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(crate::i18n::text("ui-current-detection-7c370e","当前识别"), current_profile))
                    .child(value_badge(if app.config.smart_audio.enabled {
                        crate::i18n::text("ui-apply-automatically-9f6232","自动应用")
                    } else {
                        crate::i18n::text("ui-preview-only-3bfe24","仅预览")
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .when(cfg!(target_os = "android"), |row| row.flex_col().items_start().gap_2())
                    .child(label_block(
                        crate::i18n::text("ui-automatic-tuning-strength-2c45b2","自动调音强度"),
                        crate::i18n::text("ui-lower-values-keep-more-of-your-manual-settin-77684e", "低强度保留更多手动基线，高强度更接近曲风推荐参数"),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .when(cfg!(target_os = "android"), |controls| controls.w_full().min_w(px(0.0)))
                            .child(intensity_slider)
                            .child(value_badge(format!(
                                "{}%",
                                (app.config.smart_audio.intensity * 100.0).round() as u32
                            ))),
                    ),
            ),
    )
}

pub(super) fn eq_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let active_preset = EqPreset::ALL
        .into_iter()
        .find(|preset| preset.matches(&app.config.eq));
    let mut presets = div().flex().flex_wrap().items_center().gap_2();
    for preset in EqPreset::ALL {
        presets = presets.child(preset_chip(
            SharedString::from(format!("eq-preset-{preset:?}")),
            eq_preset_name(preset),
            active_preset == Some(preset),
            cx.listener(move |this, _, _, cx| this.set_manual_eq_preset(preset, cx)),
        ));
    }
    if active_preset.is_none() {
        presets = presets.child(readonly_chip(crate::i18n::text("ui-custom-62e1ae", "Custom 自定义"), true));
    }

    let frequencies = [
        "31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
    ];
    let mut bands = div().flex().items_end().justify_between().gap_2().px_2();
    for (index, frequency) in frequencies.into_iter().enumerate() {
        bands = bands.child(eq_band(app, cx, index, frequency));
    }

    card(
        crate::i18n::text("ui-10-band-graphic-equalizer-42d981", "专业 10 段图形均衡器"),
        crate::i18n::text("ui-drag-to-make-broad-adjustments-or-use-and-fo-bc0632", "Slider 用于快速定位；每段保留 − / + 精调按钮，单次 0.5 dB，避免拖拽难以准确落点"),
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(presets)
                    .child(toggle_switch(
                        "eq-enabled",
                        app.config.eq.enabled,
                        cx.listener(|this, _, _, cx| this.toggle_manual_eq(cx)),
                    )),
            )
            .child(step_row(
                crate::i18n::text("ui-preamp-a0477c", "Preamp 前级增益"),
                crate::i18n::text("ui-lower-preamp-gain-when-boosting-multiple-ban-83c704", "提升多个频段时可降低前级，给数字峰值保留余量"),
                format!("{:+.1} dB", app.config.eq.preamp_db),
                "eq-preamp-dec",
                "eq-preamp-inc",
                cx.listener(|this, _, _, cx| this.adjust_manual_eq_preamp(-0.5, cx)),
                cx.listener(|this, _, _, cx| this.adjust_manual_eq_preamp(0.5, cx)),
            ))
            .child(
                div()
                    .p_5()
                    .rounded_2xl()
                    .bg(theme::bg_card())
                    .border_1()
                    .border_color(border_card())
                    .child(bands),
            ),
    )
}

fn eq_band(
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
    index: usize,
    frequency: &str,
) -> impl IntoElement {
    let db = app.config.eq.bands_db[index];
    let ratio = ((db + 12.0) / 24.0).clamp(0.0, 1.0);
    let mut style = SliderStyle::settings_control();
    style.filled_color = if db >= 0.0 {
        ACCENT_RED.into()
    } else {
        theme::INFO_BLUE.into()
    };
    let weak = cx.weak_entity();

    div()
        .w(px(58.0))
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if db.abs() > 0.01 {
                    ACCENT_RED
                } else {
                    text_tertiary()
                })
                .child(format!("{db:+.1}")),
        )
        .child(interactive_vertical_slider(
            SharedString::from(format!("eq-band-slider-{index}")),
            ratio,
            px(112.0),
            style,
            move |ratio, cx| {
                let _ = weak.update(cx, |app, app_cx| {
                    app.set_manual_eq_band_ratio(index, ratio, app_cx)
                });
            },
        ))
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(text_secondary())
                .child(frequency.to_owned()),
        )
        .child(
            div()
                .flex()
                .gap_1()
                .child(step_button(
                    SharedString::from(format!("eq-band-{index}-dec")),
                    "−",
                    cx.listener(move |this, _, _, cx| this.adjust_manual_eq_band(index, -0.5, cx)),
                ))
                .child(step_button(
                    SharedString::from(format!("eq-band-{index}-inc")),
                    "+",
                    cx.listener(move |this, _, _, cx| this.adjust_manual_eq_band(index, 0.5, cx)),
                )),
        )
}

pub(super) fn spatial_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let active_preset = SpatialPreset::ALL
        .into_iter()
        .find(|preset| preset.matches(&app.config.spatial));
    let mut presets = div().flex().flex_wrap().items_center().gap_2();
    for preset in SpatialPreset::ALL {
        presets = presets.child(preset_chip(
            SharedString::from(format!("spatial-preset-{preset:?}")),
            spatial_preset_name(preset),
            active_preset == Some(preset),
            cx.listener(move |this, _, _, cx| this.set_manual_spatial_preset(preset, cx)),
        ));
    }
    if active_preset.is_none() {
        presets = presets.child(readonly_chip(crate::i18n::text("ui-custom-62e1ae", "Custom 自定义"), true));
    }

    let mut virtual_beds = div().flex().flex_wrap().items_center().gap_2();
    for (mode, label) in [
        (VirtualBedMode::Auto, crate::i18n::text("ui-auto-022783", "Auto 自动")),
        (VirtualBedMode::Off, crate::i18n::text("ui-bypass-415223", "Off 直通")),
        (VirtualBedMode::Surround5_1, "5.1"),
        (VirtualBedMode::Surround7_1, "7.1"),
        (VirtualBedMode::Surround5_1_2, "5.1.2"),
        (VirtualBedMode::Surround5_1_4, "5.1.4"),
        (VirtualBedMode::Surround7_1_2, "7.1.2"),
        (VirtualBedMode::Surround7_1_4, "7.1.4"),
    ] {
        virtual_beds = virtual_beds.child(preset_chip(
            SharedString::from(format!("spatial-virtual-bed-{mode:?}")),
            label,
            app.config.spatial.virtual_bed == mode,
            cx.listener(move |this, _, _, cx| this.set_virtual_bed_mode(mode, cx)),
        ));
    }

    let mut source_layouts = div().flex().flex_wrap().items_center().gap_2();
    for (mode, label) in [
        (SourceLayoutOverride::None, crate::i18n::text("ui-no-override-5b5837", "None 不覆盖")),
        (SourceLayoutOverride::Surround5_1, "5.1"),
        (SourceLayoutOverride::Surround7_1, "7.1"),
        (SourceLayoutOverride::Surround5_1_2, "5.1.2"),
        (SourceLayoutOverride::Surround5_1_4, "5.1.4"),
        (SourceLayoutOverride::Surround7_1_2, "7.1.2"),
        (SourceLayoutOverride::Surround7_1_4, "7.1.4"),
    ] {
        source_layouts = source_layouts.child(preset_chip(
            SharedString::from(format!("spatial-source-layout-{mode:?}")),
            label,
            app.config.spatial.source_layout_override == mode,
            cx.listener(move |this, _, _, cx| this.set_source_layout_override(mode, cx)),
        ));
    }

    let mut parameters = div().flex().flex_col().gap_3();
    for (title, subtitle, control, value) in [
        (
            crate::i18n::text("ui-width-f7f7f8", "声场宽度 Width"),
            crate::i18n::text("ui-m-s-side-expansion-67370d", "M/S 侧声道扩展"),
            SpatialControl::Width,
            app.config.spatial.width,
        ),
        (
            crate::i18n::text("ui-depth-1e8144", "空间深度 Depth"),
            crate::i18n::text("ui-early-reflections-and-depth-6e78d0", "早期反射与纵深"),
            SpatialControl::Depth,
            app.config.spatial.depth,
        ),
        (
            crate::i18n::text("ui-distance-5805b3", "听感距离 Distance"),
            crate::i18n::text("ui-air-absorption-and-distance-attenuation-527bed","空气吸收和距离衰减"),
            SpatialControl::Distance,
            app.config.spatial.distance,
        ),
        (
            crate::i18n::text("ui-spatial-mix-3810a3", "空间混合 Mix"),
            crate::i18n::text("ui-balance-between-original-and-spatial-audio-7acf53", "原始信号与空间信号比例"),
            SpatialControl::Mix,
            app.config.spatial.mix,
        ),
        (
            "Crossfeed",
            crate::i18n::text("ui-headphone-crossfeed-b4a368", "耳机左右声道交叉馈送"),
            SpatialControl::Crossfeed,
            app.config.spatial.crossfeed,
        ),
        (
            "Room Size",
            crate::i18n::text("ui-sets-the-spatial-extent-of-early-reflections-530b7b", "参数化早期反射与晚期扩散场的空间尺度"),
            SpatialControl::Room,
            app.config.spatial.room_size,
        ),
        (
            crate::i18n::text("ui-envelopment-8e1d9d", "Envelopment 空间包围度"),
            crate::i18n::text("ui-adjust-perceived-height-and-surround-without-7d7e7c", "控制外部化以及上下、侧后方的包围感，不代表额外实体声道"),
            SpatialControl::Immersive3d,
            app.config.spatial.immersive_3d,
        ),
    ] {
        parameters = parameters.child(spatial_parameter_row(
            title,
            subtitle,
            control,
            format!("{}%", (value.clamp(0.0, 1.0) * 100.0).round() as u32),
            0.05,
            cx,
        ));
    }

    if app.config.spatial.motion_mode != SpatialMotionMode::Static {
        parameters = parameters
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(spatial_parameter_row(
                crate::i18n::text("ui-motion-speed-7bd35d", "运动速度 Speed"),
                crate::i18n::text("ui-spherical-motion-speed-driven-by-the-audio-c-8eb809", "音频采样时钟驱动的球面轨迹速度"),
                SpatialControl::MotionSpeed,
                format!("{:.3} Hz", app.config.spatial.motion_speed_hz),
                0.01,
                cx,
            ))
            .child(spatial_parameter_row(
                crate::i18n::text("ui-orbit-radius-9aff70", "轨道半径 Radius"),
                crate::i18n::text("ui-motion-radius-for-the-virtual-source-or-spea-871c87", "虚拟声源或完整 speaker bed 相对听者的运动尺度"),
                SpatialControl::MotionRadius,
                format!(
                    "{}%",
                    (app.config.spatial.motion_radius * 100.0).round() as u32
                ),
                0.05,
                cx,
            ))
            .child(spatial_parameter_row(
                crate::i18n::text("ui-motion-intensity-490998", "运动强度 Intensity"),
                crate::i18n::text("ui-how-strongly-motion-affects-the-orientation-d7c128", "Scene Motion 对球形声场姿态的作用强度"),
                SpatialControl::MotionIntensity,
                format!(
                    "{}%",
                    (app.config.spatial.motion_intensity * 100.0).round() as u32
                ),
                0.05,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(
                        crate::i18n::text("ui-orbit-direction-1c6932","轨道方向"),
                        crate::i18n::text("ui-motion-direction-for-8d-360-front-back-plane-8b8581", "8D / 360° / 前后 / 行星 / Helix 等 Scene Motion 的运动方向"),
                    ))
                    .child(
                        div()
                            .id("spatial-direction")
                            .px_3()
                            .py_1p5()
                            .rounded_full()
                            .cursor_pointer()
                            .bg(theme::bg_hover())
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(text_primary())
                            .child(if app.config.spatial.clockwise {
                                crate::i18n::text("ui-clockwise-click-to-reverse-d40099", "顺时针 CW · 点击反转")
                            } else {
                                crate::i18n::text("ui-counterclockwise-click-to-reverse-d30ab9", "逆时针 CCW · 点击反转")
                            })
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.toggle_spatial_direction(cx)),
                            ),
                    ),
            );
    }

    card(
        crate::i18n::text("ui-spatial-audio-parametric-binaural-sound-fiel-9e5ed4", "专业空间音频 · 参数化双耳球形声场"),
        crate::i18n::text("ui-hifi-direct-minimizes-processing-venue-and-i-680673", "HiFi Direct 保持低处理参考；音乐厅、演唱会、影院与 Immersive 使用静态空间场；8D / 360° / Planetary / Helix 使用音频时钟 Scene Motion。Helix 可穿越上下半球，不伪造 7.1.4 不存在的 floor speaker。"),
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(presets)
                    .child(toggle_switch(
                        "spatial-enabled",
                        app.config.spatial.enabled,
                        cx.listener(|this, _, _, cx| this.toggle_manual_spatial(cx)),
                    )),
            )
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label_block(
                        "Stereo Virtual Speaker Bed",
                        crate::i18n::text("ui-for-mono-and-stereo-only-auto-selects-a-virt-2fa9ef", "仅用于 Mono/Stereo。Auto 按当前空间参数选择内部虚拟声床；Off 使用双耳直通，保留 L/R 差异并以相位安全的 M/S 侧场扩展空间，不合成虚拟音箱。这里不会声明现有多声道 PCM 的 speaker layout。"),
                    ))
                    .child(virtual_beds),
            )
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label_block(
                        "Source Layout Override",
                        crate::i18n::text("ui-only-for-discrete-multichannel-pcm-without-r-757fae", "仅用于 codec/container 没有可靠 speaker metadata 的离散多声道 PCM。选择值必须与实际 PCM 声道数精确匹配；可靠 metadata 永远优先。该声明独立于 Spatial 开关，因此 HiFi Direct 也可保留正确的 Native Speaker Bed 几何。"),
                    ))
                    .child(source_layouts),
            )
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(parameters),
    )
}

fn spatial_parameter_row(
    title: &str,
    subtitle: &str,
    control: SpatialControl,
    display: String,
    delta: f32,
    cx: &mut Context<MusicApp>,
) -> impl IntoElement {
    step_row(
        title,
        subtitle,
        display,
        SharedString::from(format!("spatial-{}-dec", spatial_control_key(control))),
        SharedString::from(format!("spatial-{}-inc", spatial_control_key(control))),
        cx.listener(move |this, _, _, cx| this.adjust_manual_spatial(control, -delta, cx)),
        cx.listener(move |this, _, _, cx| this.adjust_manual_spatial(control, delta, cx)),
    )
}

fn audio_laboratory_group(_app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let enabled = crate::audio::audio_debug_enabled();
    card(
        crate::i18n::text("ui-audio-laboratory-audio-analysis-fcb664", "Audio Laboratory · 专业音频分析"),
        crate::i18n::text("ui-compare-source-post-eq-and-post-spatial-in-r-c390ba", "实时对比 SOURCE / POST-EQ / POST-SPATIAL。关闭后停止频谱、LUFS、True Peak 与历史采样，不给正常播放热路径增加分析开销"),
        toggle_row(
            crate::i18n::text("ui-show-analyzer-window-e514b7","显示独立分析窗口"),
            if enabled {
                crate::i18n::text("ui-analyzer-is-running-afd579", "分析器正在运行")
            } else {
                crate::i18n::text("ui-enable-only-for-a-b-c-spectral-phase-and-lou-c870ac", "仅在需要 A/B/C、频谱、相位和响度诊断时开启")
            },
            "settings-audio-laboratory-toggle",
            enabled,
            cx.listener(|this, _, _, cx| {
                if crate::audio::audio_debug_enabled() {
                    crate::audio_debug_window::shutdown(cx);
                    this.status = crate::i18n::text("ui-audio-laboratory-closed-2d6845", "Audio Laboratory 已关闭").into();
                } else if let Err(error) = crate::audio_debug_window::open(cx) {
                    crate::audio::set_audio_debug_enabled(false);
                    this.status = format!("打开 Audio Laboratory 失败：{error:#}");
                    tracing::warn!(error = %error, "Audio Laboratory 窗口打开失败");
                } else {
                    this.status = crate::i18n::text("ui-audio-laboratory-opened-7ecf9c", "Audio Laboratory 已打开").into();
                }
                cx.notify();
            }),
        ),
    )
}

fn track_transition_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let mut modes = div().flex().flex_wrap().gap_2();
    for (mode, label, description) in [
        (
            TransitionMode::Direct,
            crate::i18n::text("ui-direct-transition-a36622","直接切换"),
            crate::i18n::text("ui-preload-without-fading-for-a-seamless-transi-25e065", "预加载后无额外淡化，自动换曲保持连续"),
        ),
        (
            TransitionMode::FadeOutIn,
            crate::i18n::text("ui-fade-out-and-in-fb1545","淡出淡入"),
            crate::i18n::text("ui-fade-out-the-current-track-then-fade-in-the-88b90e", "当前曲淡出，再让下一首平滑淡入"),
        ),
        (
            TransitionMode::Crossfade,
            crate::i18n::text("ui-crossfade-4907b7","交叉淡化"),
            crate::i18n::text("ui-decode-both-tracks-and-blend-them-with-a-smo-04e08e", "两首同时解码，用平滑恒和曲线重叠混合"),
        ),
    ] {
        let active = app.config.transition.mode == mode;
        modes = modes.child(
            div()
                .id(SharedString::from(format!("transition-mode-{mode:?}")))
                .min_w(px(150.0))
                .p_3()
                .rounded_xl()
                .cursor_pointer()
                .border_1()
                .border_color(if active { ACCENT_RED } else { border_card() })
                .bg(if active {
                    theme::accent_red_muted()
                } else {
                    theme::bg_hover()
                })
                .transition(press_transition())
                .active(|style| style.scale(0.98))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(if active { ACCENT_RED } else { text_primary() })
                        .child(label),
                )
                .child(
                    div()
                        .mt_1()
                        .text_xs()
                        .text_color(text_tertiary())
                        .child(description),
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_track_transition_mode(mode, cx)),
                ),
        );
    }

    let mut details = div().flex().flex_col().gap_3();
    if app.config.transition.mode != TransitionMode::Direct {
        details = details.child(step_row(
            crate::i18n::text("ui-transition-duration-8ae7e6","过渡时长"),
            if app.config.transition.mode == TransitionMode::Crossfade {
                crate::i18n::text("ui-start-decoding-and-blending-the-next-track-a-36a21a", "进入当前曲尾部窗口后提前启动下一首解码和重叠混音")
            } else {
                crate::i18n::text("ui-split-the-duration-evenly-between-fade-out-a-25544d", "总时长平均分配给淡出与淡入")
            },
            format!(
                "{:.2} s",
                app.config.transition.duration_ms as f32 / 1_000.0
            ),
            "transition-duration-dec",
            "transition-duration-inc",
            cx.listener(|this, _, _, cx| this.adjust_track_transition_duration(-250, cx)),
            cx.listener(|this, _, _, cx| this.adjust_track_transition_duration(250, cx)),
        ));
    }

    if app.config.transition.mode == TransitionMode::Crossfade {
        details = details
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(
                        crate::i18n::text("ui-smart-cue-ee721c", "Smart Cue 智能入点"),
                        crate::i18n::text("ui-analyze-the-next-track-in-the-background-and-88faec", "后台分析下一首前段能量包络，只跳过明确静音/无效空白；古典、氛围、人声使用更保守上限"),
                    ))
                    .child(toggle_switch(
                        "transition-smart-cue",
                        app.config.transition.smart_cue,
                        cx.listener(|this, _, _, cx| this.toggle_transition_smart_cue(cx)),
                    )),
            )
            .child_if(app.config.transition.smart_cue, || {
                step_row(
                    crate::i18n::text("ui-maximum-smart-skip-a1b3bd","最大智能跳过"),
                    crate::i18n::text("ui-an-upper-limit-not-a-fixed-skip-start-at-zer-888093", "安全上限而非固定跳过；检测不到稳定 onset 时从 0 开始"),
                    format!(
                        "{:.2} s",
                        app.config.transition.max_smart_cue_ms as f32 / 1_000.0
                    ),
                    "transition-cue-dec",
                    "transition-cue-inc",
                    cx.listener(|this, _, _, cx| this.adjust_transition_max_cue(-250, cx)),
                    cx.listener(|this, _, _, cx| this.adjust_transition_max_cue(250, cx)),
                )
            });
    }

    card(
        crate::i18n::text("ui-next-track-auto-transition-50de39", "下一首音乐 · 自动过渡"),
        crate::i18n::text("ui-automatic-transitions-only-crossfade-decodes-f38777", "仅作用于自动换曲。Crossfade 在音频工作线程中同时解码两首歌，并利用预加载阶段 Smart Cue 找到下一首更自然的进入位置"),
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(crate::i18n::text("ui-automatic-transition-6cf295","自动过渡"), crate::i18n::text("ui-use-a-direct-transition-when-disabled-19a862", "关闭时保持普通直接切换")))
                    .child(toggle_switch(
                        "transition-enabled",
                        app.config.transition.enabled,
                        cx.listener(|this, _, _, cx| this.toggle_track_transition(cx)),
                    )),
            )
            .child(modes)
            .child(details),
    )
}

fn stage_settings_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let config = &app.config.stage;
    let mut alignment = div().flex().gap_2();
    for (value, label) in [
        (StageLyricAlignment::Left, crate::i18n::text("ui-left-aligned-2bd744","左对齐")),
        (StageLyricAlignment::Center, crate::i18n::text("ui-centered-4cc388","居中")),
    ] {
        let active = config.lyrics.alignment == value;
        alignment = alignment.child(
            div()
                .id(SharedString::from(format!("stage-align-{value:?}")))
                .px_3()
                .py_1p5()
                .rounded_full()
                .cursor_pointer()
                .bg(if active {
                    ACCENT_RED.into()
                } else {
                    theme::bg_hover()
                })
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if active { TEXT_WHITE } else { text_primary() })
                .transition(press_transition())
                .child(label)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_stage_alignment(value, cx)),
                ),
        );
    }
    let mut spectrum_style = div().flex().gap_2();
    for (value, label) in [
        (SpectrumStyle::Bars, crate::i18n::text("ui-stepped-f5fad3","阶梯")),
        (SpectrumStyle::Curve, crate::i18n::text("ui-curve-937dc7","曲线")),
    ] {
        let active = config.spectrum_style == value;
        spectrum_style = spectrum_style.child(
            div()
                .id(SharedString::from(format!("stage-spectrum-style-{value:?}")))
                .px_3()
                .py_1p5()
                .rounded_full()
                .cursor_pointer()
                .bg(if active {
                    ACCENT_RED.into()
                } else {
                    theme::bg_hover()
                })
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if active { TEXT_WHITE } else { text_primary() })
                .transition(press_transition())
                .child(label)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_stage_spectrum_style(value, cx)),
                ),
        );
    }
    let mut spectrum_alignment = div().flex().gap_2();
    for (value, label) in [
        (SpectrumAlignment::Left, crate::i18n::text("ui-left-e2e0c4","左")),
        (SpectrumAlignment::Center, crate::i18n::text("ui-centered-4cc388","居中")),
        (SpectrumAlignment::Right, crate::i18n::text("ui-right-14ab1f","右")),
    ] {
        let active = config.spectrum_alignment == value;
        spectrum_alignment = spectrum_alignment.child(
            div()
                .id(SharedString::from(format!(
                    "stage-spectrum-align-{value:?}"
                )))
                .px_3()
                .py_1p5()
                .rounded_full()
                .cursor_pointer()
                .bg(if active {
                    ACCENT_RED.into()
                } else {
                    theme::bg_hover()
                })
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if active { TEXT_WHITE } else { text_primary() })
                .transition(press_transition())
                .child(label)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.set_stage_spectrum_alignment(value, cx)
                    }),
                ),
        );
    }
    let mut motion = div().flex().gap_2();
    for (value, label) in [
        (StageLyricMotion::Full, crate::i18n::text("stage-lyric-motion-custom", "自定义")),
        (StageLyricMotion::Simplified, crate::i18n::text("ui-reduced-eafbcb","简化")),
    ] {
        let active = config.lyrics.motion == value;
        motion = motion.child(
            div()
                .id(SharedString::from(format!("stage-motion-{value:?}")))
                .px_3()
                .py_1p5()
                .rounded_full()
                .cursor_pointer()
                .bg(if active {
                    ACCENT_RED.into()
                } else {
                    theme::bg_hover()
                })
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if active { TEXT_WHITE } else { text_primary() })
                .transition(press_transition())
                .child(label)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_stage_motion(value, cx)),
                ),
        );
    }
    card(
        crate::i18n::text("ui-immersive-stage-bedfb4","沉浸式舞台"),
        crate::i18n::text("ui-the-stage-and-preferences-share-these-settin-ef134a", "舞台设置弹窗与主界面共用同一份配置；调整立即生效并在下次打开时沿用"),
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(step_row(
                crate::i18n::text("ui-lyric-size-7eb039","歌词字号"),
                crate::i18n::text("ui-stage-lyric-size-e7ed46","沉浸舞台主歌词字号"),
                format!("{:.0} px", config.lyrics.font_size),
                "stage-font-dec",
                "stage-font-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_font_size(-2.0, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_font_size(2.0, cx)),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(crate::i18n::text("ui-lyric-alignment-f5f431","歌词对齐"), crate::i18n::text("ui-stage-lyric-alignment-fca3d2","舞台歌词水平布局")))
                    .child(alignment),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(crate::i18n::text("ui-lyric-animation-be8047","歌词动效"), crate::i18n::text("stage-lyric-motion-description", "简化模式与系统减少动态效果均会暂停下面的装饰动效，逐字同步和翻译仍然保留。")))
                    .child(motion),
            )
            .children(StageLyricEffect::ALL.into_iter().map(|effect| {
                toggle_row(
                    effect.label(),
                    effect.description(),
                    effect.id(),
                    config.lyrics.effects.enabled(effect),
                    cx.listener(move |app, _, _, cx| app.toggle_stage_lyric_effect(effect, cx)),
                )
            }))
            .child(step_row(
                crate::i18n::text("ui-background-brightness-544406","背景亮度"),
                crate::i18n::text("ui-stage-background-brightness-64c08f","沉浸舞台流体背景亮度"),
                format!("{:.0}%", config.background_brightness * 100.0),
                "stage-brightness-dec",
                "stage-brightness-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_brightness(-0.1, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_brightness(0.1, cx)),
            ))
            .children(StageEffect::ALL.into_iter().map(|effect| {
                let (dec, inc) = match effect {
                    StageEffect::CoverBreath => ("stage-breath-dec", "stage-breath-inc"),
                    StageEffect::BottomSpectrum => ("stage-spectrum-gain-dec", "stage-spectrum-gain-inc"),
                    StageEffect::BottomGlow => ("stage-glow-gain-dec", "stage-glow-gain-inc"),
                    StageEffect::FluidPulse => ("stage-fluid-gain-dec", "stage-fluid-gain-inc"),
                };
                step_row(
                    effect.strength_label(),
                    crate::i18n::text("ui-affects-only-this-effect-0-disables-motion-m-3dc8ba", "仅调此效果；0% 无律动，最高 300%"),
                    format!("{:.0}%", config.effect_strength(effect) * 100.0),
                    dec,
                    inc,
                    cx.listener(move |this, _, _, cx| this.adjust_stage_effect_strength(effect, -0.1, cx)),
                    cx.listener(move |this, _, _, cx| this.adjust_stage_effect_strength(effect, 0.1, cx)),
                )
            }))
            .child(step_row(
                crate::i18n::text("ui-spectrum-height-9bffa0","频谱高度"),
                crate::i18n::text("ui-stage-space-reserved-for-the-spectrum-48-220-fc57f1", "底部频谱占用的舞台高度，48–220 px"),
                format!("{:.0} px", config.spectrum_height),
                "stage-spectrum-height-dec",
                "stage-spectrum-height-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_height(-8.0, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_height(8.0, cx)),
            ))
            .child(step_row(
                crate::i18n::text("ui-spectrum-weight-b3cd16","频谱粗细"),
                crate::i18n::text("ui-bar-or-line-width-2-64-px-6f20d7", "阶梯柱宽或曲线线宽，2–64 px"),
                format!("{:.0} px", config.spectrum_bar_width),
                "stage-spectrum-width-dec",
                "stage-spectrum-width-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_bar_width(-2.0, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_bar_width(2.0, cx)),
            ))
            .child(step_row(
                crate::i18n::text("ui-spectrum-bands-4dc142","频谱条数"),
                crate::i18n::text("ui-number-of-displayed-frequency-bands-16-64-29e820", "显示的频段数量，16–64 条"),
                format!("{} 条", config.spectrum_bands),
                "stage-spectrum-bands-dec",
                "stage-spectrum-bands-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_bands(-8, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_bands(8, cx)),
            ))
            .child(step_row(
                crate::i18n::text("ui-glow-height-fb2eb1","光晕高度"),
                crate::i18n::text("ui-height-of-the-audio-reactive-glow-72-220-px-4cd7e8", "底部音频响应光晕的高度，72–220 px"),
                format!("{:.0} px", config.glow_height),
                "stage-glow-height-dec",
                "stage-glow-height-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_glow_height(-8.0, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_glow_height(8.0, cx)),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(crate::i18n::text("ui-spectrum-style-b44264","频谱样式"), crate::i18n::text("ui-stepped-bars-or-a-smooth-curve-2f28cf", "阶梯柱状或平滑曲线")))
                    .child(spectrum_style),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(crate::i18n::text("ui-spectrum-alignment-75f1c4","频谱对齐"), crate::i18n::text("ui-horizontal-position-of-the-spectrum-along-th-cccfe9", "整组频谱在舞台底部的水平位置")))
                    .child(spectrum_alignment),
            )
            .child(crate::ui::stage_settings_panel::stage_color_row(
                app,
                cx,
                crate::ui::stage_settings_panel::StageColorTarget::Fluid,
                crate::ui::components::dialog::DialogTheme::light(),
            ))
            .child(crate::ui::stage_settings_panel::stage_color_row(
                app,
                cx,
                crate::ui::stage_settings_panel::StageColorTarget::Breath,
                crate::ui::components::dialog::DialogTheme::light(),
            ))
            .child(crate::ui::stage_settings_panel::stage_color_row(
                app,
                cx,
                crate::ui::stage_settings_panel::StageColorTarget::Spectrum,
                crate::ui::components::dialog::DialogTheme::light(),
            ))
            .child(crate::ui::stage_settings_panel::stage_color_row(
                app,
                cx,
                crate::ui::stage_settings_panel::StageColorTarget::Glow,
                crate::ui::components::dialog::DialogTheme::light(),
            ))
            .child(toggle_row(
                crate::i18n::text("ui-cover-pulse-934d8e","封面呼吸"),
                crate::i18n::text("ui-bass-expands-the-cover-glow-while-mids-and-h-f5f164","低频扩大封面柔光，中高频轻提亮度，歌词背景保持暗色"),
                "stage-cover-breath",
                config.cover_breath,
                cx.listener(|this, _, _, cx| {
                    let enabled = !this.config.stage.cover_breath;
                    this.set_stage_cover_breath(enabled, cx);
                }),
            ))
            .child(toggle_row(
                crate::i18n::text("ui-bottom-spectrum-0d6b20","底部频谱"),
                crate::i18n::text("ui-low-to-high-frequencies-run-along-the-bottom-ac9b0e", "舞台底部从左到右排列低频到高频，歌词不随节拍跳动"),
                "stage-bottom-spectrum",
                config.bottom_spectrum,
                cx.listener(|this, _, _, cx| {
                    let enabled = !this.config.stage.bottom_spectrum;
                    this.set_stage_bottom_spectrum(enabled, cx);
                }),
            ))
            .child(toggle_row(
                crate::i18n::text("ui-bottom-glow-166268","底部光晕"),
                crate::i18n::text("ui-a-soft-glow-moves-with-the-bass-and-shares-t-ce84d7", "低矮柔边，只随低频在底部轻微起伏；与频谱共用颜色"),
                "stage-bottom-glow",
                config.bottom_glow,
                cx.listener(|this, _, _, cx| {
                    let enabled = !this.config.stage.bottom_glow;
                    this.set_stage_bottom_glow(enabled, cx);
                }),
            )),
    )
}

fn desktop_lyrics_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let config = &app.config.desktop_lyrics;
    card(
        crate::i18n::text("ui-desktop-lyrics-486b54","桌面歌词"),
        crate::i18n::text("ui-toggle-desktop-lyrics-from-the-player-bar-se-172b7d", "桌面歌词通过底部播放器“词”按钮显示/隐藏；这里配置桌面小组件的交互与样式"),
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(toggle_row(
                crate::i18n::text("ui-lock-desktop-lyrics-88e17a","锁定桌面歌词"),
                crate::i18n::text("ui-prevent-dragging-you-can-still-unlock-using-736432", "锁定后禁止拖动组件位置，仍可通过快捷键解锁"),
                "desktop-lyrics-lock",
                config.locked,
                cx.listener(|this, _, _, cx| this.toggle_desktop_lyrics_lock(cx)),
            ))
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(toggle_row(
                crate::i18n::text("ui-always-on-top-6e0c63","始终置顶"),
                crate::i18n::text("ui-on-windows-the-overlay-uses-a-non-activating-e1f3e6", "Windows 使用非激活 TOOLWINDOW 小组件 + HWND_TOPMOST，不进入普通窗口层级"),
                "desktop-lyrics-topmost",
                config.always_on_top,
                cx.listener(|this, _, _, cx| this.toggle_desktop_lyrics_topmost(cx)),
            ))
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(toggle_row(
                crate::i18n::text("ui-show-translation-9d7a1b","显示翻译"),
                crate::i18n::text("ui-show-translations-when-available-f71b8a", "歌词存在翻译时显示双语内容"),
                "desktop-lyrics-translation",
                config.show_translation,
                cx.listener(|this, _, _, cx| this.toggle_desktop_lyrics_translation(cx)),
            ))
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(toggle_row(
                crate::i18n::text("ui-show-next-line-ade9cc","显示下一句"),
                crate::i18n::text("ui-show-current-and-next-lyrics-together-33960f","双行模式同时显示当前句与下一句"),
                "desktop-lyrics-two-line",
                config.two_line,
                cx.listener(|this, _, _, cx| this.toggle_desktop_lyrics_two_line(cx)),
            ))
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(desktop_lyrics_alignment_row(app, cx))
            .child(step_row(
                crate::i18n::text("ui-lyric-size-7eb039","歌词字号"),
                crate::i18n::text("ui-desktop-lyric-size-b5da36", "透明桌面歌词主行字号"),
                format!("{:.0} px", config.font_size),
                "desktop-lyrics-font-dec",
                "desktop-lyrics-font-inc",
                cx.listener(|this, _, _, cx| this.adjust_desktop_lyrics_font(-2.0, cx)),
                cx.listener(|this, _, _, cx| this.adjust_desktop_lyrics_font(2.0, cx)),
            ))
            .child(desktop_lyrics_color_row(
                crate::i18n::text("ui-current-line-color-7dd122","当前歌词颜色"),
                config.active_color,
                LyricsColorTarget::Active,
                cx,
            ))
            .child(desktop_lyrics_color_row(
                crate::i18n::text("ui-next-line-color-eba3b5","下一句颜色"),
                config.inactive_color,
                LyricsColorTarget::Inactive,
                cx,
            ))
            .child(desktop_lyrics_color_row(
                crate::i18n::text("ui-translation-color-71891d","翻译颜色"),
                config.translation_color,
                LyricsColorTarget::Translation,
                cx,
            ))
            .child(div().flex().justify_end().child(action_button(
                "desktop-lyrics-reset-bounds",
                crate::i18n::text("ui-reset-desktop-lyric-position-15e72f","重置桌面歌词位置"),
                cx.listener(|this, _, _, cx| this.reset_desktop_lyrics_bounds(cx)),
            ))),
    )
}

fn desktop_lyrics_alignment_row(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let mut choices = div().flex().gap_2();
    for (alignment, label) in [
        (DesktopLyricsAlignment::Left, crate::i18n::text("ui-left-e2e0c4","左")),
        (DesktopLyricsAlignment::Center, crate::i18n::text("ui-center-a567bd","中")),
        (DesktopLyricsAlignment::Right, crate::i18n::text("ui-right-14ab1f","右")),
    ] {
        let active = app.config.desktop_lyrics.alignment == alignment;
        choices = choices.child(
            div()
                .id(SharedString::from(format!(
                    "desktop-lyrics-align-{alignment:?}"
                )))
                .px_3()
                .py_1p5()
                .rounded_full()
                .cursor_pointer()
                .bg(if active {
                    ACCENT_RED.into()
                } else {
                    theme::bg_hover()
                })
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if active { TEXT_WHITE } else { text_primary() })
                .transition(press_transition())
                .active(|style| style.scale(0.96))
                .child(label)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.set_desktop_lyrics_alignment(alignment, cx)
                    }),
                ),
        );
    }

    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(label_block(crate::i18n::text("ui-text-alignment-033e9b","文字对齐"), crate::i18n::text("ui-desktop-lyric-alignment-93a016","桌面歌词水平布局")))
        .child(choices)
}

fn desktop_lyrics_color_row(
    title: &'static str,
    current: u32,
    target: LyricsColorTarget,
    cx: &mut Context<MusicApp>,
) -> impl IntoElement {
    let mut palette = div().flex().items_center().gap_2();
    for color in [
        0xff_3b_5c, 0xff_95_00, 0x34_c7_59, 0x00_7a_ff, 0xaf_52_de, 0xf2_f2_f7,
    ] {
        let active = current == color;
        palette = palette.child(
            div()
                .id(SharedString::from(format!(
                    "lyrics-color-{target:?}-{color:06x}"
                )))
                .size(px(24.0))
                .rounded_full()
                .cursor_pointer()
                .bg(rgb(color))
                .border_1()
                .border_color(if active { ACCENT_RED } else { border_card() })
                .transition(press_transition())
                .active(|style| style.scale(0.90))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.set_desktop_lyrics_color(target, color, cx)
                    }),
                ),
        );
    }

    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(label_block(
            title,
            format!("#{:06X}", current & 0x00ff_ffff),
        ))
        .child(palette)
}

fn global_shortcuts_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let enabled = app.config.lyrics_shortcuts.enabled;
    card(
        crate::i18n::text("ui-system-wide-shortcuts-6f7dab","系统级全局快捷键"),
        crate::i18n::text("ui-off-by-default-control-playback-the-main-win-0fc41b", "默认关闭。开启后即使音栖岛不在前台，也可控制播放、主窗口和桌面歌词"),
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(toggle_row(
                crate::i18n::text("ui-enable-global-shortcuts-c6a591","启用全局快捷键"),
                if enabled {
                    crate::i18n::text("ui-registered-with-the-system-2d7334","已注册到系统")
                } else {
                    crate::i18n::text("ui-no-system-shortcuts-are-registered-by-defaul-58bc41","默认不注册任何系统热键")
                },
                "global-shortcuts-enabled",
                enabled,
                cx.listener(|this, _, _, cx| this.toggle_global_shortcuts(cx)),
            ))
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(shortcut_group_label(crate::i18n::text("ui-playback-controls-75028d", "播放控制")))
            .child(shortcut_row(crate::i18n::text("ui-play-pause-f03e2b", "播放 / 暂停"), "Ctrl + Alt + Space"))
            .child(shortcut_row(crate::i18n::text("ui-previous-track-8c7479", "上一首"), "Ctrl + Alt + ←"))
            .child(shortcut_row(crate::i18n::text("ui-next-track-486e42", "下一首"), "Ctrl + Alt + →"))
            .child(shortcut_row(crate::i18n::text("ui-back-10-seconds-597f6c", "快退 10 秒"), "Ctrl + Alt + Shift + ←"))
            .child(shortcut_row(crate::i18n::text("ui-forward-10-seconds-e0070d", "快进 10 秒"), "Ctrl + Alt + Shift + →"))
            .child(shortcut_row(crate::i18n::text("ui-volume-5-7674fc", "音量 -5%"), "Ctrl + Alt + -"))
            .child(shortcut_row(crate::i18n::text("ui-volume-5-5ac74c", "音量 +5%"), "Ctrl + Alt + ="))
            .child(shortcut_row(crate::i18n::text("ui-mute-unmute-e3bc04", "静音 / 恢复"), "Ctrl + Alt + M"))
            .child(shortcut_row(crate::i18n::text("ui-shuffle-f34b7c", "随机播放"), "Ctrl + Alt + S"))
            .child(shortcut_row(crate::i18n::text("ui-repeat-mode-f0a5f6", "循环模式"), "Ctrl + Alt + R"))
            .child(shortcut_group_label(crate::i18n::text("ui-window-controls-e7cfed", "窗口控制")))
            .child(shortcut_row(crate::i18n::text("ui-show-main-window-91a1d3", "显示主窗口"), "Ctrl + Alt + Y"))
            .child(shortcut_row(crate::i18n::text("ui-toggle-immersive-playback-882489", "切换沉浸播放"), "Ctrl + Alt + Enter"))
            .child(shortcut_group_label(crate::i18n::text("ui-lyrics-controls-e990e3", "歌词控制")))
            .child(shortcut_row(crate::i18n::text("ui-toggle-desktop-lyrics-85317e", "显示 / 隐藏桌面歌词"), "Ctrl + Alt + L"))
            .child(shortcut_row(crate::i18n::text("ui-toggle-lyrics-lock-2c74fb", "锁定 / 解锁歌词"), "Ctrl + Alt + K"))
            .child(shortcut_row(crate::i18n::text("ui-toggle-translation-5b8192", "显示 / 隐藏翻译"), "Ctrl + Alt + T"))
            .child(shortcut_row(crate::i18n::text("ui-increase-lyric-size-ed949b", "增大歌词字号"), "Ctrl + Alt + ↑"))
            .child(shortcut_row(crate::i18n::text("ui-decrease-lyric-size-046d61", "减小歌词字号"), "Ctrl + Alt + ↓")),
    )
}

fn shortcut_group_label(label: &'static str) -> impl IntoElement {
    div()
        .mt_1()
        .text_xs()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(text_tertiary())
        .child(label)
}

fn shortcut_row(label: &'static str, shortcut: &'static str) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(div().text_sm().text_color(text_secondary()).child(label))
        .child(
            div()
                .px_3()
                .py_1p5()
                .rounded_full()
                .bg(theme::bg_pill())
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(text_primary())
                .child(shortcut),
        )
}

fn storage_directory_rows(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    use crate::settings::StorageDirectory;
    let download = app.storage_directory(StorageDirectory::Downloads);
    let cache = app.storage_directory(StorageDirectory::Cache);
    let cache_pending = cache != app.active_cache_root;
    let label = crate::i18n::text("storage-change-folder", "更改目录");
    let row = |title, path: std::path::PathBuf, kind, id, cx: &mut Context<MusicApp>| {
        div().flex().min_w(px(0.0)).flex_wrap().items_center().justify_between().gap_3()
            .child(div().flex_1().min_w(px(120.0))
                .child(label_block(title, path.to_string_lossy().into_owned())))
            .child(action_button(id, label, cx.listener(move |app, _, _, cx| {
                app.choose_storage_directory(kind, cx);
            })))
    };
    div().flex().flex_col().gap_4()
        .child(row(crate::i18n::text("storage-download-folder", "下载目录"), download,
            StorageDirectory::Downloads, "settings-download-folder", cx))
        .child(div().h(px(1.0)).bg(border_hairline()))
        .child(row(crate::i18n::text("storage-cache-folder", "缓存目录"), cache,
            StorageDirectory::Cache, "settings-cache-folder", cx))
        .child(div().text_xs().text_color(text_tertiary()).child(
            if cache_pending {
                crate::i18n::text("storage-cache-restart", "重启后启用新缓存目录，旧文件不会移动或删除。")
            } else {
                crate::i18n::text("storage-cache-hint", "用于封面、歌词和在线播放缓存，旧目录的数据不会迁移。")
            }
        ))
        .when(cache_pending, |row| row.child(div().text_xs().text_color(text_tertiary())
            .child(format!("{} {}", crate::i18n::text("storage-cache-active", "当前使用："),
                app.active_cache_root.display()))))
}

fn storage_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    card(
        crate::i18n::text("storage-folders-title", "存储目录"),
        crate::i18n::text("storage-folders-hint", "管理下载位置和在线播放缓存位置"),
        div().flex().flex_col().gap_4()
            .child(storage_directory_rows(app, cx))
            .child(super::storage_chart::render(app, cx)),
    )
}

fn directories_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    // Android can read only user-selected documents, not monitor music folders.
    if cfg!(target_os = "android") {
        return storage_group(app, cx).into_any_element();
    }
    let mut list = div().flex().flex_col().gap_2();
    if app.config.music_dirs.is_empty() {
        list = list.child(
            div()
                .text_xs()
                .text_color(text_tertiary())
                .child(crate::i18n::text("ui-no-music-folders-yet-7afedc", "尚未添加音乐目录")),
        );
    } else {
        for dir in &app.config.music_dirs {
            list = list.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_xl()
                    .bg(theme::bg_hover())
                    .text_xs()
                    .text_color(text_primary())
                    .child(dir.to_string_lossy().to_string()),
            );
        }
    }
    let storage = storage_group(app, cx).into_any_element();
    let music = card(
        crate::i18n::text("ui-music-folders-and-monitoring-7f2917","本地音乐目录与监控"),
        crate::i18n::text("ui-watch-folders-for-changes-and-rebuild-the-lo-e13b56", "目录变化自动增量同步；必要时可重建本地索引"),
        div().flex().flex_col().gap_4().child(list).child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(action_button(
                    "settings-add-folder",
                    crate::i18n::text("ui-add-folder-45da2d","添加文件夹"),
                    cx.listener(|this, _, _, cx| this.choose_folder(cx)),
                ))
                .child(action_button(
                    "settings-rescan",
                    crate::i18n::text("ui-quick-sync-0d9d7d","增量同步"),
                    cx.listener(|this, _, _, cx| this.rescan_library(cx)),
                ))
                .child(action_button(
                    "settings-reset-index",
                    crate::i18n::text("ui-rebuild-index-9b178a","重建索引"),
                    cx.listener(|this, _, _, cx| this.reset_library_index(cx)),
                )),
        ),
    );
    div().flex().flex_col().gap_4().child(storage).child(music).into_any_element()
}

fn online_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    card(
        crate::i18n::text("ui-online-metadata-artwork-and-lyrics-feb74c","在线元数据、封面与歌词"),
        crate::i18n::text("ui-prefer-local-artwork-online-services-fill-mi-7c0fa3", "本地封面保持最高优先级；在线服务只补全缺失信息，并继续使用统一候选匹配器"),
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(toggle_row(
                crate::i18n::text("ui-online-metadata-and-artwork-fallback-ac615d", "联网元数据与封面 fallback"),
                crate::i18n::text("ui-netease-qq-spotify-migu-qianqian-kugou-music-59e176", "网易、QQ、Spotify、咪咕、千千、酷狗 + MusicBrainz/AcoustID"),
                "settings-online-meta",
                app.config.online_metadata,
                cx.listener(|this, _, _, cx| this.toggle_online_metadata(cx)),
            ))
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(toggle_row(
                crate::i18n::text("ui-online-lyrics-55bcd3","在线歌词"),
                crate::i18n::text("ui-prefer-local-lyrics-then-look-for-lyrics-and-bb8eaf", "本地歌词优先，缺失后再尝试在线同步歌词与翻译"),
                "settings-online-lyrics",
                app.config.online_lyrics,
                cx.listener(|this, _, _, cx| this.toggle_online_lyrics(cx)),
            ))
            .child(div().h(px(1.0)).bg(border_hairline()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(
                        crate::i18n::text("ui-acoustid-fingerprint-067556", "AcoustID 音频指纹"),
                        if app
                            .config
                            .acoustid_api_key
                            .as_deref()
                            .is_some_and(|key| !key.trim().is_empty())
                        {
                            crate::i18n::text("ui-api-key-configured-95f7dc","已配置 API Key")
                        } else {
                            crate::i18n::text("ui-not-configured-matching-uses-local-tags-and-975708", "未配置，当前主要依赖本地标签与在线候选匹配")
                        },
                    ))
                    .child(action_button(
                        "settings-acoustid",
                        crate::i18n::text("ui-configure-key-da3535","配置密钥"),
                        cx.listener(|this, _, _, cx| this.edit_acoustid_key(cx)),
                    )),
            )
            .child(div().flex().justify_end().child(action_button(
                "settings-retry-enrichment",
                crate::i18n::text("ui-identify-current-track-again-09a08d","重新识别当前曲目"),
                cx.listener(|this, _, _, cx| this.retry_current_enrichment(cx)),
            ))),
    )
}

fn appearance_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    use crate::settings::PlayerChromeSettings;
    let radius = app.config.player_chrome.floating_corner_radius();
    let weak = cx.weak_entity();
    let preview = weak.clone();
    let mut corner_slider = crate::ui::components::slider::InteractiveSliderState::new(
        "floating-corner-radius",
        |_, _| {},
        move |ratio, cx| { let _ = preview.update(cx, |app, cx| app.update_floating_corner(ratio, false, cx)); },
        move |ratio, cx| { let _ = weak.update(cx, |app, cx| app.update_floating_corner(ratio, true, cx)); },
    );
    corner_slider.defer_commit_until_release();
    let corner_slider = corner_slider.render(f32::from(radius) / f32::from(PlayerChromeSettings::MAX_FLOAT_RADIUS), SliderStyle::settings_control());
    card(
        crate::i18n::text("ui-appearance-and-motion-dd2cbb","视觉与动效"),
        crate::i18n::text("ui-player-bar-appearance-immersive-controls-and-7e1536","播放条外观、沉浸控件和舞台动态背景"),
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(interface_preferences(app, cx))
            .child(toggle_row(
                crate::i18n::text("ui-floating-player-bar-0ea989","悬浮播放条"),
                crate::i18n::text("ui-float-the-player-bar-away-from-the-window-ed-b09e0a", "改用与窗口边缘分离的播放条；关闭后保留原版布局"),
                "settings-floating-transport",
                app.config.player_chrome.floating_transport,
                cx.listener(|this, _, _, cx| this.toggle_floating_transport(cx)),
            ))
            .child(step_row(
                crate::i18n::text("ui-floating-player-width-79b3c3","悬浮播放条宽度"),
                crate::i18n::text("ui-60-100-of-available-width-with-space-reserve-73a5de", "占窗口可用宽度的 60–100%；窄窗口保留按钮所需空间"),
                format!("{}%", app.config.player_chrome.floating_width_percent()),
                "floating-width-dec", "floating-width-inc",
                cx.listener(|app, _, _, cx| app.adjust_floating_width(-5, cx)),
                cx.listener(|app, _, _, cx| app.adjust_floating_width(5, cx)),
            ))
            .child(div().flex().items_center().justify_between().gap_4()
                .child(label_block(crate::i18n::text("ui-floating-player-corners-8a1d0c","悬浮播放条圆角"), crate::i18n::text("ui-drag-from-0-36-px-only-affects-the-floating-442026", "拖动调节 0–36 px；仅影响悬浮播放条")))
                .child(div().flex().items_center().gap_3()
                    .child(corner_slider.w(px(170.0)))
                    .child(div().w(px(42.0)).text_right().text_sm().child(format!("{radius} px")))))
            .child(toggle_row(
                crate::i18n::text("ui-liquid-glass-b1c9c1","液态玻璃"),
                if cfg!(nova_liquid_backdrop) {
                    crate::i18n::text("ui-floating-player-bar-only-switch-off-to-use-g-4c2e60", "仅用于悬浮播放条；关闭后改用普通高斯模糊")
                } else {
                    crate::i18n::text("ui-floating-player-bar-only-this-build-supports-cc91b9", "仅用于悬浮播放条；当前构建支持模糊和高光，不支持折射")
                },
                "settings-player-liquid-glass",
                app.config.player_chrome.liquid_glass,
                cx.listener(|this, _, _, cx| this.toggle_player_liquid_glass(cx)),
            ))
            .child(step_row(
                crate::i18n::text("ui-liquid-glass-blur-5ca8f1","液态玻璃模糊"),
                crate::i18n::text("ui-floating-player-bar-only-zero-disables-blur-1fb5bf", "仅用于悬浮播放条；0 为不模糊"),
                format!("{} px", app.config.player_chrome.blur(true)),
                "player-liquid-blur-dec", "player-liquid-blur-inc",
                cx.listener(|app, _, _, cx| app.adjust_player_glass_blur(true, -1, cx)),
                cx.listener(|app, _, _, cx| app.adjust_player_glass_blur(true, 1, cx)),
            ))
            .child(step_row(
                crate::i18n::text("ui-frosted-glass-blur-f3d248","普通玻璃模糊"),
                crate::i18n::text("ui-floating-player-bar-only-zero-disables-blur-1fb5bf", "仅用于悬浮播放条；0 为不模糊"),
                format!("{} px", app.config.player_chrome.blur(false)),
                "player-frosted-blur-dec", "player-frosted-blur-inc",
                cx.listener(|app, _, _, cx| app.adjust_player_glass_blur(false, -1, cx)),
                cx.listener(|app, _, _, cx| app.adjust_player_glass_blur(false, 1, cx)),
            ))
            .child(toggle_row(
                crate::i18n::text("ui-animated-ambient-background-675ecc","动态弥散背景"),
                crate::i18n::text("ui-animate-the-fluid-background-or-keep-a-stati-ef748d", "开启后流体背景随时间缓慢流动；关闭后使用静态封面渐变"),
                "settings-blur-toggle",
                app.config.dynamic_blur,
                cx.listener(|this, _, _, cx| this.toggle_blur(cx)),
            ))
            .child(step_row(
                "Blur Radius",
                crate::i18n::text("ui-stage-background-blur-radius-2-80-px-5bf1f1", "沉浸舞台背景柔化半径，2–80 px"),
                format!("{:.0} px", app.config.blur_radius),
                "settings-blur-dec",
                "settings-blur-inc",
                cx.listener(|this, _, _, cx| this.adjust_blur_radius(-2.0, cx)),
                cx.listener(|this, _, _, cx| this.adjust_blur_radius(2.0, cx)),
            )),
    )
}

fn log_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let debug = app.config.log.level.eq_ignore_ascii_case("debug");
    let subtitle = format!("当前级别：{}", app.config.log.level.to_uppercase());
    card(
        crate::i18n::text("ui-logging-and-diagnostics-132648","日志与系统诊断"),
        crate::i18n::text("ui-debug-logs-include-dsp-decoding-smart-cue-ne-06290b", "Debug 模式输出音频 DSP、解码、Smart Cue、网络与 GPUI 详细跟踪信息"),
        toggle_row(
            crate::i18n::text("ui-debug-logging-9daae8", "Debug 详细日志"),
            subtitle,
            "settings-debug-log",
            debug,
            cx.listener(|this, _, _, cx| this.toggle_debug_log(cx)),
        ),
    )
}

fn card(title: &str, subtitle: &str, content: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_4()
        .p_6()
        .rounded_2xl()
        .bg(theme::bg_card())
        .border_1()
        .border_color(border_card())
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_base()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(text_primary())
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(text_tertiary())
                        .child(subtitle.to_owned()),
                ),
        )
        .child(content)
}

fn label_block(title: &str, subtitle: impl Into<SharedString>) -> impl IntoElement {
    let subtitle = subtitle.into();
    div()
        .when(cfg!(target_os = "android"), |label| label.min_w(px(0.0)))
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(text_primary())
                .child(title.to_owned()),
        )
        .child(div().text_xs().text_color(text_tertiary()).child(subtitle))
}

fn step_row(
    title: &str,
    subtitle: &str,
    value: String,
    dec_id: impl Into<gpui::ElementId>,
    inc_id: impl Into<gpui::ElementId>,
    on_dec: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    on_inc: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_5()
        .when(cfg!(target_os = "android"), |row| row.flex_col().items_start().gap_2())
        .child(label_block(title, subtitle.to_owned()))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(step_button(dec_id, "−", on_dec))
                .child(
                    div()
                        .min_w(px(72.0))
                        .text_center()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(text_primary())
                        .child(value),
                )
                .child(step_button(inc_id, "+", on_inc)),
        )
}

fn spatial_control_key(control: SpatialControl) -> &'static str {
    match control {
        SpatialControl::Width => "width",
        SpatialControl::Depth => "depth",
        SpatialControl::Distance => "distance",
        SpatialControl::Mix => "mix",
        SpatialControl::Crossfeed => "crossfeed",
        SpatialControl::Room => "room",
        SpatialControl::Immersive3d => "3d",
        SpatialControl::MotionSpeed => "motion-speed",
        SpatialControl::MotionRadius => "motion-radius",
        SpatialControl::MotionIntensity => "motion-intensity",
    }
}

fn preset_chip(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    active: bool,
    handler: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_3()
        .py_1p5()
        .rounded_full()
        .cursor_pointer()
        .bg(if active {
            ACCENT_RED.into()
        } else {
            theme::bg_hover()
        })
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(if active { TEXT_WHITE } else { text_primary() })
        .transition(press_transition())
        .active(|style| style.scale(0.96))
        .child(label)
        .on_mouse_down(gpui::MouseButton::Left, handler)
}

fn readonly_chip(label: &'static str, active: bool) -> impl IntoElement {
    div()
        .px_3()
        .py_1p5()
        .rounded_full()
        .bg(if active {
            ACCENT_RED.into()
        } else {
            theme::bg_hover()
        })
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(if active { TEXT_WHITE } else { text_primary() })
        .child(label)
}

fn step_button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    handler: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .size(px(if cfg!(target_os = "android") { 44.0 } else { 26.0 }))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .bg(theme::bg_hover())
        .border_1()
        .border_color(border_card())
        .transition(press_transition())
        .active(|style| style.scale(0.92))
        .child(theme::themed_icon(
            if label == "−" { icon!(minus) } else { icon!(plus) },
            14.0,
            text_primary().into(),
        ))
        .on_mouse_down(gpui::MouseButton::Left, handler)
}

fn toggle_switch(
    id: impl Into<gpui::ElementId>,
    active: bool,
    handler: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    crate::ui::components::switch::toggle_switch(
        id,
        active,
        crate::ui::components::switch::SwitchStyle::light(),
        handler,
    )
}

fn toggle_row(
    title: &str,
    subtitle: impl Into<SharedString>,
    id: impl Into<gpui::ElementId>,
    active: bool,
    handler: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(label_block(title, subtitle))
        .child(toggle_switch(id, active, handler))
}

fn action_button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    handler: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_4()
        .py_2()
        .rounded_full()
        .cursor_pointer()
        .bg(theme::bg_hover())
        .border_1()
        .border_color(border_card())
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(text_primary())
        .transition(press_transition())
        .active(|style| style.scale(0.96))
        .child(label)
        .on_mouse_down(gpui::MouseButton::Left, handler)
}

fn value_badge(value: impl Into<SharedString>) -> impl IntoElement {
    div()
        .px_2p5()
        .py_1()
        .rounded_full()
        .bg(theme::bg_pill())
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(text_secondary())
        .child(value.into())
}

fn eq_preset_name(preset: EqPreset) -> &'static str {
    match preset {
        EqPreset::Flat => crate::i18n::text("ui-flat-fd7045", "Flat 原声"),
        EqPreset::Pop => crate::i18n::text("ui-pop-3cd544", "Pop 流行"),
        EqPreset::Rock => crate::i18n::text("ui-rock-616f3f", "Rock 摇滚"),
        EqPreset::Vocal => crate::i18n::text("ui-vocal-239d80", "Vocal 人声"),
        EqPreset::Classical => crate::i18n::text("ui-classical-40c056", "Classical 古典"),
    }
}

fn spatial_preset_name(preset: SpatialPreset) -> &'static str {
    match preset {
        SpatialPreset::Hifi => "HiFi Direct",
        SpatialPreset::Studio => crate::i18n::text("ui-studio-6d929c", "Studio 监听"),
        SpatialPreset::Wide => crate::i18n::text("ui-wide-6697b5", "Wide 宽阔"),
        SpatialPreset::Headphones => crate::i18n::text("ui-headphones-868ef1", "Headphone 耳机"),
        SpatialPreset::ConcertHall => crate::i18n::text("ui-concert-hall-541fdf", "Concert Hall 音乐厅"),
        SpatialPreset::LiveConcert => crate::i18n::text("ui-live-concert-1b7a45", "Live Concert 演唱会"),
        SpatialPreset::Cinema => crate::i18n::text("ui-cinema-c795ba", "Cinema 影院"),
        SpatialPreset::Immersive3d => crate::i18n::text("ui-immersive-d91e34", "Immersive 全景声场"),
        SpatialPreset::Orbit8d => crate::i18n::text("ui-8d-spherical-motion-815a7d", "8D 球面轨迹"),
        SpatialPreset::Orbit360 => crate::i18n::text("ui-360-orbit-4860d9", "360° 环绕"),
        SpatialPreset::Pendulum => crate::i18n::text("ui-pendulum-d9f290", "Pendulum 左右摆动"),
        SpatialPreset::FrontBack => crate::i18n::text("ui-front-back-8cedbc", "Front/Back 前后穿梭"),
        SpatialPreset::Planetary => crate::i18n::text("ui-planetary-246398", "Planetary 音乐行星"),
        SpatialPreset::NearEar => crate::i18n::text("ui-near-ear-5fed86", "Near Ear 近耳旋绕"),
        SpatialPreset::HelixSphere => crate::i18n::text("ui-helix-a91e07", "Helix 全域螺旋"),
    }
}
