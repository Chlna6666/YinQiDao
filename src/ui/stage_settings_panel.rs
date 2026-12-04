use gpui::{
    Animation, AnimationExt as _, AnimationProperty, AnyElement, Context, ElementId, IntoElement,
    TransformOrigin, WeakEntity, div, prelude::*, px,
};
use lucide_gpui::icon;

use crate::settings::{StageLyricAlignment, StageLyricMotion, StageSettings};

use super::{
    shell::{MusicApp, app_listener},
    theme::{self, TEXT_WHITE, dark, themed_icon},
};

pub(super) fn render(
    parent: WeakEntity<MusicApp>,
    settings: &StageSettings,
    open: bool,
    visibility: f32,
) -> AnyElement {
    if visibility <= 0.01 {
        return div().into_any_element();
    }
    let trigger = {
        let parent = parent.clone();
        div()
            .id("stage-settings-trigger")
            .group("stage-settings-trigger")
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
            .opacity(visibility * if open { 1.0 } else { 0.58 })
            .hover(|style| style.opacity(visibility).bg(dark::scrim(0.48)))
            .focusable()
            .focus(|style| style.opacity(visibility))
            .transition(theme::press_transition())
            .child(themed_icon(
                icon!(sliders_horizontal),
                17.0,
                TEXT_WHITE.into(),
            ))
            .child(
                div()
                    .absolute()
                    .right(px(46.0))
                    .top(px(9.0))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(dark::scrim(0.72))
                    .text_xs()
                    .text_color(dark::white(0.86))
                    .opacity(0.0)
                    .group_hover("stage-settings-trigger", |style| style.opacity(1.0))
                    .child("舞台设置"),
            )
            .on_mouse_down(
                gpui::MouseButton::Left,
                app_listener(&parent, |app, _, _, cx| {
                    cx.stop_propagation();
                    app.toggle_stage_settings(cx);
                }),
            )
            .into_any_element()
    };

    if !open {
        return trigger;
    }

    let font_size = settings.lyrics.font_size;
    let brightness = settings.background_brightness;
    let panel = div()
        .id("stage-settings-panel")
        .occlude()
        .absolute()
        .right(px(20.0))
        .bottom(px(68.0))
        .w(px(300.0))
        .p_4()
        .rounded_2xl()
        .bg(dark::scrim(0.88))
        .border_1()
        .border_color(dark::white(0.14))
        .shadow_lg()
        .flex()
        .flex_col()
        .gap_3()
        .opacity(visibility)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(TEXT_WHITE)
                        .child("舞台设置"),
                )
                .child(
                    div()
                        .id("stage-settings-close")
                        .size(px(22.0))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|style| style.bg(dark::white(0.12)))
                        .child(themed_icon(icon!(x), 13.0, dark::white(0.85)))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            app_listener(&parent, |app, _, _, cx| {
                                cx.stop_propagation();
                                app.close_stage_settings(cx);
                            }),
                        ),
                ),
        )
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
        ))
        .child(value_row(
            "背景亮度",
            format!("{:.0}%", brightness * 100.0),
            parent,
            |app, cx| app.adjust_stage_brightness(-0.1, cx),
            |app, cx| app.adjust_stage_brightness(0.1, cx),
        ))
        .with_animation(
            ElementId::named_usize("stage-settings-panel-anim", 0),
            Animation::new(std::time::Duration::from_millis(180)).with_property(
                AnimationProperty::scale_opacity(
                    0.96,
                    1.0,
                    0.0,
                    1.0,
                    TransformOrigin::new(0.5, 1.0),
                ),
            ),
            |element, _| element,
        );

    div()
        .absolute()
        .inset_0()
        .child(panel)
        .child(trigger)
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
        .child(div().text_xs().text_color(dark::white(0.68)).child(label))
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
                        .text_color(TEXT_WHITE)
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
        .bg(dark::white(0.10))
        .hover(|style| style.bg(dark::white(0.18)))
        .transition(theme::press_transition())
        .text_sm()
        .text_color(TEXT_WHITE)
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
        .child(div().text_xs().text_color(dark::white(0.68)).child(label))
        .child(div().flex().items_center().gap_1p5());
    for (choice_label, value) in choices {
        let parent = parent.clone();
        let select = select.clone();
        row = row.child(
            div()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_xs()
                .text_color(if value == selected {
                    TEXT_WHITE
                } else {
                    dark::white(0.56).into()
                })
                .bg(if value == selected {
                    dark::white(0.16)
                } else {
                    theme::dark::scrim(0.0)
                })
                .hover(|style| style.bg(dark::white(0.12)))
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
