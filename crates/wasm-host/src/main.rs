//! `alchemii-wasm-host --module <alchemii-game.wasm> <disc> [game options]`: plays a game's
//! browser module as a desktop game. The options are a game executable's (`--storage`,
//! `--launched`, `--play`, `--handover`…), and so are the window, menus and saves.
//!
//! `alchemii-wasm-host --precompile <alchemii-game.wasm>`: compiles the module for this machine
//! now (at build time), so launches load the cached code instead of compiling.

use std::{ffi::OsString, path::PathBuf};

fn main() {
    match run() {
        Ok(0) => {}
        Ok(status) => std::process::exit(i32::from(status)),
        Err(error) => {
            eprintln!("alchemii-wasm-host: {error}");
            std::process::exit(1);
        }
    }
}

fn run() -> Result<u8, String> {
    let usage = "usage: alchemii-wasm-host --module <game.wasm> <disc> [game options] | \
                 alchemii-wasm-host --precompile <game.wasm>";
    let mut args = std::env::args_os().skip(1);
    match args.next().as_ref().and_then(|flag| flag.to_str()) {
        Some("--module") => {}
        Some("--precompile") => {
            let module = PathBuf::from(args.next().ok_or(usage)?);
            let cached = alchemii_wasm_host::precompile(&module)?;
            println!("{}", cached.display());
            return Ok(0);
        }
        _ => return Err(usage.into()),
    }
    let module = PathBuf::from(args.next().ok_or(usage)?);
    let disc = PathBuf::from(args.next().ok_or(usage)?);
    let options: Vec<OsString> = args.collect();
    let guest = alchemii_wasm_host::WasmGuest::new(&module, &disc)?;
    let (expected, config, _) = guest.describe()?;
    // The GUI build draws the window with Rune (docs/rune-gui-rust.md), as a game does.
    #[cfg(feature = "gui")]
    alchemii_gui_rune::install();
    alchemii_runtime::desktop::run_with(&disc, &expected, &guest, config, options, true)
}
