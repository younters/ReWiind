//! Keeps the home menu's `poll` going without a window that can draw.
//!
//! The menu starts the next game, notices that a game has ended and obeys SIGTERM in its `poll`,
//! which Rune runs with the window's frames and timers. While the screen is locked or the display
//! sleeps, neither may come: the app then stood still until someone looked at it. A thread of its
//! own runs an overdue `poll` from outside the frames.
use rune::{AppHandle, Tx};
use std::{
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Longer than the slowest wait the menu asks for, so that a window that draws never sees this.
const OVERDUE: Duration = Duration::from_millis(400);
const LOOK: Duration = Duration::from_millis(100);

/// When the menu polled last, on the app's clock and on the system's.
#[derive(Clone)]
pub(crate) struct Pulse(Arc<Inner>);

struct Inner {
    polled: Mutex<(f64, Instant)>,
    /// A `poll` is on its way to the UI thread.
    asked: AtomicBool,
}

impl Default for Pulse {
    fn default() -> Self {
        Self(Arc::new(Inner {
            polled: Mutex::new((0., Instant::now())),
            asked: AtomicBool::new(false),
        }))
    }
}

impl Pulse {
    pub(crate) fn polled(&self, clock: f64) {
        *self.0.polled.lock().unwrap_or_else(PoisonError::into_inner) = (clock, Instant::now());
    }

    /// The app's clock as it would be `now`, if the last `poll` is too long ago.
    pub(crate) fn overdue(&self, now: Instant) -> Option<f64> {
        let (clock, at) = *self.0.polled.lock().unwrap_or_else(PoisonError::into_inner);
        let since = now.saturating_duration_since(at);
        (since >= OVERDUE).then_some(clock + since.as_secs_f64())
    }

    /// Watches until the app's state is gone. `late` polls if that is still overdue. It runs on
    /// the UI thread, where what it asks of the window still happens.
    pub(crate) fn watch<S: 'static>(
        &self,
        handle: AppHandle<S>,
        late: fn(&mut S, Instant, &mut Tx) -> bool,
    ) {
        let inner: Weak<Inner> = Arc::downgrade(&self.0);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(LOOK);
                let Some(inner) = inner.upgrade() else { return };
                let pulse = Pulse(inner);
                if pulse.overdue(Instant::now()).is_none()
                    || pulse.0.asked.swap(true, Ordering::Relaxed)
                {
                    continue;
                }
                let inner = Arc::downgrade(&pulse.0);
                handle.update_if(move |state, tx| {
                    if let Some(inner) = inner.upgrade() {
                        inner.asked.store(false, Ordering::Relaxed);
                    }
                    late(state, Instant::now(), tx)
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poll_is_overdue_only_after_the_menus_own_waits_and_goes_on_with_its_clock() {
        let pulse = Pulse::default();
        pulse.polled(7.);
        let at = pulse.0.polled.lock().unwrap().1;
        assert_eq!(pulse.overdue(at + Duration::from_millis(100)), None);
        assert_eq!(pulse.overdue(at + Duration::from_millis(500)), Some(7.5));
        pulse.polled(8.);
        assert_eq!(pulse.overdue(Instant::now()), None);
    }
}
