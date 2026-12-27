//! The Rune shell's browser bundle (docs/rune-gui-rust.md, slice 6). Built with Rune's
//! `scripts/web-build.sh alchemii-gui-rune-web`; the exports are `alchemii_gui_rune::web`'s.

#[cfg(target_arch = "wasm32")]
pub use alchemii_gui_rune::web::*;
