//! What the pointer is on, and the hand that shows it.
//!
//! [`crate::menu::control_tx`] is the only place that makes something selectable. It sets the
//! element's cursor and reports the same element's hover and press here, so the system cursor
//! (the browser, Linux, Windows) and the hand drawn in the scene (macOS) always agree and no
//! second hit test exists.
//!
//! The scene hand is macOS only. Rune's image cursor bypasses AppKit cursor rectangles and
//! periodically reasserts NSCursor, even for background windows, so there the hand stays
//! entirely in the scene. Rune's Hidden cursor uses a transparent cursor rect on the content
//! NSView, so AppKit owns clipping, activation and occlusion.

use crate::cue::{self, Cue};
use std::cell::RefCell;

/// How the hand looks. Elsewhere the system cursor's picture says the same.
#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Look {
    #[default]
    Point,
    /// Over something selectable.
    Select,
    /// Holding it down.
    Press,
}

#[derive(Default)]
struct On {
    over: Option<String>,
    pressed: bool,
    /// The controls of the view being built: a control that left takes the hand's look with it.
    live: Vec<String>,
}

thread_local! {
    static ON: RefCell<On> = RefCell::default();
    /// The control a phone put the pointer on.
    #[cfg(not(target_arch = "wasm32"))]
    static PHONE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Starts a view's registration.
pub(crate) fn begin() {
    ON.with_borrow_mut(|on| on.live.clear());
}

/// Ends it: what the pointer was on may be gone.
pub(crate) fn finish() {
    ON.with_borrow_mut(|on| {
        if on.over.as_ref().is_some_and(|id| !on.live.contains(id)) {
            on.over = None;
            on.pressed = false;
        }
    });
}

pub(crate) fn register(id: &str) {
    ON.with_borrow_mut(|on| on.live.push(id.to_owned()));
}

pub(crate) fn hover(id: &str, inside: bool) {
    let entered = ON.with_borrow_mut(|on| {
        let was = on.over.as_deref() == Some(id);
        if inside {
            on.over = Some(id.to_owned());
        } else if was {
            on.over = None;
        }
        inside && !was
    });
    if entered {
        cue::play(Cue::Hover);
    }
}

/// A phone points at the control `id`, at none of them, or has stopped pointing.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn phone(id: Option<&str>) {
    let was = PHONE.take();
    if was.as_deref() != id
        && let Some(was) = was
    {
        hover(&was, false);
    }
    if let Some(id) = id {
        hover(id, true);
        PHONE.set(Some(id.to_owned()));
    }
}

pub(crate) fn press(down: bool) {
    ON.with_borrow_mut(|on| on.pressed = down);
}

/// The control under the pointer.
pub(crate) fn over() -> Option<String> {
    ON.with_borrow(|on| on.over.clone())
}

pub(crate) fn is_over(id: &str) -> bool {
    ON.with_borrow(|on| on.over.as_deref() == Some(id))
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) fn look() -> Look {
    ON.with_borrow(|on| match (&on.over, on.pressed) {
        (_, true) => Look::Press,
        (Some(_), false) => Look::Select,
        (None, false) => Look::Point,
    })
}

#[cfg(target_os = "macos")]
pub(crate) use hand::Hand;

#[cfg(target_os = "macos")]
mod hand {
    use super::{Look, look};
    use crate::art::{Art, Picture};
    use crate::tokens::{TITLE_BAR, motion};
    use rune::{Cursor, El, Live, Tx, WindowEvent, el};
    use std::cell::Cell;

    pub(crate) struct Hand {
        at: Live<[f32; 2]>,
        scale: Live<f32>,
        tilt: Live<f32>,
        focused: bool,
        visible: bool,
        /// A phone moves it, not the mouse.
        phone: Cell<bool>,
        /// The window's size in points while it has a title bar and edges to drag.
        framed: Cell<Option<(f32, f32)>>,
    }

    /// How near a side or the bottom AppKit resizes the window.
    const EDGE: f32 = 6.;

    /// The fingertip, as a fraction of the picture.
    const TIP: [f32; 2] = [16. / 60., 3. / 84.];
    const OUTSIDE: [f32; 2] = [-128., -128.];

    impl Default for Hand {
        fn default() -> Self {
            Self {
                at: Live::new(OUTSIDE),
                scale: Live::new(1.),
                tilt: Live::new(0.),
                focused: true,
                visible: true,
                phone: Cell::new(false),
                framed: Cell::new(None),
            }
        }
    }

