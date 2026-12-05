//! Stacked notification component based on Motion Prompt #1-236.
//!
//! Reference: "叠放提示展开 / Toast stack fan-out", Motion Prompt #1-236,
//! MIT License (c) 2026 Lorenzo Cabra — https://motion.sadjjk.cn/?lang=zh-Hans#1-236
//!
//! Cards are 300x56, radius 20. Collapsed, the rear entries peek 14px above the
//! front card and scale down 5% per depth from their top edge. Hovering the
//! frame expands them into a 10px-gap list with the reference spring
//! (stiffness 380, damping 34); rear content fades over 0.22s. Icons come from
//! `lucide-gpui`; the component never paints its own glyphs.
//!
//! Up to three entries are kept. Each entry supports a kind, title, message,
//! optional action and close button; auto-dismiss pauses while the stack is
//! hovered, and only visible/expanded cards capture close/action clicks.

use std::{
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Context, Easing, IntoElement, Render, Rgba, SharedString, Timer, Transition,
    TransitionProperty, Window, div, prelude::*, px,
};
use lucide_gpui::icon;

use crate::ui::theme::{self, ACCENT_RED, INFO_BLUE, SUCCESS_GREEN, text_primary, text_secondary};

const TOAST_W: f32 = 300.0;
const TOAST_H: f32 = 56.0;
const TOAST_RADIUS: f32 = 20.0;
const TOAST_GAP: f32 = 10.0;
const TOAST_PEEK: f32 = 14.0;
const MAX_VISIBLE: usize = 3;
const HOLD: Duration = Duration::from_millis(4_000);
const SPRING_STIFFNESS: f32 = 380.0;
const SPRING_DAMPING: f32 = 34.0;
const REVEAL_SECS: f32 = 0.22;
const CLOSE_HOVER_SECS: u64 = 160;
const ANIMATION_FRAME: Duration = Duration::from_micros(16_667);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ToastKind {
    Error,
    Info,
    Success,
}

pub(crate) type ToastHandler = dyn Fn(&mut Window, &mut App);

#[derive(Clone)]
pub(crate) struct ToastAction {
    pub label: SharedString,
    pub handler: Rc<ToastHandler>,
}

#[derive(Clone)]
struct ToastEntry {
    id: u64,
    kind: ToastKind,
    title: SharedString,
    message: SharedString,
    action: Option<ToastAction>,
    expires_at: Instant,
}

#[derive(Default)]
pub(crate) struct ToastStack {
    /// Front entry first; older entries fall behind it.
    entries: VecDeque<ToastEntry>,
    next_id: u64,
    hovered: bool,
    close_hovered: Option<u64>,
    /// One (time, entering) sample per hover transition. Summing the spring
    /// step responses preserves position and velocity when hover reverses
    /// mid-flight, matching the reference `TS_open` implementation.
    hover_events: Vec<(Instant, bool)>,
    expiry_generation: u64,
}

impl ToastStack {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(
        &mut self,
        kind: ToastKind,
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
        action: Option<ToastAction>,
        cx: &mut Context<Self>,
    ) {
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        self.entries.push_front(ToastEntry {
            id,
            kind,
            title: title.into(),
            message: message.into(),
            action,
            expires_at: Instant::now() + HOLD,
        });
        while self.entries.len() > MAX_VISIBLE {
            self.entries.pop_back();
        }
        self.schedule_expiry(cx);
        cx.notify();
    }

