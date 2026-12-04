use gpui::{Context, IntoElement, SharedString, div, prelude::*, px, rgb};
use lucide_gpui::icon;

use crate::{
    audio::{EqPreset, SpatialPreset, classify_smart_audio},
    desktop_lyrics::LyricsColorTarget,
    model::{SourceLayoutOverride, SpatialMotionMode, TransitionMode, VirtualBedMode},
    preferences::SpatialControl,
    settings::{
        DesktopLyricsAlignment, SpectrumAlignment, SpectrumStyle, StageLyricAlignment,
        StageLyricMotion,
    },
};

use super::{
    components::{SliderStyle, interactive_slider, interactive_vertical_slider},
    shell::MusicApp,
    theme::{
        self, ACCENT_RED, BORDER_CARD, BORDER_HAIRLINE, TEXT_PRIMARY, TEXT_SECONDARY,
        TEXT_TERTIARY, TEXT_WHITE, press_transition,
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
                .pt_5()
                .pb_3()
                .bg(theme::BG_CARD)
                .border_b_1()
                .border_color(BORDER_HAIRLINE)
                .child(header())
                .child(div().mt_3().child(settings_tabs(&scroll, cx))),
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
                .scrollbar_width(px(9.0))
                .track_scroll(&scroll)
                .flex()
                .flex_col()
                .px_8()
                .pt_5()
                .pb_8()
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
        ("音频", 0usize),
        ("EQ", 2),
        ("空间", 3),
        ("实验室", 4),
        ("播放", 5),
        ("歌词", 7),
        ("系统", 8),
        ("外观 / 诊断", 11),
    ];

    let mut row = div().w_full().flex().flex_wrap().items_center().gap_2();
    for (index, (label, target)) in tabs.into_iter().enumerate() {
        let selected = index == active;
        let handle = scroll.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("settings-tab-{index}")))
                .px_3()
                .py_1p5()
                .rounded_full()
                .cursor_pointer()
                .bg(if selected {
                    ACCENT_RED.into()
                } else {
                    theme::bg_hover()
                })
                .border_1()
                .border_color(if selected { ACCENT_RED } else { BORDER_CARD })
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if selected { TEXT_WHITE } else { TEXT_PRIMARY })
                .hover(|style| style.opacity(0.88))
                .transition(press_transition())
                .active(|style| style.scale(0.96))
                .child(label)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |_this, _, _, cx| {
                        handle.scroll_to_top_of_item(target);
                        cx.notify();
                    }),
                ),
        );
    }
    row
}

fn header() -> impl IntoElement {
    div()
        .text_2xl()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(TEXT_PRIMARY)
        .child("偏好设置")
}

