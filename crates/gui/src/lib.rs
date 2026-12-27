//! The GUI models the shells share, without a toolkit: the display preferences and their
//! settings rows (`display`), the controller settings (`controls`), the in-game menu's entries
//! (`menu`, which the browser page lists), the shared pad navigation (`pads`) and the library
//! entry (`Title`). The Rune shell
//! (`alchemii-gui-rune`) draws them on the desktop and in the browser.
#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod menu;
mod title;

pub use menu::{MenuAction, MenuItems};
pub use title::Title;

pub mod calibration;
pub mod controls;
pub mod display;
pub mod pads;
pub mod ports;