    fn remove(&mut self, id: u64, cx: &mut Context<Self>) {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.id != id);
        if self.close_hovered == Some(id) {
            self.close_hovered = None;
        }
        if self.entries.len() != before {
            cx.notify();
        }
    }

    fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.hovered == hovered {
            return;
        }
        self.hovered = hovered;
        self.hover_events.push((Instant::now(), hovered));
        if !hovered {
            self.expire_due(cx);
            self.schedule_expiry(cx);
        }
        cx.notify();
    }

    fn next_expiry_delay(&self) -> Option<Duration> {
        if self.hovered {
            return None;
        }
        let now = Instant::now();
        self.entries
            .iter()
            .map(|entry| entry.expires_at.saturating_duration_since(now))
            .min()
    }

    fn expire_due(&mut self, cx: &mut Context<Self>) -> bool {
        let now = Instant::now();
        let before = self.entries.len();
        self.entries.retain(|entry| entry.expires_at > now);
        if self.entries.len() != before {
            cx.notify();
        }
        !self.entries.is_empty()
    }

    /// One dismiss loop per push/hover state. Older loops stop at the next wake
    /// because the generation no longer matches, so there is no timer leak.
    fn schedule_expiry(&mut self, cx: &mut Context<Self>) {
        self.expiry_generation = self.expiry_generation.wrapping_add(1);
        let generation = self.expiry_generation;
        cx.spawn(async move |this, cx| {
            loop {
                let wait = this
                    .update(cx, |stack, _| {
                        if stack.expiry_generation != generation {
                            return None;
                        }
                        stack.next_expiry_delay()
                    })
                    .ok()
                    .flatten();
                let Some(wait) = wait else {
                    return;
                };
                Timer::after(wait).await;
                let keep_going = this
                    .update(cx, |stack, cx| {
                        if stack.expiry_generation != generation {
                            return false;
                        }
                        stack.expire_due(cx)
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
            }
        })
        .detach();
    }

    fn open_at(&self, now: Instant) -> f32 {
        self.hover_events
            .iter()
            .map(|(at, entering)| {
                let elapsed = now.saturating_duration_since(*at).as_secs_f32();
                if *entering {
                    spring(elapsed)
                } else {
                    -spring(elapsed)
                }
            })
            .sum()
    }

    fn reveal_at(&self, now: Instant) -> f32 {
        self.hover_events
            .iter()
            .map(|(at, entering)| {
                let elapsed = now.saturating_duration_since(*at).as_secs_f32();
                if *entering {
                    reveal_ramp(elapsed)
                } else {
                    -reveal_ramp(elapsed)
                }
            })
            .sum::<f32>()
            .clamp(0.0, 1.0)
    }

    fn animating(&self, now: Instant) -> bool {
        self.hover_events
            .last()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) < Duration::from_millis(900))
    }

    fn card(
        &self,
        entry: &ToastEntry,
        depth: usize,
        total: usize,
        open: f32,
        reveal: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (y, scale) = card_geometry(depth, total, open);
        let front = depth == 0;
        let tuck = if front { 0.0 } else { 1.0 - reveal };
        let content_alpha = if front { 1.0 } else { reveal };
        let interactive = front || reveal > 0.5;
        let text_right = if entry.action.is_some() && interactive {
            108.0
        } else {
            44.0
        };
        let accent = kind_color(entry.kind);
        let card_bg = theme::toast_card().blend(theme::toast_wash().alpha(tuck.clamp(0.0, 1.0)));
        let close_hovered = self.close_hovered == Some(entry.id);

        div()
            .id(SharedString::from(format!("toast-card-{}", entry.id)))
            .absolute()
            .left(px(0.0))
            .top(px(y))
            .w(px(TOAST_W))
            .h(px(TOAST_H))
            .transform_origin(gpui::TransformOrigin::new(0.5, 0.0))
            .scale(scale)
            .rounded(px(TOAST_RADIUS))
            .bg(card_bg)
            .shadow_lg()
            .overflow_hidden()
            // Keep clicks on the card body from reaching the page, without
            // occluding the parent frame's hover hitbox (which owns fan-out).
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .w(px(5.0))
                    .bg(accent)
                    .opacity(content_alpha),
            )
            .child(
                div()
                    .absolute()
                    .left(px(16.0))
                    .top(px(13.0))
                    .size(px(30.0))
                    .rounded(px(9.0))
                    .bg(accent)
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(content_alpha)
                    .child(theme::themed_icon(
                        kind_icon(entry.kind),
                        16.0,
                        theme::TEXT_WHITE.into(),
                    )),
            )
            .child(
                div()
                    .absolute()
                    .left(px(58.0))
                    .right(px(text_right))
                    .top(px(9.0))
                    .bottom(px(8.0))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(1.0))
                    .opacity(content_alpha)
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(text_primary())
                            .truncate()
                            .child(entry.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(text_secondary())
                            .truncate()
                            .child(entry.message.clone()),
                    ),
            )
            .children(
                entry
                    .action
                    .as_ref()
                    .filter(|_| interactive)
                    .map(|action| self.action_button(entry.id, action, content_alpha, cx)),
            )
            .children(
                interactive.then(|| self.close_button(entry.id, content_alpha, close_hovered, cx)),
            )
            .into_any_element()
    }

    fn action_button(
        &self,
        id: u64,
        action: &ToastAction,
        alpha: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = action.label.clone();
        let handler = action.handler.clone();
        div()
            .id(SharedString::from(format!("toast-action-{id}")))
            .absolute()
            .right(px(48.0))
            .top(px(14.0))
            .w(px(56.0))
            .h(px(28.0))
            .rounded(px(14.0))
            .bg(ACCENT_RED.alpha(0.14))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .opacity(alpha)
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(ACCENT_RED)
                    .truncate()
                    .child(label),
            )
            .on_mouse_down(gpui::MouseButton::Left, {
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    handler(window, cx);
                    this.remove(id, cx);
                })
            })
            .into_any_element()
    }

    fn close_button(
        &self,
        id: u64,
        alpha: f32,
        hovered: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(SharedString::from(format!("toast-close-{id}")))
            .absolute()
            .right(px(12.0))
            .top(px(14.0))
            .size(px(28.0))
            .rounded_full()
            .cursor_pointer()
            .opacity(alpha)
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.close_hovered = hovered.then_some(id);
                cx.notify();
            }))
            .on_mouse_down(gpui::MouseButton::Left, {
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.remove(id, cx);
                })
            })
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded_full()
                    .bg(theme::toast_wash())
                    .opacity(if hovered { 1.0 } else { 0.0 })
                    .transition(
                        Transition::new(Duration::from_millis(CLOSE_HOVER_SECS))
                            .ease(Easing::InOutCubic)
                            .properties([TransitionProperty::Opacity]),
                    ),
            )
            .child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(theme::themed_icon(
                        icon!(x),
                        14.0,
                        if hovered {
                            text_primary().into()
                        } else {
                            text_secondary().into()
                        },
                    )),
            )
            .into_any_element()
    }
}