fn audio_device_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let mut devices = div().flex().flex_col().gap_2();
    if app.output_devices.is_empty() {
        devices = devices.child(
            div()
                .text_xs()
                .text_color(TEXT_TERTIARY)
                .child("未检测到可用音频输出设备"),
        );
    } else {
        for device in &app.output_devices {
            let id = device.id.clone();
            let active = app.config.output_device.as_deref() == Some(device.id.as_str());
            devices = devices.child(
                div()
                    .id(SharedString::from(format!("settings-output-{}", device.id)))
                    .flex()
                    .items_center()
                    .justify_between()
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
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(TEXT_PRIMARY)
                                    .child(device.name.clone()),
                            )
                            .child(div().text_xs().text_color(TEXT_TERTIARY).child(format!(
                                "{} Hz · {} 声道 · {} · 最高 {} Hz / {} 声道",
                                device.sample_rate,
                                device.channels,
                                if device.float_output {
                                    "F32"
                                } else {
                                    device.sample_format.as_str()
                                },
                                device.max_sample_rate,
                                device.max_channels
                            ))),
                    )
                    .child(value_badge(if active { "使用中" } else { "切换" }))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.set_output_device(id.clone(), cx)),
                    ),
            );
        }
    }

    card(
        "音频硬件与输出",
        "输出设备切换后重新建立音频引擎，并恢复当前持久化 DSP 策略",
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(step_row(
                "主输出音量",
                "播放器最终输出增益",
                format!("{}%", (app.config.volume * 100.0).round() as u32),
                "settings-volume-dec",
                "settings-volume-inc",
                cx.listener(|this, _, _, cx| this.adjust_volume(-0.05, cx)),
                cx.listener(|this, _, _, cx| this.adjust_volume(0.05, cx)),
            ))
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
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
        .unwrap_or_else(|| "播放歌曲后显示当前自动识别结果".to_string());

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
    .w(px(280.0));

    card(
        "智能音效 · 自动曲风匹配",
        "根据 Genre、标题、专辑和音源标签选择 EQ 与静态空间参数；已标记 8D / 360° / Binaural / Atmos 的音源避免重复空间化",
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
                        "自动调音",
                        "每次切歌由音频工作线程重新判断，不依赖设置页存活",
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
                    .child(label_block("当前识别", current_profile))
                    .child(value_badge(if app.config.smart_audio.enabled {
                        "自动应用"
                    } else {
                        "仅预览"
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .child(label_block(
                        "自动调音强度",
                        "低强度保留更多手动基线，高强度更接近曲风推荐参数",
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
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
        presets = presets.child(readonly_chip("Custom 自定义", true));
    }

    let frequencies = [
        "31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
    ];
    let mut bands = div().flex().items_end().justify_between().gap_2().px_2();
    for (index, frequency) in frequencies.into_iter().enumerate() {
        bands = bands.child(eq_band(app, cx, index, frequency));
    }

    card(
        "专业 10 段图形均衡器",
        "Slider 用于快速定位；每段保留 − / + 精调按钮，单次 0.5 dB，避免拖拽难以准确落点",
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
                "Preamp 前级增益",
                "提升多个频段时可降低前级，给数字峰值保留余量",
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
                    .bg(theme::BG_CARD)
                    .border_1()
                    .border_color(BORDER_CARD)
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
                    TEXT_TERTIARY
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
                .text_color(TEXT_SECONDARY)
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
        presets = presets.child(readonly_chip("Custom 自定义", true));
    }

    let mut virtual_beds = div().flex().flex_wrap().items_center().gap_2();
    for (mode, label) in [
        (VirtualBedMode::Auto, "Auto 自动"),
        (VirtualBedMode::Off, "Off 直通"),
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
        (SourceLayoutOverride::None, "None 不覆盖"),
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
            "声场宽度 Width",
            "M/S 侧声道扩展",
            SpatialControl::Width,
            app.config.spatial.width,
        ),
        (
            "空间深度 Depth",
            "早期反射与纵深",
            SpatialControl::Depth,
            app.config.spatial.depth,
        ),
        (
            "听感距离 Distance",
            "空气吸收和距离衰减",
            SpatialControl::Distance,
            app.config.spatial.distance,
        ),
        (
            "空间混合 Mix",
            "原始信号与空间信号比例",
            SpatialControl::Mix,
            app.config.spatial.mix,
        ),
        (
            "Crossfeed",
            "耳机左右声道交叉馈送",
            SpatialControl::Crossfeed,
            app.config.spatial.crossfeed,
        ),
        (
            "Room Size",
            "参数化早期反射与晚期扩散场的空间尺度",
            SpatialControl::Room,
            app.config.spatial.room_size,
        ),
        (
            "Envelopment 空间包围度",
            "控制外部化以及上下、侧后方的包围感，不代表额外实体声道",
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
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
            .child(spatial_parameter_row(
                "运动速度 Speed",
                "音频采样时钟驱动的球面轨迹速度",
                SpatialControl::MotionSpeed,
                format!("{:.3} Hz", app.config.spatial.motion_speed_hz),
                0.01,
                cx,
            ))
            .child(spatial_parameter_row(
                "轨道半径 Radius",
                "虚拟声源或完整 speaker bed 相对听者的运动尺度",
                SpatialControl::MotionRadius,
                format!(
                    "{}%",
                    (app.config.spatial.motion_radius * 100.0).round() as u32
                ),
                0.05,
                cx,
            ))
            .child(spatial_parameter_row(
                "运动强度 Intensity",
                "Scene Motion 对球形声场姿态的作用强度",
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
                        "轨道方向",
                        "8D / 360° / 前后 / 行星 / Helix 等 Scene Motion 的运动方向",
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
                            .text_color(TEXT_PRIMARY)
                            .child(if app.config.spatial.clockwise {
                                "顺时针 CW · 点击反转"
                            } else {
                                "逆时针 CCW · 点击反转"
                            })
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.toggle_spatial_direction(cx)),
                            ),
                    ),
            );
    }

    card(
        "专业空间音频 · 参数化双耳球形声场",
        "HiFi Direct 保持低处理参考；音乐厅、演唱会、影院与 Immersive 使用静态空间场；8D / 360° / Planetary / Helix 使用音频时钟 Scene Motion。Helix 可穿越上下半球，不伪造 7.1.4 不存在的 floor speaker。",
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
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label_block(
                        "Stereo Virtual Speaker Bed",
                        "仅用于 Mono/Stereo。Auto 按当前空间参数选择内部虚拟声床；Off 使用双耳直通，保留 L/R 差异并以相位安全的 M/S 侧场扩展空间，不合成虚拟音箱。这里不会声明现有多声道 PCM 的 speaker layout。",
                    ))
                    .child(virtual_beds),
            )
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label_block(
                        "Source Layout Override",
                        "仅用于 codec/container 没有可靠 speaker metadata 的离散多声道 PCM。选择值必须与实际 PCM 声道数精确匹配；可靠 metadata 永远优先。该声明独立于 Spatial 开关，因此 HiFi Direct 也可保留正确的 Native Speaker Bed 几何。",
                    ))
                    .child(source_layouts),
            )
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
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
        "Audio Laboratory · 专业音频分析",
        "实时对比 SOURCE / POST-EQ / POST-SPATIAL。关闭后停止频谱、LUFS、True Peak 与历史采样，不给正常播放热路径增加分析开销",
        toggle_row(
            "显示独立分析窗口",
            if enabled {
                "分析器正在运行"
            } else {
                "仅在需要 A/B/C、频谱、相位和响度诊断时开启"
            },
            "settings-audio-laboratory-toggle",
            enabled,
            cx.listener(|this, _, _, cx| {
                if crate::audio::audio_debug_enabled() {
                    crate::audio_debug_window::shutdown(cx);
                    this.status = "Audio Laboratory 已关闭".into();
                } else if let Err(error) = crate::audio_debug_window::open(cx) {
                    crate::audio::set_audio_debug_enabled(false);
                    this.status = format!("打开 Audio Laboratory 失败：{error:#}");
                    tracing::warn!(error = %error, "Audio Laboratory 窗口打开失败");
                } else {
                    this.status = "Audio Laboratory 已打开".into();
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
            "直接切换",
            "预加载后无额外淡化，自动换曲保持连续",
        ),
        (
            TransitionMode::FadeOutIn,
            "淡出淡入",
            "当前曲淡出，再让下一首平滑淡入",
        ),
        (
            TransitionMode::Crossfade,
            "交叉淡化",
            "两首同时解码，用平滑恒和曲线重叠混合",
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
                .border_color(if active { ACCENT_RED } else { BORDER_CARD })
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
                        .text_color(if active { ACCENT_RED } else { TEXT_PRIMARY })
                        .child(label),
                )
                .child(
                    div()
                        .mt_1()
                        .text_xs()
                        .text_color(TEXT_TERTIARY)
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
            "过渡时长",
            if app.config.transition.mode == TransitionMode::Crossfade {
                "进入当前曲尾部窗口后提前启动下一首解码和重叠混音"
            } else {
                "总时长平均分配给淡出与淡入"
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
                        "Smart Cue 智能入点",
                        "后台分析下一首前段能量包络，只跳过明确静音/无效空白；古典、氛围、人声使用更保守上限",
                    ))
                    .child(toggle_switch(
                        "transition-smart-cue",
                        app.config.transition.smart_cue,
                        cx.listener(|this, _, _, cx| this.toggle_transition_smart_cue(cx)),
                    )),
            )
            .child_if(app.config.transition.smart_cue, || {
                step_row(
                    "最大智能跳过",
                    "安全上限而非固定跳过；检测不到稳定 onset 时从 0 开始",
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
        "下一首音乐 · 自动过渡",
        "仅作用于自动换曲。Crossfade 在音频工作线程中同时解码两首歌，并利用预加载阶段 Smart Cue 找到下一首更自然的进入位置",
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
                    .child(label_block("自动过渡", "关闭时保持普通直接切换"))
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
        (StageLyricAlignment::Left, "左对齐"),
        (StageLyricAlignment::Center, "居中"),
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
                .text_color(if active { TEXT_WHITE } else { TEXT_PRIMARY })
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
        (SpectrumStyle::Bars, "阶梯"),
        (SpectrumStyle::Curve, "曲线"),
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
                .text_color(if active { TEXT_WHITE } else { TEXT_PRIMARY })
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
        (SpectrumAlignment::Left, "左"),
        (SpectrumAlignment::Center, "居中"),
        (SpectrumAlignment::Right, "右"),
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
                .text_color(if active { TEXT_WHITE } else { TEXT_PRIMARY })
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
        (StageLyricMotion::Full, "完整"),
        (StageLyricMotion::Simplified, "简化"),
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
                .text_color(if active { TEXT_WHITE } else { TEXT_PRIMARY })
                .transition(press_transition())
                .child(label)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_stage_motion(value, cx)),
                ),
        );
    }
    card(
        "沉浸式舞台",
        "舞台设置弹窗与主界面共用同一份配置；调整立即生效并在下次打开时沿用",
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(step_row(
                "歌词字号",
                "沉浸舞台主歌词字号",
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
                    .child(label_block("歌词对齐", "舞台歌词水平布局"))
                    .child(alignment),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block("歌词动效", "完整保留长音字形动画，简化只保留基础揭示"))
                    .child(motion),
            )
            .child(step_row(
                "背景亮度",
                "沉浸舞台流体背景亮度",
                format!("{:.0}%", config.background_brightness * 100.0),
                "stage-brightness-dec",
                "stage-brightness-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_brightness(-0.1, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_brightness(0.1, cx)),
            ))
            .child(step_row(
                "效果强度",
                "封面呼吸、底部频谱、底部光晕与流体背景律动的共同强度",
                format!("{:.0}%", config.effect_intensity * 100.0),
                "stage-effect-intensity-dec",
                "stage-effect-intensity-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_effect_intensity(-0.1, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_effect_intensity(0.1, cx)),
            ))
            .child(step_row(
                "频谱高度",
                "底部频谱占用的舞台高度，48–220 px",
                format!("{:.0} px", config.spectrum_height),
                "stage-spectrum-height-dec",
                "stage-spectrum-height-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_height(-8.0, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_height(8.0, cx)),
            ))
            .child(step_row(
                "频谱粗细",
                "阶梯柱宽或曲线线宽，2–64 px",
                format!("{:.0} px", config.spectrum_bar_width),
                "stage-spectrum-width-dec",
                "stage-spectrum-width-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_bar_width(-2.0, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_bar_width(2.0, cx)),
            ))
            .child(step_row(
                "频谱条数",
                "显示的频段数量，16–64 条",
                format!("{} 条", config.spectrum_bands),
                "stage-spectrum-bands-dec",
                "stage-spectrum-bands-inc",
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_bands(-8, cx)),
                cx.listener(|this, _, _, cx| this.adjust_stage_spectrum_bands(8, cx)),
            ))
            .child(step_row(
                "光晕高度",
                "底部音频响应光晕的高度，72–220 px",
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
                    .child(label_block("频谱样式", "阶梯柱状或平滑曲线"))
                    .child(spectrum_style),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block("频谱对齐", "整组频谱在舞台底部的水平位置"))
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
                "封面呼吸",
                "低频扩大封面柔光，中高频轻提亮度，歌词背景保持暗色",
                "stage-cover-breath",
                config.cover_breath,
                cx.listener(|this, _, _, cx| {
                    let enabled = !this.config.stage.cover_breath;
                    this.set_stage_cover_breath(enabled, cx);
                }),
            ))
            .child(toggle_row(
                "底部频谱",
                "舞台底部从左到右排列低频到高频，歌词不随节拍跳动",
                "stage-bottom-spectrum",
                config.bottom_spectrum,
                cx.listener(|this, _, _, cx| {
                    let enabled = !this.config.stage.bottom_spectrum;
                    this.set_stage_bottom_spectrum(enabled, cx);
                }),
            ))
            .child(toggle_row(
                "底部光晕",
                "低矮柔边，只随低频在底部轻微起伏；与频谱共用颜色",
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
        "桌面歌词",
        "桌面歌词通过底部播放器“词”按钮显示/隐藏；这里配置桌面小组件的交互与样式",
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(toggle_row(
                "锁定桌面歌词",
                "锁定后禁止拖动组件位置，仍可通过快捷键解锁",
                "desktop-lyrics-lock",
                config.locked,
                cx.listener(|this, _, _, cx| this.toggle_desktop_lyrics_lock(cx)),
            ))
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
            .child(toggle_row(
                "始终置顶",
                "Windows 使用非激活 TOOLWINDOW 小组件 + HWND_TOPMOST，不进入普通窗口层级",
                "desktop-lyrics-topmost",
                config.always_on_top,
                cx.listener(|this, _, _, cx| this.toggle_desktop_lyrics_topmost(cx)),
            ))
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
            .child(toggle_row(
                "显示翻译",
                "歌词存在翻译时显示双语内容",
                "desktop-lyrics-translation",
                config.show_translation,
                cx.listener(|this, _, _, cx| this.toggle_desktop_lyrics_translation(cx)),
            ))
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
            .child(toggle_row(
                "显示下一句",
                "双行模式同时显示当前句与下一句",
                "desktop-lyrics-two-line",
                config.two_line,
                cx.listener(|this, _, _, cx| this.toggle_desktop_lyrics_two_line(cx)),
            ))
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
            .child(desktop_lyrics_alignment_row(app, cx))
            .child(step_row(
                "歌词字号",
                "透明桌面歌词主行字号",
                format!("{:.0} px", config.font_size),
                "desktop-lyrics-font-dec",
                "desktop-lyrics-font-inc",
                cx.listener(|this, _, _, cx| this.adjust_desktop_lyrics_font(-2.0, cx)),
                cx.listener(|this, _, _, cx| this.adjust_desktop_lyrics_font(2.0, cx)),
            ))
            .child(desktop_lyrics_color_row(
                "当前歌词颜色",
                config.active_color,
                LyricsColorTarget::Active,
                cx,
            ))
            .child(desktop_lyrics_color_row(
                "下一句颜色",
                config.inactive_color,
                LyricsColorTarget::Inactive,
                cx,
            ))
            .child(desktop_lyrics_color_row(
                "翻译颜色",
                config.translation_color,
                LyricsColorTarget::Translation,
                cx,
            ))
            .child(div().flex().justify_end().child(action_button(
                "desktop-lyrics-reset-bounds",
                "重置桌面歌词位置",
                cx.listener(|this, _, _, cx| this.reset_desktop_lyrics_bounds(cx)),
            ))),
    )
}

fn desktop_lyrics_alignment_row(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let mut choices = div().flex().gap_2();
    for (alignment, label) in [
        (DesktopLyricsAlignment::Left, "左"),
        (DesktopLyricsAlignment::Center, "中"),
        (DesktopLyricsAlignment::Right, "右"),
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
                .text_color(if active { TEXT_WHITE } else { TEXT_PRIMARY })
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
        .child(label_block("文字对齐", "桌面歌词水平布局"))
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
                .border_color(if active { ACCENT_RED } else { BORDER_CARD })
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
        "系统级全局快捷键",
        "默认关闭。开启后即使音栖岛不在前台，也可控制播放、主窗口和桌面歌词",
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(toggle_row(
                "启用全局快捷键",
                if enabled {
                    "已注册到系统"
                } else {
                    "默认不注册任何系统热键"
                },
                "global-shortcuts-enabled",
                enabled,
                cx.listener(|this, _, _, cx| this.toggle_global_shortcuts(cx)),
            ))
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
            .child(shortcut_group_label("播放控制"))
            .child(shortcut_row("播放 / 暂停", "Ctrl + Alt + Space"))
            .child(shortcut_row("上一首", "Ctrl + Alt + ←"))
            .child(shortcut_row("下一首", "Ctrl + Alt + →"))
            .child(shortcut_row("快退 10 秒", "Ctrl + Alt + Shift + ←"))
            .child(shortcut_row("快进 10 秒", "Ctrl + Alt + Shift + →"))
            .child(shortcut_row("音量 -5%", "Ctrl + Alt + -"))
            .child(shortcut_row("音量 +5%", "Ctrl + Alt + ="))
            .child(shortcut_row("静音 / 恢复", "Ctrl + Alt + M"))
            .child(shortcut_row("随机播放", "Ctrl + Alt + S"))
            .child(shortcut_row("循环模式", "Ctrl + Alt + R"))
            .child(shortcut_group_label("窗口控制"))
            .child(shortcut_row("显示主窗口", "Ctrl + Alt + Y"))
            .child(shortcut_row("切换沉浸播放", "Ctrl + Alt + Enter"))
            .child(shortcut_group_label("歌词控制"))
            .child(shortcut_row("显示 / 隐藏桌面歌词", "Ctrl + Alt + L"))
            .child(shortcut_row("锁定 / 解锁歌词", "Ctrl + Alt + K"))
            .child(shortcut_row("显示 / 隐藏翻译", "Ctrl + Alt + T"))
            .child(shortcut_row("增大歌词字号", "Ctrl + Alt + ↑"))
            .child(shortcut_row("减小歌词字号", "Ctrl + Alt + ↓")),
    )
}

fn shortcut_group_label(label: &'static str) -> impl IntoElement {
    div()
        .mt_1()
        .text_xs()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(TEXT_TERTIARY)
        .child(label)
}

fn shortcut_row(label: &'static str, shortcut: &'static str) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(div().text_sm().text_color(TEXT_SECONDARY).child(label))
        .child(
            div()
                .px_3()
                .py_1p5()
                .rounded_full()
                .bg(theme::bg_pill())
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(TEXT_PRIMARY)
                .child(shortcut),
        )
}

