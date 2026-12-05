use gpui::{Hsla, hsla};

use crate::ui::theme::{self, ACCENT_RED, dark};

/// Shared tokens for floating dialogs and popovers so light-page and
/// dark-stage surfaces use the same hierarchy, radii and interaction states.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DialogTheme {
    pub surface: Hsla,
    pub raised: Hsla,
    pub raised_border: Hsla,
    pub border: Hsla,
    pub divider: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_tertiary: Hsla,
    pub text_quaternary: Hsla,
    pub hover: Hsla,
    pub control: Hsla,
    pub control_hover: Hsla,
    pub selected: Hsla,
    pub knob: Hsla,
    pub accent: Hsla,
    pub accent_muted: Hsla,
    pub backdrop: Hsla,
}

impl DialogTheme {
    pub fn dark() -> Self {
        Self {
            surface: dark::scrim(0.96),
            raised: dark::white(0.055),
            raised_border: dark::white(0.09),
            border: dark::white(0.14),
            divider: dark::white(0.06),
            text_primary: dark::text_primary(),
            text_secondary: dark::text_secondary(),
            text_tertiary: dark::text_tertiary(),
            text_quaternary: dark::text_quaternary(),
            hover: dark::hover_fill(),
            control: dark::white(0.10),
            control_hover: dark::white(0.18),
            selected: dark::white(0.18),
            knob: dark::white(0.96),
            accent: ACCENT_RED.into(),
            accent_muted: theme::accent_red_muted(),
            backdrop: dark::scrim(0.46),
        }
    }

    pub fn light() -> Self {
        Self {
            surface: theme::bg_card().into(),
            raised: theme::bg_canvas().into(),
            raised_border: theme::border_card().into(),
            border: theme::border_card().into(),
            divider: theme::border_hairline().into(),
            text_primary: theme::text_primary().into(),
            text_secondary: theme::text_secondary().into(),
            text_tertiary: theme::text_tertiary().into(),
            text_quaternary: theme::text_tertiary().into(),
            hover: theme::bg_hover(),
            control: theme::bg_canvas_alt().into(),
            control_hover: theme::bg_hover(),
            selected: theme::bg_active(),
            knob: theme::bg_card().into(),
            accent: ACCENT_RED.into(),
            accent_muted: theme::accent_red_muted(),
            backdrop: hsla(0.0, 0.0, 0.0, 0.18),
        }
    }
}
