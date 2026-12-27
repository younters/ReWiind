//! Brings the home menu's window back when the system had no memory for it.
//!
//! On Wayland a hidden window is gone, and coming back from a game makes a new one, with a device
//! and a swapchain of its own. The game's memory is free only once its process has ended, so what
//! was refused right after the game may well be there a moment later.

/// Seconds from one try to the next.
const RETRY: f64 = 0.5;
/// Seconds of trying, from the end of the game's process, before the menu starts afresh.
const GIVE_UP: f64 = 10.;

#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    Rest,
    Open,
    Restart,
}

#[derive(Default)]
pub(crate) struct Reopen {
    /// When the window was first missing with no game left.
    since: Option<f64>,
    tried: Option<f64>,
    restarted: bool,
}

impl Reopen {
    /// What to do at `now`, on the menu's clock. `refused`: the last try to open the window
    /// failed. `game`: a game's process still runs.
    pub(crate) fn step(&mut self, refused: bool, game: bool, now: f64) -> Step {
        if !refused {
            *self = Self::default();
            return Step::Rest;
        }
        if game {
            return Step::Rest;
        }
        let since = *self.since.get_or_insert(now);
        if now - since >= GIVE_UP && !std::mem::replace(&mut self.restarted, true) {
            return Step::Restart;
        }
        if self.tried.is_some_and(|tried| now - tried < RETRY) {
            return Step::Rest;
        }
        self.tried = Some(now);
        Step::Open
    }
}
