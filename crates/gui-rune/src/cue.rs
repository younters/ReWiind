//! What the shell just did, for whoever wants to answer it (menu sounds). Every kind of event
//! goes through [`play`], on native and web alike. Nothing listens by default.
//!
//! One action gives one cue: a press that turned a page, stepped a value or went back plays
//! that, and only a press with nothing more telling plays [`Cue::Press`] ([`pressed`]).

use std::cell::{Cell, RefCell};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    /// The pointer or the focus moved onto something selectable.
    Hover,
    Press,
    /// Back, cancel, or closing a page.
    Back,
    Toggle {
        on: bool,
    },
    /// A value moved one step up or down.
    Step {
        up: bool,
    },
    Page {
        forward: bool,
    },
    /// Turning past the first or last page.
    Edge {
        forward: bool,
    },
    /// Another screen or settings page opened.
    Screen,
    HomeOpen,
    HomeClose,
    Dialog,
    /// A game's page opened.
    Preview,
    /// A game starts.
    Start,
    /// The menu is back after a game.
    Return,
    /// Something could not be done.
    Error,
    /// A game's build finished.
    Built,
    /// A controller connected or disconnected.
    Pad {
        on: bool,
    },
}

type Listener = Box<dyn Fn(Cue)>;

thread_local! {
    static LISTENER: RefCell<Option<Listener>> = const { RefCell::new(None) };
    static PLAYED: Cell<u64> = const { Cell::new(0) };
}

/// Sets the listener of this UI thread. It runs inside event handlers, so it must return at
/// once and must not call back into the shell.
pub fn listen(listener: impl Fn(Cue) + 'static) {
    LISTENER.with(|slot| *slot.borrow_mut() = Some(Box::new(listener)));
}

pub fn play(cue: Cue) {
    PLAYED.set(PLAYED.get().wrapping_add(1));
    LISTENER.with(|slot| {
        if let Some(listener) = &*slot.borrow() {
            listener(cue);
        }
    });
}

/// The action already sounded in its own way: no press on top.
pub(crate) fn answered() {
    PLAYED.set(PLAYED.get().wrapping_add(1));
}

/// Runs a control's press; it sounds as a plain press unless `f` played something itself.
pub(crate) fn pressed(f: impl FnOnce()) {
    let before = PLAYED.get();
    f();
    if PLAYED.get() == before {
        play(Cue::Press);
    }
}

/// Runs a setting's step; it sounds as a step unless `f` played something itself.
pub(crate) fn stepped(up: bool, f: impl FnOnce()) {
    let before = PLAYED.get();
    f();
    if PLAYED.get() == before {
        play(Cue::Step { up });
    }
}

/// Collects this thread's cues, for tests.
#[cfg(test)]
pub(crate) fn record() -> std::rc::Rc<RefCell<Vec<Cue>>> {
    let heard = std::rc::Rc::new(RefCell::new(Vec::new()));
    let sink = heard.clone();
    listen(move |cue| sink.borrow_mut().push(cue));
    heard
}
