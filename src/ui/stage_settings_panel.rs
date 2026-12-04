use gpui::{
    Animation, AnimationExt as _, AnimationProperty, AnyElement, Context, ElementId, IntoElement,
    SharedString, TransformOrigin, WeakEntity, div, prelude::*, px, rgb,
};
use lucide_gpui::icon;

use crate::settings::{SpectrumAlignment, SpectrumStyle, StageLyricAlignment, StageLyricMotion};

use super::{
    components::{dialog::DialogTheme, modal::GlobalModal, tooltip::tooltip},
    shell::{MusicApp, app_listener},
    theme::{self, TEXT_WHITE, dark, themed_icon},
};

/// Bottom-right entry point. The settings are a dark, scrim-less popover so
/// opening them never dims the stage or competes with the lyrics.
pub(super) fn render_trigger(parent: WeakEntity<MusicApp>, visibility: f32) -> AnyElement {
    if visibility <= 0.01 {
        return div().into_any_element();
    }
    div()
        .id("stage-settings-capsule")
        .occlude()
        .absolute()
        .right(px(20.0))
        .bottom(px(20.0))
        .h(px(38.0))
        .rounded_full()
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .bg(dark::scrim(0.30))
        .border_1()
        .border_color(dark::white(0.14))
        .opacity(visibility * 0.62)
        .hover(|style| style.opacity(visibility).bg(dark::scrim(0.46)))
        .transition(theme::press_transition())
        .child(capsule_button(
            "stage-track-info-capsule",
            icon!(audio_lines),
            "音频详细信息",
            parent.clone(),
            |app, _, _, cx| {
                cx.stop_propagation();
                app.open_modal(GlobalModal::TrackInfo, cx);
            },
        ))
        .child(
            div()
                .w(px(1.0))
                .h(px(16.0))
                .flex_none()
                .bg(dark::white(0.14)),
        )
        .child(capsule_button(
            "stage-settings-trigger",
            icon!(sliders_horizontal),
            "舞台设置",
            parent,
            |app, _, _, cx| {
                cx.stop_propagation();
                app.stage_last_user_activity = std::time::Instant::now();
                if matches!(app.active_modal, Some(GlobalModal::StageSettings)) {
                    app.close_modal(cx);
                } else {
                    app.open_modal(GlobalModal::StageSettings, cx);
                }
            },
        ))
        .into_any_element()
}

fn capsule_button(
    id: &'static str,
    icon_path: &'static str,
    label: &'static str,
    parent: WeakEntity<MusicApp>,
    action: impl Fn(&mut MusicApp, &gpui::MouseDownEvent, &mut gpui::Window, &mut Context<MusicApp>)
    + 'static,
) -> AnyElement {
    div()
        .id(id)
        .size(px(30.0))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|style| style.bg(dark::white(0.12)))
        .focusable()
        .focus(|style| style.bg(dark::white(0.12)))
        .transition(theme::press_transition())
        .child(themed_icon(icon_path, 16.0, TEXT_WHITE.into()))
        .tooltip(tooltip(label))
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(&parent, move |app, event, window, cx| {
                action(app, event, window, cx);
            }),
        )
        .into_any_element()
}

