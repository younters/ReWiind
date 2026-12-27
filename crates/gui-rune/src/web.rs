//! The browser entry points (docs/rune-gui-rust.md, slice 6; specs/06-browser.md section 3).
//!
//! Two Rune apps share one bundle. [`start_home`] draws the site's home menu full window with
//! [`WebMenu`]. [`start_game`] mounts a transparent canvas stacked over a title page's game
//! canvas and draws the HOME screen and the stats overlay there ([`WebGame`]); the game's
//! frames, workers and WebGPU canvas stay the page's own, on their hand-written imports.
//!
//! Everything crosses one small message boundary, `globalThis.alchemiiShell` (`web/bridge.js`,
//! installed by the page's `shell.mjs`): JSON calls from Rust to the page, and the `game_*`
//! exports from the page to Rust. The page keeps its storage (OPFS, falling back to IndexedDB,
//! and `localStorage`) and answers from caches it loads before starting Rune.

use crate::host::Navigate;
use crate::page::{PageLink, WebGame, WebMenu, game_app};
use rune::Tx;
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/web/bridge.js")]
extern "C" {
    #[wasm_bindgen(js_name = call)]
    fn bridge_call(name: &str, arg: &str) -> Option<String>;
}

/// `globalThis.alchemiiShell`.
struct Bridge;

impl PageLink for Bridge {
    fn call(&self, name: &str, arg: Value) -> Result<Value, String> {
        let arg = if arg.is_null() {
            String::new()
        } else {
            arg.to_string()
        };
        let value = bridge_call(name, &arg)
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or(Value::Null);
        match value.get("error").and_then(Value::as_str) {
            Some(error) => Err(error.to_owned()),
            None => Ok(value),
        }
    }
}

/// Starts the home menu, full window. The page has installed `alchemiiShell` and loaded its
/// caches first.
#[wasm_bindgen]
pub fn start_home() -> Result<(), JsValue> {
    let (app, handle) = crate::menu::app(Box::new(WebMenu::new(Rc::new(Bridge))));
    *handle
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(app.handle());
    crate::sound::start(crate::sound::Place::Menu);
    app.try_run().map_err(|error| JsValue::from_str(&error))
}

thread_local! {
    static GAME: RefCell<Option<rune::AppHandle<WebGame>>> = const { RefCell::new(None) };
}

fn with_game(f: impl FnOnce(&mut WebGame, &mut Tx) + Send + 'static) {
    GAME.with(|game| {
        if let Some(handle) = &*game.borrow() {
            handle.update(f);
        }
    });
}

/// Mounts the HOME screen and overlay on the page's canvas `canvas_id`, stacked over the game.
#[wasm_bindgen]
pub fn start_game(canvas_id: &str) -> Result<(), JsValue> {
    let mut options = rune::WindowOptions::default();
    options.transparent = true;
    let app = game_app(Rc::new(Bridge))
        .canvas_id(canvas_id)
        .window_options(options)
        .click_through_empty(true)
        .preserve_host_focus(true);
    GAME.with(|game| *game.borrow_mut() = Some(app.handle()));
    crate::sound::start(crate::sound::Place::Game);
    app.try_run().map_err(|error| JsValue::from_str(&error))
}

/// The page asks for the HOME screen (Escape, P, a Remote's HOME, a gamepad's Guide): it opens,
/// or closes when open. The shell answers with `pause` or `resume`.
#[wasm_bindgen]
pub fn game_home() {
    with_game(|s, _| s.home_pressed());
}

/// Gamepad or arrow-key navigation while the HOME screen is open: left, right, up, down,
/// select, back, page-left or page-right.
#[wasm_bindgen]
pub fn game_navigate(step: &str) {
    let step = match step {
        "left" => Navigate::Left,
        "right" => Navigate::Right,
        "up" => Navigate::Up,
        "down" => Navigate::Down,
        "select" => Navigate::Select,
        "back" => Navigate::Back,
        "page-left" => Navigate::PageLeft,
        "page-right" => Navigate::PageRight,
        _ => return,
    };
    with_game(move |s, tx| s.navigate(step, tx));
}

/// The page's controllers while the HOME screen is open, as JSON: each pad's inputs in the
/// bindings' order (`a`, `b`, `x`, `y`, `menu`, `left`, …), mapped like the desktop's.
#[wasm_bindgen]
pub fn game_pads(samples: &str) {
    let samples: Value = serde_json::from_str(samples).unwrap_or_default();
    with_game(move |s, tx| s.pads(&samples, tx));
}

/// The machine worker's `stats` message, as JSON.
#[wasm_bindgen]
pub fn game_stats(figures: &str) {
    let figures: Value = serde_json::from_str(figures).unwrap_or_default();
    with_game(move |s, _| {
        s.stats(&figures);
    });
}

/// A function key the page saw while the title runs (`f3`): the overlay's shortcut shows or
/// hides the overlay and saves the choice.
#[wasm_bindgen]
pub fn game_key_name(name: &str) {
    let name = name.to_owned();
    with_game(move |s, _| {
        s.shortcut(&name);
    });
}

/// A line for the player (a command's answer): in the HOME screen, or over the game for a while.
#[wasm_bindgen]
pub fn game_status(line: &str) {
    let line = line.to_owned();
    with_game(move |s, tx| s.set_status(line, tx));
}

/// State changed without a pad or a frame (a phone joined, or calibration advanced).
#[wasm_bindgen]
pub fn game_refresh() {
    with_game(|s, _| s.refresh());
}
