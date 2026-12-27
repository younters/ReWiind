//! What the system refuses Rune while a window is up.
//!
//! In a game, Rune draws the game's picture from a small ring of textures, each as large as the window. One
//! that the system had no memory for stays in the ring, and the picture is missing whenever its
//! turn comes. Rune makes the ring anew when the picture's size changes, so for a while after a
//! refusal every other picture goes without its last row, and only refused ones are missing. That
//! costs nothing: Rune makes a texture for each picture of a large window in any case. The menu has many pictures, and makes its window anew.
use rune::{Diagnostic, DiagnosticCode};
use std::{
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

static REFUSED: AtomicBool = AtomicBool::new(false);

/// Notes from now on when memory is refused. With `ALCHEMII_RUNE_HANDOFF_TRACE` it also says who
/// asked for it.
pub(crate) fn watch() {
    let trace = std::env::var_os("ALCHEMII_RUNE_HANDOFF_TRACE").is_some();
    rune::on_diagnostic(move |news: &Diagnostic| {
        if news.code() != DiagnosticCode::GpuUncapturedError {
            return;
        }
        if news
            .message()
            .to_ascii_lowercase()
            .contains("out of memory")
        {
            REFUSED.store(true, Ordering::Release);
        }
        if trace {
            let asked = std::backtrace::Backtrace::force_capture();
            eprintln!("refused: {}\n{asked}", news.message());
        }
    });
}

/// Whether memory was refused since this was asked last.
pub(crate) fn take() -> bool {
    let refused = REFUSED.swap(false, Ordering::AcqRel);
    if refused {
        // Rune reports the same words once for each watcher.
        watch();
    }
    refused
}

/// How long pictures change their size after a refusal, and how often a new one is looked for
/// meanwhile: Rune prints each one found.
const TROUBLE: Duration = Duration::from_secs(1);
const LOOK: Duration = Duration::from_millis(250);

/// Which pictures go without their last row.
#[derive(Default)]
pub(crate) struct Renewal(Mutex<State>);

#[derive(Default)]
struct State {
    looked: Option<Instant>,
    /// Until when every other picture is short.
    until: Option<Instant>,
    short: bool,
}

impl Renewal {
    /// Whether the next picture does.
    pub(crate) fn short(&self) -> bool {
        self.step(Instant::now(), take)
    }

    fn step(&self, now: Instant, refused: impl FnOnce() -> bool) -> bool {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let due = state.looked.is_none_or(|at| now >= at + LOOK);
        if (state.until.is_none() || due) && refused() {
            if state.until.is_none() {
                eprintln!("window: no memory for a game picture, each is made anew for now");
            }
            state.looked = Some(now);
            state.until = Some(now + TROUBLE);
        }
        if state.until.is_some_and(|until| now >= until) {
            eprintln!("window: memory for the game pictures again");
            state.until = None;
        }
        state.short = state.until.is_some() && !state.short;
        state.short
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELD: Duration = Duration::from_millis(20);

    #[test]
    fn after_a_refusal_no_picture_has_the_size_of_the_one_before() {
        let renewal = Renewal::default();
        let start = Instant::now();
        assert!(!renewal.step(start, || false));
        let mut now = start + FIELD;
        assert!(renewal.step(now, || true));
        let mut last = true;
        while now + FIELD < start + FIELD + TROUBLE {
            now += FIELD;
            let short = renewal.step(now, || false);
            assert_ne!(short, last);
            last = short;
        }
        for _ in 0..10 {
            now += FIELD;
            assert!(!renewal.step(now, || false));
        }
    }

    #[test]
    fn lasting_refusals_are_looked_for_a_few_times_a_second() {
        let renewal = Renewal::default();
        let start = Instant::now();
        let mut looked = 0;
        let mut last = false;
        for field in 0..500 {
            let short = renewal.step(start + FIELD * field, || {
                looked += 1;
                true
            });
            assert_ne!(short, last);
            last = short;
        }
        assert!((30..=40).contains(&looked), "{looked}");
    }
}
