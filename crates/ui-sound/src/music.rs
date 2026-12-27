//! The pieces, and the player that renders them in blocks.
//!
//! Every piece uses the notes of D major, so the effects (its five-note scale) always fit.
//! Voices and the room carry on over the end of a piece into its next pass, so there is no
//! seam. Some lines play only on every second pass.

use crate::{
    RATE,
    math::{self, Rng},
    score::{self, Event},
    synth::{Finish, Instrument, Note, Room, STEP, Voice},
};

/// Which passes play a line.
pub const EVERY: u8 = 3;
pub const FIRST: u8 = 1;
pub const SECOND: u8 = 2;

/// One instrument's part.
pub struct Line {
    pub voice: &'static Instrument,
    pub level: f32,
    pub pan: f32,
    /// Which of two alternating passes play the line.
    pub passes: u8,
    pub text: &'static str,
}

pub struct Score {
    /// Eighths per bar.
    pub bar: u32,
    /// Quarter notes per minute.
    pub tempo: f64,
    /// Overall level in decibels.
    pub gain: f64,
    pub lines: &'static [Line],
}

/// A line with its notes read.
struct Part {
    line: &'static Line,
    events: Vec<Event>,
}

/// Plays one piece without end.
pub struct Player {
    parts: Vec<Part>,
    voices: Vec<Voice>,
    room: Room,
    finish: Finish,
    gain: f32,
    eighth: f64,
    /// Frames in one pass, a whole number of steps.
    length: u64,
    at: u64,
    block: [[f32; 2]; STEP],
    used: usize,
}

impl Player {
    pub fn new(score: &'static Score) -> Self {
        let mut eighths = 0;
        let parts = score
            .lines
            .iter()
            .map(|line| {
                // The tests read every score, so a mistake never reaches a build.
                let (mut events, length) = score::parse(line.text, score.bar).unwrap_or_default();
                events.sort_by_key(|event| event.at);
                eighths = eighths.max(length);
                Part { line, events }
            })
            .collect();
        let eighth = f64::from(RATE) * 30.0 / score.tempo;
        Self {
            parts,
            voices: Vec::new(),
            room: Room::new(1.7),
            finish: Finish::default(),
            gain: math::db(score.gain),
            eighth,
            length: (f64::from(eighths) * eighth) as u64 / STEP as u64 * STEP as u64,
            at: 0,
            block: [[0.0; 2]; STEP],
            used: STEP,
        }
    }

    /// Frames in one pass. Two passes make the whole cycle.
    pub fn length(&self) -> u64 {
        self.length
    }

    /// Fills `out` with the next frames.
    pub fn render(&mut self, out: &mut [[f32; 2]]) {
        for frame in out {
            if self.used == STEP {
                self.step();
                self.used = 0;
            }
            *frame = self.block[self.used];
            self.used += 1;
        }
    }

    fn step(&mut self) {
        let pass = self.at / self.length;
        let from = self.at % self.length;
        let to = from + STEP as u64;
        let mask = 1 << (pass % 2);
        for (index, part) in self.parts.iter().enumerate() {
            if part.line.passes & mask == 0 {
                continue;
            }
            // A note's time in the piece is on the beat, plus a little looseness when it starts.
            let first = part
                .events
                .partition_point(|event| ((f64::from(event.at) * self.eighth) as u64) < from);
            for event in &part.events[first..] {
                let on = (f64::from(event.at) * self.eighth) as u64;
                if on >= to {
                    break;
                }
                let seed = event.at * 64 + u32::from(event.key) + index as u32 * 8191;
                let mut loose = Rng::new(seed + 1);
                loose.next();
                let late = (loose.next() + 1.0) * 0.006 + f32::from(event.order) * 0.018;
                let touch = 1.0 + loose.next() * 0.09;
                let note = Note {
                    key: f64::from(event.key),
                    level: part.line.level * touch * if event.soft { 0.62 } else { 1.0 },
                    pan: part.line.pan,
                    gate: (f64::from(event.length) * self.eighth / f64::from(RATE)) as f32,
                    ..Note::default()
                };
                let wait = (on - from) as u32 + (late * RATE as f32) as u32;
                self.voices
                    .push(Voice::new(part.line.voice, note, wait, seed));
            }
        }
        self.at += STEP as u64;
        self.block = [[0.0; 2]; STEP];
        let mut wet = [[0.0; 2]; STEP];
        let block = &mut self.block;
        self.voices
            .retain_mut(|voice| voice.render(block, &mut wet));
        self.room.add(&wet, block);
        self.finish.apply(block, self.gain);
    }
}
