//! The effects. All notes come from D E F# A B, the scale the music shares.

use crate::{
    RATE, math,
    style::Style,
    synth::{Finish, Instrument, Note, Room, STEP, Voice},
};

/// Something the shell says with a sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Cue {
    Hover,
    Select,
    Back,
    ToggleOn,
    ToggleOff,
    Tick,
    PageLeft,
    PageRight,
    Edge,
    Preview,
    Start,
    Return,
    HomeOpen,
    HomeClose,
    Dialog,
    Error,
    BuildDone,
    PadOn,
    PadOff,
}

/// How many pitches hover moves between.
pub const HOVERS: usize = 3;

impl Cue {
    pub const ALL: [Self; 19] = [
        Self::Hover,
        Self::Select,
        Self::Back,
        Self::ToggleOn,
        Self::ToggleOff,
        Self::Tick,
        Self::PageLeft,
        Self::PageRight,
        Self::Edge,
        Self::Preview,
        Self::Start,
        Self::Return,
        Self::HomeOpen,
        Self::HomeClose,
        Self::Dialog,
        Self::Error,
        Self::BuildDone,
        Self::PadOn,
        Self::PadOff,
    ];

    /// Music steps back a little under it.
    pub fn ducks(self) -> bool {
        matches!(
            self,
            Self::Preview
                | Self::Start
                | Self::Return
                | Self::HomeOpen
                | Self::HomeClose
                | Self::Dialog
                | Self::Error
                | Self::BuildDone
        )
    }

    /// The least time between two of these, in seconds, so quick movement never rattles.
    pub fn spacing(self) -> f64 {
        match self {
            Self::Hover => 0.075,
            Self::Tick => 0.05,
            Self::PageLeft | Self::PageRight | Self::Edge => 0.12,
            _ => 0.04,
        }
    }

    /// The effect's highest peak at the default volume, in decibels below full scale.
    pub fn peak(self) -> f64 {
        match self {
            Self::Hover => -30.0,
            Self::Tick => -27.0,
            Self::Edge | Self::ToggleOff | Self::PageLeft | Self::PageRight => -20.0,
            Self::Back | Self::ToggleOn | Self::PadOff => -18.0,
            Self::Select | Self::Error | Self::Dialog | Self::Preview | Self::PadOn => -16.0,
            Self::HomeOpen | Self::HomeClose | Self::Return => -15.0,
            Self::Start | Self::BuildDone => -13.0,
        }
    }

    /// Renders the effect. `variation` picks the hover pitch and is ignored elsewhere.
    pub fn render(self, style: Style, variation: usize) -> Vec<[f32; 2]> {
        let mut take = Take::default();
        style.effect(self, variation, &mut take);
        take.finish(math::db(self.peak()))
    }
}

/// The voices of one effect.
#[derive(Default)]
pub struct Take(Vec<Voice>);

fn frames(seconds: f32) -> u32 {
    (seconds * RATE as f32) as u32
}

impl Take {
    fn add(&mut self, instrument: &Instrument, at: f32, key: &str, note: Note) {
        let key = f64::from(crate::score::key(key).unwrap_or(69));
        let seed = self.0.len() as u32 + 5;
        self.0.push(Voice::new(
            instrument,
            Note { key, ..note },
            frames(at),
            seed,
        ));
    }

    /// A note at `at` seconds.
    pub fn note(&mut self, instrument: &Instrument, at: f32, key: &str, level: f32, pan: f32) {
        self.bend(instrument, at, key, level, pan, 0.0);
    }

    /// A note held for `gate` seconds.
    pub fn hold(&mut self, instrument: &Instrument, at: f32, key: &str, level: f32, gate: f32) {
        self.add(
            instrument,
            at,
            key,
            Note {
                level,
                gate,
                ..Note::default()
            },
        );
    }

    /// A note whose pitch starts `bend` semitones away and settles at once.
    pub fn bend(
        &mut self,
        instrument: &Instrument,
        at: f32,
        key: &str,
        level: f32,
        pan: f32,
        bend: f32,
    ) {
        self.add(
            instrument,
            at,
            key,
            Note {
                level,
                pan,
                bend,
                ..Note::default()
            },
        );
    }

    /// A note that slides from `bend` semitones away, halving the distance every `glide` seconds.
    pub fn slide(
        &mut self,
        instrument: &Instrument,
        at: f32,
        key: &str,
        level: f32,
        bend: f32,
        glide: f32,
    ) {
        self.add(
            instrument,
            at,
            key,
            Note {
                level,
                bend,
                glide,
                ..Note::default()
            },
        );
    }

    /// Moving air: hertz and position from and to, over `seconds`.
    pub fn air(&mut self, hz: (f32, f32), pan: (f32, f32), seconds: f32, level: f32, at: f32) {
        self.0
            .push(Voice::sweep(hz, pan, seconds, level, frames(at)));
    }

    /// Mixes the voices in a small room, scales them to `peak`, and ends in true silence.
    fn finish(mut self, peak: f32) -> Vec<[f32; 2]> {
        let mut out: Vec<[f32; 2]> = Vec::new();
        let mut room = Room::new(0.8);
        let mut finish = Finish::default();
        let mut tail = RATE as usize / STEP;
        while tail > 0 {
            let mut block = [[0.0; 2]; STEP];
            let mut wet = [[0.0; 2]; STEP];
            self.0
                .retain_mut(|voice| voice.render(&mut block, &mut wet));
            if self.0.is_empty() {
                tail -= 1;
            }
            room.add(&wet, &mut block);
            finish.apply(&mut block, 1.0);
            out.extend(block);
        }
        let loudest = out.iter().flatten().fold(0.0f32, |a, b| a.max(b.abs()));
        let heard = |frame: &[f32; 2]| frame[0].abs().max(frame[1].abs()) > loudest * 0.001;
        let end = out.iter().rposition(heard).map_or(0, |at| at + 1);
        let fade = (RATE as usize / 50).min(end);
        out.truncate(end);
        for (i, frame) in out[end - fade..].iter_mut().enumerate() {
            let left = 1.0 - (i + 1) as f32 / fade as f32;
            *frame = frame.map(|sample| sample * left);
        }
        let gain = peak / loudest.max(1e-9);
        for frame in &mut out {
            *frame = frame.map(|sample| sample * gain);
        }
        out
    }
}
