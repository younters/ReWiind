//! The session's types as the shell's views see them. On the desktop they are the runtime's
//! (`desktop::host`, `desktop::dsu`); the browser build has no runtime in its graph, so it
//! carries the same shapes here and the page's message boundary fills them (`web.rs`).

#[cfg(not(target_arch = "wasm32"))]
pub use alchemii_runtime::desktop::dsu;
#[cfg(not(target_arch = "wasm32"))]
pub use alchemii_runtime::desktop::host::{HostCommand, Navigate, PointerAction, SessionStats};

#[cfg(target_arch = "wasm32")]
pub use web_types::*;

#[cfg(target_arch = "wasm32")]
mod web_types {
    /// Commands from the shell (the desktop's `desktop::host::HostCommand`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum HostCommand {
        /// The HOME screen opened (true) or closed (false).
        Pause(bool),
        Reset,
        /// Back to the home menu.
        Menu,
        Quit,
        /// Reset and keep no resume state (spec 06e section 5).
        StartFresh,
        SaveState(u8),
        LoadState(u8),
        StopRecording,
        /// A one-shot pointer action; the page offers none yet.
        Pointer(PointerAction),
    }

    /// HOME's pointer actions (the desktop's `PointerAction`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PointerAction {
        ResetCalibration,
        ClearAutomatic,
        RecenterDsu,
    }

    /// Menu navigation (shared with the desktop's controller mapping).
    pub use alchemii_gui::pads::Navigate;

    /// The session's speed figures (spec 06 section 4).
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct SessionStats {
        pub speed: f64,
        pub fields_per_second: f64,
        pub field_ms: f64,
        pub audio_ms: f64,
        pub fallback: f64,
    }

    pub mod dsu {
        pub use alchemii_dsu::*;
        use serde::{Deserialize, Serialize};

        /// Live status of one configured DSU server (the desktop's `desktop::dsu`).
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub struct DsuServerStatus {
            pub host: String,
            pub port: u16,
            pub resolved: Option<String>,
            pub receiving: bool,
            pub error: Option<String>,
            pub slots: [SlotStatus; SLOTS_PER_SERVER],
        }
    }
}

/// A step of the shared controller mapping (`alchemii_gui::pads`) as the shell's [`Navigate`]
/// (the runtime's own type on the desktop).
pub(crate) fn pad_step(step: alchemii_gui::pads::Navigate) -> Navigate {
    use alchemii_gui::pads::Navigate as Pad;
    match step {
        Pad::Left => Navigate::Left,
        Pad::Right => Navigate::Right,
        Pad::Up => Navigate::Up,
        Pad::Down => Navigate::Down,
        Pad::Select => Navigate::Select,
        Pad::Back => Navigate::Back,
        Pad::Menu => Navigate::Menu,
        Pad::PageLeft => Navigate::PageLeft,
        Pad::PageRight => Navigate::PageRight,
    }
}
