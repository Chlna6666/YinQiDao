use std::time::Instant;

use gpui::{
    App, Bounds, Canvas, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, Styled, WeakEntity, Window, canvas,
};

use super::mini_player_view::MiniPlayerView;
#[derive(Clone, Copy)]
struct Spring {
    value: f32,
    target: f32,
    velocity: f32,
}

impl Spring {
    const fn new(value: f32) -> Self {
        Self {
            value,
            target: value,
            velocity: 0.0,
        }
    }

    fn step(&mut self, dt: f32) -> bool {
        // Analytic damped spring: no overshoot explosion after a missed frame.
        let decay = 24.0 * 0.76;
        let frequency = 24.0 * f32::sqrt(1.0 - 0.76 * 0.76);
        let dx = self.value - self.target;
        let b = (self.velocity + decay * dx) / frequency;
        let (s, c) = (frequency * dt).sin_cos();
        let offset = dx * c + b * s;
        let e = (-decay * dt).exp();
        self.value = self.target + e * offset;
        self.velocity = e * (frequency * (b * c - dx * s) - decay * offset);
        let moving = (self.value - self.target).abs() > 0.0006 || self.velocity.abs() > 0.012;
        if !moving {
            self.value = self.target;
            self.velocity = 0.0;
        }
        moving
    }
}

pub(super) struct DockLens {
    x: Spring,
    y: Spring,
    pressure: Spring,
    last_tick: Option<Instant>,
}

impl Default for DockLens {
    fn default() -> Self {
        Self {
            x: Spring::new(0.5),
            y: Spring::new(0.5),
            pressure: Spring::new(0.0),
            last_tick: None,
        }
    }
}

impl DockLens {
    pub fn sample(&self) -> [f32; 3] {
        [
            self.x.value.clamp(0.0, 1.0),
            self.y.value.clamp(0.0, 1.0),
            self.pressure.value.clamp(0.0, 1.0),
        ]
    }

    fn advance(&mut self, now: Instant) -> bool {
        let dt = self
            .last_tick
            .replace(now)
            .map_or(1.0 / 60.0, |last| now.saturating_duration_since(last).as_secs_f32())
            .min(1.0);
        let moving = self.x.step(dt) | self.y.step(dt) | self.pressure.step(dt);
        if !moving {
            self.last_tick = None;
        }
        moving
    }

    fn aim(&mut self, position: Option<[f32; 2]>, pressing: bool) -> bool {
        let response = if position.is_none() {
            0.0
        } else if pressing {
            0.98
        } else {
            0.67
        };
        let mut changed = self.pressure.target != response;
        // On reentry the light starts under the cursor rather than flying in from across the dock.
        if let Some([x, y]) = position {
            if self.pressure.value <= 0.001 && self.pressure.target == 0.0 {
                self.x = Spring::new(x);
                self.y = Spring::new(y);
            }
            changed |= (self.x.target - x).abs() > 0.0005 || (self.y.target - y).abs() > 0.002;
            self.x.target = x;
            self.y.target = y;
        }
        self.pressure.target = response;
        changed
    }
}

fn local(bounds: Bounds<Pixels>, position: Point<Pixels>) -> Option<[f32; 2]> {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 0.0 || h <= 0.0 || !bounds.contains(&position) {
        return None;
    }
    Some([
        f32::from(position.x - bounds.origin.x) / w,
        f32::from(position.y - bounds.origin.y) / h,
    ])
}

fn schedule(owner: WeakEntity<MiniPlayerView>, window: &Window) {
    window.on_next_frame(move |window, cx| {
        let moving = owner
            .update(cx, |view, cx| {
                if !view.dock_lens_enabled() {
                    view.dock_lens = DockLens::default();
                    return false;
                }
                let moving = view.dock_lens.advance(Instant::now());
                cx.notify();
                moving
            })
            .unwrap_or(false);
        if moving {
            schedule(owner, window);
        }
    });
}

fn update(
    owner: &WeakEntity<MiniPlayerView>,
    position: Option<[f32; 2]>,
    pressing: bool,
    window: &Window,
    cx: &mut App,
) {
    let start = owner
        .update(cx, |view, cx| {
            if !view.dock_lens_enabled() || !view.dock_lens.aim(position, pressing) {
                return false;
            }
            let lens = &mut view.dock_lens;
            if super::theme::prefers_reduced_motion() {
                lens.x = Spring::new(lens.x.target);
                lens.y = Spring::new(lens.y.target);
                lens.pressure = Spring::new(lens.pressure.target);
                lens.last_tick = None;
                cx.notify();
                return false;
            }
            if lens.last_tick.is_some() {
                return false;
            }
            lens.last_tick = Some(Instant::now());
            true
        })
        .unwrap_or(false);
    if start {
        schedule(owner.clone(), window);
    }
}

/// Non-intercepting input observer: it tracks the full dock without becoming a hitbox.
pub(super) fn pointer_input(owner: WeakEntity<MiniPlayerView>) -> Canvas<()> {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let view = owner.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase.capture() {
                    update(
                        &view,
                        local(bounds, event.position),
                        event.pressed_button == Some(MouseButton::Left),
                        window,
                        cx,
                    );
                }
            });
            let view = owner.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase.capture() && event.button == MouseButton::Left {
                    update(&view, local(bounds, event.position), true, window, cx);
                }
            });
            let view = owner.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase.capture() && event.button == MouseButton::Left {
                    update(&view, local(bounds, event.position), false, window, cx);
                }
            });
            window.on_mouse_event(move |_: &MouseExitEvent, phase, window, cx| {
                if phase.capture() {
                    update(&owner, None, false, window, cx);
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lens_spring_tracks_press_and_settles_after_exit() {
        let mut lens = DockLens::default();
        assert!(lens.aim(Some([0.1, 0.2]), false));
        for _ in 0..100 {
            lens.pressure.step(0.01);
        }
        assert_eq!(lens.sample()[2], 0.67);
        assert!(lens.aim(Some([0.9, 0.3]), true));
        for _ in 0..100 {
            lens.pressure.step(0.01);
            lens.x.step(0.01);
        }
        assert_eq!(lens.sample()[2], 0.98);
        assert_eq!(lens.sample()[0], 0.9);
        assert!(lens.aim(None, false));
        for _ in 0..30 {
            lens.pressure.step(0.05);
        }
        assert_eq!(lens.sample()[2], 0.0);
        assert!(!lens.pressure.step(0.016));
    }
}