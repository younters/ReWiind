//! The shell's sounds: original music and effects, synthesized at 48 kHz from small scores and
//! instrument tables. Nothing of ours is sampled; a title's own sound plays as a [`Recording`]. The same code gives the same samples on every
//! platform.
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod cue;
mod desk;
mod math;
mod mixer;
mod music;
mod recording;
mod score;
mod style;
mod synth;

pub use cue::{Cue, HOVERS};
pub use desk::{Desk, Levels, Limiter, Request};
pub use mixer::{Clip, Command, Mixer, gain};
pub use music::Player;
pub use recording::Recording;
pub use style::{Choices, Piece, Slot, Style};

/// Frames per second of everything the crate renders.
pub const RATE: u32 = 48_000;

/// The volume, out of 100, that plays everything as composed.
pub const DEFAULT_VOLUME: u8 = 70;

#[cfg(test)]
mod tests;