    impl Hand {
        /// Where the window is moved or resized, unless the pointer is on a control there. The
        /// system's own cursor shows instead of the hand.
        fn on_frame(&self, x: f32, y: f32) -> bool {
            look() == Look::Point
                && self.framed.get().is_some_and(|(w, h)| {
                    y < TITLE_BAR || x < EDGE || x >= w - EDGE || y >= h - EDGE
                })
        }

        pub fn leave(&self, tx: &mut Tx) {
            self.at.snap(OUTSIDE);
            self.scale.snap(1.);
            self.tilt.snap(0.);
            tx.set_cursor(Some(Cursor::Default));
        }

        pub fn visible(&mut self, shown: bool, tx: &mut Tx) {
            self.visible = shown;
            if !shown {
                self.leave(tx);
            }
        }

        /// Shows the hand where a phone points, or takes it away.
        pub fn phone(&self, at: Option<[f32; 2]>, tx: &mut Tx) {
            let at = at.filter(|_| self.visible);
            if !self.phone.replace(at.is_some()) && at.is_none() {
                return;
            }
            match at {
                Some(at) if self.at.get() == OUTSIDE => {
                    tx.set_cursor(None);
                    self.at.snap(at);
                }
                Some(at) => {
                    self.at.set(at);
                }
                None => {
                    self.at.snap(OUTSIDE);
                }
            }
        }

        /// Observe only. All events continue to Rune's normal input routing.
        pub fn event(&mut self, event: &WindowEvent, tx: &mut Tx) -> bool {
            if matches!(event, WindowEvent::PointerMoved { .. }) {
                self.phone.set(false);
            }
            match *event {
                WindowEvent::Focused(focused) => {
                    self.focused = focused;
                    if !focused {
                        self.leave(tx);
                    }
                }
                WindowEvent::PointerLeft { .. } | WindowEvent::CloseRequested => self.leave(tx),
                WindowEvent::Occluded(hidden) => self.visible(!hidden, tx),
                WindowEvent::PointerMoved { x, y, .. } if self.on_frame(x, y) => self.leave(tx),
                WindowEvent::PointerMoved { x, y, .. } if self.visible && self.focused => {
                    if self.at.get() == OUTSIDE {
                        tx.set_cursor(None);
                        self.at.snap([x, y]);
                    } else {
                        let dx = x - self.at.get()[0];
                        self.at.set([x, y]);
                        if !motion::reduced() {
                            self.tilt.pulse(
                                (dx * 0.009).clamp(-0.14, 0.14),
                                0.,
                                std::time::Duration::from_millis(45),
                            );
                        }
                    }
                }
                WindowEvent::PointerButton { pressed, .. } if self.visible && self.focused => {
                    self.scale.set(if pressed { 0.9 } else { 1. });
                }
                _ => {}
            }
            false
        }

        /// `framed` is the window's size, or `None` in full screen.
        pub fn draw(&self, root: El, art: Option<&Art>, framed: Option<(f32, f32)>) -> El {
            self.framed.set(framed);
            let Some(art) = art else { return root };
            let shown = look();
            let mut hand = el().size(60., 84.);
            for (picture, at) in [
                (Picture::Hand, Look::Point),
                (Picture::HandSelect, Look::Select),
                (Picture::HandPress, Look::Press),
            ] {
                hand = hand.child(
                    el().key(format!("hand-{at:?}"))
                        .absolute(0., 0.)
                        .size(60., 84.)
                        .pixels(art.image(picture).pixels())
                        .opacity(if at == shown { 1. } else { 0. })
                        .opacity_motion(motion::CUT),
                );
            }
            let hand = hand
                .key("hand-look")
                .origin(TIP[0], TIP[1])
                .scale(match shown {
                    Look::Point => 1.,
                    Look::Select => motion::LIFT,
                    Look::Press => 1.02,
                })
                .scale_motion(if motion::reduced() {
                    motion::CUT.into()
                } else {
                    rune::Anim::from(motion::POP)
                });
            // The position itself is never smoothed: the hand is where the pointer is.
            let hand = el()
                .key("player-hand")
                .absolute(-16., -3.)
                .size(60., 84.)
                .origin(TIP[0], TIP[1])
                .child(hand)
                .live_offset(&self.at);
            root.child(if motion::reduced() {
                hand
            } else {
                hand.live_scale(self.scale.smooth(motion::RELEASE))
                    .live_rotation(self.tilt.smooth(motion::TILT))
            })
        }
    }
}
