//! The shell's sounds (docs/rune-gui-rust.md, Sound): turns the views' cues and places into
//! requests for `alchemii-ui-sound`, and keeps the player's volumes and choices. The views
//! never wait for audio, and nothing here can fail them.
//!
//! [`start`] connects this UI thread to its output: on the desktop a worker thread
//! ([`native`]), in the browser Web Audio ([`web`]). Without it (tests, captures) all is silent.

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(target_arch = "wasm32")]
mod web;

use crate::cue;
use crate::theme::storage;
use alchemii_ui_sound::{Choices, Cue, Levels, Limiter, Piece, Recording, Request, Slot, Style};
use serde_json::{Value, json};
use std::{cell::RefCell, sync::Arc};

const KEY: &str = if cfg!(target_arch = "wasm32") {
    "alchemii-rune-sound"
} else {
    "rune_sound"
};

/// Where the shell's sound comes out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// The home menu, which has the output to itself.
    Menu,
    /// The HOME screen over a game, whose own output carries it.
    Game,
}

/// What the output is told.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Message {
    Ask(Request),
    /// Give the device up now: a game has the screen.
    #[cfg(not(target_arch = "wasm32"))]
    Rest,
}

type Sink = Box<dyn Fn(Message)>;

struct Front {
    levels: Levels,
    limiter: Limiter,
    epoch: rune::time::Instant,
    scene: Option<Piece>,
    title: Option<Arc<Recording>>,
    /// The music picked on the Sound page, playing there in place of the page's own.
    audition: Option<Piece>,
    sink: Option<Sink>,
}

thread_local! {
    static FRONT: RefCell<Front> = RefCell::new(Front {
        levels: read(),
        limiter: Limiter::default(),
        epoch: rune::time::Instant::now(),
        scene: None,
        title: None,
        audition: None,
        sink: None,
    });
}

impl Front {
    fn send(&self, message: Message) {
        if let Some(sink) = &self.sink {
            sink(message);
        }
    }

    fn ask(&self, request: Request) {
        self.send(Message::Ask(request));
    }

    fn save(&self) -> Result<(), String> {
        self.ask(Request::Settings(self.levels));
        storage::save_value(KEY, write(&self.levels))
    }
}

/// Connects this thread's cues to the speakers.
pub(crate) fn start(place: Place) {
    #[cfg(not(target_arch = "wasm32"))]
    let sink = native::sink(place, levels());
    #[cfg(target_arch = "wasm32")]
    let sink = web::sink(place, levels());
    connect(sink);
}

fn connect(sink: Sink) {
    FRONT.with_borrow_mut(|front| front.sink = Some(sink));
    cue::listen(|cue| play(sounding(cue)));
}

fn sounding(cue: cue::Cue) -> Cue {
    use cue::Cue as Did;
    match cue {
        Did::Hover => Cue::Hover,
        Did::Press | Did::Screen => Cue::Select,
        Did::Back => Cue::Back,
        Did::Toggle { on: true } => Cue::ToggleOn,
        Did::Toggle { on: false } => Cue::ToggleOff,
        Did::Step { .. } => Cue::Tick,
        Did::Page { forward: true } => Cue::PageRight,
        Did::Page { forward: false } => Cue::PageLeft,
        Did::Edge { .. } => Cue::Edge,
        Did::HomeOpen => Cue::HomeOpen,
        Did::HomeClose => Cue::HomeClose,
        Did::Dialog => Cue::Dialog,
        Did::Preview => Cue::Preview,
        Did::Start => Cue::Start,
        Did::Return => Cue::Return,
        Did::Error => Cue::Error,
        Did::Built => Cue::BuildDone,
        Did::Pad { on: true } => Cue::PadOn,
        Did::Pad { on: false } => Cue::PadOff,
    }
}

fn play(cue: Cue) {
    FRONT.with_borrow_mut(|front| {
        let now = front.epoch.elapsed().as_secs_f64();
        if front.levels.effects > 0 && front.limiter.allow(cue, now) {
            front.ask(Request::Play(cue));
        }
    });
}

/// The music of the place now showing. Cheap to call on every poll.
pub(crate) fn scene(scene: Option<Piece>, seconds: f32) {
    FRONT.with_borrow_mut(|front| {
        let scene = scene.map(|piece| front.audition.unwrap_or(piece));
        if front.scene != scene {
            front.scene = scene;
            front.ask(Request::Scene(scene, seconds));
        }
    });
}

/// The sound of the title whose page is open, in place of the music.
pub(crate) fn title(title: Option<&Arc<Recording>>) {
    FRONT.with_borrow_mut(|front| {
        if front.title.as_ref() != title {
            front.title = title.cloned();
            front.ask(Request::Title(front.title.clone()));
        }
    });
}