impl Render for ToastStack {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.entries.len();
        if total == 0 {
            return div().into_any_element();
        }

        let now = Instant::now();
        let open = self.open_at(now);
        let reveal = self.reveal_at(now);
        if self.animating(now) {
            window.request_invalidation_for(cx.entity_id(), Instant::now() + ANIMATION_FRAME, cx);
        }

        let list_h = total as f32 * TOAST_H + (total.saturating_sub(1)) as f32 * TOAST_GAP;
        let mut frame = div()
            .id("toast-stack-frame")
            .relative()
            .w(px(TOAST_W))
            .h(px(list_h))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.set_hovered(*hovered, cx);
            }));

        // Paint back-to-front; the newest toast is the frontmost child.
        for (depth, entry) in self.entries.iter().enumerate().rev() {
            frame = frame.child(self.card(entry, depth, total, open, reveal, cx));
        }

        frame.into_any_element()
    }
}

fn card_geometry(depth: usize, total: usize, open: f32) -> (f32, f32) {
    let list_h = total as f32 * TOAST_H + (total.saturating_sub(1)) as f32 * TOAST_GAP;
    let stack_h = TOAST_H + (total.saturating_sub(1)) as f32 * TOAST_PEEK;
    let last = (total.saturating_sub(1)) as f32;
    let k = depth as f32;
    let stack_y = (list_h - stack_h) / 2.0 + (last - k) * TOAST_PEEK;
    let open_y = (last - k) * (TOAST_H + TOAST_GAP);
    let stacked_scale = 1.0 - k * 0.05;
    (
        stack_y + (open_y - stack_y) * open,
        stacked_scale + (1.0 - stacked_scale) * open,
    )
}

