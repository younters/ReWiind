//! Keyboard and gamepad focus for the home menu and its settings.
//!
//! Each frame's view registers its focusable controls with their rectangles. The arrow keys and
//! the D-pad move to the nearest control in that direction. Left and right step a setting's
//! value instead when the focused control has one. Enter or A presses; Escape or B goes back
//! (the menu's own back). A ring marks the focused control once a key or pad has moved it.

use crate::cue::{self, Cue};
use crate::host::Navigate;
use crate::menu::pressable;
use crate::tokens;
use rune::{El, Tx};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub(crate) type Press<S> = Rc<dyn Fn(&mut S, &mut Tx)>;
pub(crate) type Step<S> = Rc<dyn Fn(&mut S, bool)>;

struct Target<S> {
    key: String,
    rect: [f32; 4],
    /// The control's corner radius in points, where its shape doesn't tell ([`Focus::round`]).
    radius: Option<f32>,
    press: Press<S>,
    step: Option<Step<S>>,
}

/// A window state whose views register focus targets: the home menu and the game window
/// (whose HOME screen shows the same controller pages).
pub(crate) trait Focused: Sized + 'static {
    fn focus(&self) -> &Focus<Self>;
}

pub(crate) struct Focus<S> {
    /// This frame's focusable controls, in drawing order; the first is the default.
    targets: RefCell<Vec<Target<S>>>,
    key: RefCell<Option<String>>,
    /// A key or pad has moved the focus: the ring shows.
    shown: Cell<bool>,
    /// A scrolling list: its targets' key prefix, and the top and bottom of what shows.
    list: Cell<Option<(&'static str, [f32; 2])>>,
    /// The window's size in points, as the last view had it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) size: Cell<(f32, f32)>,
    #[cfg(not(target_arch = "wasm32"))]
    aim: Cell<Aim>,
}

/// A phone's pointer beside the D-pad: whichever was used last leads.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Default)]
struct Aim {
    /// It has reported at all; `at` is where it points.
    seen: bool,
    at: Option<[f32; 2]>,
    /// Where it pointed when something else took the lead, creeping after it, so that only a
    /// movement counts and not a hand's unrest or a slow drift. `None` while it leads.
    rest: Option<[f32; 2]>,
    since: Option<std::time::Instant>,
}

/// How far in window fractions a phone turns to take the lead back.
#[cfg(not(target_arch = "wasm32"))]
const TAKE: f32 = 0.1;
/// How long the resting place takes to follow a drift.
#[cfg(not(target_arch = "wasm32"))]
const CREEP: f32 = 1.;

impl<S> Default for Focus<S> {
    fn default() -> Self {
        Focus {
            targets: RefCell::default(),
            key: RefCell::default(),
            shown: Cell::default(),
            list: Cell::default(),
            #[cfg(not(target_arch = "wasm32"))]
            size: Cell::default(),
            #[cfg(not(target_arch = "wasm32"))]
            aim: Cell::default(),
        }
    }
}

impl<S> Focus<S> {
    /// Starts a frame's registration.
    pub(crate) fn begin(&self) {
        self.targets.borrow_mut().clear();
        self.list.set(None);
    }

    /// The targets whose keys start with `prefix` scroll between `top` and `bottom`: keys and
    /// pads bring them into view, and the ring hides while its control is scrolled away.
    pub(crate) fn limit(&self, prefix: &'static str, [top, bottom]: [f32; 2]) {
        self.list.set(Some((prefix, [top, bottom])));
    }

    /// `key` is in the scrolling list.
    fn listed(&self, key: &str) -> bool {
        self.list
            .get()
            .is_some_and(|(prefix, _)| key.starts_with(prefix))
    }

    /// Moves the focus to the neighbouring page's tile, if a key or pad put it on a tile.
    pub(crate) fn turn(&self, to: impl FnOnce(usize) -> usize) {
        let mut key = self.key.borrow_mut();
        if let Some(slot) = key.as_deref().and_then(slot) {
            *key = Some(format!("slot{}", to(slot)));
        }
    }

