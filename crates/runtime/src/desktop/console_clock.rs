//! What the console's clock starts at when a player starts a game (spec 02a section 6): it
//! counts seconds of local time since 2000.

use sdl3::sys::time::{SDL_DateTime, SDL_GetCurrentTime, SDL_TimeToDateTime};
use std::time::{SystemTime, UNIX_EPOCH};

/// 2000-01-01 in Unix time.
const START: i64 = 946_684_800;

/// The counter at the start of a run with this configured value. A player's own session has
/// local time; headless and recorded runs keep the configured clock, so that they repeat.
pub(super) fn start(configured: u32, live: bool, now: impl FnOnce() -> u32) -> u32 {
    if live && configured == 0 {
        now()
    } else {
        configured
    }
}

/// The counter for local time now.
pub(super) fn now() -> u32 {
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    counter(unix, offset())
}

/// Seconds east of UTC, 0 where the system does not say.
fn offset() -> i32 {
    let mut ticks = 0;
    let mut date = SDL_DateTime::default();
    // SAFETY: both calls write only the values passed, which outlive them. SDL needs no
    // initialisation for them.
    let known = unsafe {
        SDL_GetCurrentTime(&raw mut ticks) && SDL_TimeToDateTime(ticks, &raw mut date, true)
    };
    if known { date.utc_offset } else { 0 }
}

fn counter(unix: u64, offset: i32) -> u32 {
    let seconds = i64::try_from(unix).unwrap_or(START) + i64::from(offset) - START;
    u32::try_from(seconds).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_live_sessions_start_at_local_time() {
        let now = || 850_000_000;
        assert_eq!(start(0, true, now), 850_000_000);
        assert_eq!(start(0, false, now), 0);
        // A configured clock wins.
        assert_eq!(start(77, true, now), 77);
        assert_eq!(start(77, false, now), 77);
    }

    #[test]
    fn the_counter_is_local_time_since_2000() {
        assert_eq!(counter(946_684_800, 0), 0);
        // 2026-12-22 22:00:00 UTC is 15:00 seven hours west of it.
        let day = 9_852;
        assert_eq!(counter(1_797_976_800, -7 * 3600), day * 86_400 + 15 * 3600);
        assert_eq!(counter(0, 0), 0);
        assert!(offset().abs() <= 14 * 3600);
    }
}
