use gpui::{
    AnyElement, Context, IntoElement, Render, SharedString, WeakEntity, Window, div, hsla,
    prelude::*, px,
};
use lucide_gpui::icon;

use crate::plugin::management::{PluginImportCandidate, PluginInstallStatus};
use crate::settings::SidebarMyModule;
use crate::ui::shell::{MusicApp, sidebar_my_module_visual};
use crate::ui::theme::dark;
use crate::ui::{plugin_settings, theme};

#[derive(Clone, Debug)]
pub enum ContextMenuAction {
    ViewList,
    Play,
    PlayNext,
    AddToQueue,
    DownloadAll,
}

#[derive(Clone, Debug)]
pub enum ContextMenuTarget {
    DailyRecommendations {
        route: crate::plugin::abi::PluginRoute,
        tracks: std::sync::Arc<[crate::plugin::abi::RemoteTrack]>,
    },
    OnlinePlaylist {
        route: crate::plugin::abi::PluginRoute,
        collection: crate::plugin::abi::MediaCollectionRef,
        title: String,
        subtitle: String,
        cover_url: Option<String>,
    },
    OnlineTrack {
        route: crate::plugin::abi::PluginRoute,
        track: crate::plugin::abi::RemoteTrack,
    },
}

#[derive(Clone, Debug)]
pub struct ContextMenuItem {
    pub label: String,
    pub icon: &'static str,
    pub action: ContextMenuAction,
}

#[derive(Clone, Debug)]
pub struct ContextMenuData {
    pub position: gpui::Point<gpui::Pixels>,
    pub title: String,
    pub items: Vec<ContextMenuItem>,
    pub target: ContextMenuTarget,
}

#[derive(Clone, Debug)]
pub enum GlobalModal {
    PluginImport(Box<PluginImportCandidate>),
    ServiceAuth,
    ContextMenu(Box<ContextMenuData>),
    SidebarModules,
    StageSettings,
    TrackInfo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarModuleGroup {
    Pinned,
    Collapsed,
}

#[derive(Clone, Copy, Debug)]
struct SidebarModuleDrag {
    module: SidebarMyModule,
}

/// Modal-local editing state. Changes stay in the draft until 完成 is pressed,
/// so closing the dialog discards an accidental reorder.
#[derive(Clone, Debug)]
pub(crate) struct SidebarModulesDraft {
    pub pinned: Vec<SidebarMyModule>,
    pub collapsed: Vec<SidebarMyModule>,
}

impl SidebarModulesDraft {
    pub(crate) fn new(pinned: Vec<SidebarMyModule>, collapsed: Vec<SidebarMyModule>) -> Self {
        Self { pinned, collapsed }
    }

    fn group_of(&self, module: SidebarMyModule) -> Option<SidebarModuleGroup> {
        if self.pinned.contains(&module) {
            Some(SidebarModuleGroup::Pinned)
        } else if self.collapsed.contains(&module) {
            Some(SidebarModuleGroup::Collapsed)
        } else {
            None
        }
    }

    fn move_module(
        &mut self,
        module: SidebarMyModule,
        target_group: SidebarModuleGroup,
        target: Option<SidebarMyModule>,
    ) {
        let Some(from_group) = self.group_of(module) else {
            return;
        };
        if from_group == target_group && target == Some(module) {
            return;
        }
        let removed = match from_group {
            SidebarModuleGroup::Pinned => {
                let Some(index) = self
                    .pinned
                    .iter()
                    .position(|candidate| *candidate == module)
                else {
                    return;
                };
                self.pinned.remove(index)
            }
            SidebarModuleGroup::Collapsed => {
                let Some(index) = self
                    .collapsed
                    .iter()
                    .position(|candidate| *candidate == module)
                else {
                    return;
                };
                self.collapsed.remove(index)
            }
        };
        let list = match target_group {
            SidebarModuleGroup::Pinned => &mut self.pinned,
            SidebarModuleGroup::Collapsed => &mut self.collapsed,
        };
        let index = target
            .and_then(|target| list.iter().position(|candidate| *candidate == target))
            .unwrap_or(list.len());
        list.insert(index.min(list.len()), removed);
    }