/// Rendered by the global modal layer as a centered dark dialog. The backdrop
/// is transparent so the stage stays visible, but the dialog owns its own space,
/// two-column layout and scroll region instead of clinging to the screen edge.
pub(super) fn render_panel(app: &MusicApp, cx: &mut Context<MusicApp>) -> AnyElement {
    let settings = &app.config.stage;
    let font_size = settings.lyrics.font_size;
    let brightness = settings.background_brightness;
    let intensity = settings.effect_intensity;
    let spectrum_height = settings.spectrum_height;
    let spectrum_bar_width = settings.spectrum_bar_width;
    let spectrum_bands = settings.spectrum_bands;
    let glow_height = settings.glow_height;
    let blur_radius = app.config.blur_radius;
    let dynamic_blur = app.config.dynamic_blur;
    let parent = cx.weak_entity();
    let dialog = DialogTheme::dark();

    div()
        .id("stage-settings-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(dark::scrim(0.0))
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|app, _, _, cx| app.close_modal(cx)),
        )
        .child(
            div()
                .id("stage-settings-panel")
                .occlude()
                .w(px(620.0))
                .max_w_full()
                .h(px(620.0))
                .max_h_full()
                .rounded_2xl()
                .bg(dialog.surface)
                .border_1()
                .border_color(dialog.border)
                .shadow_lg()
                .p_5()
                .flex()
                .flex_col()
                .gap_4()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(dialog.text_primary)
                                        .child("舞台设置"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(dialog.text_tertiary)
                                        .child("歌词、背景与音频动效即时预览；不暂停播放"),
                                ),
                        )
                        .child(
                            div()
                                .id("stage-settings-close")
                                .p_1()
                                .rounded_full()
                                .cursor_pointer()
                                .hover(|style| style.bg(dialog.hover))
                                .child(themed_icon(icon!(x), 16.0, dialog.text_secondary))
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(|app, _, _, cx| app.close_modal(cx)),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("stage-settings-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .scrollbar_width(px(9.0))
                        .pr_1()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .gap_4()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .child(section_label("歌词"))
                                        .child(
                                            panel_card()
                                                .child(value_row(
                                                    "歌词字号",
                                                    format!("{font_size:.0} px"),
                                                    parent.clone(),
                                                    |app, cx| {
                                                        app.adjust_stage_font_size(-2.0, cx)
                                                    },
                                                    |app, cx| {
                                                        app.adjust_stage_font_size(2.0, cx)
                                                    },
                                                ))
                                                .child(choice_row(
                                                    "歌词对齐",
                                                    parent.clone(),
                                                    [
                                                        ("左对齐", StageLyricAlignment::Left),
                                                        ("居中", StageLyricAlignment::Center),
                                                    ],
                                                    settings.lyrics.alignment,
                                                    |app, value, cx| {
                                                        app.set_stage_alignment(value, cx)
                                                    },
                                                ))
                                                .child(choice_row(
                                                    "歌词动效",
                                                    parent.clone(),
                                                    [
                                                        ("完整", StageLyricMotion::Full),
                                                        ("简化", StageLyricMotion::Simplified),
                                                    ],
                                                    settings.lyrics.motion,
                                                    |app, value, cx| {
                                                        app.set_stage_motion(value, cx)
                                                    },
                                                )),
                                        )
                                        .child(section_label("背景"))
                                        .child(
                                            panel_card()
                                                .child(value_row(
                                                    "背景亮度",
                                                    format!("{:.0}%", brightness * 100.0),
                                                    parent.clone(),
                                                    |app, cx| {
                                                        app.adjust_stage_brightness(-0.1, cx)
                                                    },
                                                    |app, cx| {
                                                        app.adjust_stage_brightness(0.1, cx)
                                                    },
                                                ))
                                                .child(effect_toggle_row(
                                                    "动态弥散背景",
                                                    "开启后流体背景随时间流动，关闭后固定为静态封面渐变",
                                                    "stage-dynamic-blur",
                                                    dynamic_blur,
                                                    cx.listener(|app, _, _, cx| {
                                                        app.toggle_blur(cx)
                                                    }),
                                                ))
                                                .child(value_row(
                                                    "背景模糊",
                                                    format!("{blur_radius:.0} px"),
                                                    parent.clone(),
                                                    |app, cx| app.adjust_blur_radius(-2.0, cx),
                                                    |app, cx| app.adjust_blur_radius(2.0, cx),
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(300.0))
                                        .flex_none()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .child(section_label("音频动态效果"))
                                        .child(
                                            panel_card()
                                                .child(effect_toggle_row(
                                                    "封面呼吸",
                                                    "低频扩大封面柔光，中高频轻提亮度，歌词背景保持暗色",
                                                    "stage-cover-breath",
                                                    settings.cover_breath,
                                                    cx.listener(|app, _, _, cx| {
                                                        let enabled =
                                                            !app.config.stage.cover_breath;
                                                        app.set_stage_cover_breath(enabled, cx);
                                                    }),
                                                ))
                                                .child(effect_toggle_row(
                                                    "底部频谱",
                                                    "舞台底部低频到高频，位于模糊背景之上；默认关闭",
                                                    "stage-bottom-spectrum",
                                                    settings.bottom_spectrum,
                                                    cx.listener(|app, _, _, cx| {
                                                        let enabled =
                                                            !app.config.stage.bottom_spectrum;
                                                        app.set_stage_bottom_spectrum(enabled, cx);
                                                    }),
                                                ))
                                                .child(effect_toggle_row(
                                                    "底部光晕",
                                                    "低矮柔边，只随低频在底部轻微起伏；与频谱共用颜色",
                                                    "stage-bottom-glow",
                                                    settings.bottom_glow,
                                                    cx.listener(|app, _, _, cx| {
                                                        let enabled =
                                                            !app.config.stage.bottom_glow;
                                                        app.set_stage_bottom_glow(enabled, cx);
                                                    }),
                                                ))
                                                .child(choice_row(
                                                    "频谱样式",
                                                    parent.clone(),
                                                    [
                                                        ("阶梯", SpectrumStyle::Bars),
                                                        ("曲线", SpectrumStyle::Curve),
                                                    ],
                                                    settings.spectrum_style,
                                                    |app, value, cx| {
                                                        app.set_stage_spectrum_style(value, cx)
                                                    },
                                                ))
                                                .child(choice_row(
                                                    "频谱对齐",
                                                    parent.clone(),
                                                    [
                                                        ("左", SpectrumAlignment::Left),
                                                        ("居中", SpectrumAlignment::Center),
                                                        ("右", SpectrumAlignment::Right),
                                                    ],
                                                    settings.spectrum_alignment,
                                                    |app, value, cx| {
                                                        app.set_stage_spectrum_alignment(value, cx)
                                                    },
                                                ))
                                                .child(value_row(
                                                    "频谱粗细",
                                                    format!("{spectrum_bar_width:.0} px"),
                                                    parent.clone(),
                                                    |app, cx| {
                                                        app.adjust_stage_spectrum_bar_width(
                                                            -2.0, cx,
                                                        )
                                                    },
                                                    |app, cx| {
                                                        app.adjust_stage_spectrum_bar_width(
                                                            2.0, cx,
                                                        )
                                                    },
                                                ))
                                                .child(value_row(
                                                    "频谱条数",
                                                    format!("{spectrum_bands} 条"),
                                                    parent.clone(),
                                                    |app, cx| {
                                                        app.adjust_stage_spectrum_bands(-8, cx)
                                                    },
                                                    |app, cx| {
                                                        app.adjust_stage_spectrum_bands(8, cx)
                                                    },
                                                ))
                                                .child(value_row(
                                                    "光晕高度",
                                                    format!("{glow_height:.0} px"),
                                                    parent.clone(),
                                                    |app, cx| {
                                                        app.adjust_stage_glow_height(-8.0, cx)
                                                    },
                                                    |app, cx| {
                                                        app.adjust_stage_glow_height(8.0, cx)
                                                    },
                                                ))
                                                .child(value_row(
                                                    "效果强度",
                                                    format!("{:.0}%", intensity * 100.0),
                                                    parent.clone(),
                                                    |app, cx| {
                                                        app.adjust_stage_effect_intensity(-0.1, cx)
                                                    },
                                                    |app, cx| {
                                                        app.adjust_stage_effect_intensity(0.1, cx)
                                                    },
                                                ))
                                                .child(value_row(
                                                    "频谱高度",
                                                    format!("{spectrum_height:.0} px"),
                                                    parent,
                                                    |app, cx| {
                                                        app.adjust_stage_spectrum_height(-8.0, cx)
                                                    },
                                                    |app, cx| {
                                                        app.adjust_stage_spectrum_height(8.0, cx)
                                                    },
                                                )),
                                        ),
                                ),
                        )
                        .child(audio_effect_color_row_dark(app, cx)),
                )
                .with_animation(
                    ElementId::named_usize("stage-settings-panel-anim", 0),
                    Animation::new(std::time::Duration::from_millis(160)).with_property(
                        AnimationProperty::scale_opacity(
                            0.98,
                            1.0,
                            0.0,
                            1.0,
                            TransformOrigin::new(0.5, 0.5),
                        ),
                    ),
                    |element, _| element,
                ),
        )
        .into_any_element()
}

