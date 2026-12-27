//! Wheel and trackpad scrolling as page turns: one deliberate gesture turns one page.
//!
//! A trackpad that reports when fingers land and lift drags the page along with a horizontal
//! scroll, and its momentum is ignored. Where the platform reports only deltas (the browser),
//! a gesture ends at a pause, or when a clearly stronger push rises out of the last one's
//! momentum. A mouse wheel turns a page per flick, and keeps turning at a steady pace while it
//! spins. There is one pointer per UI thread, so one gesture is kept per thread.

use rune::{El, GesturePhase, Tx, WheelEvent};
use std::cell::RefCell;

/// Points a scroll travels before it turns a page.
const TRAVEL: f32 = 36.;
/// A pause this long (seconds) ends a gesture that reports no end.
const PAUSE: f64 = 0.16;
/// While a wheel keeps spinning: seconds from one page to the next.
const SPIN: f64 = 0.4;
/// Points per line of a list.
const LINE: f32 = 22.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Scroll {
    /// The page follows the fingers: points since they landed, right positive.
    Drag(f32),
    /// They lifted: the travel, and the speed in points per second.
    Settle(f32, f32),
    /// One page on (true) or back.
    Turn(bool),
}

#[derive(Default)]
struct Gesture {
    phased: bool,
    turned: bool,
    horizontal: Option<bool>,
    travel: [f32; 2],
    speed: f32,
    size: f32,
    at: f64,
    turned_at: f64,
    lines: f32,
}

impl Gesture {
    fn restart(&mut self) {
        *self = Gesture {
            at: self.at,
            lines: self.lines,
            ..Gesture::default()
        };
    }

    /// `track`: the view can follow a horizontal drag.
    fn feed(&mut self, ev: &WheelEvent, track: bool) -> Option<Scroll> {
        if ev.momentum {
            return None;
        }
        let now = ev.time.unwrap_or(self.at);
        let since = now - self.at;
        let size = ev.dx.hypot(ev.dy);
        match ev.phase {
            GesturePhase::Began => {
                self.restart();
                self.phased = true;
            }
            GesturePhase::Ended => {
                let (travel, speed) = (self.travel[0], self.speed);
                let dragged = track && self.phased && self.horizontal == Some(true);
                self.restart();
                self.turned = true;
                self.at = now;
                // Whatever the fingers did right before a long hold no longer counts.
                let speed = if since > 0.1 || ev.cancelled {
                    0.
                } else {
                    speed
                };
                let travel = if ev.cancelled { 0. } else { travel };
                return dragged.then_some(Scroll::Settle(travel, speed));
            }
            GesturePhase::Moved if !self.phased => {
                let spin = !ev.precise && self.turned && now - self.turned_at >= SPIN;
                let push = ev.precise
                    && self.turned
                    && now - self.turned_at >= SPIN
                    && size > self.size * 1.6 + 3.;
                if since > PAUSE || spin || push {
                    self.restart();
                }
            }
            GesturePhase::Moved => {}
        }
        if size == 0. {
            return None;
        }
        self.at = now;
        self.size = size;
        self.travel[0] += ev.dx;
        self.travel[1] += ev.dy;
        if since > 0. {
            self.speed = ev.dx / since as f32;
        }
        let [x, y] = self.travel;
        if self.horizontal.is_none() && (!ev.precise || x.hypot(y) >= 5.) {
            self.horizontal = Some(x.abs() > y.abs());
        }
        let horizontal = self.horizontal?;
        if horizontal && track && self.phased {
            return Some(Scroll::Drag(x));
        }
        let along = if horizontal { x } else { y };
        let enough = !ev.precise || along.abs() >= TRAVEL;
        if self.turned || !enough || along == 0. {
            return None;
        }
        self.turned = true;
        self.turned_at = now;
        Some(Scroll::Turn(along < 0.))
    }

    /// Whole lines to move a list by, up positive.
    fn lines(&mut self, ev: &WheelEvent) -> i32 {
        self.lines += ev.dy / LINE;
        let whole = self.lines.trunc();
        self.lines -= whole;
        whole as i32
    }
}

thread_local! {
    static GESTURE: RefCell<Gesture> = RefCell::default();
}

pub(crate) fn feed(ev: &WheelEvent, track: bool) -> Option<Scroll> {
    GESTURE.with_borrow_mut(|gesture| gesture.feed(ev, track))
}

/// Turns pages with the wheel over `e`: `f` gets true for the next one.
pub(crate) fn turns<S: 'static>(e: El, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> El {
    e.on_wheel(move |s: &mut S, ev: WheelEvent, tx: &mut Tx| {
        match feed(&ev, false) {
            Some(Scroll::Turn(forward)) => {
                if !crate::tokens::motion::reduced() {
                    tx.animated();
                }
                f(s, forward, tx);
            }
            _ => tx.live_only(),
        }
        true
    })
}

/// Scrolls a list by lines with the wheel over `e`, momentum included: `f` gets how many
/// lines earlier (positive) or later.
pub(crate) fn lines<S: 'static>(e: El, f: impl Fn(&mut S, i32, &mut Tx) + 'static) -> El {
    e.on_wheel(move |s: &mut S, ev: WheelEvent, tx: &mut Tx| {
        match GESTURE.with_borrow_mut(|gesture| gesture.lines(&ev)) {
            0 => tx.live_only(),
            lines => f(s, lines, tx),
        }
        true
    })
}