    /// The focused control's key, while the ring shows.
    pub(crate) fn focused(&self) -> Option<String> {
        self.shown
            .get()
            .then(|| self.key.borrow().clone())
            .flatten()
    }

    /// The ring around the focused control, after the frame's controls are registered. A
    /// focus that left with its page moves to the page's first control.
    pub(crate) fn ring(&self, u: f32) -> Option<El> {
        if !self.shown.get() {
            return None;
        }
        let targets = self.targets.borrow();
        let mut key = self.key.borrow_mut();
        let target = match targets
            .iter()
            .find(|t| key.as_deref() == Some(t.key.as_str()))
        {
            Some(target) => target,
            None => {
                let first = targets.first()?;
                *key = Some(first.key.clone());
                first
            }
        };
        let [_, y, w, h] = target.rect;
        if let Some((prefix, [top, bottom])) = self.list.get()
            && target.key.starts_with(prefix)
            && !(top..=bottom).contains(&(y + h / 2.))
        {
            return None;
        }
        let radius = if let Some(radius) = target.radius {
            radius
        } else if target.key.starts_with("slot") {
            tokens::TILE_RADIUS * w / tokens::TILE_W
        } else if h > 100. * u && w > h * 1.2 {
            // A port's card.
            tokens::CARD_RADIUS * u
        } else {
            w.min(h) / 2.
        };
        let k = lift(&target.key, target.rect);
        let [x, y, w, h] = target.rect;
        let grown = [x - w * (k - 1.) / 2., y - h * (k - 1.) / 2., w * k, h * k];
        Some(tokens::ring(grown, radius * k, u))
    }

    /// Where the control `key` was drawn last.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn rect(&self, key: &str) -> Option<[f32; 4]> {
        let targets = self.targets.borrow();
        Some(targets.iter().find(|t| t.key == key)?.rect)
    }

    fn add(&self, target: Target<S>) {
        self.targets.borrow_mut().push(target);
    }

    /// The ring follows the control registered last at this corner radius.
    pub(crate) fn round(&self, radius: f32) {
        if let Some(target) = self.targets.borrow_mut().last_mut() {
            target.radius = Some(radius);
        }
    }

    /// Puts the focus on `key`, or takes it off everything; whether the ring shows stays.
    pub(crate) fn put(&self, key: Option<&str>) {
        *self.key.borrow_mut() = key.map(str::to_owned);
    }

