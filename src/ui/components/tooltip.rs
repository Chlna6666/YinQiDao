use gpui::{AnyView, App, IntoElement, Render, SharedString, Window, div, prelude::*, px};

use super::super::theme::{TEXT_WHITE, dark};

/// Shared tooltip body used by all hover hints.
///
/// Positioning is owned by GPUI's window tooltip layer, which clamps the
/// measured tooltip inside the window and flips it around the pointer. Views
/// should not paint their own absolute labels next to edge controls.
pub struct Tooltip {
    label: SharedString,
}

impl Tooltip {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
        }
    }
}

impl Render for Tooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .px_2p5()
            .py_1p5()
            .rounded_md()
            .bg(dark::scrim(0.90))
            .border_1()
            .border_color(dark::white(0.14))
            .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_md())
            .text_xs()
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(TEXT_WHITE)
            .child(self.label.clone())
    }
}

/// Build the standard tooltip closure accepted by GPUI's `.tooltip(...)`.
pub fn tooltip(
    label: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label = label.into();
    move |_, cx| cx.new(|_| Tooltip::new(label.clone())).into()
}
