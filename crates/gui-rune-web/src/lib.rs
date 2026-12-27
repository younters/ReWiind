//! The Rune shell's browser bundle (docs/rune-gui-rust.md, slice 6). Built with Rune's
//! `scripts/web-build.sh rewiind-gui-rune-web`; the exports are `rewiind_gui_rune::web`'s.

#[cfg(target_arch = "wasm32")]
pub use rewiind_gui_rune::web::*;