    /// Puts the focus on `key` with its ring, as if a pad had moved there.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn show(&self, key: &str) {
        self.put(Some(key));
        self.shown.set(true);
    }

    /// A phone points at `at`, in window fractions, or beside the window. True if it leads:
    /// the ring is then on the control it points at, or nowhere.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn point(&self, at: Option<[f32; 2]>, now: std::time::Instant) -> bool {
        let mut aim = self.aim.get();
        let dt = aim
            .since
            .replace(now)
            .map_or(0., |since| (now - since).as_secs_f32());
        let first = !std::mem::replace(&mut aim.seen, true);
        let back = !first && aim.at.is_none() && at.is_some();
        aim.at = at;
        if first {
            aim.rest = Some(at.unwrap_or([0.5; 2]));
        } else if back {
            // A finger came down, or it came back into the window.
            aim.rest = None;
        } else if let (Some(rest), Some(at)) = (&mut aim.rest, at) {
            if (at[0] - rest[0]).hypot(at[1] - rest[1]) > TAKE {
                aim.rest = None;
            } else {
                let step = (dt / CREEP).min(1.);
                rest[0] += (at[0] - rest[0]) * step;
                rest[1] += (at[1] - rest[1]) * step;
            }
        }
        self.aim.set(aim);
        self.follow_point()
    }

    /// Something else is used: a phone's pointer waits until it moves again.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn rest_point(&self) {
        let mut aim = self.aim.get();
        if aim.seen && aim.rest.is_none() {
            aim.rest = Some(aim.at.unwrap_or([0.5; 2]));
            self.aim.set(aim);
            crate::pointer::phone(None);
        }
    }

    /// The menu closed: the next pointer starts anew.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn forget_point(&self) {
        self.rest_point();
        self.aim.set(Aim::default());
    }

    /// Where the leading phone points, in window points.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn pointed(&self) -> Option<[f32; 2]> {
        let aim = self.aim.get();
        let (w, h) = self.size.get();
        aim.at
            .filter(|_| aim.seen && aim.rest.is_none())
            .map(|[x, y]| [x * w, y * h])
    }

    /// Puts the ring where the leading phone points now; the page may have changed under it.
    #[cfg(not(target_arch = "wasm32"))]
    fn follow_point(&self) -> bool {
        let aim = self.aim.get();
        if !aim.seen || aim.rest.is_some() {
            return false;
        }
        let key = self.pointed().and_then(|[x, y]| {
            self.targets
                .borrow()
                .iter()
                .rev()
                .find(|t| {
                    let [left, top, w, h] = t.rect;
                    let shows = self.list.get().is_none_or(|(prefix, [top, bottom])| {
                        !t.key.starts_with(prefix) || (top..=bottom).contains(&y)
                    });
                    shows && (left..left + w).contains(&x) && (top..top + h).contains(&y)
                })
                .map(|t| t.key.clone())
        });
        crate::pointer::phone(key.as_deref());
        match key {
            Some(key) => self.show(&key),
            None => self.hide(),
        }
        true
    }

    /// A phone leads but points at nothing, so A chooses nothing.
    pub(crate) fn points_at_nothing(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.follow_point() && !self.shown.get();
        #[cfg(target_arch = "wasm32")]
        false
    }

    /// Hides the ring until a key or pad moves the focus again.
    pub(crate) fn hide(&self) {
        self.shown.set(false);
    }
}

/// How much the focused control stands up from its page: a little, less for a long one. The
/// channel tiles grow by themselves.
fn lift(key: &str, [_, _, w, _]: [f32; 4]) -> f32 {
    if slot(key).is_some() || tokens::motion::reduced() {
        1.
    } else {
        1. + (9. / w.max(1.)).min(0.045)
    }
}

/// The menu slot a tile's key names.
pub(crate) fn slot(key: &str) -> Option<usize> {
    key.strip_prefix("slot")?.parse().ok()
}

/// [`crate::menu::control_tx`] that keys, arrows and pads can also reach. `rect` is where the view put
/// it, in window points.
pub(crate) fn target<S: Focused>(
    s: &S,
    e: El,
    key: impl Into<String>,
    rect: [f32; 4],
    name: &str,
    f: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    register(s, e, key.into(), rect, name, Rc::new(f), None)
}

/// [`target`] for a setting whose value left and right step through.
pub(crate) fn stepper<S: Focused>(
    s: &S,
    e: El,
    key: impl Into<String>,
    rect: [f32; 4],
    name: &str,
    step: impl Fn(&mut S, bool) + 'static,
) -> El {
    let step: Step<S> = Rc::new(step);
    let forward = step.clone();
    let press: Press<S> =
        Rc::new(move |s: &mut S, _: &mut Tx| cue::stepped(true, || forward(s, true)));
    register(s, e, key.into(), rect, name, press, Some(step))
}

