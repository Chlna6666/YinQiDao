pub use crate::model::AppPage as AppRoute;
use gpui::App;

/// 获取当前 gpui-router pathname。插件路由保持原始 pathname，不强行映射到固定 AppPage。
pub fn current_pathname(cx: &App) -> String {
    gpui_router::use_location(cx).pathname.to_string()
}

/// 获取当前内建 gpui-router 路由。未知/插件 pathname 仍按 AppPage 的兜底规则映射。
pub fn current_route(cx: &App) -> AppRoute {
    AppRoute::from_pathname(&current_pathname(cx))
}

/// 使用 gpui-router 进行内建页面跳转。
pub fn navigate_to(cx: &mut App, route: AppRoute) {
    navigate_path(cx, route.pathname());
}

/// 使用 gpui-router 跳转到 Host 已验证的动态 pathname。
pub fn navigate_path(cx: &mut App, pathname: &str) {
    let mut navigate = gpui_router::use_navigate(cx);
    navigate(pathname.to_owned().into());
}

/// Destructive back traversal: restoring a snapshot must never push a new entry.
pub(super) struct BackStack<T>(std::collections::VecDeque<T>);

impl<T> Default for BackStack<T> {
    fn default() -> Self {
        Self(std::collections::VecDeque::new())
    }
}

impl<T> BackStack<T> {
    pub(super) fn push(&mut self, value: T) {
        if self.0.len() >= 64 {
            self.0.pop_front();
        }
        self.0.push_back(value);
    }

    pub(super) fn pop(&mut self) -> Option<T> {
        self.0.pop_back()
    }

    pub(super) fn has_previous(&self) -> bool {
        !self.0.is_empty()
    }

    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.0.iter_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_in_reverse_visit_order_without_skipping_revisits() {
        let mut stack = BackStack::default();
        assert!(!stack.has_previous());
        for route in ["发现", "歌单 A", "设置", "歌单 A", "本地搜索"] {
            stack.push(route);
        }
        for route in ["本地搜索", "歌单 A", "设置", "歌单 A", "发现"] {
            assert_eq!(stack.pop(), Some(route));
        }
        assert_eq!(stack.pop(), None);
        assert!(!stack.has_previous());
    }
}
