use gpui::{
    AnyElement, Context, ElementId, IntoElement, SharedString, WeakEntity, div, prelude::*, px, rgb,
};
use lucide_gpui::icon;

use crate::settings::{SpectrumAlignment, SpectrumStyle, StageBackground, StageEffect, StageLyricAlignment, StageLyricEffect, StageLyricMotion, StageSettings};

use super::{
    components::{
        dialog::DialogTheme,
        modal::GlobalModal,
        switch::{SwitchStyle, toggle_switch},
        tooltip::tooltip,
    },
    shell::{MusicApp, app_listener},
    theme::{self, TEXT_WHITE, dark, themed_icon},
};

/// Bottom-right entry point. The settings are a dark, scrim-less popover so
/// opening them never dims the stage or competes with the lyrics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum StageSettingsTab {
    #[default]
    Lyrics,
    Background,
    Audio,
    Spectrum,
    Color,
}

impl StageSettingsTab {
    fn tabs() -> [(Self, &'static str); 5] {
        [
        (Self::Lyrics, crate::i18n::text("ui-lyrics-9dbfa9","歌词")),
        (Self::Background, crate::i18n::text("ui-background-f4b669","背景")),
        (Self::Audio, crate::i18n::text("ui-audio-296c63","音频")),
        (Self::Spectrum, crate::i18n::text("ui-spectrum-6a7fbe","频谱")),
        (Self::Color, crate::i18n::text("ui-color-070a80","颜色")),
        ]
    }
}

pub(super) const STAGE_CAPSULE_BOTTOM_PX: f32 = 20.0;
pub(super) const STAGE_CAPSULE_HEIGHT_PX: f32 = 38.0;

pub(super) fn render_trigger(
    parent: WeakEntity<MusicApp>,
    visibility: f32,
    show_translation: bool,
    portrait: bool,
    safe_bottom: f32,
) -> AnyElement {
    if visibility <= 0.01 {
        return div().into_any_element();
    }
    let controls = div()
        .id("stage-settings-capsule")
        .occlude()
        .when(!portrait, |el| el.absolute().right(px(20.0))
            .bottom(px(safe_bottom + if cfg!(target_os = "android") { 6.0 } else { STAGE_CAPSULE_BOTTOM_PX })))
        .h(px(if cfg!(target_os = "android") { 48.0 } else { STAGE_CAPSULE_HEIGHT_PX }))
        .rounded_full()
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .opacity(visibility * if portrait { 0.84 } else { 0.62 })
        .when(!portrait, |el| el.bg(dark::scrim(0.30)).border_1()
            .border_color(dark::white(0.14))
            .hover(|style| style.opacity(visibility).bg(dark::scrim(0.46))))
        .transition(theme::press_transition())
        .child(capsule_button(
            "stage-translation-trigger",
            icon!(languages),
            if show_translation { crate::i18n::text("ui-hide-lyric-translation-fe2de0","隐藏歌词翻译") } else { crate::i18n::text("ui-show-lyric-translation-aa7b37","显示歌词翻译") },
            show_translation,
            parent.clone(),
            |app, _, _, cx| {
                cx.stop_propagation();
                app.toggle_stage_translation(cx);
            },
        ))
        .child(capsule_button(
            "stage-queue-trigger",
            icon!(list_music),
            crate::i18n::text("ui-play-queue-f01b68","播放队列"),
            false,
            parent.clone(),
            |app, _, _, cx| {
                cx.stop_propagation();
                app.toggle_queue_drawer(cx);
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
            crate::i18n::text("ui-stage-settings-21b1bf","舞台设置"),
            false,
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
        .into_any_element();
    if portrait {
        div().absolute().left_0().right_0().bottom(px(safe_bottom + 4.0))
            .flex().justify_center().child(controls).into_any_element()
    } else {
        controls
    }
}

fn capsule_button(
    id: &'static str,
    icon_path: &'static str,
    label: &'static str,
    selected: bool,
    parent: WeakEntity<MusicApp>,
    action: impl Fn(&mut MusicApp, &gpui::MouseDownEvent, &mut gpui::Window, &mut Context<MusicApp>)
    + 'static,
) -> AnyElement {
    div()
        .id(id)
        .size(px(if cfg!(target_os = "android") { 44.0 } else { 30.0 }))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(selected, |button| button.bg(dark::white(0.19)))
        .hover(move |style| style.bg(dark::white(if selected { 0.28 } else { 0.12 })))
        .focusable()
        .focus(|style| style.bg(dark::white(0.12)))
        .transition(theme::press_transition())
        .child(themed_icon(
            icon_path,
            16.0,
            if id == "stage-translation-trigger" && !selected {
                dark::white(0.56)
            } else {
                TEXT_WHITE.into()
            },
        ))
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
    let blur_rows = settings.lyrics.lyrics_blur_rows();
    let brightness = settings.background_brightness;
    let spectrum_height = settings.spectrum_height;
    let spectrum_bar_width = settings.spectrum_bar_width;
    let spectrum_bands = settings.spectrum_bands;
    let glow_height = settings.glow_height;
    let blur_radius = app.config.blur_radius;
    let dynamic_blur = app.config.dynamic_blur;
    let parent = cx.weak_entity();
    let dialog = DialogTheme::dark();
    let tab = app.stage_settings_tab;

    let content = match tab {
        StageSettingsTab::Lyrics => panel_page()
            .child(
                panel_card()
                    .child(value_row(
                        crate::i18n::text("ui-lyric-size-7eb039","歌词字号"),
                        format!("{font_size:.0} px"),
                        parent.clone(),
                        |app, cx| app.adjust_stage_font_size(-2.0, cx),
                        |app, cx| app.adjust_stage_font_size(2.0, cx),
                    ))
                    .child(
                        div()
                            .id("stage-lyrics-blur-rows")
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(value_row(
                                crate::i18n::text("stage-lyrics-blur-rows", "周围歌词模糊行数"),
                                blur_rows.to_string(),
                                parent.clone(),
                                |app, cx| adjust_lyrics_blur_rows(app, -1, cx),
                                |app, cx| adjust_lyrics_blur_rows(app, 1, cx),
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(dialog.text_tertiary)
                                    .child(crate::i18n::text(
                                        "stage-lyrics-blur-rows-description",
                                        "调节当前句周围受模糊影响的行数。0 为关闭。",
                                    )),
                            ),
                    )
                    .child(choice_row(
                        crate::i18n::text("ui-lyric-alignment-f5f431","歌词对齐"),
                        parent.clone(),
                        [
                            (crate::i18n::text("ui-left-aligned-2bd744","左对齐"), StageLyricAlignment::Left),
                            (crate::i18n::text("ui-centered-4cc388","居中"), StageLyricAlignment::Center),
                        ],
                        settings.lyrics.alignment,
                        |app, value, cx| app.set_stage_alignment(value, cx),
                    ))
                    .child(choice_row(
                        crate::i18n::text("ui-lyric-animation-be8047","歌词动效"),
                        parent,
                        [
                            (crate::i18n::text("stage-lyric-motion-custom", "自定义"), StageLyricMotion::Full),
                            (crate::i18n::text("ui-reduced-eafbcb","简化"), StageLyricMotion::Simplified),
                        ],
                        settings.lyrics.motion,
                        |app, value, cx| app.set_stage_motion(value, cx),
                    )),
            )
            .child(panel_card().children(StageLyricEffect::ALL.into_iter().map(|effect| {
                effect_toggle_row(
                    effect.label(),
                    effect.description(),
                    effect.id(),
                    settings.lyrics.effects.enabled(effect),
                    cx.listener(move |app, _, _, cx| app.toggle_stage_lyric_effect(effect, cx)),
                )
            })))
            .into_any_element(),
        StageSettingsTab::Background => panel_page()
            .child(panel_card().child(choice_row(
                crate::i18n::text("stage-background-mode", "背景类型"),
                parent.clone(),
                [
                    (crate::i18n::text("stage-background-fluid", "流体"), StageBackground::Fluid),
                    (crate::i18n::text("stage-background-mechanical", "机械阵列 3D"), StageBackground::Mechanical),
                ],
                settings.background,
                |app, value, cx| app.set_stage_background(value, cx),
            )))
            .children((settings.background == StageBackground::Mechanical).then(|| {
                panel_card().child(div().text_sm().text_color(dialog.text_tertiary).child(
                    if !super::stage_mechanical::is_available(cx) {
                        crate::i18n::text("stage-background-mechanical-mobile-fallback", "当前图形后端无法显示机械阵列 3D，已改用纯色背景。")
                    } else { crate::i18n::text("stage-background-mechanical-note", "柱阵循环升降，低频推动起伏幅度。暂停冻结，不使用模糊或渐变。") }
                ))
            }))
            .children((settings.background == StageBackground::Fluid).then(||
                panel_card()
                    .child(value_row(
                        crate::i18n::text("ui-background-brightness-544406","背景亮度"),
                        format!("{:.0}%", brightness * 100.0),
                        parent.clone(),
                        |app, cx| app.adjust_stage_brightness(-0.1, cx),
                        |app, cx| app.adjust_stage_brightness(0.1, cx),
                    ))
                    .child(effect_toggle_row(
                        crate::i18n::text("ui-animated-ambient-background-675ecc","动态弥散背景"),
                        crate::i18n::text("ui-animate-the-fluid-background-or-keep-a-stati-3fa9ef","开启后流体背景随时间流动，关闭后固定为静态封面渐变"),
                        "stage-dynamic-blur",
                        dynamic_blur,
                        cx.listener(|app, _, _, cx| app.toggle_blur(cx)),
                    ))
                    .child(strength_row(settings, StageEffect::FluidPulse, parent.clone()))
                    .child(value_row(
                        crate::i18n::text("ui-background-blur-80faf2","背景模糊"),
                        format!("{blur_radius:.0} px"),
                        parent,
                        |app, cx| app.adjust_blur_radius(-2.0, cx),
                        |app, cx| app.adjust_blur_radius(2.0, cx),
                    ))
            ))
            .into_any_element(),
        StageSettingsTab::Audio => panel_page()
            .child(
                panel_card()
                    .child(effect_toggle_row(
                        crate::i18n::text("ui-cover-pulse-934d8e","封面呼吸"),
                        crate::i18n::text("ui-bass-expands-the-cover-glow-while-mids-and-h-f5f164","低频扩大封面柔光，中高频轻提亮度，歌词背景保持暗色"),
                        "stage-cover-breath",
                        settings.cover_breath,
                        cx.listener(|app, _, _, cx| {
                            let enabled = !app.config.stage.cover_breath;
                            app.set_stage_cover_breath(enabled, cx);
                        }),
                    ))
                    .child(strength_row(settings, StageEffect::CoverBreath, parent.clone()))
                    .child(effect_toggle_row(
                        crate::i18n::text("ui-bottom-spectrum-0d6b20","底部频谱"),
                        crate::i18n::text("ui-show-low-to-high-frequencies-over-the-blurre-7bea86","舞台底部低频到高频，位于模糊背景之上；默认关闭"),
                        "stage-bottom-spectrum",
                        settings.bottom_spectrum,
                        cx.listener(|app, _, _, cx| {
                            let enabled = !app.config.stage.bottom_spectrum;
                            app.set_stage_bottom_spectrum(enabled, cx);
                        }),
                    ))
                    .child(strength_row(settings, StageEffect::BottomSpectrum, parent.clone()))
                    .child(effect_toggle_row(
                        crate::i18n::text("ui-bottom-glow-166268","底部光晕"),
                        crate::i18n::text("ui-a-soft-glow-moves-with-the-bass-adjust-color-82f68a","低矮柔边，随低频在底部起伏；颜色与强度可独立设置"),
                        "stage-bottom-glow",
                        settings.bottom_glow,
                        cx.listener(|app, _, _, cx| {
                            let enabled = !app.config.stage.bottom_glow;
                            app.set_stage_bottom_glow(enabled, cx);
                        }),
                    ))
                    .child(strength_row(settings, StageEffect::BottomGlow, parent.clone()))
                    .child(value_row(
                        crate::i18n::text("ui-glow-height-fb2eb1","光晕高度"),
                        format!("{glow_height:.0} px"),
                        parent,
                        |app, cx| app.adjust_stage_glow_height(-8.0, cx),
                        |app, cx| app.adjust_stage_glow_height(8.0, cx),
                    )),
            )
            .into_any_element(),
        StageSettingsTab::Spectrum => panel_page()
            .child(
                panel_card()
                    .child(choice_row(
                        crate::i18n::text("ui-spectrum-style-b44264","频谱样式"),
                        parent.clone(),
                        [
                            (crate::i18n::text("ui-stepped-f5fad3","阶梯"), SpectrumStyle::Bars),
                            (crate::i18n::text("ui-curve-937dc7","曲线"), SpectrumStyle::Curve),
                        ],
                        settings.spectrum_style,
                        |app, value, cx| app.set_stage_spectrum_style(value, cx),
                    ))
                    .child(choice_row(
                        crate::i18n::text("ui-spectrum-alignment-75f1c4","频谱对齐"),
                        parent.clone(),
                        [
                            (crate::i18n::text("ui-left-e2e0c4","左"), SpectrumAlignment::Left),
                            (crate::i18n::text("ui-centered-4cc388","居中"), SpectrumAlignment::Center),
                            (crate::i18n::text("ui-right-14ab1f","右"), SpectrumAlignment::Right),
                        ],
                        settings.spectrum_alignment,
                        |app, value, cx| app.set_stage_spectrum_alignment(value, cx),
                    ))
                    .child(value_row(
                        crate::i18n::text("ui-spectrum-weight-b3cd16","频谱粗细"),
                        format!("{spectrum_bar_width:.0} px"),
                        parent.clone(),
                        |app, cx| app.adjust_stage_spectrum_bar_width(-2.0, cx),
                        |app, cx| app.adjust_stage_spectrum_bar_width(2.0, cx),
                    ))
                    .child(value_row(
                        crate::i18n::text("ui-spectrum-bands-4dc142","频谱条数"),
                        format!("{spectrum_bands} 条"),
                        parent.clone(),
                        |app, cx| app.adjust_stage_spectrum_bands(-8, cx),
                        |app, cx| app.adjust_stage_spectrum_bands(8, cx),
                    ))
                    .child(value_row(
                        crate::i18n::text("ui-spectrum-height-9bffa0","频谱高度"),
                        format!("{spectrum_height:.0} px"),
                        parent,
                        |app, cx| app.adjust_stage_spectrum_height(-8.0, cx),
                        |app, cx| app.adjust_stage_spectrum_height(8.0, cx),
                    )),
            )
            .into_any_element(),
        StageSettingsTab::Color => panel_page()
            .child(
                panel_card()
                    .child(stage_color_row(app, cx, StageColorTarget::Fluid, dialog))
                    .child(stage_color_row(app, cx, StageColorTarget::Breath, dialog))
                    .child(stage_color_row(app, cx, StageColorTarget::Spectrum, dialog))
                    .child(stage_color_row(app, cx, StageColorTarget::Glow, dialog)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(dialog.text_tertiary)
                    .child(crate::i18n::text("ui-set-each-effect-s-color-or-use-the-current-c-899380", "每种效果独立取色；跟随封面时会从当前封面主色推导。")),
            )
            .into_any_element(),
    };

    div()
        .id("stage-settings-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(dark::scrim(0.001))
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_mouse_move(|_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|app, _, _, cx| {
                cx.stop_propagation();
                app.close_modal(cx);
            }),
        )
        .child(
            div()
                .id("stage-settings-panel")
                .occlude()
                .w(px(560.0))
                .max_w_full()
                .h(px(520.0))
                .max_h_full()
                .rounded_2xl()
                .bg(dialog.surface)
                .border_1()
                .border_color(dialog.border)
                .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_lg())
                .p_5()
                .flex()
                .flex_col()
                .gap_4()
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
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
                                        .child(crate::i18n::text("ui-stage-settings-21b1bf", "舞台设置")),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(dialog.text_tertiary)
                                        .child(crate::i18n::text("ui-use-tab-to-navigate-changes-preview-without-049291","按 Tab 调整，修改即时预览；不暂停播放")),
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
                .child(tab_bar(tab, cx))
                .child(
                    div()
                        .id("stage-settings-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .when(!cfg!(target_os = "android"), |scroll| scroll.scrollbar_width(px(9.0)))
                        .pr_1()
                        .child(content),
                ),
        )
        .into_any_element()
}

fn panel_page() -> gpui::Div {
    div().flex().flex_col().gap_3()
}

fn tab_bar(active: StageSettingsTab, cx: &mut Context<MusicApp>) -> AnyElement {
    let dialog = DialogTheme::dark();
    let mut bar = div()
        .w_full()
        .flex()
        .items_center()
        .gap_1()
        .p_1()
        .rounded_full()
        .bg(dialog.raised)
        .border_1()
        .border_color(dialog.raised_border);
    for (tab, label) in StageSettingsTab::tabs() {
        let selected = tab == active;
        bar = bar.child(
            div()
                .id(SharedString::from(format!("stage-settings-tab-{label}")))
                .flex_1()
                .px_3()
                .py_1p5()
                .rounded_full()
                .cursor_pointer()
                .text_center()
                .text_xs()
                .font_weight(if selected {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::MEDIUM
                })
                .text_color(if selected {
                    dialog.text_primary
                } else {
                    dialog.text_tertiary
                })
                .bg(if selected {
                    dialog.accent_muted
                } else {
                    theme::transparent()
                })
                .hover(|style| style.bg(dialog.hover))
                .transition(theme::press_transition())
                .child(label)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |app, _, _, cx| {
                        cx.stop_propagation();
                        app.set_stage_settings_tab(tab, cx);
                    }),
                ),
        );
    }
    bar.into_any_element()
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

fn effect_color_presets() -> [(&'static str, [u8; 3]); 10] {
    [
    (crate::i18n::text("ui-white-f56e7e","白色"), [246, 246, 248]),
    (crate::i18n::text("ui-cream-ed3cdb","奶油"), [246, 229, 190]),
    (crate::i18n::text("ui-amber-089f62","琥珀"), [255, 184, 92]),
    (crate::i18n::text("ui-coral-87af97","珊瑚"), [255, 120, 96]),
    (crate::i18n::text("ui-rose-a6664d","玫瑰"), [240, 90, 130]),
    (crate::i18n::text("ui-violet-2a2e1b","紫罗兰"), [184, 120, 255]),
    (crate::i18n::text("ui-sky-blue-2484e2","天蓝"), [100, 160, 255]),
    (crate::i18n::text("ui-cyan-d76f2c","青色"), [74, 214, 232]),
    (crate::i18n::text("ui-mint-ae5067","薄荷"), [96, 222, 164]),
    (crate::i18n::text("ui-lime-0b83f9","青柠"), [206, 230, 118]),
]
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StageColorTarget {
    Fluid,
    Breath,
    Spectrum,
    Glow,
}

impl StageColorTarget {
    fn label(self) -> &'static str {
        match self {
            Self::Fluid => crate::i18n::text("ui-fluid-color-b2b902","流体颜色"),
            Self::Breath => crate::i18n::text("ui-cover-pulse-color-1a5191","封面呼吸颜色"),
            Self::Spectrum => crate::i18n::text("ui-spectrum-color-c1a1c8","频谱颜色"),
            Self::Glow => crate::i18n::text("ui-bottom-glow-color-2e5001","底部光晕颜色"),
        }
    }

    fn selected(self, app: &MusicApp) -> Option<[u8; 3]> {
        match self {
            Self::Fluid => app.config.stage.fluid_color,
            Self::Breath => app.config.stage.cover_breath_color,
            Self::Spectrum => app.config.stage.spectrum_color,
            Self::Glow => app.config.stage.bottom_glow_color,
        }
    }
}

pub(crate) fn stage_color_row(
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
    target: StageColorTarget,
    dialog: DialogTheme,
) -> AnyElement {
    let palette = app
        .snapshot
        .current_track
        .as_ref()
        .and_then(|track| app.artwork_palettes.get(&track.id));
    let cover_color = crate::gpu::stage_effect_color(palette, None);
    let selected = target.selected(app);
    let current = match selected {
        None => SharedString::from(crate::i18n::text("ui-match-cover-e4cf49","跟随封面")),
        Some([red, green, blue]) => SharedString::from(format!("#{red:02X}{green:02X}{blue:02X}")),
    };
    let label_color = dialog.text_secondary;
    let hint_color = dialog.text_tertiary;

    let mut swatches = div().flex().flex_wrap().items_center().gap_2();
    swatches = swatches.child(color_swatch(
        SharedString::from(format!("stage-color-{target:?}-cover")),
        crate::i18n::text("ui-match-cover-e4cf49","跟随封面"),
        cover_color,
        selected.is_none(),
        None,
        target,
        dialog,
        cx,
    ));
    for (index, (name, color)) in effect_color_presets().into_iter().enumerate() {
        swatches = swatches.child(color_swatch(
            SharedString::from(format!("stage-color-{target:?}-{index}")),
            name,
            color.map(|channel| f32::from(channel) / 255.0),
            selected == Some(color),
            Some(color),
            target,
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
                .child(
                    div()
                        .text_xs()
                        .text_color(label_color)
                        .child(target.label()),
                )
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
    target: StageColorTarget,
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
        .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_sm())
        .hover(|style| style.scale(1.06))
        .tooltip(tooltip(label))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |app, _, _, cx| {
                app.set_stage_color(target, custom, cx);
            }),
        )
        .into_any_element()
}

fn adjust_lyrics_blur_rows(app: &mut MusicApp, delta: i8, cx: &mut Context<MusicApp>) {
    let lyrics = &mut app.config.stage.lyrics;
    let current = lyrics.lyrics_blur_rows();
    let next = current
        .saturating_add_signed(delta)
        .min(crate::settings::StageLyricsSettings::MAX_LYRICS_BLUR_ROWS);
    if next == current {
        return;
    }

    lyrics.lyrics_blur_rows = next;
    super::stage_lyrics::sync_if_created(app, cx);
    app.stage_last_user_activity = std::time::Instant::now();
    app.save_config();
    cx.notify();
}

fn strength_row(
    settings: &StageSettings,
    effect: StageEffect,
    parent: WeakEntity<MusicApp>,
) -> AnyElement {
    value_row(
        effect.strength_label(),
        format!("{:.0}%", settings.effect_strength(effect) * 100.0),
        parent,
        move |app, cx| app.adjust_stage_effect_strength(effect, -0.1, cx),
        move |app, cx| app.adjust_stage_effect_strength(effect, 0.1, cx),
    )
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
                .flex_1()
                .min_w(px(0.0))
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
        .child(toggle_switch(
            id,
            active,
            SwitchStyle::dark(dialog),
            handler,
        ))
        .into_any_element()
}
