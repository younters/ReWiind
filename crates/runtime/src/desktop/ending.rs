//! How a process of the app ends: when the system asks it to (SIGINT, SIGTERM), and what it
//! leaves behind for the home screen when a game could not go on (spec 07 section 2).

use serde::{Deserialize, Serialize};
use std::path::Path;

/// The private directory a home screen and the game it started share, as an environment
/// variable of the game.
pub const DIRECTORY_ENV: &str = "ALCHEMII_RUNE_HANDOFF";
const TROUBLE: &str = "trouble";
/// The game waits for memory; what the home screen holds for its window may be enough.
pub const STARVED: &str = "starved";

/// Why a game ended by itself.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Cause {
    /// The disc or WAD file is not where it was.
    SourceMissing,
    /// It is there and cannot be read as a game.
    SourceUnreadable,
    /// It is another game, or another version of this one.
    SourceChanged,
    /// Another game still has the storage area, or is still writing to it.
    StorageInUse,
    /// The game's own code stopped, without an error.
    Finished,
    /// The game's code did something it cannot go on after.
    Failed,
    /// The Wii Menu was to format the console, which Alchemii does not do (spec 03h section 6.2).
    FormatRefused,
    /// The app itself failed.
    Crashed,
    /// The system had no memory left for the picture.
    OutOfMemory,
    #[serde(other)]
    Other,
}

impl Cause {
    /// The cause an error without one of its own has. The window's errors come as text.
    pub fn of(error: &str) -> Self {
        if error.to_ascii_lowercase().contains("out of memory") {
            Self::OutOfMemory
        } else {
            Self::Other
        }
    }
}

/// What a game writes down before it ends in trouble.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Trouble {
    pub cause: Cause,
    /// For whoever looks into it, not for the player.
    pub detail: String,
}

impl Trouble {
    /// Reads and removes what the last game left in `directory`.
    pub fn take(directory: &Path) -> Option<Self> {
        let path = directory.join(TROUBLE);
        let bytes = std::fs::read(&path).ok()?;
        let _ = std::fs::remove_file(path);
        serde_json::from_slice(&bytes).ok()
    }

    fn leave(&self, directory: &Path) {
        let path = directory.join(TROUBLE);
        // The first trouble is the cause of any later one.
        if !path.exists()
            && let Ok(bytes) = serde_json::to_vec(self)
        {
            let _ = std::fs::write(path, bytes);
        }
    }
}

/// Tells the home screen that started this game, if one did, why the game ends.
pub fn trouble(cause: Cause, detail: impl std::fmt::Display) {
    if let Some(directory) = std::env::var_os(DIRECTORY_ENV) {
        Trouble {
            cause,
            detail: detail.to_string(),
        }
        .leave(Path::new(&directory));
    }
}

/// Tells the home screen that started this game that memory was refused.
pub fn starved() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Some(directory) = std::env::var_os(DIRECTORY_ENV) {
            let _ = std::fs::write(Path::new(&directory).join(STARVED), b"");
        }
    });
}

/// Also tells the home screen about a panic, which otherwise only the terminal hears of.
pub fn report_panics() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        trouble(Cause::Crashed, panic);
        before(panic);
    }));
}

pub use signals::{ask_to_end, claim, install, requested, status};
pub(super) use signals::{claimed, fall};

