//! `ALCHEMII_NO_WINDOW=1`: the menu and the games it starts run as they always do, but draw into
//! nothing. Checks and timings of whole processes use it where a window would be in the way.
use rune::{App, Env};
use std::time::{Duration, Instant};

pub(crate) fn wanted() -> bool {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WANTED.get_or_init(|| std::env::var_os("ALCHEMII_NO_WINDOW").is_some())
}

/// Brings the app's window to the front, with the keyboard. With `RUNE_OPEN_INACTIVE`, which
/// Rune opens windows by, the keyboard stays with the app that has it.
pub(crate) fn front<S>(handle: &rune::AppHandle<S>) {
    if std::env::var_os("RUNE_OPEN_INACTIVE").is_some() {
        handle.show();
    } else {
        handle.open();
    }
}

/// Runs `app` until it closes its window or quits.
pub(crate) fn run<S: 'static>(app: App<S>, size: (f32, f32)) -> Result<(), String> {
    if !wanted() {
        return app.try_run();
    }
    let mut runtime = app.headless_runtime(size, Env::new(false, 1.));
    let mut last = Instant::now();
    // Any request of the app about its window as a whole ends it here: close, quit or relaunch.
    while runtime.take_shell_request().is_none() {
        let now = Instant::now();
        runtime.frame((now - last).as_secs_f64());
        last = now;
        std::thread::sleep(Duration::from_millis(8).saturating_sub(now.elapsed()));
    }
    Ok(())
}