    /// The divider is the group boundary: dropping there moves the item to
    /// the nearest edge of the other group.
    fn move_module_across_divider(&mut self, module: SidebarMyModule) {
        match self.group_of(module) {
            Some(SidebarModuleGroup::Pinned) => {
                let first = self.collapsed.first().copied();
                self.move_module(module, SidebarModuleGroup::Collapsed, first);
            }
            Some(SidebarModuleGroup::Collapsed) => {
                self.move_module(module, SidebarModuleGroup::Pinned, None);
            }
            None => {}
        }
    }
}

pub fn render(app: &MusicApp, cx: &mut Context<MusicApp>) -> Option<AnyElement> {
    match app.active_modal.as_ref() {
        Some(GlobalModal::PluginImport(candidate)) => {
            Some(render_plugin_import_modal(candidate, cx))
        }
        Some(GlobalModal::ServiceAuth) => Some(render_service_auth_modal(cx)),
        Some(GlobalModal::ContextMenu(data)) => Some(render_context_menu_modal(data, cx)),
        Some(GlobalModal::SidebarModules) => Some(render_sidebar_modules_modal(app, cx)),
        Some(GlobalModal::StageSettings) => {
            Some(crate::ui::stage_settings_panel::render_panel(app, cx))
        }
        Some(GlobalModal::TrackInfo) => Some(crate::ui::track_info::render(app, cx)),
        None => None,
    }
}

fn render_service_auth_modal(cx: &mut Context<MusicApp>) -> AnyElement {
    #[cfg(target_os = "android")]
    let scroll = cx.global::<crate::android::AuthImeScroll>().handle.clone();
    let card = div().id("service-auth-modal-card");
    #[cfg(target_os = "android")]
    let card = card.track_scroll(&scroll);

    div()
        .id("global-modal-backdrop")
        .absolute()
        .inset_0()
        .when(cfg!(target_os = "android"), |backdrop| backdrop.p(px(12.0)))
        .bg(dark::scrim(0.50))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|app, _, _, cx| {
                app.close_modal(cx);
                crate::ui::settings::cancel_service_auth_if_active(cx);
            }),
        )
        .child(
            card.occlude()
                .w(px(540.0))
                .max_w_full()
                .max_h(px(720.0))
                .when(cfg!(target_os = "android"), |card| card.max_h_full())
                .overflow_y_scroll()
                .bg(theme::bg_card())
                .border_1()
                .border_color(theme::border_card())
                .rounded_2xl()
                .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |card| card.shadow_lg())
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
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme::text_primary())
                                .child("服务账号登录与认证"),
                        )
                        .child(
                            div()
                                .id("service-auth-modal-close")
                                .cursor_pointer()
                                .p_1()
                                .rounded_full()
                                .hover(|s| s.bg(theme::bg_hover()))
                                .child(theme::themed_icon(
                                    icon!(x),
                                    16.0,
                                    theme::text_secondary().into(),
                                ))
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(|app, _, _, cx| {
                                        app.close_modal(cx);
                                        crate::ui::settings::cancel_service_auth_if_active(cx);
                                    }),
                                ),
                        ),
                )
                .child(crate::ui::settings::render_service_auth_modal_content(cx)),
        )
        .into_any_element()
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

struct SidebarModuleDragPreview {
    label: &'static str,
}

impl Render for SidebarModuleDragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_lg()
            .bg(theme::bg_card())
            .border_1()
            .border_color(theme::border_card())
            .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_md())
            .text_sm()
            .text_color(theme::text_primary())
            .child(self.label)
    }
}

