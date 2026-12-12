use gpui::{App, ElementId, Hsla, MouseDownEvent, Stateful, Window, div, prelude::*, px};

use super::dialog::DialogTheme;
use crate::ui::theme;

#[derive(Clone, Copy, Debug)]
pub(crate) struct SwitchStyle {
    pub track_on: Hsla,
    pub track_off: Hsla,
    pub knob: Hsla,
}

impl SwitchStyle {
    pub fn light() -> Self {
        Self {
            track_on: theme::ACCENT_RED.into(),
            track_off: theme::border_hairline().into(),
            knob: theme::bg_card().into(),
        }
    }

    pub fn dark(dialog: DialogTheme) -> Self {
        Self {
            track_on: dialog.accent,
            track_off: dialog.control_hover,
            knob: dialog.knob,
        }
    }
}

/// Shared compact switch. The track is `flex_none` and the knob is laid out
/// inside it, so a long description in the surrounding row can never squeeze
/// the control and push the knob outside the dialog edge.
pub(crate) fn toggle_switch(
    id: impl Into<ElementId>,
    active: bool,
    style: SwitchStyle,
    handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .w(px(46.0))
        .h(px(26.0))
        .p(px(3.0))
        .flex_none()
        .rounded_full()
        .cursor_pointer()
        .bg(if active {
            style.track_on
        } else {
            style.track_off
        })
        .flex()
        .items_center()
        .when(active, |style| style.justify_end())
        .when(!active, |style| style.justify_start())
        .transition(theme::press_transition())
        .hover(|style| style.opacity(0.88))
        .on_mouse_down(gpui::MouseButton::Left, handler)
        .child(
            div()
                .size(px(20.0))
                .flex_none()
                .rounded_full()
                .bg(style.knob)
                // The small Android thumb can expose a clipped rectangular shadow.
                .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |knob| knob.shadow_sm()),
        )
}
