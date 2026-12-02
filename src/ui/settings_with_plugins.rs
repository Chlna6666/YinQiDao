use std::sync::{Mutex, OnceLock};

use gpui::{Context, IntoElement, div, prelude::*, px};

use super::{components, plugin_settings, route, shell, theme};
use shell::MusicApp;

#[path = "plugin/service_accounts.rs"]
mod plugin_service_accounts;
#[path = "plugin/service_auth.rs"]
mod plugin_service_auth;

pub(crate) fn render_service_auth(cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    plugin_service_auth::render(cx)
}

pub(crate) fn render_service_auth_modal_content(cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    plugin_service_auth::render_modal_content(cx)
}

pub(crate) fn cancel_service_auth_if_active(cx: &mut Context<MusicApp>) {
    plugin_service_auth::cancel_active_if_any(cx);
}

// Keep the existing large settings implementation unchanged and embed it as the Preferences tab.
// Its `super::{components, shell, theme}` imports resolve to the aliases above.
mod base {
    include!("settings.rs");
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SettingsWorkspace {
    #[default]
    Preferences,
    Services,
    Authentication,
    Plugins,
}

static SETTINGS_WORKSPACE: OnceLock<Mutex<SettingsWorkspace>> = OnceLock::new();

pub(crate) fn workspace() -> SettingsWorkspace {
    SETTINGS_WORKSPACE
        .get_or_init(|| Mutex::new(SettingsWorkspace::Preferences))
        .lock()
        .map(|workspace| *workspace)
        .unwrap_or(SettingsWorkspace::Preferences)
}

pub(crate) fn select_workspace(target: SettingsWorkspace, cx: &mut Context<MusicApp>) {
    if let Ok(mut workspace) = SETTINGS_WORKSPACE
        .get_or_init(|| Mutex::new(SettingsWorkspace::Preferences))
        .lock()
    {
        *workspace = target;
    }
    route::navigate_to(cx, route::AppRoute::Settings);
    cx.notify();
}

pub(crate) fn render_quick_audio_content(
    app: &MusicApp,
    cx: &mut Context<MusicApp>,
) -> gpui::AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(base::eq_group(app, cx))
        .child(base::spatial_group(app, cx))
        .into_any_element()
}

pub(super) fn render(app: &MusicApp, cx: &mut Context<MusicApp>) -> gpui::AnyElement {
    let selected = workspace();

    let body = match selected {
        SettingsWorkspace::Preferences => base::render(app, cx),
        SettingsWorkspace::Services => plugin_service_accounts::render(cx),
        SettingsWorkspace::Authentication => plugin_service_auth::render(cx),
        SettingsWorkspace::Plugins => plugin_settings::render(app, cx),
    };

    div()
        .size_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .bg(theme::BG_CANVAS)
        .child(div().flex_1().min_h(px(0.0)).overflow_hidden().child(body))
        .into_any_element()
}
