//! On-demand account profile; no network work during startup or rendering.

use anyhow::anyhow;
use gpui::{AnyElement, Context, div, prelude::*, px};
use gpui_tokio::Tokio;

use super::{MusicApp, service_account_switch::same_account, theme};
use crate::{
    i18n::text,
    plugin::{
        abi::{PluginRoute, UserProfile},
        frontend,
        host::sessions,
        runtime_ports,
    },
};

#[derive(Default)]
pub(super) struct AccountDetails {
    request: u64,
    selection: Option<Selection>,
}

struct Selection {
    route: PluginRoute,
    package: u64,
    session: u64,
    status: Status,
}

enum Status {
    Loading,
    Ready(UserProfile),
    Failed,
}

impl Selection {
    fn matches(&self, route: &PluginRoute) -> bool {
        same_account(&self.route, route)
            && self.package == runtime_ports::package_mutation_generation()
            && self.session == sessions::generation()
    }
}

impl AccountDetails {
    pub(super) fn is_open(&self, route: &PluginRoute) -> bool {
        self.selection.as_ref().is_some_and(|s| s.matches(route))
    }

    pub(super) fn open_route(&self) -> Option<&PluginRoute> {
        self.selection
            .as_ref()
            .filter(|selection| selection.matches(&selection.route))
            .map(|selection| &selection.route)
    }

    pub(super) fn panel(&self, name: &str, provider: &str) -> Option<AnyElement> {
        let selection = self.selection.as_ref()?;
        let content = match &selection.status {
            Status::Ready(profile) => profile_fields(profile),
            Status::Loading => detail_message(text("service-profile-loading", "正在读取账号资料…")),
            Status::Failed => detail_message(text(
                "service-profile-failed",
                "暂时读不到账号资料，点此账号重试。",
            )),
        };
        Some(
            panel_surface()
                .child(panel_title())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .min_w(px(0.0))
                        .child(
                            div()
                                .truncate()
                                .text_lg()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme::text_primary())
                                .child(name.to_owned()),
                        )
                        .child(detail_message_owned(provider.to_owned())),
                )
                .child(content)
                .into_any_element(),
        )
    }
}

pub(super) fn select(app: &mut MusicApp, route: PluginRoute, cx: &mut Context<MusicApp>) {
    let details = &mut app.service_account_details;
    if details.selection.as_ref().is_some_and(|selection| {
        selection.matches(&route) && !matches!(selection.status, Status::Failed)
    }) {
        // Selecting the same row leaves the panel in place and reuses its data/request.
        return;
    }
    details.request = details.request.wrapping_add(1);
    let request = details.request;

    details.selection = Some(Selection {
        route: route.clone(),
        package: runtime_ports::package_mutation_generation(),
        session: sessions::generation(),
        status: Status::Loading,
    });
    cx.notify();
    let task = Tokio::spawn_result(cx, async move {
        let frontend = frontend::global().ok_or_else(|| anyhow!("plugin frontend unavailable"))?;
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            frontend.user_profile(&route),
        )
        .await;
        Ok::<_, anyhow::Error>((route, result.ok().and_then(Result::ok)))
    });
    cx.spawn(async move |this, cx| -> anyhow::Result<()> {
        let result = task.await;
        this.update(cx, |app, cx| {
            let details = &mut app.service_account_details;
            if details.request != request {
                return;
            }
            if let Some(selection) = details.selection.as_mut() {
                selection.status = match result {
                    Ok((route, Some(profile))) if selection.matches(&route) => {
                        Status::Ready(profile)
                    }
                    _ => Status::Failed,
                };
                cx.notify();
            }
        })?;
        Ok(())
    })
    .detach();
}

pub(super) fn empty_panel() -> AnyElement {
    panel_surface()
        .child(panel_title())
        .child(detail_message(text(
            "service-profile-select",
            "选择一个账号，查看等级和会员信息。",
        )))
        .into_any_element()
}

fn panel_surface() -> gpui::Div {
    div()
        .flex_basis(px(265.0))
        .flex_grow()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_xl()
        .border_1()
        .border_color(theme::border_hairline())
        .bg(theme::bg_card())
}

fn panel_title() -> impl IntoElement {
    div()
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme::text_secondary())
        .child(text("service-profile-title", "账号资料"))
}

fn detail_message_owned(message: String) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(theme::text_secondary())
        .child(message)
}

fn detail_message(message: &'static str) -> AnyElement {
    div()
        .text_xs()
        .text_color(theme::text_secondary())
        .child(message)
        .into_any_element()
}

fn profile_fields(profile: &UserProfile) -> AnyElement {
    let unknown = text("service-profile-unavailable", "未提供");
    let membership = profile.membership.as_ref();
    let membership_label = match membership {
        Some(info) if !info.active => text("service-profile-non-member", "非会员"),
        Some(info) => match info.tier.as_deref() {
            Some("qq-green") => text("service-profile-qq-green", "绿钻"),
            Some("qq-deluxe") => text("service-profile-qq-deluxe", "豪华绿钻"),
            Some("qq-svip") => text("service-profile-qq-svip", "超级会员"),
            _ => text("service-profile-vip", "VIP"),
        },
        None => unknown,
    };
    let mut fields = div()
        .flex()
        .flex_col()
        .pt_2()
        .border_t_1()
        .border_color(theme::border_hairline())
        .child(field(
            text("service-profile-account-level", "账号等级"),
            number(profile.level, unknown),
        ))
        .child(field(
            text("service-profile-membership", "会员身份"),
            membership_label.into(),
        ));
    if let Some(info) = membership.filter(|info| info.active) {
        if let Some(level) = info.level {
            fields = fields.child(field(
                text("service-profile-vip-level", "会员等级"),
                level.to_string(),
            ));
        }
        if let Some(date) = &info.expires_on {
            fields = fields.child(field(
                text("service-profile-expires", "会员到期"),
                date.clone(),
            ));
        }
    }
    let statistics = [
        (
            text("service-profile-listens", "累计听歌"),
            profile.listen_count,
        ),
        (
            text("service-profile-playlists", "歌单"),
            profile.playlist_count.map(u64::from),
        ),
        (
            text("service-profile-followers", "粉丝"),
            profile.follower_count.map(u64::from),
        ),
        (
            text("service-profile-following", "关注"),
            profile.following_count.map(u64::from),
        ),
    ];
    if statistics.iter().any(|(_, value)| value.is_some()) {
        fields = fields.child(
            div()
                .mt_2()
                .pt_2()
                .border_t_1()
                .border_color(theme::border_hairline())
                .children(statistics.into_iter().filter_map(|(label, value)| {
                    value.map(|value| field(label, value.to_string()))
                })),
        );
    }
    fields.into_any_element()
}

fn number(value: Option<u32>, unknown: &'static str) -> String {
    value
        .map(|level| level.to_string())
        .unwrap_or_else(|| unknown.into())
}

fn field(label: &'static str, value: String) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .py(px(5.0))
        .text_sm()
        .child(div().text_color(theme::text_secondary()).child(label))
        .child(
            div()
                .text_color(theme::text_primary())
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(value),
        )
}