fn panel_card() -> gpui::Div {
    let dialog = DialogTheme::dark();
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_3()
        .rounded_xl()
        .bg(dialog.raised)
        .border_1()
        .border_color(dialog.raised_border)
}

fn section_label(label: &'static str) -> AnyElement {
    let dialog = DialogTheme::dark();
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(dialog.text_tertiary)
        .child(label)
        .into_any_element()
}

const EFFECT_COLOR_PRESETS: [(&str, [u8; 3]); 10] = [
    ("白色", [246, 246, 248]),
    ("奶油", [246, 229, 190]),
    ("琥珀", [255, 184, 92]),
    ("珊瑚", [255, 120, 96]),
    ("玫瑰", [240, 90, 130]),
    ("紫罗兰", [184, 120, 255]),
    ("天蓝", [100, 160, 255]),
    ("青色", [74, 214, 232]),
    ("薄荷", [96, 222, 164]),
    ("青柠", [206, 230, 118]),
];

/// Shared color row used by the main (light) settings page.
pub(crate) fn audio_effect_color_row(app: &MusicApp, cx: &mut Context<MusicApp>) -> AnyElement {
    audio_effect_color_row_with(app, cx, DialogTheme::light())
}

fn audio_effect_color_row_dark(app: &MusicApp, cx: &mut Context<MusicApp>) -> AnyElement {
    audio_effect_color_row_with(app, cx, DialogTheme::dark())
}

