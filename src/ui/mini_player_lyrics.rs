use gpui::{AnyView, Context, Entity, IntoElement, div, prelude::*, px};

use super::{
    app_runtime_events, mini_player_view,
    player_stage::{PlaybackProgress, PlaybackTime},
    shell::MusicApp,
};

/// Active mini-player facade. Runtime event binding is initialized before the Stage-cover short
/// circuit so audio structural events keep flowing even while the mini-player is not materialized.
pub(super) fn mini_player(
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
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
    div()
        .relative()
        .w_full()
        .h(px(72.0))
        .child(mini_player)
        .into_any_element()
}