fn render_sidebar_modules_modal(app: &MusicApp, cx: &mut Context<MusicApp>) -> AnyElement {
    let Some(draft) = app.sidebar_modules_draft.clone() else {
        return div().into_any_element();
    };
    let weak = cx.weak_entity();

    let mut list = div()
        .id("sidebar-modules-list")
        .w_full()
        .max_h(px(480.0))
        .overflow_y_scroll()
        .rounded_xl()
        .bg(theme::bg_sidebar())
        .p_2()
        .flex()
        .flex_col()
        .gap_0p5();
    for module in &draft.pinned {
        list = list.child(sidebar_module_editor_row(
            *module,
            SidebarModuleGroup::Pinned,
            &weak,
        ));
    }
    list = list.child(sidebar_module_editor_divider(&weak));
    for module in &draft.collapsed {
        list = list.child(sidebar_module_editor_row(
            *module,
            SidebarModuleGroup::Collapsed,
            &weak,
        ));
    }

    div()
        .id("global-modal-backdrop")
        .absolute()
        .inset_0()
        .bg(dark::scrim(0.50))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|app, _, _, cx| app.cancel_sidebar_modules_editor(cx)),
        )
        .child(
            div()
                .id("sidebar-modules-modal-card")
                .occlude()
                .w(px(430.0))
                .max_w_full()
                .bg(theme::bg_card())
                .border_1()
                .border_color(theme::border_card())
                .rounded_2xl()
                .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_lg())
                .p_5()
                .flex()
                .flex_col()
                .gap_3()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().w(px(24.0)))
                        .child(
                            div()
                                .flex_1()
                                .text_center()
                                .text_lg()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme::text_primary())
                                .child("编辑我的模块"),
                        )
                        .child(
                            div()
                                .id("sidebar-modules-close")
                                .p_1()
                                .rounded_full()
                                .cursor_pointer()
                                .hover(|style| style.bg(theme::bg_hover()))
                                .child(theme::themed_icon(
                                    icon!(x),
                                    16.0,
                                    theme::text_secondary().into(),
                                ))
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(|app, _, _, cx| {
                                        app.cancel_sidebar_modules_editor(cx)
                                    }),
                                ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .text_xs()
                        .text_color(theme::text_tertiary())
                        .child("拖动可调整功能常驻和排列顺序"),
                )
                .child(list)
                .child(
                    div()
                        .id("sidebar-modules-done")
                        .w_full()
                        .h(px(42.0))
                        .rounded_full()
                        .bg(theme::ACCENT_RED)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::accent_red_active()))
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::TEXT_WHITE)
                        .child("完成")
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|app, _, _, cx| app.commit_sidebar_modules_editor(cx)),
                        ),
                ),
        )
        .into_any_element()
}