fn audio_effect_color_row_with(
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
    dialog: DialogTheme,
) -> AnyElement {
    let palette = app
        .snapshot
        .current_track
        .as_ref()
        .and_then(|track| app.artwork_palettes.get(&track.id));
    let cover_color = crate::gpu::stage_effect_color(palette, None);
    let selected = app.config.stage.effect_color;
    let current = match selected {
        None => SharedString::from("跟随封面"),
        Some([red, green, blue]) => SharedString::from(format!("#{red:02X}{green:02X}{blue:02X}")),
    };
    let label_color = dialog.text_secondary;
    let hint_color = dialog.text_tertiary;

    let mut swatches = div().flex().flex_wrap().items_center().gap_2();
    swatches = swatches.child(color_swatch(
        "stage-effect-color-cover",
        "跟随封面",
        cover_color,
        selected.is_none(),
        None,
        dialog,
        cx,
    ));
    for (name, color) in EFFECT_COLOR_PRESETS {
        swatches = swatches.child(color_swatch(
            SharedString::from(format!("stage-effect-color-{name}")),
            name,
            color.map(|channel| f32::from(channel) / 255.0),
            selected == Some(color),
            Some(color),
            dialog,
            cx,
        ));
    }

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(div().text_xs().text_color(label_color).child("光效颜色"))
                .child(div().text_xs().text_color(hint_color).child(current)),
        )
        .child(swatches)
        .into_any_element()
}

