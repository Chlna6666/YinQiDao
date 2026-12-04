use gpui::{AnyElement, Context, IntoElement, SharedString, WeakEntity, div, prelude::*, px};
use lucide_gpui::icon;

use crate::settings::{StageLyricAlignment, StageLyricMotion};

use super::{
    components::{modal::GlobalModal, tooltip::tooltip},
    shell::{MusicApp, app_listener},
    theme::{self, ACCENT_RED, TEXT_WHITE, dark, themed_icon},
};

/// Bottom-right entry point. The settings themselves live in a global modal so
/// the stage can add richer effect controls without a floating panel covering
/// the lyrics.
pub(super) fn render_trigger(parent: WeakEntity<MusicApp>, visibility: f32) -> AnyElement {
    if visibility <= 0.01 {
        return div().into_any_element();
    }
    div()
        .id("stage-settings-trigger")
        .occlude()
        .absolute()
        .right(px(20.0))
        .bottom(px(20.0))
        .size(px(38.0))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(dark::scrim(0.30))
        .border_1()
        .border_color(dark::white(0.14))
        .opacity(visibility * 0.58)
        .hover(|style| style.opacity(visibility).bg(dark::scrim(0.48)))
        .focusable()
        .focus(|style| style.opacity(visibility))
        .transition(theme::press_transition())
        .child(themed_icon(
            icon!(sliders_horizontal),
            17.0,
            TEXT_WHITE.into(),
        ))
        .tooltip(tooltip("舞台设置"))
        .on_mouse_down(
            gpui::MouseButton::Left,
            app_listener(&parent, |app, _, _, cx| {
                cx.stop_propagation();
                app.stage_last_user_activity = std::time::Instant::now();
                app.open_modal(GlobalModal::StageSettings, cx);
            }),
        )
        .into_any_element()
}

pub(super) fn render_modal(app: &MusicApp, cx: &mut Context<MusicApp>) -> AnyElement {
    let settings = &app.config.stage;
    let font_size = settings.lyrics.font_size;
    let brightness = settings.background_brightness;
    let parent = cx.weak_entity();

    div()
        .id("global-modal-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(dark::scrim(0.50))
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
                .id("stage-settings-modal")
                .occlude()
                .w(px(480.0))
                .max_w_full()
                .rounded_2xl()
                .bg(theme::BG_CARD)
                .border_1()
                .border_color(theme::BORDER_CARD)
                .shadow_lg()
                .p_6()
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
                        .gap_4()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(theme::TEXT_PRIMARY)
                                        .child("舞台设置"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme::TEXT_TERTIARY)
                                        .child("歌词与音频动态背景即时预览，设置随后续启动沿用"),
                                ),
                        )
                        .child(
                            div()
                                .id("stage-settings-close")
                                .p_1()
                                .rounded_full()
                                .cursor_pointer()
                                .hover(|style| style.bg(theme::bg_hover()))
                                .child(themed_icon(icon!(x), 16.0, theme::TEXT_SECONDARY.into()))
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(|app, _, _, cx| app.close_modal(cx)),
                                ),
                        ),
                )
                .child(section_label("歌词"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .rounded_xl()
                        .bg(theme::BG_CANVAS)
                        .border_1()
                        .border_color(theme::BORDER_CARD)
                        .child(value_row(
                            "歌词字号",
                            format!("{font_size:.0} px"),
                            parent.clone(),
                            |app, cx| app.adjust_stage_font_size(-2.0, cx),
                            |app, cx| app.adjust_stage_font_size(2.0, cx),
                        ))
                        .child(choice_row(
                            "歌词对齐",
                            parent.clone(),
                            [
                                ("左对齐", StageLyricAlignment::Left),
                                ("居中", StageLyricAlignment::Center),
                            ],
                            settings.lyrics.alignment,
                            |app, value, cx| app.set_stage_alignment(value, cx),
                        ))
                        .child(choice_row(
                            "歌词动效",
                            parent.clone(),
                            [
                                ("完整", StageLyricMotion::Full),
                                ("简化", StageLyricMotion::Simplified),
                            ],
                            settings.lyrics.motion,
                            |app, value, cx| app.set_stage_motion(value, cx),
                        )),
                )
                .child(section_label("音频动态背景"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .rounded_xl()
                        .bg(theme::BG_CANVAS)
                        .border_1()
                        .border_color(theme::BORDER_CARD)
                        .child(value_row(
                            "背景亮度",
                            format!("{:.0}%", brightness * 100.0),
                            parent,
                            |app, cx| app.adjust_stage_brightness(-0.1, cx),
                            |app, cx| app.adjust_stage_brightness(0.1, cx),
                        ))
                        .child(effect_toggle_row(
                            "封面呼吸",
                            "低频扩大封面柔光，中高频轻提亮度，歌词背景保持暗色",
                            "stage-cover-breath",
                            settings.cover_breath,
                            cx.listener(|app, _, _, cx| {
                                let enabled = !app.config.stage.cover_breath;
                                app.set_stage_cover_breath(enabled, cx);
                            }),
                        ))
                        .child(effect_toggle_row(
                            "底部频谱",
                            "舞台底部从左到右排列低频到高频，歌词不随节拍跳动",
                            "stage-bottom-spectrum",
                            settings.bottom_spectrum,
                            cx.listener(|app, _, _, cx| {
                                let enabled = !app.config.stage.bottom_spectrum;
                                app.set_stage_bottom_spectrum(enabled, cx);
                            }),
                        )),
                ),
        )
        .into_any_element()
}