fn sidebar_module_editor_row(
    module: SidebarMyModule,
    group: SidebarModuleGroup,
    weak: &WeakEntity<MusicApp>,
) -> AnyElement {
    let (label, icon) = sidebar_my_module_visual(module);
    let drop_weak = weak.clone();
    div()
        .id(SharedString::from(format!("sidebar-module-row-{label}")))
        .h(px(40.0))
        .px_3()
        .rounded_lg()
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .hover(|style| style.bg(theme::bg_hover()))
        .drag_over::<SidebarModuleDrag>(|style, _, _, _| style.bg(theme::accent_red_muted()))
        .on_drag(SidebarModuleDrag { module }, |payload, _, _, cx| {
            cx.new(|_| SidebarModuleDragPreview {
                label: sidebar_my_module_visual(payload.module).0,
            })
        })
        .on_drop::<SidebarModuleDrag>(move |payload, _window, cx| {
            // Finish the drag event before removing/remounting the source row.
            // Mutating the list inside the drop handler can unmount the row that
            // owns the drag preview while GPUI is still releasing that binding,
            // leaving stale preview entities on the following frame.
            let source = payload.module;
            let target = module;
            let drop_weak = drop_weak.clone();
            cx.defer(move |cx| {
                let _ = drop_weak.update(cx, |app, cx| {
                    if let Some(draft) = app.sidebar_modules_draft.as_mut() {
                        draft.move_module(source, group, Some(target));
                        cx.notify();
                    }
                });
            });
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(theme::themed_icon(icon, 14.0, theme::text_secondary().into()))
                .child(div().text_sm().text_color(theme::text_primary()).child(label)),
        )
        .child(theme::themed_icon(
            icon!(grip_vertical),
            16.0,
            theme::text_tertiary().into(),
        ))
        .into_any_element()
}

fn sidebar_module_editor_divider(weak: &WeakEntity<MusicApp>) -> AnyElement {
    let drop_weak = weak.clone();
    div()
        .id("sidebar-modules-divider")
        .py_2()
        .rounded_md()
        .flex()
        .items_center()
        .justify_center()
        .drag_over::<SidebarModuleDrag>(|style, _, _, _| style.bg(theme::accent_red_muted()))
        .on_drop::<SidebarModuleDrag>(move |payload, _window, cx| {
            let module = payload.module;
            let drop_weak = drop_weak.clone();
            cx.defer(move |cx| {
                let _ = drop_weak.update(cx, |app, cx| {
                    if let Some(draft) = app.sidebar_modules_draft.as_mut() {
                        draft.move_module_across_divider(module);
                        cx.notify();
                    }
                });
            });
        })
        .child(
            div()
                .text_xs()
                .text_color(theme::text_tertiary())
                .child("移到下方的功能折叠后收起"),
        )
        .into_any_element()
}

fn render_plugin_import_modal(
    candidate: &PluginImportCandidate,
    cx: &mut Context<MusicApp>,
) -> AnyElement {
    let candidate_for_confirm = candidate.clone();

    let (
        badge_text,
        badge_bg,
        badge_color,
        banner_bg,
        banner_border,
        banner_text,
        confirm_button_text,
    ) = match &candidate.install_status {
        PluginInstallStatus::NewInstall => (
            "新插件",
            theme::success_tint(0.12),
            theme::success_fg(),
            theme::success_tint(0.08),
            theme::success_tint(0.20),
            "该插件尚未安装，确认导入后将安全复制到插件库并加载注册。".to_string(),
            "确认导入",
        ),
        PluginInstallStatus::Upgrade { current_version } => (
            "版本升级",
            theme::info_tint(0.12),
            theme::info_fg(),
            theme::info_tint(0.08),
            theme::info_tint(0.20),
            format!(
                "当前已安装旧版本 v{current_version}，确认后将升级至 v{} 并更新组件与扩展。",
                candidate.version
            ),
            "确认升级",
        ),
        PluginInstallStatus::SameVersion { current_version } => (
            "覆盖重载",
            theme::warning_tint(0.12),
            theme::warning_fg(),
            theme::warning_tint(0.08),
            theme::warning_tint(0.20),
            format!(
                "已安装相同版本 v{current_version}。确认后将使用新文件覆盖现有插件并热重载运行时。"
            ),
            "确认覆盖",
        ),
        PluginInstallStatus::Downgrade { current_version } => (
            "降级警告",
            theme::error_tint(0.12),
            theme::ACCENT_RED.into(),
            theme::error_tint(0.08),
            theme::error_tint(0.20),
            format!(
                "警告：当前已安装更高版本 v{current_version}，导入将降级至 v{}，部分已有配置可能不兼容！",
                candidate.version
            ),
            "仍然降级导入",
        ),
    };

    let mut providers_section = div().flex().flex_col().gap_2();
    if !candidate.providers.is_empty() {
        providers_section = providers_section.child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_secondary())
                .child("提供者与服务能力"),
        );
        for provider in &candidate.providers {
            let mut caps_row = div().flex().flex_wrap().gap_1();
            for cap in &provider.capabilities {
                caps_row = caps_row.child(
                    div()
                        .px_2()
                        .py(px(2.0))
                        .rounded_md()
                        .bg(theme::bg_pill())
                        .text_xs()
                        .text_color(theme::text_primary())
                        .child(cap.clone()),
                );
            }
            for auth in &provider.auth_methods {
                caps_row = caps_row.child(
                    div()
                        .px_2()
                        .py(px(2.0))
                        .rounded_md()
                        .bg(theme::info_tint(0.10))
                        .text_xs()
                        .text_color(theme::info_fg())
                        .child(auth.clone()),
                );
            }
            providers_section = providers_section.child(
                div()
                    .p_3()
                    .rounded_xl()
                    .bg(theme::bg_canvas())
                    .border_1()
                    .border_color(theme::border_card())
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::text_primary())
                            .child(format!("{} ({})", provider.display_name, provider.id)),
                    )
                    .child(caps_row),
            );
        }
    }

    let network_section = if !candidate.network_domains.is_empty() {
        let mut domains_row = div().flex().flex_wrap().gap_1();
        for domain in &candidate.network_domains {
            domains_row = domains_row.child(
                div()
                    .px_2()
                    .py(px(2.0))
                    .rounded_md()
                    .bg(theme::bg_canvas())
                    .border_1()
                    .border_color(theme::border_card())
                    .text_xs()
                    .text_color(theme::text_secondary())
                    .child(domain.clone()),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::text_secondary())
                    .child("网络访问权限 (Host 白名单放行域名)"),
            )
            .child(domains_row)
    } else {
        div().flex().items_center().gap_1().child(
            div()
                .text_xs()
                .text_color(theme::text_tertiary())
                .child("该插件无外部网络访问权限（Host 沙盒完全离线隔离）"),
        )
    };

    div()
        .id("global-modal-overlay")
        .absolute()
        .inset_0()
        .occlude()
        .bg(dark::scrim(0.50))
        .flex()
        .items_center()
        .justify_center()
        .when(cfg!(target_os = "android"), |el| el.p_3())
        .when(!cfg!(target_os = "android"), |el| el.p_6())
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|app, _, _, cx| {
                app.close_modal(cx);
                app.status = "已取消导入插件".into();
            }),
        )
        .child(
            div()
                .id("global-modal-card")
                .occlude()
                .w(px(580.0))
                .max_w_full()
                .when(!cfg!(target_os = "android"), |el| el.max_h(px(660.0)).overflow_y_scroll())
                .when(cfg!(target_os = "android"), |el| el.h_full().max_h(px(680.0)).overflow_hidden())
                .bg(theme::bg_card())
                .border_1()
                .border_color(theme::border_card())
                .rounded_2xl()
                .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_lg())
                .when(cfg!(target_os = "android"), |el| el.p_3())
                .when(!cfg!(target_os = "android"), |el| el.p_6())
                .flex()
                .flex_col()
                .gap_4()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(theme::text_primary())
                                        .child("确认导入插件"),
                                )
                                .child(
                                    div()
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded_full()
                                        .bg(badge_bg)
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(badge_color)
                                        .child(badge_text),
                                ),
                        )
                        .child(
                            div()
                                .cursor_pointer()
                                .p_1()
                                .rounded_full()
                                .hover(|s| s.bg(theme::bg_hover()))
                                .child(theme::themed_icon(
                                    icon!(x),
                                    16.0,
                                    theme::text_tertiary().into(),
                                ))
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(|app, _, _, cx| {
                                        app.close_modal(cx);
                                        app.status = "已取消导入插件".into();
                                    }),
                                ),
                        ),
                )
                .child(
                    div().id("plugin-import-body")
                        .min_h(px(0.0))
                        .flex().flex_col().gap_4()
                        .when(cfg!(target_os = "android"), |el| el.flex_1().overflow_y_scroll())
                        .child(
                    div()
                        .p_3()
                        .rounded_xl()
                        .bg(banner_bg)
                        .border_1()
                        .border_color(banner_border)
                        .text_xs()
                        .text_color(badge_color)
                        .child(banner_text),
                )
                .child(
                    div()
                        .p_4()
                        .rounded_xl()
                        .bg(theme::bg_canvas())
                        .border_1()
                        .border_color(theme::border_card())
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme::text_primary())
                                        .child(candidate.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme::text_secondary())
                                        .child(format!("v{}", candidate.version)),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::text_secondary())
                                .child(format!("插件 ID: {}", candidate.plugin_id)),
                        )
                        .children((!candidate.description.trim().is_empty()).then(|| {
                            div()
                                .text_xs()
                                .text_color(theme::text_secondary())
                                .child(candidate.description.clone())
                        }))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::text_tertiary())
                                .child(format!(
                                    "组件文件: {} ({})",
                                    candidate.component_file,
                                    format_bytes(candidate.component_bytes)
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::text_tertiary())
                                .truncate()
                                .child(format!("来源目录: {}", candidate.package_dir.display())),
                        ),
                )
                .children((!candidate.providers.is_empty()).then_some(providers_section))
                .child(network_section),
                )
                .child(
                    div()
                        .pt_2()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_3()
                        .child(modal_secondary_button(
                            "plugin-import-cancel",
                            "取消",
                            false,
                            cx.listener(|app, _, _, cx| {
                                app.close_modal(cx);
                                app.status = "已取消导入插件".into();
                            }),
                        ))
                        .child(modal_primary_button(
                            "plugin-import-confirm",
                            confirm_button_text,
                            false,
                            cx.listener(move |app, _, _, cx| {
                                app.close_modal(cx);
                                plugin_settings::confirm_import(candidate_for_confirm.clone(), cx);
                            }),
                        )),
                ),
        )
        .into_any_element()
}

