//! Desktop-only integrations are not installed on Android.
use gpui::{App, Window};
use crate::ui::MusicApp;

pub(crate) fn refresh_taskbar(_: &MusicApp, _: &mut App) {}
pub(crate) fn refresh_language(_: &mut App) {}
pub(crate) fn playback_error(_: &mut App) {}
pub(crate) fn close(_: &mut Window, cx: &mut App) {
    cx.quit();
}