fn color_swatch(
    id: impl Into<ElementId>,
    label: &'static str,
    color: [f32; 3],
    selected: bool,
    custom: Option<[u8; 3]>,
    dialog: DialogTheme,
    cx: &mut Context<MusicApp>,
) -> AnyElement {
    let red = (color[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let green = (color[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let blue = (color[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    let border = if selected {
        dialog.text_primary
    } else {
        dialog.raised_border
    };
    div()
        .id(id)
        .size(px(24.0))
        .rounded_full()
        .cursor_pointer()
        .bg(rgb(u32::from(red) << 16
            | u32::from(green) << 8
            | u32::from(blue)))
        .border_2()
        .border_color(border)
        .shadow_sm()
        .hover(|style| style.scale(1.06))
        .tooltip(tooltip(label))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |app, _, _, cx| {
                app.set_stage_effect_color(custom, cx);
            }),
        )
        .into_any_element()
}

fn value_row(
    label: &'static str,
    value: String,
    parent: WeakEntity<MusicApp>,
    dec: impl Fn(&mut MusicApp, &mut Context<MusicApp>) + 'static,
    inc: impl Fn(&mut MusicApp, &mut Context<MusicApp>) + 'static,
) -> AnyElement {
    let dialog = DialogTheme::dark();
    let dec_parent = parent.clone();
    let inc_parent = parent;
    div()
        .flex()
        .items_center()
        .justify_between()
        .child(div().text_xs().text_color(dark::white(0.66)).child(label))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(step_button(dec_parent, "−", dec))
                .child(
                    div()
                        .min_w(px(58.0))
                        .text_center()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(dialog.text_primary)
                        .child(value),
                )
                .child(step_button(inc_parent, "+", inc)),
        )
        .into_any_element()
}

fn step_button(
    parent: WeakEntity<MusicApp>,
    label: &'static str,
    action: impl Fn(&mut MusicApp, &mut Context<MusicApp>) + 'static,
) -> AnyElement {
    let dialog = DialogTheme::dark();
    div()
        .size(px(24.0))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(dialog.control)
        .hover(|style| style.bg(dialog.control_hover))
        .transition(theme::press_transition())
        .text_sm()
        .text_color(dialog.text_primary)
        .child(label)
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(&parent, move |app, _, _, cx| {
                cx.stop_propagation();
                action(app, cx);
            }),
        )
        .into_any_element()
}

fn choice_row<T: Copy + PartialEq + 'static, const N: usize>(
    label: &'static str,
    parent: WeakEntity<MusicApp>,
    choices: [(&'static str, T); N],
    selected: T,
    select: impl Fn(&mut MusicApp, T, &mut Context<MusicApp>) + Clone + 'static,
) -> AnyElement {
    let dialog = DialogTheme::dark();
    let mut row = div()
        .flex()
        .items_center()
        .justify_between()
        .child(div().text_xs().text_color(dark::white(0.66)).child(label))
        .child(div().flex().items_center().gap_1p5());
    for (choice_label, value) in choices {
        let parent = parent.clone();
        let select = select.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!(
                    "stage-choice-{label}-{choice_label}"
                )))
                .px_2p5()
                .py_1()
                .rounded_full()
                .cursor_pointer()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if value == selected {
                    dialog.text_primary
                } else {
                    dialog.text_tertiary
                })
                .bg(if value == selected {
                    dialog.selected
                } else {
                    theme::dark::scrim(0.0)
                })
                .hover(|style| style.bg(dialog.hover))
                .transition(theme::press_transition())
                .child(choice_label)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    app_listener(&parent, move |app, _, _, cx| {
                        cx.stop_propagation();
                        select(app, value, cx);
                    }),
                ),
        );
    }
    row.into_any_element()
}

fn effect_toggle_row(
    label: &'static str,
    description: &'static str,
    id: &'static str,
    active: bool,
    handler: impl Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let dialog = DialogTheme::dark();
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(dialog.text_primary)
                        .child(label),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(dialog.text_tertiary)
                        .child(description),
                ),
        )
        .child(
            div()
                .w(px(46.0))
                .h(px(26.0))
                .p(px(3.0))
                .rounded_full()
                .cursor_pointer()
                .bg(if active {
                    dialog.accent
                } else {
                    dialog.control_hover
                })
                .flex()
                .when(active, |style| style.justify_end())
                .when(!active, |style| style.justify_start())
                .on_mouse_down(gpui::MouseButton::Left, handler)
                .child(
                    div()
                        .size(px(20.0))
                        .rounded_full()
                        .bg(dialog.knob)
                        .shadow_sm(),
                )
                .transition(theme::press_transition()),
        )
        .into_any_element()
}