pub fn modal_primary_button<I, F>(
    id: I,
    label: &'static str,
    disabled: bool,
    on_press: F,
) -> AnyElement
where
    I: Into<gpui::ElementId>,
    F: Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let button = div()
        .id(id.into())
        .px_4()
        .py_2()
        .rounded_lg()
        .bg(theme::ACCENT_RED)
        .text_sm()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme::TEXT_WHITE)
        .child(label);
    if disabled {
        button.opacity(0.45).into_any_element()
    } else {
        button
            .cursor_pointer()
            .hover(|style| style.bg(theme::ACCENT_RED_HOVER))
            .active(|style| style.scale(0.98))
            .on_mouse_down(gpui::MouseButton::Left, on_press)
            .into_any_element()
    }
}

pub fn modal_secondary_button<I, F>(
    id: I,
    label: &'static str,
    disabled: bool,
    on_press: F,
) -> AnyElement
where
    I: Into<gpui::ElementId>,
    F: Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
{
    let button = div()
        .id(id.into())
        .px_4()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(theme::border_card())
        .bg(theme::bg_canvas())
        .text_sm()
        .text_color(theme::text_primary())
        .child(label);
    if disabled {
        button.opacity(0.45).into_any_element()
    } else {
        button
            .cursor_pointer()
            .hover(|style| style.bg(theme::bg_hover()))
            .active(|style| style.scale(0.98))
            .on_mouse_down(gpui::MouseButton::Left, on_press)
            .into_any_element()
    }
}

