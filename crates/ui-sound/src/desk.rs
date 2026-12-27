//! The shell's side: keeps the player's choices and the rendered effects, and turns requests
//! into mixer commands. It belongs on a worker thread where there is one.

use crate::{
    DEFAULT_VOLUME, RATE,
    cue::{Cue, HOVERS},
    mixer::{Clip, Command},
    recording::Recording,
    style::{Choices, Piece, Slot, Style},
};
use std::{collections::HashMap, sync::Arc};

/// The player's sound settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Levels {
    /// 0 to 100.
    pub music: u8,
    /// 0 to 100.
    pub effects: u8,
    pub choices: Choices,
}

impl Default for Levels {
    fn default() -> Self {
        Self {
            music: DEFAULT_VOLUME,
            effects: DEFAULT_VOLUME,
            choices: Choices::default(),
        }
    }
}

impl Levels {
    pub fn silent(&self) -> bool {
        self.music == 0 && self.effects == 0
    }
}

/// What a view or its host wants to hear.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Settings(Levels),
    Play(Cue),
    /// Plays one style of a sound by itself, cutting off the last sample.
    Sample(Slot, Style),
    /// The music of the current place, faded over some seconds.
    Scene(Option<Piece>, f32),
    /// A title's own sound in place of the music, once or for as long as it repeats itself; then
    /// silence until this is none again.
    Title(Option<Arc<Recording>>),
}

#[derive(Clone, PartialEq)]
enum Track {
    Music(Piece, Style),
    Title(Arc<Recording>),
}

pub struct Desk {
    levels: Levels,
    scene: Option<Piece>,
    title: Option<Arc<Recording>>,
    /// The title's sound was cut off: it does not begin again.
    heard: bool,
    /// What plays, or has played to its end.
    track: Option<Track>,
    clips: HashMap<(Cue, Style, usize), Arc<Clip>>,
    /// Which hover pitch comes next.
    hover: usize,
}

impl Desk {
    pub fn new(levels: Levels) -> Self {
        Self {
            levels,
            scene: None,
            title: None,
            heard: false,
            track: None,
            clips: HashMap::new(),
            hover: 0,
        }
    }

    pub fn levels(&self) -> &Levels {
        &self.levels
    }

    /// A menu is showing and something in it can sound.
    pub fn active(&self) -> bool {
        self.scene.is_some() && !self.levels.silent()
    }

    /// Commands that bring a fresh mixer to the current state.
    pub fn restart(&mut self, out: &mut dyn FnMut(Command)) {
        self.track = None;
        self.volume(out);
        self.music(1.5, out);
    }

    pub fn handle(&mut self, request: Request, out: &mut dyn FnMut(Command)) {
        match request {
            Request::Settings(levels) => {
                self.levels = levels;
                self.volume(out);
                self.music(0.6, out);
            }
            Request::Play(cue) => {
                if self.levels.effects == 0 {
                    return;
                }
                let variation = if cue == Cue::Hover { self.vary() } else { 0 };
                let style = self.levels.choices.get(Slot::of(cue));
                let clip = self.clip(cue, style, variation);
                out(Command::Play { clip, wait: 0 });
            }
            Request::Sample(slot, style) => {
                out(Command::Hush);
                let mut wait = 0;
                for &cue in slot.cues() {
                    let clip = self.clip(cue, style, 0);
                    // The second of a pair follows once the first has mostly died away.
                    let next = wait + (clip.frames.len() as u32).min(RATE * 7 / 10);
                    out(Command::Play { clip, wait });
                    wait = next;
                }
            }
            Request::Scene(scene, seconds) => {
                if scene.is_none()
                    && matches!(&self.track, Some(Track::Title(title)) if title.repeats.is_none())
                {
                    self.heard = true;
                }
                self.scene = scene;
                self.music(seconds, out);
            }
            Request::Title(title) => {
                self.title = title;
                self.heard = false;
                self.music(0.8, out);
            }
        }
    }

    /// Renders one chosen effect that is still missing. False once all are ready.
    pub fn prepare(&mut self) -> bool {
        let missing = Cue::ALL.into_iter().find_map(|cue| {
            let style = self.levels.choices.get(Slot::of(cue));
            (0..if cue == Cue::Hover { HOVERS } else { 1 })
                .map(|variation| (cue, style, variation))
                .find(|key| !self.clips.contains_key(key))
        });
        let Some((cue, style, variation)) = missing else {
            return false;
        };
        self.clip(cue, style, variation);
        true
    }

    fn vary(&mut self) -> usize {
        // Never the same pitch twice running, and no rising or falling run.
        const ORDER: [usize; 8] = [1, 0, 2, 1, 2, 0, 1, 2];
        self.hover = (self.hover + 1) % ORDER.len();
        ORDER[self.hover]
    }

    fn clip(&mut self, cue: Cue, style: Style, variation: usize) -> Arc<Clip> {
        self.clips
            .entry((cue, style, variation))
            .or_insert_with(|| {
                Arc::new(Clip {
                    frames: cue.render(style, variation),
                    ducks: cue.ducks(),
                })
            })
            .clone()
    }

    fn volume(&self, out: &mut dyn FnMut(Command)) {
        out(Command::Volume {
            music: self.levels.music,
            effects: self.levels.effects,
        });
    }

    fn music(&mut self, seconds: f32, out: &mut dyn FnMut(Command)) {
        let track = self.scene.and_then(|piece| match &self.title {
            Some(_) if self.heard => None,
            Some(title) => Some(Track::Title(title.clone())),
            None => Some(Track::Music(piece, self.levels.choices.get(piece.slot()))),
        });
        if track == self.track {
            return;
        }
        self.track = track;
        out(match &self.track {
            Some(Track::Title(title)) => Command::Recording {
                recording: title.clone(),
                seconds,
            },
            Some(Track::Music(piece, style)) => Command::Music {
                player: Some(Box::new(piece.player(*style))),
                seconds,
            },
            None => Command::Music {
                player: None,
                seconds,
            },
        });
    }
}

/// Drops effects that follow their own kind too closely.
#[derive(Default)]
pub struct Limiter(HashMap<Cue, f64>);

impl Limiter {
    /// Whether `cue` may sound at `now`, in seconds.
    pub fn allow(&mut self, cue: Cue, now: f64) -> bool {
        let last = self.0.entry(cue).or_insert(f64::NEG_INFINITY);
        // A clock that went backwards must not silence anything for long.
        if now >= *last && now - *last < cue.spacing() {
            return false;
        }
        *last = now;
        true
    }
}
