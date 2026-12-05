use gpui::{AnyView, Context, Entity, IntoElement, div, prelude::*, px};

use super::{
    app_runtime_events, control_glass, mini_player_view,
    player_stage::{PlaybackProgress, PlaybackTime},
    shell::MusicApp,
};

pub(super) fn floating_width(viewport: f32, chrome: crate::settings::PlayerChromeSettings) -> f32 {
    let available = (viewport - 2.0 * control_glass::FLOAT_GUTTER).max(1.0);
    (available * f32::from(chrome.floating_width_percent()) / 100.0).max(available.min(620.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::PlayerChromeSettings;

    #[test]
    fn player_floating_width_respects_requested_width_and_keeps_room_for_buttons() {
        let compact = PlayerChromeSettings {
            floating_width_percent: 60,
            ..Default::default()
        };
        assert_eq!(floating_width(820., compact), 620.);
        assert_eq!(floating_width(1120., compact), 648.);
        assert_eq!(floating_width(420., compact), 380.);
        assert_eq!(
            floating_width(1120., PlayerChromeSettings::default()),
            1080.
        );
    }
}

/// Active mini-player facade. Runtime event binding is initialized before the Stage-cover short
/// circuit so audio structural events keep flowing even while the mini-player is not materialized.
pub(super) fn mini_player(
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
    viewport_width: f32,
    playback_progress: Entity<PlaybackProgress>,
    playback_time: Entity<PlaybackTime>,
) -> gpui::AnyElement {
    app_runtime_events::ensure_audio_runtime(app, cx);

    if app.stage_open && !app.stage_animating && app.stage_progress >= 0.999 {
        return div().into_any_element();
    }

    let mini_player = mini_player_view::view(app, cx, playback_progress, playback_time);
    // The 72px transport is tiny, but its outer cached/reuse-on-window-refresh
    // boundary can replay an incomplete primitive range after Stage is
    // mounted/unmounted. Keep the inner time/progress entities cached and
    // allow the actual controls to paint on window refresh instead.
    let mini_player = AnyView::from(mini_player);
    if app.config.player_chrome.floating_transport {
        let width = floating_width(viewport_width, app.config.player_chrome);
        // A sibling above the full-height shell, not a footer taking part in flex.
        return div()
            .absolute()
            .left(px(control_glass::FLOAT_GUTTER))
            .right(px(control_glass::FLOAT_GUTTER))
            .bottom(px(control_glass::FLOAT_BOTTOM))
            .h(px(control_glass::BAR_HEIGHT))
            .flex()
            .justify_center()
            .child(div().w(px(width)).flex_none().child(mini_player))
            .into_any_element();
    }
    div()
        .relative()
        .w_full()
        .h(px(control_glass::BAR_HEIGHT))
        .child(mini_player)
        .into_any_element()
}
