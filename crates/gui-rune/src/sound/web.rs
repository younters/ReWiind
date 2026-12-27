//! The browser's sound: effects are buffers Web Audio plays at once, and music is rendered a
//! little ahead in short pieces. The page may only sound after the player's first press; until
//! then effects are dropped and the music waits (`web/bridge.js`).

use super::{Message, Place, Sink};
use alchemii_ui_sound::{Clip, Command, Desk, Levels, Mixer, Request, gain};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/web/bridge.js")]
extern "C" {
    /// Calls `tick` ten times a second, or stops.
    #[wasm_bindgen(js_name = soundTimer)]
    fn timer(tick: Option<&js_sys::Function>);
    /// Seconds of music queued; negative while the page may not sound.
    #[wasm_bindgen(js_name = soundAhead)]
    fn ahead() -> f64;
    /// Keeps an effect's interleaved frames as buffer `id`.
    #[wasm_bindgen(js_name = soundLoad)]
    fn load(id: u32, frames: &[f32]) -> bool;
    #[wasm_bindgen(js_name = soundPlay)]
    fn play(id: u32, wait: f64, gain: f32, ducks: bool);
    #[wasm_bindgen(js_name = soundHush)]
    fn hush();
    /// Queues the next interleaved frames of music.
    #[wasm_bindgen(js_name = soundMusic)]
    fn music(frames: &[f32]);
}

/// Seconds of music kept queued, and the frames rendered at a time (a few milliseconds' work).
const AHEAD: f64 = 0.4;
const CHUNK: usize = 4_800;

struct Speaker {
    desk: Desk,
    mixer: Mixer,
    effects: u8,
    /// Buffers handed over, by the clip they came from.
    loaded: HashMap<*const Clip, (Arc<Clip>, u32)>,
    tick: Option<Closure<dyn Fn()>>,
    ticking: bool,
    prepared: bool,
}

impl Speaker {
    fn hear(&mut self, message: Message) {
        let Message::Ask(request) = message;
        let sounds = matches!(request, Request::Play(_) | Request::Sample(..));
        if sounds && ahead() < 0. {
            return;
        }
        self.prepared &= !matches!(request, Request::Settings(_));
        let mut commands = Vec::new();
        self.desk
            .handle(request, &mut |command| commands.push(command));
        for command in commands {
            match command {
                Command::Play { clip, wait } => self.play(&clip, wait),
                Command::Hush => hush(),
                command => {
                    if let Command::Volume { effects, .. } = command {
                        self.effects = effects;
                    }
                    self.mixer.apply(command);
                }
            }
        }
        self.run();
    }

    fn play(&mut self, clip: &Arc<Clip>, wait: u32) {
        let next = self.loaded.len() as u32;
        let at = Arc::as_ptr(clip);
        let id = match self.loaded.get(&at) {
            Some((_, id)) => *id,
            None => {
                if !load(next, clip.frames.as_flattened()) {
                    return;
                }
                self.loaded.insert(at, (clip.clone(), next));
                next
            }
        };
        let wait = f64::from(wait) / f64::from(alchemii_ui_sound::RATE);
        play(id, wait, gain(self.effects), clip.ducks);
    }

    fn run(&mut self) {
        let wanted = !self.mixer.silent() || !self.prepared;
        if wanted != self.ticking {
            self.ticking = wanted;
            let tick = self.tick.as_ref().map(|tick| tick.as_ref().unchecked_ref());
            timer(tick.filter(|_| wanted));
        }
    }

    fn tick(&mut self) {
        let queued = ahead();
        if queued < 0. {
            return;
        }
        if !self.mixer.silent() {
            let mut queued = queued;
            while queued < AHEAD {
                let mut frames = vec![[0.; 2]; CHUNK];
                self.mixer.mix(&mut frames);
                music(frames.as_flattened());
                queued += CHUNK as f64 / f64::from(alchemii_ui_sound::RATE);
            }
        }
        if !self.prepared {
            self.prepared = !self.desk.prepare();
        }
        self.run();
    }
}

pub(super) fn sink(place: Place, levels: Levels) -> Sink {
    let speaker = Rc::new(RefCell::new(Speaker {
        desk: Desk::new(levels),
        mixer: Mixer::default(),
        effects: levels.effects,
        loaded: HashMap::new(),
        tick: None,
        ticking: false,
        // Over a game the effects are rendered as they are first needed.
        prepared: place != Place::Menu,
    }));
    let ticker = Rc::downgrade(&speaker);
    {
        let mut speaker = speaker.borrow_mut();
        speaker.tick = Some(Closure::new(move || {
            if let Some(speaker) = ticker.upgrade()
                && let Ok(mut speaker) = speaker.try_borrow_mut()
            {
                speaker.tick();
            }
        }));
        let speaker = &mut *speaker;
        let mixer = &mut speaker.mixer;
        speaker.desk.restart(&mut |command| mixer.apply(command));
        speaker.run();
    }
    Box::new(move |message| {
        if let Ok(mut speaker) = speaker.try_borrow_mut() {
            speaker.hear(message);
        }
    })
}