fn spring(t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    let omega0 = SPRING_STIFFNESS.sqrt();
    let zeta = SPRING_DAMPING / (2.0 * omega0);
    let omega_d = omega0 * (1.0 - zeta * zeta).sqrt();
    let decay = (-zeta * omega0 * t).exp();
    1.0 - decay * ((omega_d * t).cos() + (zeta * omega0 / omega_d) * (omega_d * t).sin())
}

fn reveal_ramp(t: f32) -> f32 {
    cubic_bezier_ease((t / REVEAL_SECS).clamp(0.0, 1.0))
}

/// Reference content fade: cubic-bezier(0.25, 0.1, 0.25, 1).
fn cubic_bezier_ease(x: f32) -> f32 {
    const X1: f32 = 0.25;
    const Y1: f32 = 0.1;
    const X2: f32 = 0.25;
    const Y2: f32 = 1.0;
    let x = x.clamp(0.0, 1.0);
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let mut low = 0.0;
    let mut high = 1.0;
    for _ in 0..8 {
        let mid = (low + high) / 2.0;
        if bezier_coordinate(mid, X1, X2) < x {
            low = mid;
        } else {
            high = mid;
        }
    }
    bezier_coordinate((low + high) / 2.0, Y1, Y2)
}

fn bezier_coordinate(t: f32, p1: f32, p2: f32) -> f32 {
    let inv = 1.0 - t;
    3.0 * inv * inv * t * p1 + 3.0 * inv * t * t * p2 + t * t * t
}

fn kind_color(kind: ToastKind) -> Rgba {
    match kind {
        ToastKind::Error => ACCENT_RED,
        ToastKind::Info => INFO_BLUE,
        ToastKind::Success => SUCCESS_GREEN,
    }
}

fn kind_icon(kind: ToastKind) -> &'static str {
    match kind {
        ToastKind::Error => icon!(x),
        ToastKind::Info => icon!(info),
        ToastKind::Success => icon!(check),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_and_expand_geometry_match_reference() {
        // Reference TS_place for three toasts: 14px peek, 5% scale per depth,
        // then a 10px-gap list with the front card lowest.
        assert_eq!(card_geometry(0, 3, 0.0), (80.0, 1.0));
        assert_eq!(card_geometry(1, 3, 0.0), (66.0, 0.95));
        assert_eq!(card_geometry(2, 3, 0.0), (52.0, 0.90));
        assert_eq!(card_geometry(0, 3, 1.0), (132.0, 1.0));
        assert_eq!(card_geometry(1, 3, 1.0), (66.0, 1.0));
        assert_eq!(card_geometry(2, 3, 1.0), (0.0, 1.0));
    }

    #[test]
    fn spring_and_reveal_reach_their_targets() {
        assert_eq!(spring(0.0), 0.0);
        assert!((spring(1.5) - 1.0).abs() < 0.001);
        assert_eq!(reveal_ramp(0.0), 0.0);
        assert!((reveal_ramp(REVEAL_SECS) - 1.0).abs() < 0.001);
    }
}

#[cfg(test)]
mod motion_tests {
    use super::*;

    #[test]
    fn hover_spring_is_continuous_and_settles() {
        let now = Instant::now();
        let stack = ToastStack {
            hover_events: vec![(now, true)],
            ..ToastStack::default()
        };
        let mid = stack.open_at(now + Duration::from_millis(120));
        assert!(mid > 0.0 && mid < 1.2, "mid spring sample: {mid}");
        assert!((stack.open_at(now + Duration::from_secs(2)) - 1.0).abs() < 0.001);
        assert!((stack.reveal_at(now + Duration::from_secs(1)) - 1.0).abs() < 0.001);
    }
}
