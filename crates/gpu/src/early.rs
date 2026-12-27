//! EFB copies read back before the machine asks for them.
//!
//! A game that reads a copy from memory usually does so again for the next copy to the same
//! place. Once that has happened a few times, the read is submitted with the copy, so its
//! pixels are already there, or at least on their way, when the machine wants them. A read
//! nobody asked for costs the GPU one texture copy, so a place loses its credit when its
//! copies stop being read.

use std::collections::HashMap;

use alchemii_render::Range;

/// Copies of a place read in a row before the next one is read early.
const TRUST: u8 = 2;
/// The most credit a place keeps: how many unread copies past `TRUST` it takes to stop.
const CREDIT: u8 = 3;
/// Places remembered. A game that never copies to the same place twice starts over.
const PLACES: usize = 64;

/// Reads submitted with their copies, and what became of them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EarlyReads {
    pub started: u64,
    /// Started reads the machine then asked for.
    pub used: u64,
    /// Started reads whose copy was replaced or dropped unread.
    pub wasted: u64,
    /// Copies the machine asked for with no read started.
    pub late: u64,
}

struct Place<R> {
    credit: u8,
    /// Whether the machine asked for the place's latest copy.
    asked: bool,
    read: Option<(Range, R)>,
}

/// What is known of each place copies go to, with the reads started for them.
pub(crate) struct Guess<R> {
    places: HashMap<(u32, usize), Place<R>>,
    pub(crate) stats: EarlyReads,
}

impl<R> Default for Guess<R> {
    fn default() -> Self {
        Self {
            places: HashMap::new(),
            stats: EarlyReads::default(),
        }
    }
}

impl<R> Guess<R> {
    /// Notes a new copy, which settles whether the one before it was read, and tells whether
    /// to read this one early.
    pub fn copied(&mut self, range: Range) -> bool {
        let Some(place) = self.places.get_mut(&(range.address, range.bytes)) else {
            return false;
        };
        if place.read.take().is_some() {
            self.stats.wasted += 1;
        }
        if std::mem::take(&mut place.asked) {
            place.credit = (place.credit + 1).min(CREDIT);
        } else {
            place.credit = place.credit.saturating_sub(1);
        }
        place.credit >= TRUST
    }

    pub fn started(&mut self, range: Range, read: R) {
        if let Some(place) = self.places.get_mut(&(range.address, range.bytes)) {
            place.read = Some((range, read));
            self.stats.started += 1;
        }
    }

    /// Notes that the machine asks for a copy, and hands over its read if one was started.
    pub fn asked(&mut self, range: Range) -> Option<R> {
        let key = (range.address, range.bytes);
        if self.places.len() >= PLACES && !self.places.contains_key(&key) {
            self.clear();
        }
        let place = self.places.entry(key).or_insert(Place {
            credit: 0,
            asked: false,
            read: None,
        });
        place.asked = true;
        if let Some((_, read)) = place.read.take_if(|(started, _)| *started == range) {
            self.stats.used += 1;
            return Some(read);
        }
        self.stats.late += 1;
        None
    }

    /// Forgets every place, as on a reset.
    pub fn clear(&mut self) {
        let unread = self.places.values().filter(|p| p.read.is_some()).count();
        self.stats.wasted += unread as u64;
        self.places.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(generation: u64) -> Range {
        Range {
            address: 0x1000,
            bytes: 64,
            generation,
        }
    }

    /// Copies once per entry; the machine asks for the copies marked true.
    fn run(asks: impl IntoIterator<Item = bool>) -> EarlyReads {
        let mut guess = Guess::default();
        for (generation, ask) in asks.into_iter().enumerate() {
            let range = range(generation as u64);
            if guess.copied(range) {
                guess.started(range, generation);
            }
            if ask && let Some(read) = guess.asked(range) {
                assert_eq!(read, generation, "another copy's pixels");
            }
        }
        guess.stats
    }

    #[test]
    fn copies_read_every_time_are_read_early() {
        let stats = run([true; 100]);
        assert_eq!((stats.late, stats.used, stats.wasted), (2, 98, 0));
    }

    #[test]
    fn unread_copies_are_not_read_for_long() {
        let stats = run((0..100).map(|i| i < 10));
        assert_eq!(stats.used, 8);
        // The first unread copy, and the one after it.
        assert_eq!(stats.wasted, 2);
    }

    #[test]
    fn copies_read_now_and_then_are_not_read_early() {
        assert_eq!(run((0..100).map(|i| i % 2 == 0)).started, 0);
        assert_eq!(run((0..100).map(|i| i % 5 == 0)).started, 0);
    }

    #[test]
    fn an_older_copy_is_not_answered_with_a_newer_one() {
        let mut guess = Guess::default();
        for generation in 0..3 {
            if guess.copied(range(generation)) {
                guess.started(range(generation), generation);
            }
            if generation < 2 {
                assert_eq!(guess.asked(range(generation)), None);
            }
        }
        assert_eq!(guess.stats.started, 1);
        assert_eq!(guess.asked(range(1)), None);
        assert_eq!(guess.asked(range(2)), Some(2));
    }
}