fn render_context_menu_modal(data: &ContextMenuData, cx: &mut Context<MusicApp>) -> AnyElement {
    let position = data.position;
    let data_clone = data.clone();

    div()
        .id("context-menu-backdrop")
        .absolute()
        .inset_0()
        .bg(dark::scrim(0.01))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|app, _, _, cx| {
                app.close_modal(cx);
            }),
        )
        .on_mouse_down(
            gpui::MouseButton::Right,
            cx.listener(|app, _, _, cx| {
                app.close_modal(cx);
            }),
        )
        .child(
            div()
                .id("context-menu-popup")
                .occlude()
                .absolute()
                .left(position.x)
                .top(position.y)
                .w(px(160.0))
                .bg(theme::bg_card())
                .border_1()
                .border_color(theme::border_card())
                .rounded_xl()
                .when(crate::ui::theme::BOX_SHADOWS_ENABLED, |element| element.shadow_lg())
                .p_1p5()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .children(data.items.iter().cloned().map(|item| {
                    let action = item.action.clone();
                    let target = data_clone.target.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::bg_hover()))
                        .transition(theme::press_transition())
                        .child(theme::themed_icon(
                            item.icon,
                            14.0,
                            theme::text_secondary().into(),
                        ))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme::text_primary())
                                .child(item.label),
                        )
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |app, _, _, cx| {
                                app.close_modal(cx);
                                app.execute_context_menu_action(&action, &target, cx);
                            }),
                        )
                })),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use SidebarMyModule::*;

    #[test]
    fn sidebar_modules_draft_reorders_within_and_across_groups() {
        let mut draft =
            SidebarModulesDraft::new(vec![OnlineLiked, Recent], vec![LocalMusic, CloudDrive]);

        draft.move_module(OnlineLiked, SidebarModuleGroup::Pinned, None);
        assert_eq!(draft.pinned, vec![Recent, OnlineLiked]);
        assert_eq!(draft.collapsed, vec![LocalMusic, CloudDrive]);

        draft.move_module(OnlineLiked, SidebarModuleGroup::Collapsed, Some(LocalMusic));
        assert_eq!(draft.pinned, vec![Recent]);
        assert_eq!(draft.collapsed, vec![OnlineLiked, LocalMusic, CloudDrive]);

        draft.move_module_across_divider(LocalMusic);
        assert_eq!(draft.pinned, vec![Recent, LocalMusic]);
        assert_eq!(draft.collapsed, vec![OnlineLiked, CloudDrive]);

        draft.move_module_across_divider(Recent);
        assert_eq!(draft.pinned, vec![LocalMusic]);
        assert_eq!(draft.collapsed, vec![Recent, OnlineLiked, CloudDrive]);
    }

    #[test]
    fn sidebar_modules_draft_ignores_drop_on_itself() {
        let mut draft = SidebarModulesDraft::new(vec![OnlineLiked, Recent], vec![LocalMusic]);
        draft.move_module(Recent, SidebarModuleGroup::Pinned, Some(Recent));

        assert_eq!(draft.pinned, vec![OnlineLiked, Recent]);
        assert_eq!(draft.collapsed, vec![LocalMusic]);
    }
}