#[cfg(unix)]
mod signals {
    use std::{
        ffi::c_int,
        sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering},
    };

    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;
    const SIG_DFL: usize = 0;
    const SIG_IGN: usize = 1;
    const SIG_ERR: usize = usize::MAX;

    unsafe extern "C" {
        fn signal(signum: c_int, handler: usize) -> usize;
        fn raise(sig: c_int) -> c_int;
        fn kill(pid: c_int, sig: c_int) -> c_int;
    }

    static RECEIVED: AtomicI32 = AtomicI32::new(0);
    static CLAIMED: AtomicBool = AtomicBool::new(false);
    /// The handlers replaced for SIGINT and SIGTERM.
    static PREVIOUS: [AtomicUsize; 2] = [AtomicUsize::new(SIG_DFL), AtomicUsize::new(SIG_DFL)];

    fn slot(sig: c_int) -> usize {
        usize::from(sig == SIGTERM)
    }

    fn replaced(sig: c_int) -> Option<extern "C" fn(c_int)> {
        match PREVIOUS[slot(sig)].load(Ordering::SeqCst) {
            SIG_DFL | SIG_IGN | SIG_ERR => None,
            // SAFETY: `signal` returned it as the installed handler for `sig`, so it is a
            // valid `extern "C" fn(c_int)`.
            handler => Some(unsafe { std::mem::transmute::<usize, extern "C" fn(c_int)>(handler) }),
        }
    }

    extern "C" fn on_signal(sig: c_int) {
        // Only an atomic store and a call of the replaced handler: both are safe in a signal
        // handler.
        RECEIVED.store(sig, Ordering::SeqCst);
        if let Some(handler) = replaced(sig) {
            handler(sig);
        }
    }

    /// Notes SIGINT and SIGTERM instead of ending the process at once. Before any window or
    /// controller library, which would otherwise take them.
    pub fn install() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            for sig in [SIGINT, SIGTERM] {
                let handler = on_signal as extern "C" fn(c_int) as usize;
                // SAFETY: `on_signal` only performs async-signal-safe work.
                match unsafe { signal(sig, handler) } {
                    // Leave ignored signals ignored.
                    SIG_IGN => {
                        // SAFETY: restores the disposition just replaced.
                        unsafe { signal(sig, SIG_IGN) };
                    }
                    SIG_ERR => {}
                    previous => PREVIOUS[slot(sig)].store(previous, Ordering::SeqCst),
                }
            }
        });
    }

    /// From now on this process watches [`requested`] and ends by itself.
    pub fn claim() {
        CLAIMED.store(true, Ordering::SeqCst);
    }

    pub(in super::super) fn claimed() -> bool {
        CLAIMED.load(Ordering::SeqCst)
    }

    /// Whether the system asked this process to end.
    pub fn requested() -> bool {
        RECEIVED.load(Ordering::SeqCst) != 0
    }

    /// The status of a process that ended because it was asked to, as shells write it.
    pub fn status() -> Option<u8> {
        match RECEIVED.load(Ordering::SeqCst) {
            0 => None,
            sig => u8::try_from(128 + sig).ok(),
        }
    }

    /// Ends the process by the signal it was sent, as if it had no handler. Does nothing when a
    /// library's handler is there to end it.
    pub(in super::super) fn fall() {
        let sig = RECEIVED.swap(0, Ordering::SeqCst);
        if sig != 0 && replaced(sig).is_none() {
            // SAFETY: restores the default action and delivers the signal to this process.
            unsafe {
                signal(sig, SIG_DFL);
                raise(sig);
            }
        }
    }

    /// Asks a child process, by its identifier, to end cleanly.
    pub fn ask_to_end(child: u32) {
        if let Ok(pid) = c_int::try_from(child)
            && pid > 0
        {
            // SAFETY: sends a signal; the caller has not reaped the child, so its identifier
            // is still its own.
            unsafe { kill(pid, SIGTERM) };
        }
    }
}

#[cfg(not(unix))]
mod signals {
    pub fn install() {}
    pub fn claim() {}
    pub(in super::super) fn claimed() -> bool {
        false
    }
    pub fn requested() -> bool {
        false
    }
    pub fn status() -> Option<u8> {
        None
    }
    pub(in super::super) fn fall() {}
    pub fn ask_to_end(_: u32) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_trouble_stays_and_is_read_once() {
        let root = std::env::temp_dir().join(format!("alchemii-trouble-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(Trouble::take(&root), None);
        let first = Trouble {
            cause: Cause::SourceMissing,
            detail: "a".into(),
        };
        first.leave(&root);
        Trouble {
            cause: Cause::Crashed,
            detail: "b".into(),
        }
        .leave(&root);
        assert_eq!(Trouble::take(&root), Some(first));
        assert_eq!(Trouble::take(&root), None);
        // A newer app's cause, and a damaged file.
        std::fs::write(root.join(TROUBLE), r#"{"cause":"new","detail":""}"#).unwrap();
        assert_eq!(Trouble::take(&root).unwrap().cause, Cause::Other);
        assert_eq!(Cause::of("Vulkan out of memory"), Cause::OutOfMemory);
        assert_eq!(Cause::of("no display"), Cause::Other);
        std::fs::write(root.join(TROUBLE), "{").unwrap();
        assert_eq!(Trouble::take(&root), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
