//! Reads the running game's build once in the background so its pages are in the host's page
//! cache before translated code reaches them.
//!
//! A game executable or library holds all of its translated code (Wii Sports is about 256 MB). When the
//! file is not cached, every newly reached region of code takes a major page fault that reads a
//! few pages from storage; on slow storage such as an SD card each fault costs milliseconds, and
//! the emulation thread waits while the faults pile up into stalls of hundreds of milliseconds.
//! One sequential read of the whole file at startup costs a few seconds on a background thread
//! instead. This only touches the host page cache and changes nothing the guest can observe.

use std::io::Read;

const CHUNK: usize = 2 << 20;
/// Reading stops when the system has less than this free: the game's own start needs it more, and
/// some file systems (ZFS) hold what was read in memory that they don't give back at once.
const ENOUGH: u64 = 2 << 30;

/// Starts a best-effort background read without delaying boot.
pub(super) fn start() {
    // Dropping the handle detaches the thread; the process does not wait for it at exit.
    let _ = std::thread::Builder::new()
        .name("alchemii-prefetch".into())
        .spawn(read_build);
}

fn read_build() {
    let Ok(path) = super::artifact() else {
        return;
    };
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    let mut buffer = vec![0u8; CHUNK];
    let enough = std::env::var("ALCHEMII_PREFETCH_ABOVE_MB")
        .ok()
        .and_then(|mb| mb.parse::<u64>().ok())
        .map_or(ENOUGH, |mb| mb << 20);
    while !cfg!(target_os = "linux")
        || super::disc_cache::available_memory().is_none_or(|free| free >= enough)
    {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}