fn directories_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    let mut list = div().flex().flex_col().gap_2();
    if app.config.music_dirs.is_empty() {
        list = list.child(
            div()
                .text_xs()
                .text_color(TEXT_TERTIARY)
                .child("尚未添加音乐目录"),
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
                    .text_color(TEXT_PRIMARY)
                    .child(dir.to_string_lossy().to_string()),
            );
        }
    }
    card(
        "本地音乐目录与监控",
        "目录变化自动增量同步；必要时可重建本地索引",
        div().flex().flex_col().gap_4().child(list).child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(action_button(
                    "settings-add-folder",
                    "添加文件夹",
                    cx.listener(|this, _, _, cx| this.choose_folder(cx)),
                ))
                .child(action_button(
                    "settings-rescan",
                    "增量同步",
                    cx.listener(|this, _, _, cx| this.rescan_library(cx)),
                ))
                .child(action_button(
                    "settings-reset-index",
                    "重建索引",
                    cx.listener(|this, _, _, cx| this.reset_library_index(cx)),
                )),
        ),
    )
}

fn online_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    card(
        "在线元数据、封面与歌词",
        "本地封面保持最高优先级；在线服务只补全缺失信息，并继续使用统一候选匹配器",
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(toggle_row(
                "联网元数据与封面 fallback",
                "网易、QQ、Spotify、咪咕、千千、酷狗 + MusicBrainz/AcoustID",
                "settings-online-meta",
                app.config.online_metadata,
                cx.listener(|this, _, _, cx| this.toggle_online_metadata(cx)),
            ))
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
            .child(toggle_row(
                "在线歌词",
                "本地歌词优先，缺失后再尝试在线同步歌词与翻译",
                "settings-online-lyrics",
                app.config.online_lyrics,
                cx.listener(|this, _, _, cx| this.toggle_online_lyrics(cx)),
            ))
            .child(div().h(px(1.0)).bg(BORDER_HAIRLINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(label_block(
                        "AcoustID 音频指纹",
                        if app
                            .config
                            .acoustid_api_key
                            .as_deref()
                            .is_some_and(|key| !key.trim().is_empty())
                        {
                            "已配置 API Key"
                        } else {
                            "未配置，当前主要依赖本地标签与在线候选匹配"
                        },
                    ))
                    .child(action_button(
                        "settings-acoustid",
                        "配置密钥",
                        cx.listener(|this, _, _, cx| this.edit_acoustid_key(cx)),
                    )),
            )
            .child(div().flex().justify_end().child(action_button(
                "settings-retry-enrichment",
                "重新识别当前曲目",
                cx.listener(|this, _, _, cx| this.retry_current_enrichment(cx)),
            ))),
    )
}