fn section_label(label: &'static str) -> AnyElement {
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme::TEXT_SECONDARY)
        .child(label)
        .into_any_element()
}

fn value_row(
    label: &'static str,
    value: String,
    parent: WeakEntity<MusicApp>,
    dec: impl Fn(&mut MusicApp, &mut Context<MusicApp>) + 'static,
    inc: impl Fn(&mut MusicApp, &mut Context<MusicApp>) + 'static,
) -> AnyElement {
    let dec_parent = parent.clone();
    let inc_parent = parent;
    div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_xs()
                .text_color(theme::TEXT_SECONDARY)
                .child(label),
        )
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
                        .text_color(theme::TEXT_PRIMARY)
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
    div()
        .size(px(24.0))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(theme::bg_hover())
        .hover(|style| style.bg(theme::BG_CANVAS_ALT))
        .transition(theme::press_transition())
        .text_sm()
        .text_color(theme::TEXT_PRIMARY)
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

fn choice_row<T: Copy + PartialEq + 'static>(
    label: &'static str,
    parent: WeakEntity<MusicApp>,
    choices: [(&'static str, T); 2],
    selected: T,
    select: impl Fn(&mut MusicApp, T, &mut Context<MusicApp>) + Clone + 'static,
) -> AnyElement {
    let mut row = div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_xs()
                .text_color(theme::TEXT_SECONDARY)
                .child(label),
        )
        .child(div().flex().items_center().gap_1p5());
    for (choice_label, value) in choices {
        let parent = parent.clone();
        let select = select.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!(
                    "stage-choice-{label}-{choice_label}"
                )))
                .px_3()
                .py_1p5()
                .rounded_full()
                .cursor_pointer()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if value == selected {
                    TEXT_WHITE
                } else {
                    theme::TEXT_PRIMARY
                })
                .bg(if value == selected {
                    ACCENT_RED.into()
                } else {
                    theme::bg_hover()
                })
                .hover(|style| style.bg(theme::BG_CANVAS_ALT))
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
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::TEXT_PRIMARY)
                        .child(label),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::TEXT_TERTIARY)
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
                    ACCENT_RED
                } else {
                    theme::BORDER_HAIRLINE
                })
                .flex()
                .when(active, |style| style.justify_end())
                .when(!active, |style| style.justify_start())
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, handler)
                .child(
                    div()
                        .size(px(20.0))
                        .rounded_full()
                        .bg(theme::BG_CARD)
                        .shadow_sm(),
                )
                .transition(theme::press_transition()),
        )
        .into_any_element()
}
