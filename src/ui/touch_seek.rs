//! Android-only capture for the two transport rails. General touch-to-pan
//! remains owned by GPUI; only a contact that starts on a visible rail is ours.
use std::{cell::RefCell, rc::Rc};

use gpui::{App, Bounds, Pixels};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Surface {
    Stage,
    Capsule,
}

#[derive(Clone, Copy)]
pub(crate) enum Event {
    Begin(f32),
    Move(f32),
    End(f32),
    Cancel,
}

pub(crate) type Callback = Rc<dyn Fn(Event, &mut App)>;
type Invoke = Rc<dyn Fn(Callback, Event)>;

#[derive(Clone, Copy)]
struct HitArea {
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
}

impl HitArea {
    fn contains(self, x: f32, y: f32) -> bool {
        (self.left..=self.right).contains(&x) && (self.top..=self.bottom).contains(&y)
    }

    fn ratio(self, x: f32) -> f32 {
        ((x - self.left) / (self.right - self.left)).clamp(0.0, 1.0)
    }
}

#[derive(Clone)]
struct Target {
    area: HitArea,
    callback: Callback,
}

struct Capture {
    id: i32,
    surface: Surface,
    target: Target,
}

#[derive(Default)]
struct Route {
    surface: Option<Surface>,
    stage: Option<Target>,
    capsule: Option<Target>,
    active: Option<Capture>,
    invoke: Option<Invoke>,
}

thread_local! { static ROUTE: RefCell<Route> = RefCell::new(Route::default()); }

pub(crate) fn install(invoke: impl Fn(Callback, Event) + 'static) {
    ROUTE.with_borrow_mut(|route| route.invoke = Some(Rc::new(invoke)));
}

pub(crate) fn surface(surface: Option<Surface>) {
    ROUTE.with_borrow_mut(|route| route.surface = surface);
}

pub(crate) fn register(surface: Surface, bounds: Bounds<Pixels>, scale: f32, callback: Callback) {
    let area = HitArea {
        left: f32::from(bounds.left()) * scale,
        right: f32::from(bounds.right()) * scale,
        top: f32::from(bounds.top()) * scale,
        bottom: f32::from(bounds.bottom()) * scale,
    };
    if [area.left, area.right, area.top, area.bottom]
        .iter()
        .all(|p| p.is_finite())
        && area.right > area.left
        && area.bottom > area.top
    {
        ROUTE.with_borrow_mut(|route| {
            *match surface {
                Surface::Stage => &mut route.stage,
                Surface::Capsule => &mut route.capsule,
            } = Some(Target { area, callback });
        });
    }
}

pub(crate) fn clear(surface: Surface) {
    ROUTE.with_borrow_mut(|route| match surface {
        Surface::Stage => route.stage = None,
        Surface::Capsule => route.capsule = None,
    });
}

fn deliver(message: Option<(Invoke, Callback, Event)>) {
    // The callback may invalidate the surface or synchronously touch the
    // route again. No RefCell borrow remains held while invoking it.
    if let Some((invoke, callback, event)) = message {
        invoke(callback, event);
    }
}

pub(crate) fn cancel() {
    deliver(ROUTE.with_borrow_mut(|route| {
        let active = route.active.take()?;
        Some((route.invoke.clone()?, active.target.callback, Event::Cancel))
    }));
}

pub(crate) fn input(id: i32, phase: i32, x: f32, y: f32) -> bool {
    let handled = ROUTE.with_borrow_mut(|route| {
        let invoke = route.invoke.clone()?;
        if let Some(active) = route.active.as_ref() {
            if phase == 0
                || phase == 3
                || route.surface != Some(active.surface)
                || match active.surface {
                    Surface::Stage => route.stage.is_none(),
                    Surface::Capsule => route.capsule.is_none(),
                }
            {
                let active = route.active.take()?;
                return Some((invoke, active.target.callback, Event::Cancel));
            }
            if id != active.id || !x.is_finite() {
                return None;
            }
            let ratio = active.target.area.ratio(x);
            if phase == 2 {
                let active = route.active.take()?;
                return Some((invoke, active.target.callback, Event::End(ratio)));
            }
            return (phase == 1)
                .then(|| (invoke, active.target.callback.clone(), Event::Move(ratio)));
        }
        if phase != 0 {
            return None;
        }
        let surface = route.surface?;
        let target = match surface {
            Surface::Stage => route.stage.as_ref(),
            Surface::Capsule => route.capsule.as_ref(),
        }?;
        if !target.area.contains(x, y) {
            return None;
        }
        let (target, callback) = (target.clone(), target.callback.clone());
        let ratio = target.area.ratio(x);
        route.active = Some(Capture {
            id,
            surface,
            target,
        });
        Some((invoke, callback, Event::Begin(ratio)))
    });
    let consumed = handled.is_some();
    deliver(handled);
    consumed
}