fn appearance_group(app: &MusicApp, cx: &mut Context<MusicApp>) -> impl IntoElement {
    card(
        "视觉与动效",
        "控制沉浸舞台动态背景与模糊强度",
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(toggle_row(
                "动态弥散背景",
                "开启后流体背景随时间缓慢流动；关闭后使用静态封面渐变",
                "settings-blur-toggle",
                app.config.dynamic_blur,
                cx.listener(|this, _, _, cx| this.toggle_blur(cx)),
            ))
            .child(step_row(
                "Blur Radius",
                "沉浸舞台背景柔化半径，2–80 px",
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
        "日志与系统诊断",
        "Debug 模式输出音频 DSP、解码、Smart Cue、网络与 GPUI 详细跟踪信息",
        toggle_row(
            "Debug 详细日志",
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
        .bg(theme::BG_CARD)
        .border_1()
        .border_color(BORDER_CARD)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_base()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(TEXT_PRIMARY)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(TEXT_TERTIARY)
                        .child(subtitle.to_owned()),
                ),
        )
        .child(content)
}

fn label_block(title: &str, subtitle: impl Into<SharedString>) -> impl IntoElement {
    let subtitle = subtitle.into();
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(TEXT_PRIMARY)
                .child(title.to_owned()),
        )
        .child(div().text_xs().text_color(TEXT_TERTIARY).child(subtitle))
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
                        .text_color(TEXT_PRIMARY)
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
        .text_color(if active { TEXT_WHITE } else { TEXT_PRIMARY })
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
        .text_color(if active { TEXT_WHITE } else { TEXT_PRIMARY })
        .child(label)
}

fn step_button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    handler: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .size(px(26.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .bg(theme::bg_hover())
        .border_1()
        .border_color(BORDER_CARD)
        .transition(press_transition())
        .active(|style| style.scale(0.92))
        .child(theme::themed_icon(
            if label == "−" { icon!(minus) } else { icon!(plus) },
            14.0,
            TEXT_PRIMARY.into(),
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
        .border_color(BORDER_CARD)
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(TEXT_PRIMARY)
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
        .text_color(TEXT_SECONDARY)
        .child(value.into())
}

fn eq_preset_name(preset: EqPreset) -> &'static str {
    match preset {
        EqPreset::Flat => "Flat 原声",
        EqPreset::Pop => "Pop 流行",
        EqPreset::Rock => "Rock 摇滚",
        EqPreset::Vocal => "Vocal 人声",
        EqPreset::Classical => "Classical 古典",
    }
}

fn spatial_preset_name(preset: SpatialPreset) -> &'static str {
    match preset {
        SpatialPreset::Hifi => "HiFi Direct",
        SpatialPreset::Studio => "Studio 监听",
        SpatialPreset::Wide => "Wide 宽阔",
        SpatialPreset::Headphones => "Headphone 耳机",
        SpatialPreset::ConcertHall => "Concert Hall 音乐厅",
        SpatialPreset::LiveConcert => "Live Concert 演唱会",
        SpatialPreset::Cinema => "Cinema 影院",
        SpatialPreset::Immersive3d => "Immersive 全景声场",
        SpatialPreset::Orbit8d => "8D 球面轨迹",
        SpatialPreset::Orbit360 => "360° 环绕",
        SpatialPreset::Pendulum => "Pendulum 左右摆动",
        SpatialPreset::FrontBack => "Front/Back 前后穿梭",
        SpatialPreset::Planetary => "Planetary 音乐行星",
        SpatialPreset::NearEar => "Near Ear 近耳旋绕",
        SpatialPreset::HelixSphere => "Helix 全域螺旋",
    }
}
