//! The Wii-style shell drawn with Anomaly Rune (docs/rune-gui-rust.md): the home menu
//! ([`menu`]), the HOME screen and the settings pages. On the desktop it is the game window
//! over the session API and the menu window; in the browser ([`web`], slice 6) the same views
//! draw the site's home page and an overlay canvas stacked over the game's WebGPU canvas.
//!
//! The game executable calls [`install`] before `alchemii_runtime::desktop::run`; the runtime
//! then opens its window through `game::GameHost` and runs the guest on a session thread.
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod art;
mod calibrate;
mod clock;
pub use clock::file_stamp;
pub mod controllers;
#[cfg(not(target_arch = "wasm32"))]
pub mod cover;
pub mod cue;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod design;
mod focus;
mod frame;
#[cfg(not(target_arch = "wasm32"))]
mod frames;
#[cfg(not(target_arch = "wasm32"))]
mod game;
mod glyph;
#[cfg(not(target_arch = "wasm32"))]
pub mod handoff;
mod home_screen;
pub mod host;
mod keys;
#[cfg(not(target_arch = "wasm32"))]
pub mod lettering;
pub mod main_screen;
pub mod menu;
mod notice;
pub mod overlay;
pub mod page;
pub mod panels;
mod phone;
mod pointer;
pub mod ports;
#[cfg(not(target_arch = "wasm32"))]
mod pulse;
#[cfg(target_os = "linux")]
mod refused;
#[cfg(not(target_arch = "wasm32"))]
mod reopen;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod screens;
pub mod settings;
mod sound;
mod sounds;
mod theme;
mod tokens;
#[cfg(not(target_arch = "wasm32"))]
mod unseen;
#[cfg(target_arch = "wasm32")]
pub mod web;
mod wheel;

/// Makes the desktop window a Rune window (the GUI build of a game executable).
#[cfg(not(target_arch = "wasm32"))]
pub fn install() {
    alchemii_runtime::desktop::host::install(Box::new(game::GameHost));
}
