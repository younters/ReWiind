//! The browser's gfx back end (docs/rust-no-wgpu.md, stage 3; a port of `zig/gfx/webgpu.zig`).
//!
//! Everything the device should do goes into one packed stream of `u32` words, and
//! JavaScript (`run` in `crates/cli/web/webgpu-imports.mjs`) executes the stream in one call:
//! object creation and release under ids chosen here, error scopes, ring and texture writes,
//! the passes and copies of a list, its submission and the maps that follow. The imports are
//! declared by hand: no wasm-bindgen, js-sys or web-sys (spec 06 section 3).
//!
//! The stream runs when a list is submitted, and at once after anything whose answer comes
//! back later (an error scope pop, a work-done token, an asynchronous pipeline), so
//! JavaScript sees every call in the order the renderer made it. A creation that only records
//! (`create_texture`, `create_sampler`, ...) waits for the next run; nothing can use the
//! object before then, because only a run stream uses objects.
//!
//! Stream records: a header word `op | operand_words << 8`, then the operands. Objects are
//! named by their id's index; JavaScript keeps them in arrays by kind. Pointers are wasm
//! addresses into memory that stays alive until the stream has run (or, for a read, until
//! its map settles).
//!
//! Asynchronous answers come back through the export `alchemii_webgpu_settled`, which runs
//! the registered callback and then the host's [`set_after_settled`] hook (the worker's task
//! executor). Natively the crate is empty apart from the token table.

#[cfg(target_arch = "wasm32")]
mod backend;
#[cfg(target_arch = "wasm32")]
pub use backend::WebGpu;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

type TokenCallback = Box<dyn FnOnce(i32, u32)>;

thread_local! {
    static TOKENS: RefCell<HashMap<u32, TokenCallback>> = RefCell::new(HashMap::new());
    static NEXT_TOKEN: Cell<u32> = const { Cell::new(1) };
    static AFTER_SETTLED: Cell<Option<fn()>> = const { Cell::new(None) };
}

/// A token JavaScript passes back to [`alchemii_webgpu_settled`] with a status and a value.
pub fn new_token(callback: impl FnOnce(i32, u32) + 'static) -> u32 {
    let token = NEXT_TOKEN.with(|next| {
        let token = next.get();
        next.set(token.wrapping_add(1).max(1));
        token
    });
    TOKENS.with_borrow_mut(|tokens| tokens.insert(token, Box::new(callback)));
    token
}

/// Runs after every settlement, outside any callback: the worker polls the tasks the
/// settlement woke.
pub fn set_after_settled(hook: fn()) {
    AFTER_SETTLED.set(Some(hook));
}

/// Called by JavaScript when an asynchronous call settles. Status: 0 ok, 1 validation, 2
/// out of memory, 3 internal, -1 failed.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_webgpu_settled(token: u32, status: i32, value: u32) {
    let callback = TOKENS.with_borrow_mut(|tokens| tokens.remove(&token));
    if let Some(callback) = callback {
        callback(status, value);
    }
    if let Some(hook) = AFTER_SETTLED.get() {
        hook();
    }
}