fn register<S: Focused>(
    s: &S,
    e: El,
    key: String,
    rect: [f32; 4],
    name: &str,
    press: Press<S>,
    step: Option<Step<S>>,
) -> El {
    s.focus().add(Target {
        key: key.clone(),
        rect,
        radius: None,
        press: press.clone(),
        step,
    });
    let k = if s.focus().focused().as_deref() == Some(key.as_str()) {
        lift(&key, rect)
    } else {
        1.
    };
    let e = if slot(&key).is_none() {
        e.scale(k).scale_motion(tokens::motion::POP)
    } else {
        e
    };
    let pressed = key.clone();
    pressable(
        tokens::interactive(e).key(key.clone()),
        &key,
        name,
        move |s: &mut S, tx: &mut Tx| {
            // A click moves the focus too, so keys carry on from there.
            *s.focus().key.borrow_mut() = Some(pressed.clone());
            press(s, tx)
        },
    )
}

/// Moves, steps or presses for one navigation input (not Back, which the menu handles).
/// Returns false when nothing lies that way, for the caller's own use of the key.
pub(crate) fn navigate<S: Focused>(s: &mut S, step: Navigate, tx: &mut Tx) -> bool {
    if matches!(
        step,
        Navigate::Back | Navigate::PageLeft | Navigate::PageRight
    ) {
        return false;
    }
    if step == Navigate::Select {
        if s.focus().points_at_nothing() {
            return true;
        }
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        s.focus().rest_point();
    }
    let hidden = !s.focus().shown.replace(true);
    let current = {
        let key = s.focus().key.borrow();
        s.focus()
            .targets
            .borrow()
            .iter()
            .position(|t| key.as_deref() == Some(t.key.as_str()))
    };
    let (i, placed) = match current {
        Some(i) => (i, false),
        None => {
            // Nothing focused on this page yet: its first control takes the focus.
            let first = s.focus().targets.borrow().first().map(|t| t.key.clone());
            if first.is_none() {
                return false;
            }
            *s.focus().key.borrow_mut() = first;
            (0, true)
        }
    };
    let (press, stepper) = {
        let targets = s.focus().targets.borrow();
        (targets[i].press.clone(), targets[i].step.clone())
    };
    match (step, stepper) {
        // Enter and A press whatever has the focus, shown or not.
        (Navigate::Select, _) => cue::pressed(|| press(s, tx)),
        // A move that only placed or revealed the focus goes no further.
        _ if hidden || placed => {}
        (Navigate::Left | Navigate::Right, Some(stepper)) => {
            cue::stepped(step == Navigate::Right, || {
                stepper(s, step == Navigate::Right);
            });
        }
        (direction, _) => {
            let next = nearest(&s.focus().targets.borrow(), i, direction);
            match next {
                Some(key) => {
                    if s.focus().listed(&key) {
                        tx.scroll_center(key.clone());
                    }
                    *s.focus().key.borrow_mut() = Some(key);
                    cue::play(Cue::Hover);
                }
                None => return false,
            }
        }
    }
    true
}

/// The control nearest to target `i` in `direction`: distance along it, with sideways
/// distance counting double so movement stays in its row or column. Left and
/// right stay in the row while it goes on, and take one mostly above or below only when
/// nothing else lies that way.
fn nearest<S>(targets: &[Target<S>], i: usize, direction: Navigate) -> Option<String> {
    let center = |t: &Target<S>| [t.rect[0] + t.rect[2] / 2., t.rect[1] + t.rect[3] / 2.];
    let from = center(&targets[i]);
    targets
        .iter()
        .enumerate()
        .filter(|&(j, _)| j != i)
        .filter_map(|(_, t)| {
            let to = center(t);
            let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
            let (along, across) = match direction {
                Navigate::Left => (-dx, dy),
                Navigate::Right => (dx, dy),
                Navigate::Up => (-dy, dx),
                Navigate::Down => (dy, dx),
                _ => return None,
            };
            let across = across.abs();
            let beside = matches!(direction, Navigate::Left | Navigate::Right);
            let off = match beside {
                true if across < (targets[i].rect[3] + t.rect[3]) / 2. => 0,
                true if across > 2. * along => 2,
                _ => 1,
            };
            (along > 1.).then_some((off, along + 2. * across, t))
        })
        .min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))
        .map(|(_, _, t)| t.key.clone())
}