/// A game has the screen: stop everything and let go of the device.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn rest() {
    FRONT.with_borrow_mut(|front| {
        front.scene = None;
        front.send(Message::Rest);
    });
}

pub(crate) fn levels() -> Levels {
    FRONT.with_borrow(|front| front.levels)
}

/// Steps a volume by ten, live.
pub(crate) fn step(music: bool, up: bool) -> Result<(), String> {
    FRONT.with_borrow_mut(|front| {
        let volume = if music {
            &mut front.levels.music
        } else {
            &mut front.levels.effects
        };
        let tens = (*volume + 5) / 10;
        *volume = if up { tens + 1 } else { tens.saturating_sub(1) }.min(10) * 10;
        front.save()
    })
}

/// Picks `style` for one sound, or for all of them, and lets the player hear it. Picking the
/// current one again repeats it.
pub(crate) fn choose(slot: Option<Slot>, style: Style) -> Result<(), String> {
    cue::answered();
    FRONT.with_borrow_mut(|front| {
        match slot {
            Some(slot) => front.levels.choices.set(slot, style),
            None => front.levels.choices = Choices::all(style),
        }
        let saved = front.save();
        match slot.and_then(Slot::piece) {
            Some(piece) => {
                front.audition = Some(piece);
                if front.scene.is_some() && front.scene != Some(piece) {
                    front.scene = Some(piece);
                    front.ask(Request::Scene(front.scene, 0.6));
                }
            }
            None => front.ask(Request::Sample(slot.unwrap_or(Slot::Select), style)),
        }
        saved
    })
}

/// The Sound page closed: the place's own music plays again.
pub(crate) fn end_audition() {
    FRONT.with_borrow_mut(|front| front.audition = None);
}

/// The settings files may have changed underneath: a backup was imported, or a game ran.
pub(crate) fn reload() {
    FRONT.with_borrow_mut(|front| {
        let levels = read();
        if levels != front.levels {
            front.levels = levels;
            front.ask(Request::Settings(levels));
        }
    });
}

fn read() -> Levels {
    levels_from(&storage::read_value(KEY).unwrap_or_default())
}

/// Reads the saved form; anything missing or unknown keeps its default.
fn levels_from(value: &Value) -> Levels {
    let mut levels = Levels::default();
    let volume = |key: &str, default: u8| value[key].as_u64().map_or(default, |n| n.min(100) as u8);
    levels.music = volume("music", levels.music);
    levels.effects = volume("effects", levels.effects);
    for slot in Slot::ALL {
        let chosen = value["styles"][slot.id()].as_str();
        if let Some(style) = Style::ALL
            .into_iter()
            .find(|style| chosen.is_some_and(|name| name.eq_ignore_ascii_case(style.name())))
        {
            levels.choices.set(slot, style);
        }
    }
    levels
}

fn write(levels: &Levels) -> Value {
    let styles: serde_json::Map<String, Value> = Slot::ALL
        .into_iter()
        .map(|slot| {
            let name = levels.choices.get(slot).name().to_lowercase();
            (slot.id().to_owned(), name.into())
        })
        .collect();
    json!({ "music": levels.music, "effects": levels.effects, "styles": styles })
}

/// Collects this thread's messages, for tests.
#[cfg(test)]
pub(crate) fn record() -> std::rc::Rc<RefCell<Vec<Message>>> {
    let heard = std::rc::Rc::new(RefCell::new(Vec::new()));
    let sink = heard.clone();
    connect(Box::new(move |message| sink.borrow_mut().push(message)));
    heard
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_a_round_trip_and_bad_files() {
        let mut levels = Levels {
            music: 20,
            effects: 0,
            ..Levels::default()
        };
        levels.choices.set(Slot::Home, Style::Air);
        levels.choices.set(Slot::MenuMusic, Style::Wood);
        assert_eq!(levels_from(&write(&levels)), levels);
        for bad in [
            Value::Null,
            json!([]),
            json!({"music": "loud", "styles": {"home": "tin", "page": 3}}),
        ] {
            assert_eq!(levels_from(&bad), Levels::default());
        }
        assert_eq!(levels_from(&json!({"music": 900})).music, 100);
    }

    #[test]
    fn a_sweep_over_the_grid_sounds_a_few_times_only() {
        let heard = record();
        for _ in 0..50 {
            cue::play(cue::Cue::Hover);
        }
        assert!(heard.borrow().len() <= 2, "{}", heard.borrow().len());
    }
}
