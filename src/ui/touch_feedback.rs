//! Android press feedback is visual only: GPUI still decides whether to tap or pan.

#[cfg(any(target_os = "android", test))]
#[derive(Default)]
struct Press {
    contact: Option<(u64, f32, f32)>,
    pressed: Option<(&'static str, usize)>,
    blocked: bool,
    scale: f32,
}

#[cfg(any(target_os = "android", test))]
impl Press {
    fn input(&mut self, id: u64, phase: i32, x: f32, y: f32) -> bool {
        match (phase, self.contact) {
            (0, None) => {
                self.contact = Some((id, x, y));
                self.blocked = false;
                true
            }
            (0, Some(_)) => {
                self.blocked = true;
                self.pressed.take().is_some()
            }
            (1, Some((active, start_x, start_y))) if id == active => {
                if !self.blocked && (x - start_x).hypot(y - start_y) > self.scale.max(1.0) * 8.0 {
                    self.blocked = true;
                    self.pressed.take();
                    return true;
                }
                false
            }
            (2 | 3, Some((active, _, _))) if id == active => self.clear(),
            _ => false,
        }
    }

    fn claim(&mut self, key: (&'static str, usize)) -> bool {
        if self.contact.is_some() && !self.blocked && self.pressed.is_none() {
            self.pressed = Some(key);
            true
        } else {
            false
        }
    }

    fn clear(&mut self) -> bool {
        let was_active = self.contact.take().is_some() && !self.blocked;
        self.blocked = false;
        self.pressed.take().is_some() || was_active
    }
}

#[cfg(target_os = "android")]
mod android {
    use super::Press;
    use std::cell::RefCell;

    type Refresh = Box<dyn FnMut()>;
    thread_local! {
        pub(super) static PRESS: RefCell<Press> = RefCell::new(Press::default());
        static REFRESH: RefCell<Option<Refresh>> = const { RefCell::new(None) };
        pub(super) static SCOPE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    pub(crate) fn install(refresh: impl FnMut() + 'static) {
        REFRESH.with(|slot| *slot.borrow_mut() = Some(Box::new(refresh)));
    }

    fn refresh() {
        REFRESH.with(|slot| {
            if let Some(refresh) = slot.borrow_mut().as_mut() {
                refresh();
            }
        });
    }

    pub(crate) fn input(id: u64, phase: i32, x: f32, y: f32) {
        if PRESS.with(|press| press.borrow_mut().input(id, phase, x, y)) {
            refresh();
        }
    }

    pub(crate) fn surface(queue: Option<bool>) {
        SCOPE.set(queue);
    }

    pub(crate) fn cancel() {
        if PRESS.with(|press| press.borrow_mut().clear()) {
            refresh();
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) use android::{cancel, input, install, surface};

/// Draw a visual press from the raw contact without intercepting taps or scrolls.
pub(super) fn layer(
    _key: (&'static str, usize),
    _radius: f32,
    _color: gpui::Hsla,
) -> Option<gpui::AnyElement> {
    #[cfg(target_os = "android")]
    {
        use gpui::{IntoElement, Styled};
        return Some(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    if android::SCOPE.get() != Some(_key.0.starts_with("drawer-")) {
                        return;
                    }
                    let scale = window.scale_factor();
                    let clip = window.content_mask().bounds;
                    let visible_press = android::PRESS.with(|press| {
                        let mut press = press.borrow_mut();
                        press.scale = scale;
                        let Some((_, x, y)) = press.contact else {
                            return false;
                        };
                        let start = gpui::point(gpui::px(x / scale), gpui::px(y / scale));
                        if press.blocked || !bounds.contains(&start) || !clip.contains(&start) {
                            return false;
                        }
                        press.pressed == Some(_key) || press.claim(_key)
                    });
                    if visible_press {
                        window
                            .paint_quad(gpui::fill(bounds, _color).corner_radii(gpui::px(_radius)));
                    }
                },
            )
            .absolute()
            .inset_0()
            .w_full()
            .h_full()
            .into_any_element(),
        );
    }
    #[cfg(not(target_os = "android"))]
    None
}

#[cfg(test)]
mod tests {
    use super::Press;

    #[test]
    fn touch_press_clears_before_fling_and_does_not_retarget() {
        let mut press = Press::default();
        assert!(press.input(2, 0, 10.0, 10.0));
        assert!(press.claim(("queue", 4)));
        assert!(!press.input(2, 1, 10.0, 17.0));
        assert!(press.input(2, 1, 10.0, 19.0));
        assert_eq!(press.pressed, None);
        assert!(!press.claim(("queue", 5)));
        assert!(!press.input(2, 2, 10.0, 38.0));
        press.input(2, 0, 10.0, 38.0);
        assert!(press.claim(("queue", 5)));
        assert!(press.input(2, 2, 10.0, 38.0));
        assert_eq!(press.pressed, None);
    }

    #[test]
    fn drag_before_first_frame_does_not_get_a_late_highlight() {
        let mut press = Press {
            scale: 2.0,
            ..Press::default()
        };
        assert!(press.input(1, 0, 21.0, 55.0));
        assert!(!press.input(1, 1, 21.0, 70.0));
        assert!(press.input(1, 1, 21.0, 72.0));
        assert!(!press.claim(("queue", 3)));
        assert!(!press.input(1, 2, 21.0, 72.0));
    }

    #[test]
    fn cancel_and_second_contact_never_leave_a_pressed_row() {
        let mut press = Press::default();
        press.input(1, 0, 0.0, 0.0);
        assert!(press.claim(("home", 0)));
        assert!(press.input(1, 3, 0.0, 0.0));
        press.input(1, 0, 0.0, 0.0);
        assert!(press.claim(("home", 0)));
        assert!(press.input(2, 0, 0.0, 0.0));
        assert!(!press.claim(("home", 1)));
        assert_eq!(press.pressed, None);
    }
}
